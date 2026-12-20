//! The window's picture drawn by the GPU on macOS, as the web build draws its
//! canvas: the renderer's frame goes up at its own size (only the rows that
//! changed), and one fragment shader scales it into the window.
//!
//! Scaling on the CPU ([`crate::render::Renderer::show`]) is a pass over every
//! pixel of the window that changed, and a copy of them into the window's
//! surface: on a Retina screen 5 to 8 million pixels, at up to the monitor's
//! 120 frames a second. Measured on an M3 Pro (2026-12-20, the board's front
//! door at its 120 frames a second, a maximized window of 3600 x 2040): 63%
//! of a core with phosphor mode off and 77 to 93% with it on, at 57 to 96
//! frames a second; the owner saw 130%. The web build, which scales on the
//! GPU, costs him 23 to 35%.
//!
//! The shader is the CPU's arithmetic on the CPU's numbers: the scaler's own
//! taps (which frame pixel each of the window's shows, and its share of a
//! seam) and phosphor mode's own glass (crt.rs's map and shading, built once
//! a size as the CPU's), with render.rs's blends on whole 0RGB pixels; so
//! the picture is the CPU's to the bit. The tint and glow of phosphor mode
//! stay on the CPU, at the frame's own size.
//!
//! The picture goes into [`MacSurface`]'s IOSurfaces, which the window server
//! is handed as before: the same layer, the same sRGB. `BADTERM_GPU=0` keeps
//! the CPU's way; `BADTERM_GPU_CHECK=1` draws both and says, in the frame
//! costs' log (`BADTERM_STATS`), how many pixels differ.
//!
//! [`MacSurface`]: super::mac_surface::MacSurface

use std::ops::Range;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue, MTLCompileOptions,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLResourceOptions, MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use crate::crt::{Crt, CrtMode, Curvature, Scanlines};
use crate::render::{Display, Scaler};

/// The shader: render.rs's `Renderer::show`, per pixel, from the CPU's own
/// numbers. A pixel is 0RGB in a uint, as the CPU's are.
const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

// mac_metal.rs's View, field for field.
struct View {
    uint rx, ry, rw, rh;
    uint nw, nh;
    uint crt, curved, bezel;
};

struct Corner {
    float4 at [[position]];
};

// One triangle over the whole target.
vertex Corner corner(uint id [[vertex_id]]) {
    Corner c;
    c.at = float4(float(id & 1) * 4.0 - 1.0, float(id >> 1) * 4.0 - 1.0, 0.0, 1.0);
    return c;
}

// render.rs's mix: w/256 of a, the rest b.
static uint mixed(uint a, uint b, uint w) {
    uint rb = ((a & 0xFF00FFu) * w + (b & 0xFF00FFu) * (256u - w)) >> 8;
    uint g = (((a >> 8) & 0xFFu) * w + ((b >> 8) & 0xFFu) * (256u - w)) & 0xFF00u;
    return (rb & 0xFF00FFu) | g;
}

// crt.rs's brighten: s/256 of the pixel.
static uint brighten(uint p, uint s) {
    return ((((p & 0xFF00FFu) * s) >> 8) & 0xFF00FFu) | ((((p >> 8) & 0xFFu) * s) & 0xFF00u);
}

// render.rs's blend_over: the bezel's 0xAARRGGBB over the pixel.
static uint over(uint p, uint b) {
    uint a = b >> 24;
    if (a == 0u) {
        return p;
    }
    if (a == 255u) {
        return b & 0xFFFFFFu;
    }
    uint r = (((b >> 16) & 0xFFu) * a + ((p >> 16) & 0xFFu) * (255u - a)) / 255u;
    uint g = (((b >> 8) & 0xFFu) * a + ((p >> 8) & 0xFFu) * (255u - a)) / 255u;
    uint bl = ((b & 0xFFu) * a + (p & 0xFFu) * (255u - a)) / 255u;
    return (r << 16) | (g << 8) | bl;
}

