//! The master bus's limiter. The mixer sums up to 16 channels (music on
//! one, effects on the rest), and when a big effect lands on the music bed
//! the sum can pass full scale, which the clamp after it would make heard
//! as clipping. The limiter turns the whole mix down for as long as such a
//! coincidence lasts, and back up after, so nothing reaches the clamp.
//!
//! A look-ahead peak limiter, with the same gain on both channels:
//!
//! - It reads each frame's peak and the peaks half-way between frames (2x
//!   oversampled, by a 6-point interpolation), so what a DAC or a resampler
//!   rebuilds between the samples stays under the ceiling too.
//! - The gain a frame needs (the ceiling over its peak, or 1) is held while
//!   that frame is in the look-ahead and for [`HOLD_MS`] after (a running
//!   maximum of the peaks); released exponentially, aiming a little past
//!   its target so that it gets there, back to 1 within [`RELEASE_MS`] from
//!   any depth; and smoothed by two running averages that together span the
//!   look-ahead, so it is down by the time the frame that needs it leaves
//!   the delay line, and it never moves in a step.
//! - Out comes the mix, delayed by the look-ahead (and the frames the
//!   detector reads ahead), times that gain. Below the ceiling the gain is
//!   exactly 1, and the output is the input, delayed, bit for bit.
//!
//! O(1) a frame (the running maximum amortized), and every buffer is made
//! with the limiter: nothing allocates as it runs. The averages are sums
//! of integers, so they never drift.

/// The loudest it lets out: -1 dBFS (as an f32 exactly, which the output
/// is held to).
pub(super) const CEILING: f32 = 0.891_251;
/// How far ahead it looks, which is how long the gain takes to come down.
const LOOKAHEAD_MS: f64 = 3.0;
/// How long the gain stays down after the peak has passed, so that a low
/// note's every cycle doesn't pull it down and let it up again.
const HOLD_MS: f64 = 10.0;
/// Back to 1 within this long after the hold, from any depth.
const RELEASE_MS: f64 = 100.0;
/// The release aims this far past its target, which an exponential would
/// otherwise only ever approach.
const OVERSHOOT: f64 = 0.02;
/// The value half-way between frames 0 and 1, from frames -2 to 3
/// (Lagrange): within 0.2 dB of the truth up to a fifth of the rate,
/// 0.45 dB at a quarter.
const HALF: [f32; 6] = [3.0 / 256.0, -25.0 / 256.0, 150.0 / 256.0, 150.0 / 256.0, -25.0 / 256.0, 3.0 / 256.0];
/// Where the frame being judged sits in the frames the detector holds:
/// before the half-way point it interpolates.
const JUDGED: usize = HALF.len() / 2 - 1;
/// How many frames past the one it judges the detector reads.
const AHEAD: usize = HALF.len() - 1 - JUDGED;
/// 1.0 in the averages' fixed point.
const ONE: u64 = 1 << 32;

pub(super) struct Limiter {
    /// The last frames in, oldest first; the one at [`JUDGED`] is judged.
    recent: [[f32; 2]; HALF.len()],
    /// The peak half-way before the frame being judged (found a frame ago).
    mid_before: f32,
    /// The loudest peak of those still holding the gain down.
    peaks: RunningMax,
    /// The gain after the release: at most what the held peak allows.
    gain: f64,
    /// How much of the way to its aim the release goes each frame.
    release: f64,
    /// The two running averages of the gain, in fixed point.
    first: RunningSum,
    second: RunningSum,
    /// What 1.0 is after both averages.
    full: u64,
    /// The mix, delayed (interleaved stereo), and where the oldest frame is.
    delay: Box<[f32]>,
    at: usize,
    /// Silent frames in a row coming in: once the delay line holds only
    /// those, nothing more will come out of it.
    quiet: usize,
}

impl Limiter {
    pub(super) fn new(rate: u32) -> Limiter {
        let frames = |ms: f64| (ms * rate as f64 / 1000.0).round() as usize;
        // The attack, at least a frame (and not absurd at an absurd rate).
        let attack = frames(LOOKAHEAD_MS).clamp(1, 1 << 14);
        // Two averages spanning `attack` frames between them.
        let (a, b) = (attack.div_ceil(2), attack + 1 - attack.div_ceil(2));
        let hold = attack + frames(HOLD_MS).min(1 << 16);
        // The exponential's time constant, in frames, that reaches 1 from 0
        // in RELEASE_MS by aiming at 1 + OVERSHOOT.
        let tau = (RELEASE_MS * rate as f64 / 1000.0).max(1.0) / ((1.0 + OVERSHOOT) / OVERSHOOT).ln();
        // A frame's gain is ready AHEAD frames after it comes in, and an
        // attack's worth of frames after that, it is all the way down.
        let delay = AHEAD + attack - 1;
        let mut l = Limiter {
            recent: [[0.0; 2]; HALF.len()],
            mid_before: 0.0,
            peaks: RunningMax::new(hold),
            gain: 1.0,
            release: 1.0 - (-1.0 / tau).exp(),
            first: RunningSum::new(a),
            second: RunningSum::new(b),
            full: a as u64 * b as u64 * ONE,
            delay: vec![0.0; delay * 2].into_boxed_slice(),
            at: 0,
            quiet: 0,
        };
        l.reset();
        l
    }

