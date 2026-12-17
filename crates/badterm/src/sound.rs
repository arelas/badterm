//! Playing a BBS's sound: ANSI music, which a square wave plays like a PC
//! speaker, and SyncTERM's audio channels (samples and tones the BBS
//! queues, with fades, loops and volume), mixed together by a background
//! thread that feeds the system's audio output (on Linux the desktop's sound
//! server, PulseAudio or PipeWire, or else ALSA, loaded at run time;
//! CoreAudio or WASAPI through cpal elsewhere). The mix goes out
//! through a limiter, so sounds that coincide are turned down, not clipped.
//!
//! An output can go away: a monitor with speakers is switched off,
//! headphones are unplugged, the system's default changes. It is opened
//! again, on whatever the default is then. While there is none, sounds go
//! on unheard by the clock, so music is where it should be when there is.
//! After a while with nothing to play it is let go of: an output kept open
//! keeps a computer from sleeping.
//!
//! Each call has a mixer of its own. The one on screen is heard; the others
//! go on by the clock, so a BBS that was told its music plays is right, and
//! what one BBS sets is nothing to another. The bell is in none of them.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use badterm_core::audio::{self, AudioOp, BASE_DB, CHANNELS, EFFECTS_CHANNEL, Sound};
use badterm_core::music::Tone;

mod limiter;
use limiter::Limiter;

/// Quiet: a square wave at full scale is harsh.
const VOLUME: f32 = 0.12;
/// Fade in and out over this long, so notes don't click.
const FADE_MS: u32 = 3;
/// Samples mixed at a time, so a change is heard quickly.
const CHUNK_MS: u32 = 20;
/// How long to leave it before trying for an output again: each time longer,
/// up to a few seconds for one that went away, or half a minute where there
/// never was one (a try can cost some lines of the system's own complaints).
const RETRY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1000 });
const RETRY_LOST: Duration = Duration::from_millis(if cfg!(test) { 40 } else { 2000 });
const RETRY_NEVER: Duration = Duration::from_millis(if cfg!(test) { 80 } else { 30_000 });

/// How long an output is kept with nothing to play.
const REST: Duration = Duration::from_millis(if cfg!(test) { 1000 } else { 10_000 });
/// How long after a sound is sent on it is heard: what is queued for the
/// output, and the chunk before it.
pub const DELAY: Duration = Duration::from_millis(100);

/// The bell: a short high tone.
const BELL: Tone = Tone { hz: 880.0, ms: 120 };

/// What the sound thread is told; the numbers are calls' ids.
enum Cmd {
    Play(u64, Vec<Tone>),
    Audio(u64, AudioOp),
    Bell,
    /// This call is on screen: it is the one that is heard.
    Show(u64),
    /// Everything a call plays or has queued stops; its levels stay.
    Stop(u64),
    /// The call is over: nothing of it stays.
    Drop(u64),
    /// How loud all of it is, from 0 to 1.
    Volume(f32),
}

/// The sound player. The audio thread and output start on first use.
#[derive(Default)]
pub struct Player {
    tx: Option<Sender<Cmd>>,
    /// Told to the thread when it starts.
    shown: u64,
    volume: Option<f32>,
    /// Where sound goes, or why it goes nowhere.
    status: Arc<Mutex<String>>,
}

impl Player {
    fn send(&mut self, cmd: Cmd) {
        let (shown, volume) = (self.shown, self.volume);
        let status = self.status.clone();
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(Cmd::Show(shown));
            let _ = tx.send(Cmd::Volume(volume.unwrap_or(1.0)));
            thread::Builder::new()
                .name("sound".into())
                .spawn(move || run(rx, &status, backend::open))
                .map_err(|e| log::warn!("starting the sound thread: {e}"))
                .ok();
            tx
        });
        let _ = tx.send(cmd);
    }

    /// Tell the thread something that starts nothing by itself.
    fn mention(&mut self, cmd: Cmd) {
        if self.tx.is_some() {
            self.send(cmd);
        }
    }

    /// Queue tones after whatever music `call` is playing.
    pub fn play(&mut self, call: u64, tones: Vec<Tone>) {
        self.send(Cmd::Play(call, tones));
    }

    /// A SyncTERM audio command, from `call`.
    pub fn audio(&mut self, call: u64, op: AudioOp) {
        self.send(Cmd::Audio(call, op));
    }

    /// Ring the bell, over whatever is playing.
    pub fn bell(&mut self) {
        self.send(Cmd::Bell);
    }

    /// `call` is on screen now: it is the one that is heard.
    pub fn show(&mut self, call: u64) {
        self.shown = call;
        self.mention(Cmd::Show(call));
    }

    /// Stop everything `call` plays, and forget anything it queued.
    pub fn stop(&mut self, call: u64) {
        self.mention(Cmd::Stop(call));
    }

    /// `call` is over.
    pub fn forget(&mut self, call: u64) {
        self.mention(Cmd::Drop(call));
    }

    /// How loud, in percent. Whether that is a change from what it was set
    /// to before.
    pub fn set_volume(&mut self, percent: u8) -> bool {
        let v = percent.min(100) as f32 / 100.0;
        // By ear: half way is about half as loud.
        let before = self.volume.replace(v * v);
        self.mention(Cmd::Volume(v * v));
        before.is_some_and(|b| b != v * v)
    }

    /// Where the sound goes: the system's name for it, or why there is none.
    /// Empty until something has been played.
    pub fn status(&self) -> String {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// The system's own alert, as its user has set it up. Where there is none
/// worth the name (Linux), [`Player::bell`] is the bell.
pub fn system_bell() {
    #[cfg(windows)]
    // SAFETY: plays a sound by its number; MB_OK is the default one.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(0);
    }
    #[cfg(target_os = "macos")]
    {
        #[link(name = "AppKit", kind = "framework")]
        unsafe extern "C" {
            fn NSBeep();
        }
        // SAFETY: takes nothing and may be called from any thread.
        unsafe { NSBeep() };
    }
}

/// Where samples go: blocking writes of interleaved stereo samples in -1..1.
trait Output {
    fn rate(&self) -> u32;
    /// False when the output has gone away: it is no use any more.
    fn write(&mut self, samples: &[f32]) -> bool;
    /// It is known to have gone away already, with nothing written.
    fn gone(&self) -> bool {
        false
    }
    /// Nothing more comes for now: play what is still waiting for more.
    fn settle(&mut self) {}
    /// What it is, for the settings.
    fn name(&self) -> &'static str {
        ""
    }
}

/// An output, or why there is none.
type Opened = Result<Box<dyn Output>, String>;

/// Every call's mixer, and the bell.
struct Desk {
    rate: u32,
    calls: HashMap<u64, Mixer>,
    shown: u64,
    volume: f32,
    /// What is left of the bell, and what makes it.
    bell: Option<Tone>,
    ringer: Synth,
}

impl Desk {
    fn new(rate: u32) -> Desk {
        Desk { rate, calls: HashMap::new(), shown: 0, volume: 1.0, bell: None, ringer: Synth::new(rate) }
    }