// Row sy of the frame at the picture's width, at a column's tap
// (Scaler::widen).
static uint wide(texture2d<uint, access::read> f, uint2 tx, uint sy, uint nw) {
    uint a = f.read(uint2(tx.x, sy)).r;
    return tx.y == 256u ? a : mixed(a, f.read(uint2(min(tx.x + 1u, nw - 1u), sy)).r, tx.y);
}

// Pixel (x, y) of the frame scaled to the picture (Scaler::row): the first
// frame pixel each column and row shows, and its share of it.
static uint scaled(texture2d<uint, access::read> f, device const uint2 *xs, device const uint2 *ys,
                   constant View &v, uint x, uint y) {
    uint2 tx = xs[x];
    uint2 ty = ys[y];
    uint a = wide(f, tx, ty.x, v.nw);
    return ty.y == 256u ? a : mixed(a, wide(f, tx, min(ty.x + 1u, v.nh - 1u), v.nw), ty.y);
}

// A pixel of the window: black, the picture, phosphor mode's glass, the
// bezel over them.
fragment float4 picture(Corner in [[stage_in]],
                        texture2d<uint, access::read> frame [[texture(0)]],
                        texture2d<uint, access::read> bezel [[texture(1)]],
                        texture2d<uint, access::read> shade [[texture(2)]],
                        texture2d<uint, access::read> map [[texture(3)]],
                        constant View &v [[buffer(0)]],
                        device const uint2 *xs [[buffer(1)]],
                        device const uint2 *ys [[buffer(2)]]) {
    uint2 p = uint2(in.at.xy);
    uint out = 0u;
    if (p.x >= v.rx && p.y >= v.ry && p.x - v.rx < v.rw && p.y - v.ry < v.rh) {
        uint2 at = p - uint2(v.rx, v.ry);
        if (v.crt == 0u) {
            out = scaled(frame, xs, ys, v, at.x, at.y);
        } else {
            // On curved glass, where it shows from: none beyond the edge.
            uint2 from = v.curved != 0u ? map.read(at).rg : at;
            if (from.x != 0xFFFFu) {
                out = brighten(scaled(frame, xs, ys, v, from.x, from.y), shade.read(at).r);
            }
        }
    }
    if (v.bezel != 0u) {
        out = over(out, bezel.read(p).r);
    }
    return float4(float((out >> 16) & 0xFFu), float((out >> 8) & 0xFFu), float(out & 0xFFu), 255.0) / 255.0;
}
"#;

/// How the frame goes into the window: the shader's `View`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct View {
    /// The picture in the window: x, y, width, height.
    rect: [u32; 4],
    /// The frame's size.
    native: [u32; 2],
    /// 1: phosphor mode's glass; 1: curved; 1: a bezel over it all.
    crt: u32,
    curved: u32,
    bezel: u32,
}

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;

/// The frame's and the picture's sizes: (frame w, h, picture w, h).
type Sizes = (usize, usize, usize, usize);

/// What a texture of phosphor mode's glass was built for: the frame's size,
/// the picture's, and the settings.
#[derive(Clone, Copy, PartialEq)]
struct GlassFor((usize, usize), (usize, usize), Scanlines, Curvature);

pub struct Gpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    /// The frame at its own size: its texture, and the size.
    frame: Option<(Texture, (usize, usize))>,
    /// The bezel at the window's size: its texture, its number and size.
    bezel: Option<(Texture, u64, (usize, usize))>,
    /// The scaler's taps for each column and row of the picture, as the
    /// shader reads them, and the frame's and picture's sizes they are for.
    scaler: Scaler,
    taps: Option<(Sizes, Buffer, Buffer)>,
    /// Phosphor mode's glass, built as the CPU's is: its shading, and on
    /// curved glass where each pixel shows from.
    crt: Crt,
    glass: Option<(GlassFor, Texture, Option<Texture>)>,
    /// A texture of each IOSurface drawn into, by its address (the texture
    /// keeps the surface, so the address is not another's while it is here).
    targets: Vec<(usize, Texture)>,
}

/// Whether the window is drawn by the GPU: unless `BADTERM_GPU=0`.
fn wanted() -> bool {
    std::env::var_os("BADTERM_GPU").is_none_or(|v| v != "0")
}

