//! When each picture is on the screen, on a Mac, for a trace (`BADTERM_TRACE`,
//! see trace.rs). Core Animation says it of a Metal drawable and of nothing
//! else, so with every picture a 2-pixel Metal layer in the window's corner is
//! shown in the same transaction: its time on the screen is the picture's.
//! Three such layers take turns, so that two pictures in one refresh are both
//! answered for, and none waits for a drawable.
//!
//! `BADTERM_TRACE_LINK=1` also notes each of the screen's refreshes, from a
//! CVDisplayLink on its own thread. (Not always: a display link may itself
//! keep the screen at its full rate, which is one of the things measured.)

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{Message, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice,
    MTLDrawable, MTLLoadAction, MTLPixelFormat, MTLRenderPassDescriptor, MTLStoreAction,
};
use objc2_quartz_core::{CALayer, CAMetalDrawable, CAMetalLayer};

use crate::trace;

const LAYERS: usize = 3;

pub struct Probe {
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    layers: Vec<(Retained<CAMetalLayer>, Arc<AtomicUsize>)>,
    next: usize,
    view: Retained<NSObject>,
    said: f64,
}

impl Probe {
    /// Over `root`'s other layers, when a trace is wanted.
    pub fn wanted(root: &CALayer, view: &NSObject) -> Option<Probe> {
        if !trace::on() || std::env::var_os("BADTERM_TRACE_PROBE").is_some_and(|v| v == "0") {
            return None;
        }
        let device = MTLCreateSystemDefaultDevice()?;
        let queue = device.newCommandQueue()?;
        let layers = (0..LAYERS)
            .map(|i| {
                let l = CAMetalLayer::new();
                l.setDevice(Some(&device));
                l.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                l.setDrawableSize(CGSize::new(2.0, 2.0));
                l.setPresentsWithTransaction(true);
                l.setOpaque(true);
                l.setZPosition(10.0);
                l.setFrame(CGRect::new(CGPoint::new(i as f64, 0.0), CGSize::new(1.0, 1.0)));
                root.addSublayer(&l);
                (l, Arc::new(AtomicUsize::new(0)))
            })
            .collect();
        if std::env::var_os("BADTERM_TRACE_LINK").is_some_and(|v| v == "1") {
            refreshes();
        }
        Some(Probe { queue, layers, next: 0, view: view.retain(), said: 0.0 })
    }

    /// Within the transaction that shows a picture: the probe's share of it.
    pub fn mark(&mut self) {
        let now = trace::now();
        if now - self.said >= 1000.0 {
            self.said = now;
            // SAFETY: the view and its window are AppKit's, on the main
            // thread; a view out of a window has none.
            let state: usize = unsafe {
                let window: Option<Retained<NSObject>> = msg_send![&*self.view, window];
                window.map_or(0, |w| msg_send![&*w, occlusionState])
            };
            // NSWindowOcclusionStateVisible.
            trace::say('S', &[now, f64::from(u8::from(state & 2 != 0))], "");
        }
        objc2::rc::autoreleasepool(|_| {
            let handed = trace::now();
            let (layer, out) = &self.layers[self.next];
            self.next = (self.next + 1) % LAYERS;
            // One of its two is still on its way: a third might be waited for.
            if out.load(Ordering::Relaxed) >= 2 {
                return trace::say('P', &[handed, -1.0], "");
            }
            let Some(drawable) = layer.nextDrawable() else { return trace::say('P', &[handed, -1.0], "") };
            let Some(commands) = self.queue.commandBuffer() else { return };
            let pass = MTLRenderPassDescriptor::new();
            // SAFETY: attachment 0 is within the descriptor's array.
            let a = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            a.setTexture(Some(&drawable.texture()));
            a.setLoadAction(MTLLoadAction::Clear);
            a.setClearColor(MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 });
            a.setStoreAction(MTLStoreAction::Store);
            let Some(e) = commands.renderCommandEncoderWithDescriptor(&pass) else { return };
            e.endEncoding();
            out.fetch_add(1, Ordering::Relaxed);
            let out = out.clone();
            let shown = block2::RcBlock::new(move |d: std::ptr::NonNull<ProtocolObject<dyn MTLDrawable>>| {
                out.fetch_sub(1, Ordering::Relaxed);
                // SAFETY: the drawable is there for the length of its handler.
                let at = unsafe { d.as_ref() }.presentedTime();
                trace::say('P', &[handed, at * 1000.0], "");
            });
            // SAFETY: the block is copied by Metal, and what it holds may go
            // from thread to thread.
            unsafe { drawable.addPresentedHandler(block2::RcBlock::as_ptr(&shown)) };
            commands.commit();
            commands.waitUntilScheduled();
            drawable.present();
        });
    }
}

/// CVTimeStamp, field for field (CoreVideo's CVBase.h).
#[repr(C)]
struct CVTimeStamp {
    version: u32,
    video_time_scale: i32,
    video_time: i64,
    host_time: u64,
    rate_scalar: f64,
    video_refresh_period: i64,
    smpte: [u8; 24],
    flags: u64,
    reserved: u64,
}

type Link = *mut c_void;
type Each = extern "C" fn(Link, *const CVTimeStamp, *const CVTimeStamp, u64, *mut u64, *mut c_void) -> i32;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVDisplayLinkCreateWithActiveCGDisplays(link: *mut Link) -> i32;
    fn CVDisplayLinkSetOutputCallback(link: Link, each: Each, user: *mut c_void) -> i32;
    fn CVDisplayLinkStart(link: Link) -> i32;
    fn CVGetHostClockFrequency() -> f64;
}

extern "C" fn refreshed(
    _: Link,
    now: *const CVTimeStamp,
    _: *const CVTimeStamp,
    _: u64,
    _: *mut u64,
    _: *mut c_void,
) -> i32 {
    // SAFETY: CoreVideo's own time stamp, there for the length of the call.
    let at = unsafe { (*now).host_time as f64 / CVGetHostClockFrequency() };
    trace::say('R', &[at * 1000.0], "");
    0
}

/// Note each of the screen's refreshes, for as long as BadTerm runs.
fn refreshes() {
    let mut link: Link = std::ptr::null_mut();
    // SAFETY: CoreVideo's own calls; the link is never let go.
    let ok = unsafe {
        CVDisplayLinkCreateWithActiveCGDisplays(&mut link) == 0
            && !link.is_null()
            && CVDisplayLinkSetOutputCallback(link, refreshed, std::ptr::null_mut()) == 0
            && CVDisplayLinkStart(link) == 0
    };
    if !ok {
        log::warn!("BADTERM_TRACE_LINK: no display link");
    }
}
