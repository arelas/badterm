//! What a frame costs, said once a second in the log when `BADTERM_STATS`
//! is set (for measuring on a machine nobody here can sit at): how many
//! frames were drawn and skipped, and the mean and worst of drawing the
//! picture, copying it into the window's buffer and handing it over.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Tally {
    since: Option<Instant>,
    frames: u32,
    skipped: u32,
    parts: [(Duration, Duration); 3],
    rows: (u64, u64),
    size: (usize, usize),
    /// The GPU's pictures against the CPU's: pixels that differ, of how
    /// many, and the most a channel did.
    checked: Option<(u64, u64, u32)>,
    /// The GPU's own time a frame (macOS): in all, and the worst.
    gpu: Option<(Duration, Duration)>,
}

static TALLY: Mutex<Option<Tally>> = Mutex::new(None);

/// Whether the log is wanted (asked once).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BADTERM_STATS").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// A frame drawn and shown: the time each of its three parts took, the
/// rows copied of all of them, the window's size in pixels.
pub fn frame(draw: Duration, copy: Duration, present: Duration, rows: (usize, usize), size: (usize, usize)) {
    note(|t| {
        t.frames += 1;
        for (part, d) in t.parts.iter_mut().zip([draw, copy, present]) {
            part.0 += d;
            part.1 = part.1.max(d);
        }
        t.rows.0 += rows.0 as u64;
        t.rows.1 += rows.1 as u64;
        t.size = size;
    });
}

/// The GPU's own time for a frame it drew (macOS): before [`frame`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn gpu(d: Duration) {
    note(|t| {
        let g = t.gpu.get_or_insert((Duration::ZERO, Duration::ZERO));
        (g.0, g.1) = (g.0 + d, g.1.max(d));
    });
}

/// A frame the GPU drew, compared with the CPU's: `differ` pixels of
/// `pixels` differ, by `worst` at most in a channel.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn checked(differ: usize, worst: u32, pixels: usize) {
    note(|t| {
        let c = t.checked.get_or_insert((0, 0, 0));
        (c.0, c.1, c.2) = (c.0 + differ as u64, c.1 + pixels as u64, c.2.max(worst));
    });
}

/// A frame that changed nothing on the screen.
pub fn skipped() {
    note(|t| t.skipped += 1);
}

fn note(f: impl FnOnce(&mut Tally)) {
    if !on() {
        return;
    }
    let mut guard = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let t = guard.get_or_insert_with(Tally::default);
    let now = Instant::now();
    let since = *t.since.get_or_insert(now);
    f(t);
    if now.duration_since(since) >= Duration::from_secs(1) {
        let n = t.frames.max(1);
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let [d, c, p] = t.parts;
        let gpu =
            t.gpu.map_or(String::new(), |(all, worst)| format!("; GPU {:.2}/{:.2} ms", ms(all) / n as f64, ms(worst)));
        log::info!(
            "stats: {} frames + {} unchanged in {:.2}s at {}x{}; draw {:.2}/{:.2} ms, copy {:.2}/{:.2} ms, present {:.2}/{:.2} ms (mean/worst); rows copied {:.0}%{gpu}",
            t.frames,
            t.skipped,
            now.duration_since(since).as_secs_f64(),
            t.size.0,
            t.size.1,
            ms(d.0) / n as f64,
            ms(d.1),
            ms(c.0) / n as f64,
            ms(c.1),
            ms(p.0) / n as f64,
            ms(p.1),
            100.0 * t.rows.0 as f64 / t.rows.1.max(1) as f64
        );
        if let Some((differ, pixels, worst)) = t.checked {
            log::info!(
                "stats: the GPU's pictures against the CPU's: {differ} of {pixels} pixels differ, by {worst} at most"
            );
        }
        *t = Tally { since: Some(now), ..Tally::default() };
    }
}