/// Whether each frame is drawn by the CPU too and the two compared
/// (`BADTERM_GPU_CHECK`, for measuring).
pub fn checking() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BADTERM_GPU_CHECK").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// One frame for the GPU to draw: the frame (`native`: its width and
/// height), of which the rows `dirty` are new, shown at `rect` of the window
/// as `display` says, with the bezel and its number over it.
pub struct Picture<'a> {
    pub frame: &'a [u32],
    pub native: (usize, usize),
    pub dirty: &'a [Range<usize>],
    pub rect: (usize, usize, usize, usize),
    pub display: &'a Display,
    pub bezel: Option<(&'a [u32], u64)>,
}

/// What a frame on the GPU cost: going up, and the GPU's own time.
pub struct Cost {
    pub upload: Duration,
    pub gpu: Duration,
}

impl Gpu {
    /// The GPU's way, if it is wanted and there: else the CPU's.
    pub fn wanted() -> Option<Gpu> {
        if !wanted() {
            log::info!("the window is drawn on the CPU (BADTERM_GPU=0)");
            return None;
        }
        match Gpu::new() {
            Ok(gpu) => {
                log::info!("the window is drawn on the GPU ({})", gpu.device.name());
                Some(gpu)
            }
            Err(e) => {
                log::warn!("the window is drawn on the CPU: no GPU drawing ({e:#})");
                None
            }
        }
    }

