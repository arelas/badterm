//! The window's picture drawn by the GPU on macOS, as the web build draws its
//! canvas: the renderer's frame goes up at its own size (only the rows that
//! changed), and one fragment shader scales it into the window.
//!
//! Scaling on the CPU ([`crate::render::Renderer::show`]) is a pass over every
//! pixel of the window that changed, and a copy of them into the window's
//! surface: on a Retina screen 5 to 8 million pixels, at up to the monitor's
//! 120 frames a second. Measured on an M3 Pro (2026-12-20, the board's front
//! door, a maximized window of 3600 x 2040): 35% of a core at 39 frames a
//! second with phosphor mode off, 57 to 79% with it on, rising with the frame
//! rate; the owner saw 130% at his monitor's 120. The web build, which does
//! this on the GPU, costs him 23 to 35%.
//!
//! The shader is the CPU's arithmetic, integer for integer: the same taps
//! (which frame pixel each of the window's shows, and its share of a seam),
//! the same blends, the bezel over it the same; so the picture is the same to
//! the bit. Phosphor mode's tint and glow stay on the CPU, at the frame's own
//! size; its glass (scanlines, vignette, the curve) is worked out here for
//! each pixel, in single precision where the CPU has double: now and then a
//! brightness a 256th apart, or on curved glass a pixel's neighbour.
//!
//! The picture goes into [`MacSurface`]'s IOSurfaces, which the window server
//! is handed as before: the same layer, the same sRGB. `BADTERM_GPU=0` keeps
//! the CPU's way; `BADTERM_GPU_CHECK=1` draws both and says, in the frame
//! costs' log (`BADTERM_STATS`), how many pixels differ.

use std::ops::Range;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue, MTLCompileOptions,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use crate::crt::{self, CrtMode};
use crate::render::Display;

/// The shader: render.rs's `Renderer::show` and crt.rs's glass, per pixel.
const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

