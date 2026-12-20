//! When to draw. A BBS's packets can come faster than the screen shows
//! pictures, and a big window takes a while to draw: so a frame is drawn at
//! most once for each the monitor shows, and drawing never takes more than
//! half of the time, which leaves the rest for what comes in and for keys.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// The shortest time between frames: no monitor gains from more than 120 a
/// second, and nothing sends more.
const FASTEST: Duration = Duration::from_micros(8_333);
/// For a monitor that does not say how fast it is.
const USUAL: Duration = Duration::from_micros(16_667);
/// The longest wait between frames, however long they take to draw.
const SLOWEST: Duration = Duration::from_millis(250);
/// How often a window that is covered up is drawn. (Not never, in case the
/// system does not say that it shows again.)
const COVERED: Duration = Duration::from_secs(1);

pub struct Pace {
    /// Something may look different from the last frame. It can be set
    /// from anywhere the app is only borrowed.
    stale: Cell<bool>,
    /// The time between the monitor's frames.
    every: Duration,
    /// How long a frame has taken to draw lately.
    cost: Duration,
    /// When the last frame was begun.
    last: Option<Instant>,
    covered: bool,
    /// What the monitor last said of its rate.
    said: Option<u32>,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace { stale: Cell::new(false), every: USUAL, cost: Duration::ZERO, last: None, covered: false, said: None }
    }
}

impl Pace {
    /// What is on screen changed, or may have.
    pub fn want(&self) {
        self.stale.set(true);
    }

    /// Whether a frame is wanted.
    pub fn wanted(&self) -> bool {
        self.stale.get()
    }

    /// The monitor's frames a second, in thousandths, if it says.
    pub fn monitor(&mut self, millihertz: Option<u32>) {
        self.said = millihertz;
        self.every = match millihertz {
            Some(r) if r >= 20_000 => Duration::from_secs_f64(1000.0 / r as f64).max(FASTEST),
            _ => USUAL,
        };
    }

    /// What the monitor last said of its rate (for the measuring log).
    pub fn monitor_was(&self) -> Option<u32> {
        self.said
    }

    /// The window is wholly covered up, or shows again.
    pub fn covered(&mut self, covered: bool) {
        self.covered = covered;
        if !covered {
            self.last = None;
            self.want();
        }
    }

    /// When to draw next, if a frame is wanted.
    pub fn due(&self) -> Option<Instant> {
        if !self.wanted() {
            return None;
        }
        let Some(last) = self.last else { return Some(Instant::now()) };
        if self.covered {
            return Some(last + COVERED);
        }
        // A little less than the monitor's time: packets that come just as
        // often as its frames must each get theirs.
        Some(last + (self.every * 9 / 10).max(self.cost * 2).min(SLOWEST))
    }

    /// A frame was begun at `start` and is done at `end`.
    pub fn drew(&mut self, start: Instant, end: Instant) {
        self.last = Some(start);
        // Smoothed, so that one slow frame does not hold up the next.
        self.cost = (self.cost * 3 + end.saturating_duration_since(start)) / 4;
    }

    /// The frame about to be drawn shows all there is so far.
    pub fn begin(&self) {
        self.stale.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frames drawn in a second of packets `every` so many
    /// microseconds, when a frame takes `cost` to draw, once it has had a
    /// second to learn that.
    fn frames(pace: &mut Pace, every: u64, cost: u64) -> usize {
        let start = Instant::now() + Duration::from_secs(1);
        let (mut now, mut next, mut n) = (start, start, 0);
        while now < start + Duration::from_secs(2) {
            if now >= next {
                pace.want();
                next += Duration::from_micros(every);
            }
            match pace.due() {
                Some(at) if at <= now => {
                    pace.begin();
                    let end = now + Duration::from_micros(cost);
                    pace.drew(now, end);
                    n += usize::from(now >= start + Duration::from_secs(1));
                    now = end;
                }
                Some(at) => now = at.min(next),
                None => now = next,
            }
        }
        n
    }

    #[test]
    fn a_frame_for_each_the_monitor_shows_and_no_more() {
        let pace = |mhz| {
            let mut p = Pace::default();
            p.monitor(mhz);
            p
        };
        // The Vortex at 120 packets a second: all of them on a monitor as
        // fast, every other one on a usual one.
        assert!((118..=121).contains(&frames(&mut pace(Some(120_000)), 8_333, 1_000)));
        assert!((58..=67).contains(&frames(&mut pace(Some(60_000)), 8_333, 1_000)));
        assert!((58..=67).contains(&frames(&mut pace(None), 8_333, 1_000)));
        // A flood: the monitor's rate (give or take the tenth), not the
        // flood's, and never above 120 or so.
        assert!(frames(&mut pace(Some(60_000)), 200, 1_000) <= 67);
        assert!(frames(&mut pace(Some(240_000)), 200, 1_000) <= 134);
        // A slow trickle is drawn as it comes.
        assert_eq!(frames(&mut pace(Some(60_000)), 100_000, 1_000), 10);
        // Nothing to show, nothing drawn.
        assert!(pace(None).due().is_none());
    }

    #[test]
    fn drawing_takes_at_most_half_of_the_time() {
        for cost in [5_000, 20_000, 60_000] {
            let n = frames(&mut Pace::default(), 1_000, cost) as u64;
            assert!(n * cost <= 520_000 + cost, "{n} frames of {cost} us");
            assert!(n >= 4, "still {n} frames a second");
        }
    }

    #[test]
    fn a_covered_window_rests() {
        let mut p = Pace::default();
        frames(&mut p, 8_333, 1_000);
        p.covered(true);
        assert!(frames(&mut p, 8_333, 1_000) <= 2);
        // And shows at once when it is uncovered.
        p.covered(false);
        assert!(p.due().is_some_and(|at| at <= Instant::now()));
    }
}