    pub fn new() -> anyhow::Result<Gpu> {
        let device = MTLCreateSystemDefaultDevice().ok_or_else(|| anyhow!("no Metal device"))?;
        let queue = device.newCommandQueue().ok_or_else(|| anyhow!("no command queue"))?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER), Some(&MTLCompileOptions::new()))
            .map_err(|e| anyhow!("the shader: {}", e.localizedDescription()))?;
        let function = |name: &str| {
            library.newFunctionWithName(&NSString::from_str(name)).ok_or_else(|| anyhow!("no {name} in the shader"))
        };
        let described = MTLRenderPipelineDescriptor::new();
        let (corner, picture) = (function("corner")?, function("picture")?);
        described.setVertexFunction(Some(&corner));
        described.setFragmentFunction(Some(&picture));
        // SAFETY: attachment 0 is within the descriptor's array.
        unsafe { described.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&described)
            .map_err(|e| anyhow!("the pipeline: {}", e.localizedDescription()))?;
        Ok(Gpu {
            device,
            queue,
            pipeline,
            frame: None,
            bezel: None,
            scaler: Scaler::default(),
            taps: None,
            crt: Crt::default(),
            glass: None,
            targets: Vec::new(),
        })
    }

    /// Textures the CPU writes: shared on Apple silicon.
    fn storage(&self) -> MTLStorageMode {
        if self.device.hasUnifiedMemory() { MTLStorageMode::Shared } else { MTLStorageMode::Managed }
    }

    fn texture(
        &self,
        format: MTLPixelFormat,
        (w, h): (usize, usize),
        usage: MTLTextureUsage,
    ) -> anyhow::Result<Texture> {
        // SAFETY: a 2D texture of a size Metal checks.
        let described = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(format, w, h, false)
        };
        described.setUsage(usage);
        described.setStorageMode(self.storage());
        self.device.newTextureWithDescriptor(&described).ok_or_else(|| anyhow!("no texture of {w} x {h}"))
    }

    /// A buffer the shader reads, of `items`.
    fn buffer<T: Copy>(&self, items: &[T]) -> anyhow::Result<Buffer> {
        let length = size_of_val(items).max(1);
        // SAFETY: `items` is `length` bytes (an empty one is never read).
        unsafe {
            self.device.newBufferWithBytes_length_options(
                NonNull::from(items).cast(),
                length,
                MTLResourceOptions::StorageModeShared,
            )
        }
        .ok_or_else(|| anyhow!("no buffer of {length} bytes"))
    }

    /// The texture over an IOSurface, to draw into.
    fn target(&mut self, surface: &IOSurfaceRef) -> anyhow::Result<Texture> {
        let at = std::ptr::from_ref(surface) as usize;
        if let Some((_, t)) = self.targets.iter().find(|(a, _)| *a == at) {
            return Ok(t.clone());
        }
        let size = (surface.width(), surface.height());
        // Those of another size are gone with it.
        self.targets.retain(|(_, t)| (t.width(), t.height()) == size);
        // SAFETY: as in `texture`.
        let described = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                size.0,
                size.1,
                false,
            )
        };
        described.setUsage(MTLTextureUsage::RenderTarget);
        described.setStorageMode(self.storage());
        let t = self
            .device
            .newTextureWithDescriptor_iosurface_plane(&described, surface, 0)
            .ok_or_else(|| anyhow!("no texture over an IOSurface of {} x {}", size.0, size.1))?;
        if self.targets.len() >= 4 {
            self.targets.remove(0);
        }
        self.targets.push((at, t.clone()));
        Ok(t)
    }

    /// Draw the window's picture into `target` (an IOSurface of the window's
    /// size): done when it returns, so the surface can be shown.
    pub fn draw(&mut self, target: &IOSurfaceRef, picture: &Picture) -> anyhow::Result<Cost> {
        // What Metal hands back for the frame's length is let go with it.
        objc2::rc::autoreleasepool(|_| self.draw_in_pool(target, picture))
    }

    fn draw_in_pool(&mut self, target: &IOSurfaceRef, p: &Picture) -> anyhow::Result<Cost> {
        let (nw, nh) = p.native;
        let (_, _, dw, dh) = p.rect;
        if p.frame.len() < nw * nh || nw == 0 || nh == 0 || dw == 0 || dh == 0 {
            bail!("a frame of {} pixels for {nw} x {nh}, shown at {dw} x {dh}", p.frame.len());
        }
        let going_up = Instant::now();
        // The frame: a new size starts its texture again, all of it new.
        let whole = 0..nh;
        let rows = match &self.frame {
            Some((_, size)) if *size == p.native => p.dirty,
            _ => {
                self.frame =
                    Some((self.texture(MTLPixelFormat::R32Uint, p.native, MTLTextureUsage::ShaderRead)?, p.native));
                std::slice::from_ref(&whole)
            }
        };
        let Some((frame, _)) = &self.frame else { bail!("no frame texture") };
        for r in rows.iter().map(|r| r.start..r.end.min(nh)).filter(|r| !r.is_empty()) {
            upload(frame, &p.frame[r.start * nw..r.end * nw], (0, r.start), (nw, r.len()));
        }
        // The scaler's taps, for a new size.
        let sizes = (nw, nh, dw, dh);
        if self.taps.as_ref().is_none_or(|(s, _, _)| *s != sizes) {
            self.scaler.set(nw, nh, dw, dh);
            let pair = |taps: &[(usize, u32)]| taps.iter().map(|&(at, share)| [at as u32, share]).collect::<Vec<_>>();
            let (xs, ys) = (self.buffer(&pair(self.scaler.columns()))?, self.buffer(&pair(self.scaler.rows()))?);
            self.taps = Some((sizes, xs, ys));
        }
        // Phosphor mode's glass, for a new size or setting.
        let crt = p.display.crt != CrtMode::Off;
        let glass_for = GlassFor(p.native, (dw, dh), p.display.scanlines, p.display.curvature);
        if crt && self.glass.as_ref().is_none_or(|(g, _, _)| *g != glass_for) {
            self.glass = None;
            let (map, shade) = self.crt.glass(p.display, nw, nh, (dw, dh));
            let shade: Vec<u16> = shade.to_vec();
            // Where each pixel shows from, as (x, y): none beyond the edge.
            let map: Vec<[u16; 2]> = map
                .iter()
                .map(
                    |&m| if m == u32::MAX { [0xFFFF; 2] } else { [(m as usize % dw) as u16, (m as usize / dw) as u16] },
                )
                .collect();
            let shading = self.texture(MTLPixelFormat::R16Uint, (dw, dh), MTLTextureUsage::ShaderRead)?;
            upload(&shading, &shade, (0, 0), (dw, dh));
            let mapping = match map.is_empty() {
                true => None,
                false => {
                    let t = self.texture(MTLPixelFormat::RG16Uint, (dw, dh), MTLTextureUsage::ShaderRead)?;
                    upload(&t, &map, (0, 0), (dw, dh));
                    Some(t)
                }
            };
            self.glass = Some((glass_for, shading, mapping));
        }
        // The bezel, for a new one.
        let size = (target.width(), target.height());
        let bezel = match p.bezel {
            Some((pixels, number)) if pixels.len() >= size.0 * size.1 => {
                if self.bezel.as_ref().is_none_or(|(_, n, s)| *n != number || *s != size) {
                    let t = self.texture(MTLPixelFormat::R32Uint, size, MTLTextureUsage::ShaderRead)?;
                    upload(&t, &pixels[..size.0 * size.1], (0, 0), size);
                    self.bezel = Some((t, number, size));
                }
                self.bezel.as_ref().map(|(t, _, _)| t.clone())
            }
            _ => None,
        };
        let upload_took = going_up.elapsed();
        let target = self.target(target)?;
        let (Some((frame, _)), Some((_, xs, ys))) = (&self.frame, &self.taps) else { bail!("nothing to draw from") };
        let glass = self.glass.as_ref().filter(|_| crt);
        let view = View {
            rect: [p.rect.0, p.rect.1, dw, dh].map(|v| v as u32),
            native: [nw as u32, nh as u32],
            crt: u32::from(crt),
            curved: u32::from(glass.is_some_and(|(_, _, m)| m.is_some())),
            bezel: u32::from(bezel.is_some()),
        };
        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: attachment 0 is within the descriptor's array.
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&target));
        // Every pixel is drawn.
        attachment.setLoadAction(MTLLoadAction::DontCare);
        attachment.setStoreAction(MTLStoreAction::Store);
        let commands = self.queue.commandBuffer().ok_or_else(|| anyhow!("no command buffer"))?;
        let encoder = commands.renderCommandEncoderWithDescriptor(&pass).ok_or_else(|| anyhow!("no render encoder"))?;
        encoder.setRenderPipelineState(&self.pipeline);
        // SAFETY: the textures and buffers are the shader's, of its types (a
        // texture it does not read stands in for one there is none of); the
        // View's bytes are copied by Metal as the command is encoded.
        unsafe {
            encoder.setFragmentTexture_atIndex(Some(frame), 0);
            encoder.setFragmentTexture_atIndex(Some(bezel.as_ref().unwrap_or(frame)), 1);
            encoder.setFragmentTexture_atIndex(Some(glass.map_or(frame, |(_, s, _)| s)), 2);
            encoder.setFragmentTexture_atIndex(Some(glass.and_then(|(_, _, m)| m.as_ref()).unwrap_or(frame)), 3);
            encoder.setFragmentBytes_length_atIndex(NonNull::from(&view).cast(), size_of::<View>(), 0);
            encoder.setFragmentBuffer_offset_atIndex(Some(xs), 0, 1);
            encoder.setFragmentBuffer_offset_atIndex(Some(ys), 0, 2);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        encoder.endEncoding();
        commands.commit();
        // Drawn before it is shown, and before the frame's texture is
        // written again.
        commands.waitUntilCompleted();
        if commands.status() == MTLCommandBufferStatus::Error {
            let why = commands.error().map(|e| e.localizedDescription().to_string()).unwrap_or_default();
            bail!("the GPU's frame failed: {why}");
        }
        let gpu = Duration::from_secs_f64((commands.GPUEndTime() - commands.GPUStartTime()).max(0.0));
        Ok(Cost { upload: upload_took, gpu })
    }
}