// mac_metal.rs's View, field for field.
struct View {
    uint rx, ry, rw, rh;
    uint nw, nh;
    uint taps;
    uint crt;
    float curve, depth, vignette;
    uint bezel;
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

// A pixel of the frame, 0 to 255 a channel.
static uint3 pixel(texture2d<float, access::read> t, uint x, uint y) {
    return uint3(round(t.read(uint2(x, y)).rgb * 255.0));
}

// w/256 of a, the rest b (render.rs's mix).
static uint3 mixed(uint3 a, uint3 b, uint w) {
    return (a * w + b * (256 - w)) >> 8;
}

// Output pixel d of dst covering src frame pixels: the first it covers, and
// that one's share of it in 256ths (render.rs's taps).
static uint2 tap(uint d, uint src, uint dst) {
    uint start = d * src;
    uint first = start / dst;
    uint boundary = (first + 1) * dst;
    return (d + 1) * src <= boundary ? uint2(first, 256) : uint2(first, (boundary - start) * 256 / src);
}

// Row sy of the frame at the output's width, at the column tx (Scaler::widen).
static uint3 wide(texture2d<float, access::read> f, constant View &v, uint2 tx, uint sy) {
    uint3 a = pixel(f, tx.x, sy);
    return tx.y == 256 ? a : mixed(a, pixel(f, min(tx.x + 1, v.nw - 1), sy), tx.y);
}

// Pixel (x, y) of the frame scaled to the picture's size (Scaler::row):
// magnified, only the seams blended; shrunk, the nearest.
static uint3 scaled(texture2d<float, access::read> f, constant View &v, uint x, uint y) {
    if (v.taps == 0) {
        return pixel(f, x * v.nw / v.rw, y * v.nh / v.rh);
    }
    uint2 tx = tap(x, v.nw, v.rw);
    uint2 ty = tap(y, v.nh, v.rh);
    uint3 a = wide(f, v, tx, ty.x);
    if (ty.y == 256) {
        return a;
    }
    return mixed(a, wide(f, v, tx, min(ty.x + 1, v.nh - 1)), ty.y);
}

// Phosphor mode's glass at pixel (x, y) of the picture (crt.rs's Crt::build):
// where on the scaled picture it shows from (.xy), its brightness in 256ths
// (.z), and whether it shows at all (.w: not beyond the curved edge).
static uint4 glass(constant View &v, uint x, uint y) {
    float dw = float(v.rw), dh = float(v.rh);
    float scale_y = dh / float(v.nh);
    float gv = (float(y) + 0.5) / dh * 2.0 - 1.0;
    float u = (float(x) + 0.5) / dw * 2.0 - 1.0;
    // Barrel distortion: points move outward more toward the corners.
    float su = u * (1.0 + v.curve * gv * gv);
    float sv = gv * (1.0 + v.curve * u * u);
    float edge = min((1.0 - abs(su)) * dw / 2.0, (1.0 - abs(sv)) * dh / 2.0);
    if (edge <= 0.0) {
        return uint4(0);
    }
    float fy = clamp((gv + 1.0) / 2.0 * dh, 0.0, dh - 1.0);
    uint2 from = uint2(x, y);
    if (v.curve != 0.0) {
        float fx = clamp((su + 1.0) / 2.0 * dw, 0.0, dw - 1.0);
        fy = clamp((sv + 1.0) / 2.0 * dh, 0.0, dh - 1.0);
        from = uint2(uint(fx), uint(fy));
    }
    // Brightest mid-row, darkest between rows; dark at the edges, fading out
    // over the last two pixels.
    float c = precise::cos(M_PI_F * ((fy + 0.5) / scale_y));
    float scan = 1.0 - v.depth * (c * c);
    float vignette = 1.0 - v.vignette * (su * su + sv * sv) / 2.0;
    float fade = min(edge / 2.0, 1.0);
    uint shade = uint(clamp(round(scan * vignette * fade * 256.0), 0.0, 256.0));
    return uint4(from, shade, 1);
}

// A pixel of the window: black, the picture, the bezel over them.
fragment float4 picture(Corner in [[stage_in]],
                        texture2d<float, access::read> frame [[texture(0)]],
                        texture2d<float, access::read> bezel [[texture(1)]],
                        constant View &v [[buffer(0)]]) {
    uint2 p = uint2(in.at.xy);
    uint3 out = uint3(0);
    if (p.x >= v.rx && p.y >= v.ry && p.x - v.rx < v.rw && p.y - v.ry < v.rh) {
        uint x = p.x - v.rx, y = p.y - v.ry;
        if (v.crt == 0) {
            out = scaled(frame, v, x, y);
        } else {
            uint4 g = glass(v, x, y);
            if (g.w != 0) {
                out = (scaled(frame, v, g.x, g.y) * g.z) >> 8;
            }
        }
    }
    if (v.bezel != 0) {
        uint4 b = uint4(round(bezel.read(p) * 255.0));
        if (b.a == 255) {
            out = b.rgb;
        } else if (b.a != 0) {
            out = (b.rgb * b.a + out * (255 - b.a)) / 255;
        }
    }
    return float4(float3(out) / 255.0, 1.0);
}
"#;

/// How the frame goes into the window: the shader's `View`, field for field
/// (all 32 bits wide, so Rust and Metal lay it out alike).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    /// The picture in the window: x, y, width, height.
    rect: [u32; 4],
    /// The frame's size.
    native: [u32; 2],
    /// 1: magnified, by the scaler's taps; 0: shrunk, to the nearest.
    taps: u32,
    /// 1: phosphor mode's glass over it.
    crt: u32,
    /// The glass's bulge, the scanlines' depth, how dark its edges get.
    curve: f32,
    depth: f32,
    vignette: f32,
    /// 1: the bezel over it all.
    bezel: u32,
}

impl View {
    /// The frame (`native`: its width and height) shown at `rect` of the
    /// window, as `display` says; with a bezel over it, or not.
    pub fn new(rect: (usize, usize, usize, usize), native: (usize, usize), display: &Display, bezel: bool) -> View {
        let (x, y, w, h) = rect;
        let crt_on = display.crt != CrtMode::Off;
        View {
            rect: [x, y, w, h].map(|v| v as u32),
            native: [native.0 as u32, native.1 as u32],
            taps: u32::from(w >= native.0 && h >= native.1),
            crt: u32::from(crt_on),
            curve: if crt_on { display.curvature.amount() as f32 } else { 0.0 },
            depth: if crt_on { crt::scan_depth(display.scanlines.depth(), native.1, h) as f32 } else { 0.0 },
            vignette: crt::VIGNETTE as f32,
            bezel: u32::from(bezel),
        }
    }
}

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

