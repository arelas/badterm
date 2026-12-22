//! When things happen, for a window that looks slow: `BADTERM_TRACE=<file>`
//! writes a line for each thing that has to do with a frame, with its time
//! and nothing else: no text, no keys, no names. packaging/profile/paint.py
//! sums one up.
//!
//! A line is a letter and numbers, times in milliseconds on one clock (on a
//! Mac the one the system says a picture's time on the screen by):
//!
//! - `A t bytes`: the board's bytes came off the line (its own thread)
//! - `N t took`: the main thread took them in
//! - `K t`: a key went down
//! - `D t took drew`: a frame was drawn; `drew` 0 when nothing had changed
//! - `P t shown`: a picture was handed over at `t` and was on the screen at
//!   `shown` (0: never)
//! - `R t`: the screen refreshed
//! - `S t seen`: once a second, whether the system says any of the window
//!   shows
//! - `U t held n`: before a frame, how many of the window's `n` surfaces the
//!   window server still held
//! - `C t covered`: the system said the window is wholly covered (1) or not
//! - `O t role nap timers cpu`: once a second, how macOS ranks BadTerm (see
//!   macos_app.rs, `standing`)
//! - `M t took what`: the main thread was away in something else, 1 ms or
//!   more (`wait`: what is done before it sleeps; `event`: a window's event;
//!   `cache`: taking up a sound, or what else the cache was asked)
//! - `G t took what`: `woke`: the main thread was woken so long after the
//!   time it asked for (each such wake); `up`: it was up for so long before it slept again,
//!   4 ms or more, what the lines above say and the system's own work in it

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

static LINES: OnceLock<Option<Mutex<Sender<String>>>> = OnceLock::new();

/// Where the lines go: a thread of its own writes them, four times a second.
fn lines() -> Option<&'static Mutex<Sender<String>>> {
    LINES
        .get_or_init(|| {
            let path = std::env::var_os("BADTERM_TRACE").filter(|p| !p.is_empty())?;
            let mut file = match std::fs::File::create(&path) {
                Ok(f) => f,
                Err(e) => {
                    log::error!("BADTERM_TRACE: {e}");
                    return None;
                }
            };
            let (tx, rx) = channel::<String>();
            std::thread::spawn(move || {
                while let Ok(first) = rx.recv() {
                    std::thread::sleep(Duration::from_millis(250));
                    let mut all = first;
                    all.extend(rx.try_iter());
                    if file.write_all(all.as_bytes()).is_err() {
                        return;
                    }
                }
            });
            Some(Mutex::new(tx))
        })
        .as_ref()
}

/// Whether a trace is wanted.
pub fn on() -> bool {
    lines().is_some()
}

/// Now, in milliseconds.
pub fn now() -> f64 {
    #[cfg(target_os = "macos")]
    {
        objc2_quartz_core::CACurrentMediaTime() * 1000.0
    }
    #[cfg(not(target_os = "macos"))]
    {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
    }
}

/// A line: `what`, then `numbers`, then `word`.
pub fn say(what: char, numbers: &[f64], word: &str) {
    let Some(lines) = lines() else { return };
    let mut s = String::with_capacity(48);
    s.push(what);
    for n in numbers {
        let _ = write!(s, " {n:.3}");
    }
    if !word.is_empty() {
        s.push(' ');
        s.push_str(word);
    }
    s.push('\n');
    let _ = lines.lock().unwrap_or_else(|e| e.into_inner()).send(s);
}

/// What was begun at `start` ([`now`]) is over: said when it took 1 ms.
pub fn away(start: f64, word: &str) {
    if on() {
        let took = now() - start;
        if took >= 1.0 {
            say('M', &[start, took], word);
        }
    }
}