    fn command(&mut self, cmd: Cmd) {
        let rate = self.rate;
        match cmd {
            Cmd::Play(call, tones) => self.calls.entry(call).or_insert_with(|| Mixer::new(rate)).play(tones),
            Cmd::Audio(call, op) => self.calls.entry(call).or_insert_with(|| Mixer::new(rate)).audio(op),
            Cmd::Bell => {
                self.bell = Some(BELL);
                self.ringer.next_note();
            }
            Cmd::Show(call) => self.shown = call,
            Cmd::Stop(call) => {
                if let Some(m) = self.calls.get_mut(&call) {
                    m.stop();
                }
            }
            Cmd::Drop(call) => drop(self.calls.remove(&call)),
            Cmd::Volume(v) => self.volume = v,
        }
    }

    /// Another output, at another rate: everything goes on from where it is.
    fn set_rate(&mut self, rate: u32) {
        self.rate = rate;
        self.ringer = Synth::new(rate);
        self.calls.values_mut().for_each(|m| m.set_rate(rate));
    }

    fn idle(&self) -> bool {
        self.bell.is_none() && self.calls.values().all(Mixer::idle)
    }

    /// The next `ms` milliseconds: the call on screen and the bell. The
    /// other calls play them to nobody.
    fn output(&mut self, ms: u32) -> Vec<f32> {
        let frames = self.rate * ms / 1000;
        let mut out = vec![0f32; frames as usize * 2];
        for (call, m) in self.calls.iter_mut().filter(|(_, m)| !m.idle()) {
            let mixed = m.output(frames);
            if *call == self.shown {
                out = mixed;
            }
        }
        if let Some(tone) = &mut self.bell {
            let ms = tone.ms.min(ms);
            for (both, b) in out.chunks_mut(2).zip(self.ringer.render(*tone, ms)) {
                both.iter_mut().for_each(|s| *s = (*s + b).clamp(-1.0, 1.0));
            }
            tone.ms -= ms;
            if tone.ms == 0 {
                self.bell = None;
            }
        }
        out.iter_mut().for_each(|s| *s *= self.volume);
        out
    }
}