pub struct Gpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    /// The frame at its own size: its texture, and the size.
    frame: Option<(Texture, (usize, usize))>,
    /// The bezel at the window's size: its texture, its number and size.
    bezel: Option<(Texture, u64, (usize, usize))>,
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
        let options = MTLCompileOptions::new();
        // IEEE arithmetic, as the CPU's (setMathMode is macOS 15's).
        #[allow(deprecated)]
        options.setFastMathEnabled(false);
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER), Some(&options))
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
        Ok(Gpu { device, queue, pipeline, frame: None, bezel: None, targets: Vec::new() })
    }

    /// Textures the CPU writes or reads: shared on Apple silicon.
    fn storage(&self) -> MTLStorageMode {
        if self.device.hasUnifiedMemory() { MTLStorageMode::Shared } else { MTLStorageMode::Managed }
    }

    fn texture(&self, (w, h): (usize, usize), usage: MTLTextureUsage) -> anyhow::Result<Texture> {
        // SAFETY: a 2D texture of a size Metal checks.
        let described = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                w,
                h,
                false,
            )
        };
        described.setUsage(usage);
        described.setStorageMode(self.storage());
        self.device.newTextureWithDescriptor(&described).ok_or_else(|| anyhow!("no texture of {w} x {h}"))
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
    /// size) from `frame` (`native`: its width and height), of which the rows
    /// `dirty` are new, as `view` says; the bezel, with its number, over it.
    /// Done when it returns: the surface can be shown. Returns how long the
    /// frame took to go up.
    pub fn draw(
        &mut self,
        target: &IOSurfaceRef,
        frame: &[u32],
        native: (usize, usize),
        dirty: &[Range<usize>],
        view: &View,
        bezel: Option<(&[u32], u64)>,
    ) -> anyhow::Result<Duration> {
        let (nw, nh) = native;
        if frame.len() < nw * nh || nw == 0 || nh == 0 {
            bail!("a frame of {} pixels for {nw} x {nh}", frame.len());
        }
        let going_up = Instant::now();
        // A new size starts the frame's texture again, all of it new.
        let whole = 0..nh;
        let rows = match &self.frame {
            Some((_, size)) if *size == native => dirty,
            _ => {
                self.frame = Some((self.texture(native, MTLTextureUsage::ShaderRead)?, native));
                std::slice::from_ref(&whole)
            }
        };
        let Some((texture, _)) = &self.frame else { bail!("no frame texture") };
        for r in rows.iter().filter(|r| r.start < r.end.min(nh)) {
            let r = r.start..r.end.min(nh);
            upload(texture, &frame[r.start * nw..r.end * nw], (0, r.start), (nw, r.len()));
        }
        let size = (target.width(), target.height());
        let bezel_texture = match bezel {
            Some((pixels, number)) if pixels.len() >= size.0 * size.1 => {
                if self.bezel.as_ref().is_none_or(|(_, n, s)| *n != number || *s != size) {
                    let t = self.texture(size, MTLTextureUsage::ShaderRead)?;
                    upload(&t, &pixels[..size.0 * size.1], (0, 0), size);
                    self.bezel = Some((t, number, size));
                }
                self.bezel.as_ref().map(|(t, _, _)| t.clone())
            }
            _ => None,
        };
        let uploaded = going_up.elapsed();
        let target = self.target(target)?;
        let Some((texture, _)) = &self.frame else { bail!("no frame texture") };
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
        let view = *view;
        // SAFETY: the textures are the shader's two, of its type; the bytes
        // are its View's, copied by Metal as the command is encoded.
        unsafe {
            encoder.setFragmentTexture_atIndex(Some(texture), 0);
            encoder.setFragmentTexture_atIndex(Some(bezel_texture.as_ref().unwrap_or(texture)), 1);
            encoder.setFragmentBytes_length_atIndex(NonNull::from(&view).cast(), size_of::<View>(), 0);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        encoder.endEncoding();
        commands.commit();
        // Drawn before it is shown, and before the frame's texture is
        // written again: a fraction of a millisecond.
        commands.waitUntilCompleted();
        if commands.status() == MTLCommandBufferStatus::Error {
            let why = commands.error().map(|e| e.localizedDescription().to_string()).unwrap_or_default();
            bail!("the GPU's frame failed: {why}");
        }
        Ok(uploaded)
    }
}