    /// Frames from going in to coming out.
    pub(super) fn latency(&self) -> usize {
        self.delay.len() / 2
    }

    /// Nothing but silence is still to come out.
    pub(super) fn drained(&self) -> bool {
        self.quiet >= self.latency()
    }

    /// Forget everything: what's in the delay line, and any gain reduction.
    pub(super) fn reset(&mut self) {
        self.recent = [[0.0; 2]; HALF.len()];
        self.mid_before = 0.0;
        self.peaks.clear();
        self.gain = 1.0;
        self.first.fill(ONE);
        self.second.fill(ONE * self.first.len() as u64);
        self.delay.fill(0.0);
        self.at = 0;
        self.quiet = self.latency();
    }

    /// Limit interleaved stereo samples, in place.
    pub(super) fn process(&mut self, samples: &mut [f32]) {
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        for frame in samples.as_chunks_mut::<2>().0 {
            let x = frame.map(finite);
            self.quiet = if x == [0.0; 2] { self.quiet.saturating_add(1) } else { 0 };
            self.recent.copy_within(1.., 0);
            self.recent[HALF.len() - 1] = x;

            // The judged frame's peak, and the peaks half-way either side.
            let mut mid = 0f32;
            for c in 0..2 {
                let v: f32 = HALF.iter().zip(&self.recent).map(|(w, f)| w * f[c]).sum();
                mid = mid.max(v.abs());
            }
            let [l, r] = self.recent[JUDGED];
            let peak = l.abs().max(r.abs()).max(self.mid_before).max(mid);
            self.mid_before = mid;

            // The gain: held, released, averaged.
            let held = self.peaks.push(peak) as f64;
            let need = if held > CEILING as f64 { CEILING as f64 / held } else { 1.0 };
            self.gain = if need <= self.gain {
                need
            } else {
                (self.gain + (need + OVERSHOOT - self.gain) * self.release).min(need)
            };
            let fixed = (self.gain * ONE as f64) as u64;
            let g = self.second.push(self.first.push(fixed)) as f64 / self.full as f64;

            let i = self.at * 2;
            let out = [self.delay[i], self.delay[i + 1]];
            self.delay[i..i + 2].copy_from_slice(&x);
            self.at = (self.at + 1) % self.latency();
            *frame = out.map(|s| (s as f64 * g) as f32);
        }
    }
}

/// The largest of the last `len` values pushed: a ring of those that could
/// still be (each smaller than the one before), so each value goes in once
/// and out at most once.
struct RunningMax {
    vals: Box<[f32]>,
    pushed_at: Box<[u64]>,
    head: usize,
    count: usize,
    now: u64,
}

impl RunningMax {
    fn new(len: usize) -> RunningMax {
        RunningMax {
            vals: vec![0.0; len].into_boxed_slice(),
            pushed_at: vec![0; len].into_boxed_slice(),
            head: 0,
            count: 0,
            now: 0,
        }
    }

    fn clear(&mut self) {
        self.head = 0;
        self.count = 0;
        self.now = 0;
    }

    fn push(&mut self, v: f32) -> f32 {
        let len = self.vals.len();
        while self.count > 0 && self.pushed_at[self.head] + len as u64 <= self.now {
            self.head = (self.head + 1) % len;
            self.count -= 1;
        }
        while self.count > 0 && self.vals[(self.head + self.count - 1) % len] <= v {
            self.count -= 1;
        }
        let back = (self.head + self.count) % len;
        self.vals[back] = v;
        self.pushed_at[back] = self.now;
        self.count += 1;
        self.now += 1;
        self.vals[self.head]
    }
}

/// The sum of the last `len` values pushed.
struct RunningSum {
    ring: Box<[u64]>,
    at: usize,
    sum: u64,
}

impl RunningSum {
    fn new(len: usize) -> RunningSum {
        RunningSum { ring: vec![0; len].into_boxed_slice(), at: 0, sum: 0 }
    }

    fn len(&self) -> usize {
        self.ring.len()
    }

