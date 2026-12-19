//! The window's pixels on macOS, handed to the window server as IOSurfaces.
//!
//! softbuffer's macOS backend makes a new `CGImage` of the whole window
//! for every frame, in a fresh allocation, tagged "device RGB". Measured on
//! an M3 Pro with its built-in XDR display (2026-12-19, the board's front
//! door at 2880 x 1872 pixels): handing over one frame took 20 to 40 ms,
//! nearly all of it macOS converting every pixel to the display's colors on
//! the CPU (vImage's lookup tables and matrices), so an animation fell to 8
//! to 16 frames a second.
//!
//! Here the picture goes into two IOSurfaces, used in turn, tagged sRGB:
//! the window server matches their colors on the GPU, nothing is allocated
//! a frame, and only the rows that changed are written (each surface is
//! brought up to date with what changed since it was last shown). BadTerm's
//! own copy of the picture stays whole between frames, so its draw code
//! copies into it only the rows that changed, as on Linux.
//!
//! The layer handling (a sublayer of the view's, top-left, flipped, its
//! bounds and scale following the view's) is softbuffer's (MIT/Apache).

use std::num::NonZeroU32;
use std::ops::{Deref, DerefMut, Range};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_io_surface::{
    IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceColorSpace, kIOSurfaceHeight, kIOSurfacePixelFormat,
    kIOSurfaceWidth,
};
use objc2_quartz_core::{CALayer, CATransaction, kCAGravityTopLeft};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

// (Declared here rather than through objc2-io-surface's `libc` feature,
// which would add to the dependency tree for two calls.)
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(buffer: &IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: &IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
}

/// 'BGRA': a little-endian u32 of 0x00RRGGBB, as the picture is.
const BGRA: i64 = 0x4247_5241;

/// An IOSurface and the rows it lacks of the picture.
struct Plane {
    surface: CFRetained<IOSurfaceRef>,
    stale: Vec<Range<usize>>,
}

pub struct MacSurface {
    root: Retained<CALayer>,
    layer: Retained<CALayer>,
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    /// The picture holds nothing yet (a new size).
    fresh: bool,
    planes: Vec<Plane>,
    next: usize,
    srgb: Option<CFRetained<CFType>>,
    /// The bounds and scale last given to the layer.
    geometry: Option<(CGRect, f64)>,
}