/// Write `pixels` (rows of `size.0`) into `texture` at `at`.
fn upload(texture: &ProtocolObject<dyn MTLTexture>, pixels: &[u32], at: (usize, usize), size: (usize, usize)) {
    let region = MTLRegion {
        origin: MTLOrigin { x: at.0, y: at.1, z: 0 },
        size: MTLSize { width: size.0, height: size.1, depth: 1 },
    };
    // SAFETY: `pixels` holds the region's rows, `size.0` pixels of 4 bytes
    // each; the GPU is done with the texture (each frame is waited for).
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
            region,
            0,
            NonNull::from(pixels).cast(),
            size.0 * size_of::<u32>(),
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
    use crate::crt::{Curvature, Glow, Scanlines};
    use crate::render::{Font, Frame, Renderer, Scaling};
    use badterm_core::screen::{Cell, Color};

    /// The window's picture (`size`) drawn by the GPU into an IOSurface,
    /// read back.
    fn by_gpu(
        gpu: &mut Gpu,
        r: &Renderer,
        display: &Display,
        view: &View,
        size: (usize, usize),
        bezel: Option<&[u32]>,
    ) -> Vec<u32> {
        let surface = mac_surface::test_surface(size.0, size.1).expect("an IOSurface");
        let native = (r.native_width(), r.native_height());
        gpu.frame = None;
        gpu.draw(
            &surface,
            r.gpu_frame(display),
            native,
            std::slice::from_ref(&(0..native.1)),
            view,
            bezel.map(|b| (b, 1)),
        )
        .expect("drawn on the GPU");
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

    /// The GPU draws the CPU's picture: the same to the bit with phosphor
    /// mode off, at any size and shape, whole-number or not, grown or shrunk,
    /// under a bezel; on the CRT's glass, flat, within a 256th; curved, a
    /// neighbour's pixel now and then.
    #[test]
    fn the_gpu_draws_the_cpus_picture() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return eprintln!("no Metal here: not tested");
        }
        let mut gpu = Gpu::new().expect("the shader and its pipeline");
        let plain = Display::default();
        let fill = Display { scaling: Scaling::Fill, ..plain };
        let cases: Vec<(&str, (usize, usize), Display)> = vec![
            ("whole numbers", (1920, 1250), plain),
            ("4.5 x 5.4, the owner's shape", (2880, 1872), Display { pixel_aspect: 1.2, ..fill }),
            ("fit, odd", (2000, 1301), fill),
            ("stretched", (3001, 1999), Display { scaling: Scaling::Stretch, ..plain }),
            ("shrunk", (500, 300), fill),
            ("1x", (640, 400), plain),
        ];
        let mut r = busy_renderer();
        let native = (r.native_width(), r.native_height());
        for (what, (w, h), display) in &cases {
            let shown = r.show(*w, *h, (0, 0, *w, *h), display, None);
            let want: Vec<u32> = r.picture().iter().map(|p| p & 0xFF_FFFF).collect();
            let s = r.show_by_gpu(*w, *h, (0, 0, *w, *h), display, None);
            assert_eq!(s.rect, shown.rect, "{what}: the same place");
            let got = by_gpu(&mut gpu, &r, display, &View::new(s.rect, native, display, false), (*w, *h), None);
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
        let got = by_gpu(&mut gpu, &r, &fill, &View::new(s.rect, native, &fill, true), (w, h), Some(&bezel));
        assert_eq!(differ(&got, &want), (0, 0), "with a bezel");
        // Phosphor mode: flat glass and curved, color and amber.
        for (crt, curvature, glow, scanlines) in [
            (CrtMode::Color, Curvature::Off, Glow::Light, Scanlines::Medium),
            (CrtMode::Color, Curvature::Slight, Glow::Medium, Scanlines::Strong),
            (CrtMode::Amber, Curvature::Strong, Glow::Off, Scanlines::Light),
        ] {
            let display = Display { crt, curvature, glow, scanlines, pixel_aspect: 1.2, ..fill };
            let (w, h) = (2880, 1872);
            r.show(w, h, (0, 0, w, h), &display, None);
            let want: Vec<u32> = r.picture().iter().map(|p| p & 0xFF_FFFF).collect();
            let s = r.show_by_gpu(w, h, (0, 0, w, h), &display, None);
            let got = by_gpu(&mut gpu, &r, &display, &View::new(s.rect, native, &display, false), (w, h), None);
            let (n, worst) = differ(&got, &want);
            eprintln!("{crt:?} {curvature:?}: {n} of {} pixels differ, by {worst} at most", w * h);
            assert!(n * 1000 <= w * h, "{crt:?} {curvature:?}: {n} pixels differ");
            if curvature == Curvature::Off {
                assert!(worst <= 1, "{crt:?}: by {worst}");
            }
        }
    }
}