    fn fill(&mut self, v: u64) {
        self.ring.fill(v);
        self.at = 0;
        self.sum = v * self.len() as u64;
    }

    fn push(&mut self, v: u64) -> u64 {
        self.sum = self.sum - self.ring[self.at] + v;
        self.ring[self.at] = v;
        self.at = (self.at + 1) % self.len();
        self.sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 6] = [8_000, 22_050, 44_100, 48_000, 96_000, 192_000];

    /// Interleaved stereo, frame by frame.
    fn stereo(frames: usize, f: impl Fn(usize) -> (f32, f32)) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let (l, r) = f(i);
                [l, r]
            })
            .collect()
    }

    fn sine(rate: u32, hz: f64, amp: f64, i: usize) -> f32 {
        (amp * (i as f64 * hz / rate as f64 * std::f64::consts::TAU).sin()) as f32
    }

    /// Through a new limiter, in chunks of an awkward size.
    fn limited(rate: u32, input: &[f32]) -> (Limiter, Vec<f32>) {
        let mut lim = Limiter::new(rate);
        let mut out = input.to_vec();
        for chunk in out.chunks_mut(2 * 37) {
            lim.process(chunk);
        }
        (lim, out)
    }

    #[test]
    fn below_the_ceiling_it_is_the_input_delayed_bit_for_bit() {
        for rate in RATES {
            // Peaks at 0.8, about -1.9 dBFS.
            let input = stereo(rate as usize / 2, |i| {
                (sine(rate, 220.0, 0.5, i) + sine(rate, 1234.5, 0.3, i), sine(rate, 330.0, -0.8, i))
            });
            let (lim, out) = limited(rate, &input);
            let d = lim.latency() * 2;
            assert!(lim.latency() >= (rate as usize * 3 / 1000).max(1), "{rate}: looks ahead about 3 ms");
            assert!(out[..d].iter().all(|&s| s == 0.0));
            assert_eq!(out[d..], input[..input.len() - d], "{rate}");
            assert_eq!(lim.gain, 1.0);
        }
    }

    #[test]
    fn six_db_over_comes_out_under_the_ceiling_never_clipped() {
        for rate in RATES {
            // A music bed at 0.7, and on it, for a fifth of a second, a low
            // effect at 1.3: +6 dB over full scale. Quieter on the right.
            let effect = |i: usize| if (rate as usize / 5..rate as usize * 2 / 5).contains(&i) { 1.3 } else { 0.0 };
            let input = stereo(rate as usize * 3 / 5, |i| {
                let l = sine(rate, 440.0, 0.7, i) + sine(rate, 60.0, effect(i), i);
                (l, l * 0.25)
            });
            assert!(input.iter().any(|s| s.abs() > 1.99), "{rate}: really +6 dB over");
            let (lim, out) = limited(rate, &input);
            let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!(peak <= CEILING, "{rate}: {peak}");
            assert!(peak > CEILING * 0.95, "{rate}: only as far down as it needs ({peak})");
            assert!(out.iter().all(|s| s.abs() < 1.0), "{rate}: nothing left for the clamp");
            // Linked: the right was turned down exactly as the left was.
            let d = lim.latency() * 2;
            for (o, i) in out[d..].chunks(2).zip(input.chunks(2)) {
                assert!((o[1] - o[0] * 0.25).abs() < 1e-6, "{rate}: {o:?} from {i:?}");
            }
            // So their mix to mono (what a mono device plays) is under too.
            assert!(out.chunks(2).all(|f| ((f[0] + f[1]) / 2.0).abs() <= CEILING));
        }
    }

    #[test]
    fn the_peaks_between_samples_count_too() {
        for rate in [44_100, 48_000] {
            // A quarter of the rate, sampled 45 degrees off its peaks: every
            // sample is at 0.71, under the ceiling, but the wave they make
            // reaches 1.0, full scale.
            let input = stereo(rate as usize / 10, |i| {
                let v = (std::f64::consts::FRAC_PI_4 + i as f64 * std::f64::consts::FRAC_PI_2).sin() as f32;
                (v, v)
            });
            let (_, out) = limited(rate, &input);
            // Once it's settled, the samples' level is the wave's peak times
            // the square root of a half: so its peak is under full scale.
            let settled = &out[out.len() / 2..];
            let wave = settled.iter().fold(0f32, |m, s| m.max(s.abs())) / std::f32::consts::FRAC_1_SQRT_2;
            assert!(wave < 0.95, "{rate}: {wave}");
            assert!(wave > 0.9, "{rate}: {wave}");
        }
    }

    #[test]
    fn the_gain_recovers_to_unity_after_the_release() {
        for rate in RATES {
            // Steady levels make the gain plain to see: +6 dB for 200 ms,
            // then a quarter of full scale.
            let loud = rate as usize / 5;
            let input = stereo(rate as usize, |i| if i < loud { (2.0, -2.0) } else { (0.25, -0.25) });
            let (lim, out) = limited(rate, &input);
            let d = lim.latency();
            let gain: Vec<f64> =
                out.chunks(2).skip(d).zip(input.chunks(2)).map(|(o, i)| (o[0] / i[0]) as f64).collect();
            let ms = |ms: f64| (ms * rate as f64 / 1000.0) as usize;
            // Down to the ceiling for the loud part: further at its edges,
            // where a step's rebuilt wave overshoots it (as a DAC's would),
            // and exactly there in between.
            let deep = CEILING as f64 / 2.0;
            assert!(gain[..loud].iter().all(|&g| g <= deep + 1e-6), "{rate}");
            let settled = &gain[ms(LOOKAHEAD_MS + HOLD_MS + RELEASE_MS) + 8..loud - ms(LOOKAHEAD_MS) - 8];
            assert!(settled.iter().all(|&g| (g - deep).abs() < 1e-6), "{rate}");
            // Then back up: never falling, never jumping, and all the way.
            let after = &gain[loud..];
            assert!(after.windows(2).all(|w| w[1] >= w[0]), "{rate}: never falls");
            let jump = after.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
            assert!(jump < 0.5 / ms(1.0).max(1) as f64, "{rate}: smooth ({jump} a frame)");
            assert!(after[ms(HOLD_MS + RELEASE_MS / 4.0)] < 0.95, "{rate}: still on its way up");
            let back = ms(LOOKAHEAD_MS + HOLD_MS + RELEASE_MS) + 8;
            assert!(after[back..].iter().all(|&g| g == 1.0), "{rate}: {}", after[back]);
            // Unity means the input, bit for bit.
            let at = loud + back;
            assert_eq!(out[(d + at) * 2..], input[at * 2..input.len() - d * 2], "{rate}");
        }
    }

    #[test]
    fn silence_and_garbage_stay_harmless() {
        let mut lim = Limiter::new(48_000);
        assert!(lim.drained());
        // Ten seconds of silence: silence, with nothing moved.
        let mut quiet = vec![0f32; 48_000 * 2 * 10];
        lim.process(&mut quiet);
        assert!(quiet.iter().all(|&s| s == 0.0));
        assert_eq!(lim.gain, 1.0);
        assert!(lim.drained());
        // After something loud, the silence is exact zeros (not denormals),
        // and the gain on its way back is an ordinary number.
        let mut loud = stereo(4_800, |i| (sine(48_000, 100.0, 4.0, i), 0.0));
        lim.process(&mut loud);
        assert!(!lim.drained());
        for n in [lim.latency(), 480, 4_800, 48_000] {
            let mut quiet = vec![0f32; n * 2];
            lim.process(&mut quiet);
            assert!(quiet[lim.latency().min(n) * 2..].iter().all(|&s| s == 0.0));
            assert!(quiet.iter().all(|s| *s == 0.0 || s.is_normal()));
            assert!(lim.gain.is_normal() && lim.gain > 0.0 && lim.gain <= 1.0);
            assert!(lim.drained());
        }
        assert_eq!(lim.gain, 1.0, "back to unity in the silence");
        // What isn't a number is silence.
        let mut bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN].repeat(1_000);
        lim.process(&mut bad);
        assert!(bad.iter().all(|&s| s == 0.0));
        assert_eq!(lim.gain, 1.0);
        // The quietest numbers there are pass, as they are.
        let tiny = [f32::from_bits(1), -f32::from_bits(1), f32::MIN_POSITIVE / 2.0, 0.0].repeat(1_000);
        let (lim, out) = limited(48_000, &tiny);
        assert_eq!(out[lim.latency() * 2..], tiny[..tiny.len() - lim.latency() * 2]);
    }

    #[test]
    fn reset_forgets_everything() {
        let mut lim = Limiter::new(44_100);
        let mut loud = vec![3.0f32; 2_000];
        lim.process(&mut loud);
        assert!(lim.gain < 1.0 && !lim.drained());
        lim.reset();
        assert!(lim.drained());
        let mut quiet = vec![0.5f32; 2_000];
        lim.process(&mut quiet);
        let d = lim.latency() * 2;
        assert!(quiet[..d].iter().all(|&s| s == 0.0), "the loud part is gone");
        assert!(quiet[d..].iter().all(|&s| s == 0.5), "at unity at once");
    }
}