fn run(rx: Receiver<Cmd>, status: &Mutex<String>, mut open: impl FnMut() -> Opened) {
    let mut desk = Desk::new(audio::RATE);
    let mut out: Option<Box<dyn Output>> = None;
    let (mut again, mut wait) = (Instant::now(), RETRY);
    // Whether there ever was one, and whether it has been said that there is
    // none (once is enough).
    let (mut had, mut said) = (false, false);
    let say = |what: String| {
        if let Ok(mut s) = status.lock() {
            *s = what;
        }
    };
    // When the next chunk is due, while nothing but the clock takes them.
    let mut due = Instant::now();
    loop {
        // Wait for something to play, and after a while without the output.
        if desk.idle() {
            let cmd = match &mut out {
                Some(o) => {
                    o.settle();
                    match rx.recv_timeout(REST) {
                        Err(RecvTimeoutError::Timeout) => {
                            (out, again, wait) = (None, Instant::now(), RETRY);
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                        Ok(cmd) => cmd,
                    }
                }
                None => match rx.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => return,
                },
            };
            desk.command(cmd);
        }
        loop {
            match rx.try_recv() {
                Ok(cmd) => desk.command(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if desk.idle() {
            continue;
        }
        // One that went away while nothing played is changed before the next
        // sound, which would otherwise lose its start.
        if out.as_ref().is_some_and(|o| o.gone()) {
            (out, again, wait) = (None, Instant::now(), RETRY);
        }
        if out.is_none() && Instant::now() >= again {
            match open() {
                Ok(o) => {
                    (wait, had, said) = (RETRY, true, false);
                    if o.rate() != desk.rate {
                        desk.set_rate(o.rate());
                    }
                    say(o.name().to_string());
                    out = Some(o);
                }
                Err(e) => {
                    say(format!("None: {e}"));
                    if !std::mem::replace(&mut said, true) {
                        log::warn!("audio: no sound: {e}");
                    }
                    again = Instant::now() + wait;
                    wait = (wait * 2).min(if had { RETRY_LOST } else { RETRY_NEVER });
                }
            }
        }
        let samples = desk.output(CHUNK_MS);
        if let Some(o) = &mut out {
            if !o.write(&samples) {
                log::warn!("audio: the output went away; opening it again");
                (out, again, wait) = (None, Instant::now(), RETRY);
            }
        } else {
            let now = Instant::now();
            due = (due + Duration::from_millis(CHUNK_MS as u64)).max(now);
            thread::sleep(due - now);
        }
    }
}

/// Samples on their way to a callback that takes them in its own time, on
/// the system's audio thread (cpal's).
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Default)]
struct Pipe {
    waiting: std::sync::Mutex<VecDeque<f32>>,
    /// The system said the output is gone.
    lost: std::sync::atomic::AtomicBool,
    /// The callback has run.
    started: std::sync::atomic::AtomicBool,
}

#[cfg(any(windows, target_os = "macos", test))]
impl Pipe {
    /// A callback that takes nothing for this long has stopped, whether or
    /// not the system said so.
    const STALLED: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 500 });
    /// The first can take much longer (wireless headphones waking up).
    const STARTING: Duration = Duration::from_millis(if cfg!(test) { 1000 } else { 5000 });

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<f32>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The callback's: what is waiting, to take from.
    fn take(&self) -> std::sync::MutexGuard<'_, VecDeque<f32>> {
        self.started.store(true, std::sync::atomic::Ordering::Relaxed);
        self.lock()
    }

    fn lose(&self) {
        self.lost.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn is_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Add samples, and wait until no more than `limit` are waiting. False
    /// when nobody takes them any more.
    fn put(&self, samples: &[f32], limit: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.lock().extend(samples);
        let (mut least, mut since) = (usize::MAX, Instant::now());
        loop {
            if self.is_lost() {
                return false;
            }
            let left = self.lock().len();
            if left <= limit {
                return true;
            }
            if left < least {
                (least, since) = (left, Instant::now());
            }
            let patience = if self.started.load(Relaxed) { Self::STALLED } else { Self::STARTING };
            if since.elapsed() >= patience {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn db(v: f32) -> f32 {
    10f32.powf(v / 20.0)
}

/// A sound on a channel, playing.
struct Buf {
    /// Silent, and not started, until it's decoded.
    sound: Sound,
    /// Where it is, in frames at [`audio::RATE`] (fractional when the
    /// output's rate differs).
    pos: f64,
    fade_in: usize,
    fade_out: usize,
    looped: bool,
    /// Linear gains, left and right.
    gain: (f32, f32),
    /// Fading away over (frames, of how many), after a crossfade or flush.
    decay: Option<(usize, usize)>,
    /// It comes in, or goes, in a crossfade: the two together keep as loud
    /// as either, rather than sinking half way.
    cross: bool,
}

impl Buf {
    fn done(&self) -> bool {
        let ended =
            self.sound.pcm().is_some_and(|p| self.pos as usize >= p.len() / 2 && (!self.looped || p.is_empty()));
        self.decay.is_some_and(|(left, _)| left == 0) || ended
    }

    /// The next frame, `step` frames of the sound per output frame.
    fn next(&mut self, step: f64) -> (f32, f32) {
        // Not decoded yet: wait (a sound decoded to nothing is done).
        let Some(pcm) = self.sound.pcm().cloned() else { return (0.0, 0.0) };
        let n = pcm.len() / 2;
        if self.done() || n == 0 {
            return (0.0, 0.0);
        }
        let i = self.pos as usize % n;
        let t = self.pos.fract() as f32;
        let j = if i + 1 < n {
            i + 1
        } else if self.looped {
            0
        } else {
            i
        };
        let at = |k: usize, c: usize| pcm[k * 2 + c] as f32 / 32768.0;
        let (l, r) = (at(i, 0) + (at(j, 0) - at(i, 0)) * t, at(i, 1) + (at(j, 1) - at(i, 1)) * t);
        let mut g = 1.0;
        let cross = self.cross;
        let curve = |x: f32| if cross { (x * std::f32::consts::FRAC_PI_2).sin() } else { x };
        let played = self.pos as usize;
        if self.fade_in > 0 && played < self.fade_in {
            g *= curve(played as f32 / self.fade_in as f32);
        }
        if self.fade_out > 0 && !self.looped && n - i < self.fade_out {
            g *= (n - i) as f32 / self.fade_out as f32;
        }
        if let Some((left, total)) = &mut self.decay {
            g *= curve(*left as f32 / (*total).max(1) as f32);
            *left = left.saturating_sub(1);
        }
        self.pos += step;
        if self.looped && self.pos as usize >= n {
            self.pos -= n as f64;
            // Only its first pass fades in.
            self.fade_in = 0;
        }
        (l * g * self.gain.0, r * g * self.gain.1)
    }
}

/// One of SyncTERM's channels.
struct Channel {
    queue: VecDeque<Buf>,
    /// Sounds fading out under the queue (crossfades, flushes).
    fading: Vec<Buf>,
    /// The level in dB, and a ramp toward another: (target, frames left).
    level: (f32, f32),
    ramp: Option<((f32, f32), usize)>,
}

impl Channel {
    fn new(level: f32) -> Channel {
        Channel { queue: VecDeque::new(), fading: Vec::new(), level: (level, level), ramp: None }
    }

    fn idle(&self) -> bool {
        self.queue.is_empty() && self.fading.is_empty()
    }
}

struct Mixer {
    /// Frames of sound per output frame.
    step: f64,
    music: VecDeque<Tone>,
    /// Music rendered but not mixed yet.
    music_buf: VecDeque<f32>,
    synth: Synth,
    channels: Vec<Channel>,
    /// The master bus's, after the sum and before the clamp.
    limiter: Limiter,
}

impl Mixer {
    fn new(rate: u32) -> Mixer {
        let channels =
            (0..CHANNELS).map(|c| Channel::new(if c >= EFFECTS_CHANNEL { BASE_DB } else { 0.0 })).collect();
        Mixer {
            step: audio::RATE as f64 / rate as f64,
            music: VecDeque::new(),
            music_buf: VecDeque::new(),
            synth: Synth::new(rate),
            channels,
            limiter: Limiter::new(rate),
        }
    }

    /// Another output, at another rate: everything goes on from where it is.
    fn set_rate(&mut self, rate: u32) {
        self.step = audio::RATE as f64 / rate as f64;
        self.synth = Synth::new(rate);
        self.music_buf.clear();
        self.limiter = Limiter::new(rate);
    }

    /// Nothing to play, and nothing still to come out of the limiter.
    fn idle(&self) -> bool {
        self.silent() && self.limiter.drained()
    }

    /// Nothing playing or queued.
    fn silent(&self) -> bool {
        self.music.is_empty() && self.music_buf.is_empty() && self.channels.iter().all(Channel::idle)
    }

    fn play(&mut self, tones: Vec<Tone>) {
        self.music.extend(tones);
    }

    /// Stop everything and forget anything queued. The channels' levels stay.
    fn stop(&mut self) {
        self.music.clear();
        self.music_buf.clear();
        for c in &mut self.channels {
            c.queue.clear();
            c.fading.clear();
        }
        self.limiter.reset();
    }

    fn audio(&mut self, op: AudioOp) {
        match op {
            AudioOp::Queue { channel, sound, fade_in, fade_out, crossfade, looped, volume } => {
                let Some(c) = self.channels.get_mut(channel) else { return };
                let gain = (db(volume.0), db(volume.1));
                let mut buf = Buf { sound, pos: 0.0, fade_in, fade_out, looped, gain, decay: None, cross: false };
                if crossfade && let Some(mut head) = c.queue.pop_front() {
                    // What was playing fades out (looping on) as this fades in.
                    head.decay = Some((fade_in.max(1), fade_in.max(1)));
                    (head.cross, buf.cross) = (true, true);
                    c.fading.push(head);
                    c.queue.push_front(buf);
                } else {
                    // A new sound ends a loop, after its current pass.
                    if let Some(head) = c.queue.front_mut() {
                        head.looped = false;
                    }
                    c.queue.push_back(buf);
                }
            }
            AudioOp::Flush { channel, fade_out } => {
                if channel == 0 {
                    self.music.clear();
                    self.music_buf.clear();
                }
                let Some(c) = self.channels.get_mut(channel) else { return };
                if fade_out > 0
                    && let Some(mut head) = c.queue.pop_front()
                {
                    head.decay = Some((fade_out, fade_out));
                    c.fading.push(head);
                }
                c.queue.clear();
                if fade_out == 0 {
                    c.fading.clear();
                }
            }
            AudioOp::Volume { channel, left, right, ramp } => {
                let Some(c) = self.channels.get_mut(channel) else { return };
                let target = (left.unwrap_or(c.level.0), right.unwrap_or(c.level.1));
                if ramp == 0 {
                    c.level = target;
                    c.ramp = None;
                } else {
                    c.ramp = Some((target, ramp));
                }
            }
        }
    }

    /// `frames` frames for the output: the mix, through the limiter, then
    /// clamped to full scale (which the limiter keeps it under: the clamp
    /// is a last resort).
    fn output(&mut self, frames: u32) -> Vec<f32> {
        let mut out = self.render(frames);
        self.limiter.process(&mut out);
        for s in &mut out {
            *s = s.clamp(-1.0, 1.0);
        }
        // Done: whatever plays next starts afresh, however much later.
        if self.silent() && self.limiter.drained() {
            self.limiter.reset();
        }
        out
    }

    /// `frames` frames of everything playing, interleaved stereo: the plain
    /// sum, which can pass full scale.
    fn render(&mut self, frames: u32) -> Vec<f32> {
        let mut out = vec![0f32; frames as usize * 2];
        // ANSI music, on channel 0: rendered a note at a time, kept until used.
        while self.music_buf.len() < frames as usize {
            let Some(tone) = self.music.front_mut() else { break };
            let ms = tone.ms.min(CHUNK_MS);
            self.music_buf.extend(self.synth.render(*tone, ms));
            tone.ms -= ms;
            if tone.ms == 0 {
                self.music.pop_front();
                self.synth.next_note();
            }
        }
        let g0 = (db(self.channels[0].level.0), db(self.channels[0].level.1));
        let n = self.music_buf.len().min(frames as usize);
        for (i, m) in self.music_buf.drain(..n).enumerate() {
            out[i * 2] += m * g0.0;
            out[i * 2 + 1] += m * g0.1;
        }
        // RIP's sound effects, and the BBS's channels.
        let step = self.step;
        for c in &mut self.channels[EFFECTS_CHANNEL..] {
            if c.idle() && c.ramp.is_none() {
                continue;
            }
            let (mut gl, mut gr) = (db(c.level.0), db(c.level.1));
            for i in 0..frames as usize {
                if let Some((target, left)) = &mut c.ramp {
                    let k = 1.0 / *left as f32;
                    c.level.0 += (target.0 - c.level.0) * k;
                    c.level.1 += (target.1 - c.level.1) * k;
                    *left -= 1;
                    if *left == 0 {
                        c.level = *target;
                        c.ramp = None;
                    }
                    (gl, gr) = (db(c.level.0), db(c.level.1));
                }
                let (mut l, mut r) = (0.0, 0.0);
                for b in c.fading.iter_mut().chain(c.queue.front_mut()) {
                    let (bl, br) = b.next(step);
                    l += bl;
                    r += br;
                }
                out[i * 2] += l * gl;
                out[i * 2 + 1] += r * gr;
                if c.queue.front().is_some_and(Buf::done) {
                    c.queue.pop_front();
                }
            }
            c.fading.retain(|b| !b.done());
        }
        out
    }
}

/// Square-wave synthesis that keeps its phase across chunks of a note.
struct Synth {
    rate: u32,
    phase: f32,
    /// Samples into the current note, for the fades.
    pos: u32,
}

impl Synth {
    fn new(rate: u32) -> Synth {
        Synth { rate, phase: 0.0, pos: 0 }
    }

    fn next_note(&mut self) {
        self.pos = 0;
    }

    /// `ms` milliseconds of `tone`, which has `tone.ms` left (including these).
    fn render(&mut self, tone: Tone, ms: u32) -> Vec<f32> {
        let n = (self.rate as u64 * ms as u64 / 1000) as usize;
        if tone.hz == 0.0 {
            self.pos += n as u32;
            return vec![0.0; n];
        }
        let fade = (self.rate * FADE_MS / 1000).max(1) as f32;
        let left_total = (self.rate as u64 * tone.ms as u64 / 1000) as u32;
        let step = tone.hz / self.rate as f32;
        let start = self.pos;
        let samples = (0..n)
            .map(|i| {
                let level = if self.phase < 0.5 { VOLUME } else { -VOLUME };
                self.phase = (self.phase + step).fract();
                let from_start = (start + i as u32) as f32;
                let to_end = left_total.saturating_sub(i as u32) as f32;
                level * (from_start / fade).min(1.0) * (to_end / fade).min(1.0)
            })
            .collect();
        self.pos += n as u32;
        samples
    }
}

#[cfg(target_os = "linux")]
mod backend {
    //! The desktop's sound server (PulseAudio, or PipeWire, which answers as
    //! it does), as every other program on the desktop uses; where there is
    //! none, ALSA. ALSA alone is not enough: a desktop without its ALSA
    //! plugin leaves ALSA the bare card, which the server may have already.
    //!
    //! Both through `dlopen`, so neither building nor running BadTerm needs
    //! their libraries: without them there is just no music.

    use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};

    use libloading::{Library, Symbol};

    use super::{Opened, Output};

    const RATE: u32 = 44_100;
    const STREAM_PLAYBACK: c_int = 0;
    const FORMAT_S16_LE: c_int = 2;
    const ACCESS_RW_INTERLEAVED: c_int = 3;

    type Open = unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int;
    type SetParams = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    type Writei = unsafe extern "C" fn(*mut c_void, *const c_void, c_ulong) -> c_long;
    type Recover = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
    type Close = unsafe extern "C" fn(*mut c_void) -> c_int;
    type Nonblock = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    /// Fail when the card is in use, instead of waiting for it.
    const NONBLOCK: c_int = 1;
    /// Filled, and waiting for more before it starts.
    const STATE_PREPARED: c_int = 2;

    struct Alsa {
        // Keeps the library loaded for as long as the functions are used.
        _lib: Library,
        pcm: *mut c_void,
        writei: Writei,
        recover: Recover,
        close: Close,
        start: Close,
        state: Close,
    }

    pub(super) fn open() -> Opened {
        let pulse = match Pulse::open() {
            Ok(p) => {
                log::info!("audio: PulseAudio");
                return Ok(Box::new(p));
            }
            Err(e) => e,
        };
        match Alsa::open() {
            Ok(a) => {
                log::info!("audio: ALSA ({pulse})");
                Ok(Box::new(a))
            }
            Err(alsa) => Err(format!("{pulse}; {alsa}")),
        }
    }

    fn to_i16(samples: &[f32]) -> Vec<i16> {
        samples.iter().map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).collect()
    }

    /// `pa_sample_spec`.
    #[repr(C)]
    struct Spec {
        format: c_int,
        rate: u32,
        channels: u8,
    }

    /// `pa_buffer_attr`, in bytes.
    #[repr(C)]
    struct Buffering {
        most: u32,
        target: u32,
        before_start: u32,
        at_least: u32,
        recorded: u32,
    }

    const PULSE_PLAYBACK: c_int = 1;
    const PULSE_S16LE: c_int = 3;

    type SimpleNew = unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const Spec,
        *const c_void,
        *const Buffering,
        *mut c_int,
    ) -> *mut c_void;
    type SimpleWrite = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
    type SimpleFree = unsafe extern "C" fn(*mut c_void);

    struct Pulse {
        // Keeps the library loaded for as long as the functions are used.
        _lib: Library,
        stream: *mut c_void,
        write: SimpleWrite,
        free: SimpleFree,
    }

    impl Pulse {
        fn open() -> Result<Pulse, String> {
            // SAFETY: loading the system's libpulse-simple, whose
            // initialisers are safe to run, and looking up functions by
            // their documented C signatures; the strings and structures
            // passed outlive the call.
            unsafe {
                let lib = Library::new("libpulse-simple.so.0").map_err(|e| e.to_string())?;
                let sym = |name: &[u8]| -> Result<*const (), String> {
                    let s: Symbol<*const ()> = lib.get(name).map_err(|e| e.to_string())?;
                    Ok(*s)
                };
                let new: SimpleNew = std::mem::transmute(sym(b"pa_simple_new\0")?);
                let write: SimpleWrite = std::mem::transmute(sym(b"pa_simple_write\0")?);
                let free: SimpleFree = std::mem::transmute(sym(b"pa_simple_free\0")?);
                let spec = Spec { format: PULSE_S16LE, rate: RATE, channels: 2 };
                // About 100 ms queued, as with ALSA; playing starts with the
                // first 10, so a short sound isn't kept waiting for more.
                let ms = |n: u32| RATE * n / 1000 * 4;
                let buffering = Buffering {
                    most: u32::MAX,
                    target: ms(100),
                    before_start: ms(10),
                    at_least: u32::MAX,
                    recorded: u32::MAX,
                };
                let mut err = 0;
                let stream = new(
                    std::ptr::null(),
                    c"BadTerm".as_ptr(),
                    PULSE_PLAYBACK,
                    std::ptr::null(),
                    c"BBS sound".as_ptr(),
                    &spec,
                    std::ptr::null(),
                    &buffering,
                    &mut err,
                );
                if stream.is_null() {
                    return Err(format!("no sound server (PulseAudio error {err})"));
                }
                Ok(Pulse { _lib: lib, stream, write, free })
            }
        }
    }

    impl Output for Pulse {
        fn rate(&self) -> u32 {
            RATE
        }

        fn name(&self) -> &'static str {
            "PulseAudio or PipeWire"
        }

        fn write(&mut self, samples: &[f32]) -> bool {
            let pcm = to_i16(samples);
            let mut err = 0;
            // SAFETY: `pcm` is valid for its length in bytes; the call
            // returns when all of it is queued, or the server is gone.
            unsafe { (self.write)(self.stream, pcm.as_ptr().cast(), size_of_val(pcm.as_slice()), &mut err) >= 0 }
        }
    }

    impl Drop for Pulse {
        fn drop(&mut self) {
            // SAFETY: `stream` came from pa_simple_new and is freed once.
            unsafe { (self.free)(self.stream) };
        }
    }

    impl Alsa {
        fn open() -> Result<Alsa, String> {
            // SAFETY: loading the system's libasound, whose initialisers
            // are safe to run, and looking up functions by their documented
            // C signatures.
            unsafe {
                let lib = Library::new("libasound.so.2").map_err(|e| e.to_string())?;
                let sym = |name: &[u8]| -> Result<*const (), String> {
                    let s: Symbol<*const ()> = lib.get(name).map_err(|e| e.to_string())?;
                    Ok(*s)
                };
                let open: Open = std::mem::transmute(sym(b"snd_pcm_open\0")?);
                let set_params: SetParams = std::mem::transmute(sym(b"snd_pcm_set_params\0")?);
                let writei: Writei = std::mem::transmute(sym(b"snd_pcm_writei\0")?);
                let recover: Recover = std::mem::transmute(sym(b"snd_pcm_recover\0")?);
                let close: Close = std::mem::transmute(sym(b"snd_pcm_close\0")?);
                let mut pcm = std::ptr::null_mut();
                let nonblock: Nonblock = std::mem::transmute(sym(b"snd_pcm_nonblock\0")?);
                let start: Close = std::mem::transmute(sym(b"snd_pcm_start\0")?);
                let state: Close = std::mem::transmute(sym(b"snd_pcm_state\0")?);
                let err = open(&mut pcm, c"default".as_ptr(), STREAM_PLAYBACK, NONBLOCK);
                if err < 0 {
                    return Err(format!("snd_pcm_open failed ({err})"));
                }
                // Stereo 16-bit at 44.1 kHz, resampled by ALSA if need be,
                // with 100 ms of buffering.
                // (Writing to it does wait.)
                nonblock(pcm, 0);
                let err = set_params(pcm, FORMAT_S16_LE, ACCESS_RW_INTERLEAVED, 2, RATE, 1, 100_000);
                if err < 0 {
                    close(pcm);
                    return Err(format!("snd_pcm_set_params failed ({err})"));
                }
                Ok(Alsa { _lib: lib, pcm, writei, recover, close, start, state })
            }
        }
    }

    impl Output for Alsa {
        fn rate(&self) -> u32 {
            RATE
        }

        fn name(&self) -> &'static str {
            "ALSA"
        }

        fn settle(&mut self) {
            self.start();
        }

        fn write(&mut self, samples: &[f32]) -> bool {
            let pcm = to_i16(samples);
            let (mut done, mut failed) = (0, 0);
            while done < pcm.len() {
                let rest = &pcm[done..];
                // SAFETY: `rest` is valid for `rest.len() / 2` stereo frames.
                let n = unsafe { (self.writei)(self.pcm, rest.as_ptr().cast(), (rest.len() / 2) as c_ulong) };
                if n > 0 {
                    (done, failed) = (done + n as usize * 2, 0);
                    continue;
                }
                // Underruns are recovered from; with anything else, or one
                // after another, the device is gone.
                failed += 1;
                if failed > 10 || n < 0 && unsafe { (self.recover)(self.pcm, n as c_int, 1) } < 0 {
                    return false;
                }
            }
            true
        }
    }

    impl Alsa {
        /// It starts once its buffer is nearly full, which a short sound
        /// never makes it: start it, then.
        fn start(&mut self) {
            // SAFETY: `pcm` is open.
            unsafe {
                if (self.state)(self.pcm) == STATE_PREPARED {
                    (self.start)(self.pcm);
                }
            }
        }
    }

    impl Drop for Alsa {
        fn drop(&mut self) {
            // SAFETY: `pcm` came from snd_pcm_open and is closed once.
            unsafe { (self.close)(self.pcm) };
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod backend {
    //! cpal: CoreAudio on macOS, WASAPI on Windows. The callback takes
    //! samples from a pipe that `write` fills, blocking while more than a
    //! little is waiting.

    use std::sync::Arc;

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

    use super::{Opened, Output, Pipe};

    struct Cpal {
        // Playing for as long as it lives.
        _stream: Stream,
        pipe: Arc<Pipe>,
        rate: u32,
    }

    pub(super) fn open() -> Opened {
        Cpal::open().map(|c| Box::new(c) as Box<dyn Output>)
    }

    impl Cpal {
        fn open() -> Result<Cpal, String> {
            let device = cpal::default_host().default_output_device().ok_or("no audio output device")?;
            let supported = device.default_output_config().map_err(|e| e.to_string())?;
            let format = supported.sample_format();
            let config: StreamConfig = supported.into();
            let pipe = Arc::new(Pipe::default());
            let stream = match format {
                SampleFormat::F32 => build::<f32>(&device, &config, pipe.clone()),
                SampleFormat::I16 => build::<i16>(&device, &config, pipe.clone()),
                SampleFormat::U16 => build::<u16>(&device, &config, pipe.clone()),
                SampleFormat::I32 => build::<i32>(&device, &config, pipe.clone()),
                other => return Err(format!("unsupported sample format {other}")),
            }?;
            stream.play().map_err(|e| e.to_string())?;
            Ok(Cpal { _stream: stream, pipe, rate: config.sample_rate })
        }
    }

    /// Whether a stream that reports this still plays. With anything else its
    /// callback never runs again, on Windows even when the default device
    /// has only changed for another.
    fn goes_on(kind: ErrorKind) -> bool {
        matches!(kind, ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied)
    }

    fn build<T>(device: &cpal::Device, config: &StreamConfig, pipe: Arc<Pipe>) -> Result<Stream, String>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = config.channels as usize;
        let told = pipe.clone();
        device
            .build_output_stream(
                *config,
                move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                    let mut buf = pipe.take();
                    for frame in data.chunks_mut(channels.max(1)) {
                        let l = buf.pop_front().unwrap_or(0.0);
                        let r = buf.pop_front().unwrap_or(0.0);
                        match frame {
                            [only] => *only = T::from_sample((l + r) / 2.0),
                            [a, b, rest @ ..] => {
                                *a = T::from_sample(l);
                                *b = T::from_sample(r);
                                rest.fill(T::from_sample(0.0));
                            }
                            [] => {}
                        }
                    }
                },
                move |e| {
                    log::warn!("audio: {e}");
                    if !goes_on(e.kind()) {
                        told.lose();
                    }
                },
                None,
            )
            .map_err(|e| e.to_string())
    }

    impl Output for Cpal {
        fn rate(&self) -> u32 {
            self.rate
        }

        fn write(&mut self, samples: &[f32]) -> bool {
            // Keep about 100 ms queued (stereo), so Stop takes effect quickly.
            self.pipe.put(samples, self.rate as usize / 5)
        }

        fn gone(&self) -> bool {
            self.pipe.is_lost()
        }

        fn name(&self) -> &'static str {
            if cfg!(windows) { "Windows (WASAPI)" } else { "macOS (CoreAudio)" }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod backend {
    pub(super) fn open() -> super::Opened {
        Err("not on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(m: &mut Mixer, channel: usize, pcm: &[i16], crossfade: bool, looped: bool, fade_in: usize) {
        m.audio(AudioOp::Queue {
            channel,
            sound: Sound::ready(pcm.into()),
            fade_in,
            fade_out: 0,
            crossfade,
            looped,
            volume: (0.0, 0.0),
        });
    }

    #[test]
    fn channels_mix_at_their_levels() {
        let mut m = Mixer::new(audio::RATE);
        // 100 frames at half scale, left only.
        let pcm: Vec<i16> = (0..100).flat_map(|_| [16384, 0]).collect();
        queue(&mut m, 2, &pcm, false, false, 0);
        assert!(!m.idle());
        let out = m.render(150);
        // -12 dB: about a quarter of the half.
        assert!((out[0] - 0.5 * db(-12.0)).abs() < 1e-3, "{}", out[0]);
        assert_eq!(out[1], 0.0);
        assert_eq!(out[120 * 2], 0.0, "finished after 100 frames");
        assert!(m.idle());
        // The channel's level, set to 0 dB.
        m.audio(AudioOp::Volume { channel: 2, left: Some(0.0), right: None, ramp: 0 });
        queue(&mut m, 2, &pcm, false, false, 0);
        assert!((m.render(1)[0] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn rip_sound_effects_are_heard_on_their_channel() {
        // Channel 1, RIP's $BEEP$ and the rest: heard, at SyncTERM's
        // effects level (-12 dB).
        let mut m = Mixer::new(audio::RATE);
        let pcm: Vec<i16> = (0..100).flat_map(|_| [16384, 16384]).collect();
        queue(&mut m, 1, &pcm, false, false, 0);
        let out = m.render(150);
        assert!((out[0] - 0.5 * db(-12.0)).abs() < 1e-3, "{}", out[0]);
        assert_eq!(out[120 * 2], 0.0, "finished after 100 frames");
        assert!(m.idle());
    }

    #[test]
    fn resampled_to_the_outputs_rate() {
        // One second of 1 kHz at 44.1 kHz, played on a 48 kHz output.
        let pcm: Vec<i16> = (0..audio::RATE)
            .flat_map(|i| {
                let v = ((i as f64 * 1000.0 / audio::RATE as f64 * std::f64::consts::TAU).sin() * 16000.0) as i16;
                [v, v]
            })
            .collect();
        let mut m = Mixer::new(48_000);
        queue(&mut m, 2, &pcm, false, false, 0);
        let out = m.render(48_000);
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
        assert!((1995..=2001).contains(&crossings), "{crossings}");
    }

    #[test]
    fn loops_crossfades_and_flushes() {
        let mut m = Mixer::new(audio::RATE);
        m.audio(AudioOp::Volume { channel: 3, left: Some(0.0), right: Some(0.0), ramp: 0 });
        let a: Vec<i16> = (0..10).flat_map(|_| [8192, 8192]).collect();
        let b: Vec<i16> = (0..1000).flat_map(|_| [-8192, -8192]).collect();
        queue(&mut m, 3, &a, false, true, 0);
        let out = m.render(100);
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-3), "loops for as long as it's let");
        // Crossfade over 50 frames: a fades out as b fades in.
        queue(&mut m, 3, &b, true, false, 50);
        let out = m.render(100);
        assert!((out[0] - 0.25).abs() < 0.01);
        assert!(out[25 * 2].abs() < 0.01, "halfway, they cancel");
        assert!((out[60 * 2] + 0.25).abs() < 1e-3);
        // Flushed, it stops at once.
        m.audio(AudioOp::Flush { channel: 3, fade_out: 0 });
        assert!(m.idle());
    }

    /// Two mixers with the same sounds queued (each channel at 0 dB): what
    /// one sums, the other plays.
    fn twins(rate: u32, sounds: &[(usize, Vec<i16>)]) -> (Mixer, Mixer) {
        let make = || {
            let mut m = Mixer::new(rate);
            for (channel, pcm) in sounds {
                m.audio(AudioOp::Volume { channel: *channel, left: Some(0.0), right: Some(0.0), ramp: 0 });
                queue(&mut m, *channel, pcm, false, false, 0);
            }
            m
        };
        (make(), make())
    }

    /// A sine at `amp` of full scale on the left, half that on the right.
    fn tone(hz: f64, amp: f64, frames: usize) -> Vec<i16> {
        (0..frames)
            .flat_map(|i| {
                let v = ((i as f64 * hz / audio::RATE as f64 * std::f64::consts::TAU).sin() * amp * 32767.0) as i16;
                [v, v / 2]
            })
            .collect()
    }

    #[test]
    fn below_the_ceiling_the_output_is_the_sum() {
        // Music and an effect, at most 0.8 together (about -2 dBFS), on an
        // output at another rate.
        let (mut sum, mut out) = twins(48_000, &[(2, tone(220.0, 0.5, 44_100)), (3, tone(1500.0, 0.3, 22_050))]);
        let (s, o) = (sum.render(48_000), out.output(48_000));
        let d = out.limiter.latency() * 2;
        assert!(s.iter().any(|x| x.abs() > 0.7));
        assert!(o[..d].iter().all(|&x| x == 0.0));
        assert_eq!(o[d..], s[..s.len() - d], "the sum, a few milliseconds later, bit for bit");
    }

    #[test]
    fn coinciding_sounds_are_limited_not_clipped() {
        // Two channels at full scale, together: +6 dB over.
        let (mut sum, mut out) = twins(audio::RATE, &[(2, tone(100.0, 1.0, 22_050)), (3, tone(100.0, 1.0, 22_050))]);
        let (s, o) = (sum.render(audio::RATE), out.output(audio::RATE));
        assert!(s.iter().any(|x| x.abs() > 1.99), "the sum is over");
        let peak = o.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak <= limiter::CEILING, "{peak}");
        assert!(peak > limiter::CEILING * 0.99, "{peak}");
    }

    #[test]
    fn the_limiter_empties_before_the_mixer_is_idle() {
        let mut m = Mixer::new(audio::RATE);
        m.audio(AudioOp::Volume { channel: 2, left: Some(0.0), right: Some(0.0), ramp: 0 });
        let pcm: Vec<i16> = (0..100).flat_map(|_| [8192, 8192]).collect();
        queue(&mut m, 2, &pcm, false, false, 0);
        let mut heard = Vec::new();
        while !m.idle() {
            heard.extend(m.output(50));
        }
        assert_eq!(heard.iter().filter(|&&s| s == 0.25).count(), 200, "every frame of it");
        assert!(heard.iter().all(|&s| s == 0.25 || s == 0.0));
        // Stopped, it forgets what the limiter held.
        queue(&mut m, 2, &pcm, false, false, 0);
        m.output(m.limiter.latency() as u32 + 10);
        assert!(!m.idle());
        m.stop();
        assert!(m.idle());
        assert!(m.output(500).iter().all(|&s| s == 0.0));
    }

    /// An output that takes so many chunks, at once, and then is gone. It
    /// notes what it took, with its rate.
    struct Brief(u32, usize, Took);
    type Took = std::sync::Arc<std::sync::Mutex<Vec<(u32, Vec<f32>)>>>;
    impl Output for Brief {
        fn rate(&self) -> u32 {
            self.0
        }
        fn write(&mut self, samples: &[f32]) -> bool {
            if self.1 == 0 {
                return false;
            }
            self.1 -= 1;
            self.2.lock().unwrap().push((self.0, samples.to_vec()));
            thread::sleep(Duration::from_millis(2));
            true
        }
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn an_output_that_goes_away_is_opened_again() {
        let took = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        // One that lasts five chunks; none, twice; then another, at another rate.
        let mut next = vec![Some((48_000, usize::MAX)), None, None, Some((44_100, 5))];
        let t = took.clone();
        let (tx, rx) = mpsc::channel();
        let h = thread::spawn(move || {
            run(rx, &Mutex::default(), move || {
                let (rate, n) = next.pop().flatten().ok_or("none")?;
                Ok(Box::new(Brief(rate, n, t.clone())))
            });
        });
        // A loop, as a screen's music is.
        let pcm: Vec<i16> =
            (0..audio::RATE as usize * 2).map(|i| if i / 100 % 2 == 0 { 8000 } else { -8000 }).collect();
        let op = |sound| AudioOp::Queue {
            channel: 2,
            sound,
            fade_in: 0,
            fade_out: 0,
            crossfade: false,
            looped: true,
            volume: (0.0, 0.0),
        };
        tx.send(Cmd::Audio(0, op(Sound::ready(pcm.into())))).unwrap();
        until("it never came back", || took.lock().unwrap().iter().filter(|c| c.0 == 48_000).count() >= 25);
        let heard = |c: &(u32, Vec<f32>)| c.1.iter().any(|s| s.abs() > 0.01);
        {
            let t = took.lock().unwrap();
            assert_eq!(t.iter().filter(|c| c.0 == 44_100).count(), 5);
            assert!(t.iter().skip(1).all(heard), "and the music with it");
            assert!(t.iter().all(|c| c.1.len() == (c.0 * CHUNK_MS / 1000) as usize * 2));
            // At its own pitch, whatever the new rate: half a second of it
            // turns over 441 times.
            let left: Vec<f32> =
                t.iter().filter(|c| c.0 == 48_000).take(25).flat_map(|c| c.1.iter().step_by(2).copied()).collect();
            let turns = left.windows(2).filter(|w| (w[0] > 0.0) != (w[1] > 0.0)).count();
            assert!((436..=446).contains(&turns), "{turns}");
        }
        // Commands are still heard: Stop is silence, and what comes after it plays.
        tx.send(Cmd::Stop(0)).unwrap();
        until("it would not stop", || {
            let n = took.lock().unwrap().len();
            thread::sleep(Duration::from_millis(30));
            took.lock().unwrap().len() == n
        });
        let n = took.lock().unwrap().len();
        tx.send(Cmd::Play(0, vec![Tone { hz: 440.0, ms: 60 }])).unwrap();
        until("nothing plays after it", || took.lock().unwrap().iter().skip(n).any(heard));
        drop(tx);
        h.join().unwrap();
    }

    #[test]
    fn an_output_lost_in_silence_costs_the_next_sound_nothing() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        /// Plays until it is gone; what it is given after that is counted.
        struct Fading(std::sync::Arc<(AtomicBool, AtomicUsize, AtomicUsize)>);
        impl Output for Fading {
            fn rate(&self) -> u32 {
                44_100
            }
            fn write(&mut self, _: &[f32]) -> bool {
                let gone = self.gone();
                if gone { &self.0.2 } else { &self.0.1 }.fetch_add(1, SeqCst);
                !gone
            }
            fn gone(&self) -> bool {
                self.0.0.load(SeqCst)
            }
        }
        let took = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let old = std::sync::Arc::new((AtomicBool::new(false), AtomicUsize::new(0), AtomicUsize::new(0)));
        let (t, o, mut first) = (took.clone(), old.clone(), true);
        let (tx, rx) = mpsc::channel();
        let h = thread::spawn(move || {
            run(rx, &Mutex::default(), move || {
                Ok(if std::mem::take(&mut first) {
                    Box::new(Fading(o.clone())) as Box<dyn Output>
                } else {
                    Box::new(Brief(44_100, usize::MAX, t.clone()))
                })
            });
        });
        tx.send(Cmd::Play(0, vec![Tone { hz: 440.0, ms: 60 }])).unwrap();
        until("the first never played", || old.1.load(SeqCst) >= 3);
        // It is over, and then its output goes.
        until("the first never ended", || {
            let n = old.1.load(SeqCst);
            thread::sleep(Duration::from_millis(40));
            old.1.load(SeqCst) == n
        });
        old.0.store(true, SeqCst);
        tx.send(Cmd::Play(0, vec![Tone { hz: 440.0, ms: 60 }])).unwrap();
        until("the second never played", || took.lock().unwrap().len() >= 3);
        assert_eq!(old.2.load(SeqCst), 0, "its start went to an output that was gone");
        drop(tx);
        h.join().unwrap();
    }

    #[test]
    fn with_no_output_sounds_go_by_the_clock() {
        // Half a second of rest, then a long note; an output turns up after
        // the rest should be over. It comes in at the note, or near it.
        let took = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let there = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (t, th) = (took.clone(), there.clone());
        let (tx, rx) = mpsc::channel();
        let h = thread::spawn(move || {
            run(rx, &Mutex::default(), move || {
                let there = th.load(std::sync::atomic::Ordering::Relaxed);
                there.then(|| Box::new(Brief(44_100, usize::MAX, t.clone())) as Box<dyn Output>).ok_or("none".into())
            });
        });
        tx.send(Cmd::Play(0, vec![Tone { hz: 0.0, ms: 500 }, Tone { hz: 880.0, ms: 4000 }])).unwrap();
        thread::sleep(Duration::from_millis(650));
        there.store(true, std::sync::atomic::Ordering::Relaxed);
        until("the note never came", || {
            took.lock().unwrap().iter().any(|c: &(u32, Vec<f32>)| c.1.iter().any(|s| s.abs() > 0.01))
        });
        let t = took.lock().unwrap();
        let quiet = t.iter().take_while(|c| c.1.iter().all(|s| s.abs() <= 0.01)).count();
        assert!(quiet < 15, "the rest was over by then: {quiet} chunks of it were played");
        drop(t);
        drop(tx);
        h.join().unwrap();
    }

    /// Full scale on both sides for `frames`.
    fn loud(frames: usize) -> Sound {
        Sound::ready(vec![16384i16; frames * 2].into())
    }

    fn queued(sound: Sound, fade_in: usize, looped: bool) -> AudioOp {
        AudioOp::Queue { channel: 2, sound, fade_in, fade_out: 0, crossfade: false, looped, volume: (0.0, 0.0) }
    }

    /// A loop fades in the first time it plays, not each time it comes round.
    #[test]
    fn a_loop_fades_in_once() {
        let mut m = Mixer::new(audio::RATE);
        m.audio(AudioOp::Volume { channel: 2, left: Some(0.0), right: Some(0.0), ramp: 0 });
        m.audio(queued(loud(1000), 500, true));
        let out = m.render(2500);
        assert!(out[0] < 0.01 && (out[250 * 2] - 0.25).abs() < 0.01);
        for frame in [900, 1001, 1250, 2001] {
            assert!((out[frame * 2] - 0.5).abs() < 0.01, "frame {frame}: {}", out[frame * 2]);
        }
    }

    /// What one BBS sets is nothing to the next, nor to one in another tab.
    #[test]
    fn calls_have_levels_of_their_own() {
        let mut d = Desk::new(audio::RATE);
        let quiet = AudioOp::Volume { channel: 2, left: Some(-60.0), right: Some(-60.0), ramp: 0 };
        let peak = |d: &mut Desk| (0..10).flat_map(|_| d.output(20)).fold(0f32, |m, s| m.max(s.abs()));
        d.command(Cmd::Show(1));
        d.command(Cmd::Audio(1, quiet));
        d.command(Cmd::Audio(1, queued(loud(4410), 0, false)));
        assert!(peak(&mut d) < 0.001);
        // Another call; and the first again, after it hung up.
        for call in [2, 1] {
            d.command(Cmd::Drop(1));
            d.command(Cmd::Show(call));
            d.command(Cmd::Audio(call, queued(loud(4410), 0, false)));
            assert!((peak(&mut d) - 0.5 * db(-12.0)).abs() < 1e-3, "call {call}");
        }
        assert!(d.idle());
    }

    /// Music goes on in a call that is off screen, unheard, and is where it
    /// should be when it is looked at again.
    #[test]
    fn music_goes_on_off_screen() {
        let mut d = Desk::new(audio::RATE);
        d.command(Cmd::Show(1));
        // Half a second of silence, then half a second of sound, over and over.
        let half = audio::RATE as usize / 2;
        let pcm: Vec<i16> = (0..half * 4).map(|i| if i < half * 2 { 0 } else { 16384 }).collect();
        d.command(Cmd::Audio(1, queued(Sound::ready(pcm.into()), 0, true)));
        let heard = |d: &mut Desk, ms: u32| (0..ms / 20).flat_map(|_| d.output(20)).any(|s| s.abs() > 0.01);
        assert!(!heard(&mut d, 400));
        d.command(Cmd::Show(2));
        assert!(!heard(&mut d, 300), "another call's music");
        d.command(Cmd::Show(1));
        assert!(heard(&mut d, 100), "700 ms on, it is sounding");
        d.command(Cmd::Stop(1));
        assert!(d.idle());
    }

    /// The bell rings at once, whatever a BBS plays and however low it set
    /// it; and all of it is as loud as the user says.
    #[test]
    fn the_bell_is_nobodys_music() {
        let mut d = Desk::new(audio::RATE);
        d.command(Cmd::Show(1));
        d.command(Cmd::Audio(1, AudioOp::Volume { channel: 0, left: Some(-60.0), right: Some(-60.0), ramp: 0 }));
        d.command(Cmd::Play(1, vec![Tone { hz: 100.0, ms: 10_000 }]));
        d.command(Cmd::Bell);
        let out: Vec<f32> = (0..3).flat_map(|_| d.output(20)).step_by(2).collect();
        let turns = out.windows(2).filter(|w| (w[0] > 0.01) != (w[1] > 0.01)).count();
        assert!((95..=115).contains(&turns), "880 Hz for 60 ms: {turns}");
        assert!(out.iter().any(|s| s.abs() > VOLUME * 0.9));
        d.command(Cmd::Volume(0.25));
        assert!((0..2).flat_map(|_| d.output(20)).all(|s| s.abs() <= VOLUME * 0.26));
        d.command(Cmd::Stop(1));
        assert!(!d.idle(), "a tab that stops does not stop it");
        (0..4).for_each(|_| drop(d.output(20)));
        assert!(d.idle());
    }

    /// After a while in silence the output is let go, and the next sound
    /// opens it again and is whole.
    #[test]
    fn a_silent_output_is_let_go() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        struct Counted(Brief, Arc<AtomicUsize>);
        impl Output for Counted {
            fn rate(&self) -> u32 {
                self.0.rate()
            }
            fn write(&mut self, samples: &[f32]) -> bool {
                self.0.write(samples)
            }
            fn name(&self) -> &'static str {
                "a test"
            }
        }
        impl Drop for Counted {
            fn drop(&mut self) {
                self.1.fetch_add(1, SeqCst);
            }
        }
        let (took, closed): (Took, _) = (Default::default(), Arc::new(AtomicUsize::new(0)));
        let status = Arc::new(Mutex::new(String::new()));
        let (t, c, st) = (took.clone(), closed.clone(), status.clone());
        let (tx, rx) = mpsc::channel();
        let h = thread::spawn(move || {
            run(rx, &st, move || Ok(Box::new(Counted(Brief(44_100, usize::MAX, t.clone()), c.clone()))));
        });
        let heard =
            |t: &Took| -> usize { t.lock().unwrap().iter().flat_map(|c| &c.1).filter(|s| s.abs() > 0.001).count() };
        tx.send(Cmd::Bell).unwrap();
        until("never let go", || closed.load(SeqCst) == 1);
        let first = heard(&took);
        assert!(first > 9000, "the bell: {first}");
        assert_eq!(*status.lock().unwrap(), "a test");
        tx.send(Cmd::Bell).unwrap();
        until("the second was not whole", || heard(&took) == first * 2);
        drop(tx);
        h.join().unwrap();
        assert_eq!(closed.load(SeqCst), 2);
    }

    #[test]
    fn a_pipe_nobody_empties_gives_up() {
        let p = std::sync::Arc::new(Pipe::default());
        assert!(p.put(&[0.0; 10], 10), "room for these");
        // The first callback is waited for longer than any after it.
        let start = Instant::now();
        assert!(!p.put(&[0.0; 10], 10));
        assert!(start.elapsed() >= Pipe::STARTING);
        p.take().clear();
        let start = Instant::now();
        assert!(!p.put(&[0.0; 20], 10));
        assert!(start.elapsed() >= Pipe::STALLED && start.elapsed() < Pipe::STARTING);
        // Slow is not stopped.
        let q = p.clone();
        p.take().clear();
        // (Well inside the patience, however busy the machine: it takes some
        // every few milliseconds until it is told to stop, so only a stall of
        // the whole patience, not a late wake-up, fails this.)
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = done.clone();
        let slow = thread::spawn(move || {
            while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(5));
                let mut w = q.take();
                let n = w.len().min(5);
                w.drain(..n);
            }
        });
        assert!(p.put(&[0.0; 40], 5));
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        slow.join().unwrap();
        // Told it is gone, it doesn't wait at all.
        p.lose();
        let start = Instant::now();
        assert!(!p.put(&[0.0; 40], 5));
        assert!(start.elapsed() < Pipe::STALLED);
    }

    #[test]
    fn square_wave_with_fades() {
        let mut s = Synth::new(8000);
        // 10 ms of 1 kHz: 80 samples, 8 per cycle.
        let tone = Tone { hz: 1000.0, ms: 10 };
        let v = s.render(tone, 10);
        assert_eq!(v.len(), 80);
        // Faded in from silence, full volume in the middle, faded out.
        assert_eq!(v[0], 0.0);
        assert_eq!(v[40].abs(), VOLUME);
        assert!(v[79].abs() < VOLUME / 4.0);
        // Half the cycle high, half low.
        assert_eq!(v[40..48].iter().filter(|&&x| x > 0.0).count(), 4);
        // Rests are silent.
        assert!(s.render(Tone { hz: 0.0, ms: 5 }, 5).iter().all(|&x| x == 0.0));
    }
}