/// Write `pixels` (rows of `size.0`) into `texture` at `at`.
fn upload<T: Copy>(texture: &ProtocolObject<dyn MTLTexture>, pixels: &[T], at: (usize, usize), size: (usize, usize)) {
    let region = MTLRegion {
        origin: MTLOrigin { x: at.0, y: at.1, z: 0 },
        size: MTLSize { width: size.0, height: size.1, depth: 1 },
    };
    // SAFETY: `pixels` holds the region's rows, `size.0` of them a row, each
    // of the texture's format's size; the GPU is done with the texture (each
    // frame is waited for).
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
            region,
            0,
            NonNull::from(pixels).cast(),
            size.0 * size_of::<T>(),
        );
    }
}

/// How the GPU's picture in `surface` differs from the CPU's, `want` (the
/// window's, row after row): the pixels that differ, and by how much at most
/// in a channel.
pub fn compare(surface: &IOSurfaceRef, want: &[u32]) -> anyhow::Result<(usize, u32)> {
    let (w, h) = (surface.width(), surface.height());
    if want.len() < w * h {
        bail!("a picture of {} pixels for a surface of {w} x {h}", want.len());
    }
    // kIOSurfaceLockReadOnly.
    const READ: u32 = 1;
    let (mut differ, mut worst) = (0, 0);
    // SAFETY: locked for reading for the length of the reading; the rows read
    // are within its height and each within its bytes per row.
    unsafe {
        if super::mac_surface::lock(surface, READ) != 0 {
            bail!("locking an IOSurface to read it");
        }
        let base = surface.base_address().as_ptr().cast::<u8>();
        let stride = surface.bytes_per_row();
        for y in 0..h {
            let got = std::slice::from_raw_parts(base.add(y * stride).cast::<u32>(), w);
            for (&g, &p) in got.iter().zip(&want[y * w..(y + 1) * w]) {
                if (g ^ p) & 0xFF_FFFF != 0 {
                    differ += 1;
                    let d = |s: u32| ((g >> s) & 0xFF).abs_diff((p >> s) & 0xFF);
                    worst = worst.max(d(16)).max(d(8)).max(d(0));
                }
            }
        }
        super::mac_surface::unlock(surface, READ);
    }
    Ok((differ, worst))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::mac_surface;
    use crate::crt::Glow;
    use crate::render::{Font, Frame, Renderer, Scaling};
    use badterm_core::screen::{Cell, Color};

    /// The window's picture (`size`) drawn by the GPU into an IOSurface from
    /// all of `r`'s frame, read back.
    fn by_gpu(
        gpu: &mut Gpu,
        r: &Renderer,
        display: &Display,
        rect: (usize, usize, usize, usize),
        size: (usize, usize),
        bezel: Option<&[u32]>,
    ) -> Vec<u32> {
        let surface = mac_surface::test_surface(size.0, size.1).expect("an IOSurface");
        let native = (r.native_width(), r.native_height());
        let all = 0..native.1;
        let picture = Picture {
            frame: r.gpu_frame(display),
            native,
            dirty: std::slice::from_ref(&all),
            rect,
            display,
            bezel: bezel.map(|b| (b, size.0 as u64)),
        };
        gpu.draw(&surface, &picture).expect("drawn on the GPU");
        let mut out = vec![0u32; size.0 * size.1];
        // SAFETY: as in `compare`.
        unsafe {
            assert_eq!(mac_surface::lock(&surface, 1), 0);
            let base = surface.base_address().as_ptr().cast::<u8>();
            for y in 0..size.1 {
                let row = std::slice::from_raw_parts(base.add(y * surface.bytes_per_row()).cast::<u32>(), size.0);
                out[y * size.0..(y + 1) * size.0].copy_from_slice(row);
            }
            mac_surface::unlock(&surface, 1);
        }
        out.iter().map(|p| p & 0xFF_FFFF).collect()
    }

    /// A screen of every color on every color, in the font's letters, shades
    /// and blocks: seams of every kind.
    fn busy_renderer() -> Renderer {
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        let rows: Vec<Vec<Cell>> = (0..25)
            .map(|y| {
                (0..80)
                    .map(|x| {
                        let ch = [b'A' + (x % 26) as u8, 0xB0, 0xB1, 0xB2, 0xDB, b'/', 0xC4][(x + y) % 7];
                        Cell::new(ch, Color::Pc(((x + y * 3) % 16) as u8), Color::Pc(((x * 7 + y) % 8) as u8))
                    })
                    .collect()
            })
            .collect();
        let rows: Vec<&[Cell]> = rows.iter().map(|r| r.as_slice()).collect();
        r.draw(&Frame::plain(rows, Some((3, 4)), true), true, true);
        r
    }

    /// How two pictures differ: the pixels, and the most a channel does.
    fn differ(got: &[u32], want: &[u32]) -> (usize, u32) {
        got.iter().zip(want).filter(|(g, w)| g != w).fold((0, 0), |(n, worst), (g, w)| {
            let d = [16, 8, 0].map(|s| ((g >> s) & 0xFF).abs_diff((w >> s) & 0xFF));
            (n + 1, worst.max(d[0]).max(d[1]).max(d[2]))
        })
    }

    /// The GPU draws the CPU's picture, to the bit: at any size and shape,
    /// whole-number or not, grown or shrunk, under a bezel, and on phosphor
    /// mode's glass, flat and curved.
    #[test]
    fn the_gpu_draws_the_cpus_picture() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return eprintln!("no Metal here: not tested");
        }
        let mut gpu = Gpu::new().expect("the shader and its pipeline");
        let plain = Display::default();
        let fill = Display { scaling: Scaling::Fill, ..plain };
        let crt =
            |crt, curvature, glow, scanlines| Display { crt, curvature, glow, scanlines, pixel_aspect: 1.2, ..fill };
        let cases: Vec<(&str, (usize, usize), Display)> = vec![
            ("whole numbers", (1920, 1250), plain),
            ("4.5 x 5.4, the owner's shape", (2880, 1872), Display { pixel_aspect: 1.2, ..fill }),
            ("fit, odd", (2000, 1301), fill),
            ("stretched", (3001, 1999), Display { scaling: Scaling::Stretch, ..plain }),
            ("shrunk", (500, 300), fill),
            ("1x", (640, 400), plain),
            ("flat glass", (2880, 1872), crt(CrtMode::Color, Curvature::Off, Glow::Light, Scanlines::Medium)),
            ("curved glass", (2880, 1872), crt(CrtMode::Color, Curvature::Slight, Glow::Medium, Scanlines::Strong)),
            (
                "amber, strongly curved",
                (2001, 1500),
                crt(CrtMode::Amber, Curvature::Strong, Glow::Off, Scanlines::Light),
            ),
            ("green, shrunk", (500, 300), crt(CrtMode::Green, Curvature::Medium, Glow::Strong, Scanlines::Strong)),
        ];
        let mut r = busy_renderer();
        for (what, (w, h), display) in &cases {
            let shown = r.show(*w, *h, (0, 0, *w, *h), display, None);
            let want: Vec<u32> = r.picture().iter().map(|p| p & 0xFF_FFFF).collect();
            let s = r.show_by_gpu(*w, *h, (0, 0, *w, *h), display, None);
            assert_eq!(s.rect, shown.rect, "{what}: the same place");
            let got = by_gpu(&mut gpu, &r, display, s.rect, (*w, *h), None);
            assert_eq!(differ(&got, &want), (0, 0), "{what}");
        }
        // A bezel's colors and its see-through edge, over the picture.
        let (w, h) = (1700, 1100);
        let bezel: Vec<u32> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as u32, (i / w) as u32);
                let a = if x < 60 || y < 40 {
                    255
                } else if x < 90 {
                    (x - 60) * 8
                } else {
                    0
                };
                (a << 24) | ((x * 3) & 0xFF) << 16 | (y & 0xFF) << 8 | 0x40
            })
            .collect();
        let area = (60, 40, w - 120, h - 80);
        r.show(w, h, area, &fill, Some((&bezel, 7)));
        let want: Vec<u32> = r.picture().iter().map(|p| p & 0xFF_FFFF).collect();
        let s = r.show_by_gpu(w, h, area, &fill, Some(7));
        let got = by_gpu(&mut gpu, &r, &fill, s.rect, (w, h), Some(&bezel));
        assert_eq!(differ(&got, &want), (0, 0), "with a bezel");
    }
}