impl MacSurface {
    pub fn new(window: &impl HasWindowHandle) -> anyhow::Result<MacSurface> {
        MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("the window's layer is the main thread's"))?;
        let handle = window.window_handle().map_err(|e| anyhow::anyhow!("{e}"))?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            anyhow::bail!("not an AppKit window");
        };
        // SAFETY: the handle's view is a valid NSView while the window lives.
        let view: &NSObject = unsafe { handle.ns_view.cast().as_ref() };
        let _: () = unsafe { msg_send![view, setWantsLayer: Bool::YES] };
        let root: Option<Retained<CALayer>> = unsafe { msg_send![view, layer] };
        let root = root.ok_or_else(|| anyhow::anyhow!("the view has no layer"))?;
        let layer = CALayer::new();
        layer.setAnchorPoint(CGPoint::new(0.0, 0.0));
        layer.setGeometryFlipped(true);
        layer.setOpaque(true);
        layer.setContentsGravity(unsafe { kCAGravityTopLeft });
        root.addSublayer(&layer);
        let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).and_then(|c| c.property_list());
        if srgb.is_none() {
            log::warn!("no sRGB color space: the window's colors go unmatched");
        }
        Ok(MacSurface {
            root,
            layer,
            width: 0,
            height: 0,
            pixels: Vec::new(),
            fresh: true,
            planes: Vec::new(),
            next: 0,
            srgb,
            geometry: None,
        })
    }

    /// The picture's size in pixels; a new size starts it again. The layer
    /// follows the view's bounds and scale.
    pub fn resize(&mut self, width: NonZeroU32, height: NonZeroU32) -> anyhow::Result<()> {
        let (w, h) = (width.get() as usize, height.get() as usize);
        if (w, h) != (self.width, self.height) || self.planes.is_empty() {
            let planes = (0..2).map(|_| self.plane(w, h)).collect::<anyhow::Result<Vec<Plane>>>()?;
            self.planes = planes;
            (self.width, self.height) = (w, h);
            self.pixels = vec![0; w * h];
            self.fresh = true;
        }
        let geometry = (self.root.bounds(), self.root.contentsScale());
        if self.geometry != Some(geometry) {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.layer.setFrame(geometry.0);
            self.layer.setContentsScale(geometry.1);
            CATransaction::commit();
            self.geometry = Some(geometry);
        }
        Ok(())
    }

    fn plane(&self, w: usize, h: usize) -> anyhow::Result<Plane> {
        let n = |v: i64| CFNumber::new_i64(v);
        let (width, height, bytes, format) = (n(w as i64), n(h as i64), n(4), n(BGRA));
        let keys: [&CFString; 4] =
            unsafe { [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat] };
        let values: [&CFNumber; 4] = [&width, &height, &bytes, &format];
        let properties = CFDictionary::<CFString, CFNumber>::from_slices(&keys, &values);
        // SAFETY: the keys and values are IOSurface's own, of their types.
        let surface = unsafe { IOSurfaceRef::new(properties.as_opaque()) }
            .ok_or_else(|| anyhow::anyhow!("no IOSurface of {w} x {h}"))?;
        if let Some(srgb) = &self.srgb {
            // SAFETY: a color space's property list is what the key takes.
            unsafe { surface.set_value(kIOSurfaceColorSpace, srgb) };
        }
        Ok(Plane { surface, stale: std::iter::once(0..h).collect() })
    }

    pub fn buffer_mut(&mut self) -> anyhow::Result<MacBuffer<'_>> {
        Ok(MacBuffer { s: self })
    }

    /// Bring the next surface up to date and show it.
    fn present(&mut self, damage: &[softbuffer::Rect]) -> anyhow::Result<()> {
        let height = self.height;
        let rows: Vec<Range<usize>> = if std::mem::replace(&mut self.fresh, false) {
            std::iter::once(0..height).collect()
        } else {
            damage.iter().map(|r| r.y as usize..(r.y as usize + r.height.get() as usize).min(height)).collect()
        };
        for plane in &mut self.planes {
            plane.stale.extend(rows.iter().cloned());
        }
        let Some(plane) = self.planes.get_mut(self.next) else {
            anyhow::bail!("no surface to show");
        };
        let mut stale = std::mem::take(&mut plane.stale);
        stale.sort_by_key(|r| r.start);
        let stale = crate::render::grow(&stale, 0, height);
        let surface = &plane.surface;
        // SAFETY: locked for writing for the length of the copy; the rows
        // written are within its height and each within its bytes per row.
        unsafe {
            if IOSurfaceLock(surface, 0, std::ptr::null_mut()) != 0 {
                anyhow::bail!("locking an IOSurface");
            }
            let base = surface.base_address().as_ptr().cast::<u8>();
            let stride = surface.bytes_per_row();
            let w = self.width;
            for r in &stale {
                for y in r.clone() {
                    let src = &self.pixels[y * w..(y + 1) * w];
                    let dst = std::slice::from_raw_parts_mut(base.add(y * stride).cast::<u32>(), w);
                    // (Opaque: the window server reads the fourth byte.)
                    for (d, s) in dst.iter_mut().zip(src) {
                        *d = s | 0xFF00_0000;
                    }
                }
            }
            IOSurfaceUnlock(surface, 0, std::ptr::null_mut());
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: an IOSurface is one of the things a layer's contents may be.
        let object: &AnyObject = surface.as_ref();
        unsafe { self.layer.setContents(Some(object)) };
        CATransaction::commit();
        self.next = (self.next + 1) % self.planes.len();
        Ok(())
    }
}

/// The picture, to copy changed rows into, and present.
pub struct MacBuffer<'a> {
    s: &'a mut MacSurface,
}

impl MacBuffer<'_> {
    /// 0 when the picture is new (copy all of it), else 1: it holds the
    /// last frame.
    pub fn age(&self) -> u8 {
        u8::from(!self.s.fresh)
    }

    pub fn present_with_damage(self, damage: &[softbuffer::Rect]) -> anyhow::Result<()> {
        self.s.present(damage)
    }
}

impl Deref for MacBuffer<'_> {
    type Target = [u32];
    fn deref(&self) -> &[u32] {
        &self.s.pixels
    }
}

impl DerefMut for MacBuffer<'_> {
    fn deref_mut(&mut self) -> &mut [u32] {
        &mut self.s.pixels
    }
}
