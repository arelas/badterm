//! SyncTERM's Application Program Commands (`ESC _ SyncTERM:... ESC \`),
//! as CTerm documents them: a cache of files the BBS stores on this
//! machine, pictures (PPM and JPEG XL, from the cache or sent inline)
//! drawn anywhere on the screen with clipping, flips, zoom and masks, and
//! copying and pasting pixels. Synchronet's graphical doors (SyncDoom and
//! the like) draw with these.
//!
//! Pixels are drawn over the screen's cells (see
//! [`Screen::draw_pixels`]), so text written later replaces them, as in
//! SyncTERM.
//!
//! The cache, and all of a sound that takes time, is another thread's (see
//! cache.rs): here it is only asked, and what it answers is taken up in
//! [`SyncTerm::poll`]. The BBS sees everything in the order it said it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use data_encoding::{BASE64, BASE64_NOPAD};

use crate::audio::{self, Audio, AudioOp, FIRST_APC_CHANNEL, Sound};
use crate::screen::{Screen, draw_over};
use crate::sixel::{Image, solid};

mod cache;
use cache::{Bell, Keeper};

/// Larger pictures are refused.
const MAX_SIDE: usize = 4096;
/// The largest zoom: a 1x1 picture so zoomed fills any screen.
const MAX_ZOOM: i64 = 65535;
/// A JPEG XL picture's limits: no screen is wider than 2048 pixels, and a
/// small file can describe a picture that takes far more memory to decode.
const MAX_JXL_SIDE: usize = 2048;
const MAX_JXL_MEMORY: usize = 256 << 20;
/// More extra channels (alpha, depth...) than a picture for a screen needs.
const MAX_JXL_EXTRA_CHANNELS: usize = 4;
/// The most the cache for one BBS may hold.
const MAX_CACHE: u64 = 256 << 20;
/// How much of what pictures were drawn with stays here, ready to be drawn
/// with again: 64 pictures of 640x400.
const KEPT: usize = 64 << 20;
/// A picture sent inline (in base64) of up to this is worked out at once: that
/// takes a few tenths of a millisecond. A larger one has a thread.
const AT_ONCE: usize = 128 << 10;
/// How much of what is said about sound may wait for one that is being read or
/// made. Past it the rest is dropped, until all that waits has been done.
const SAID: usize = 16 << 20;
/// The longest `A;Wait` waits, in case of a sound that never ends.
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// How long to wait before looking again whether what the text after it waits
/// for (a picture being decoded, a file being read) is there.
pub(crate) const LOOK: Duration = Duration::from_millis(2);
/// The answer to `C;L`: a line for each file between these.
const LIST: &[u8] = b"\x1b_SyncTERM:C;L\n";
const LIST_END: &[u8] = b"\x1b\\";
/// What is handed to the cache's thread as it came: these can be long.
const FILES: [&[u8]; 2] = [b"SyncTERM:C;S;", b"SyncTERM:C;Append;"];
const SOUNDS: [&[u8]; 3] = [b"SyncTERM:A;Load;", b"SyncTERM:A;LoadBlob;", b"SyncTERM:A;Synth;"];

/// Which pixels to draw: a bitmap, set where the source shows.
struct Mask {
    width: usize,
    height: usize,
    /// How many bits from one row to the next, and all of them.
    row: usize,
    bits: Vec<u8>,
}

impl Mask {
    fn get(&self, x: usize, y: usize) -> bool {
        let i = y * self.row + x;
        x < self.width && y < self.height && self.bits[i / 8] & (0x80 >> (i % 8)) != 0
    }
}

/// What a file is drawn with as: the same file could be more than one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Ppm,
    Jxl,
    Mask,
    Font,
}

/// Something to draw with, ready.
#[derive(Clone)]
enum Ready {
    Picture(Arc<Image>),
    Mask(Arc<Mask>),
    Font(Arc<Vec<u8>>),
}

impl Kind {
    /// Get a file ready. A picture for the whole screen takes milliseconds
    /// (JPEG XL, 50 and more): not for the thread that draws.
    fn ready(self, file: Vec<u8>) -> Option<Ready> {
        #[cfg(test)]
        tests::READY_HERE.set(tests::READY_HERE.get() + 1);
        match self {
            Kind::Ppm => decode_ppm(&file).map(|p| Ready::Picture(Arc::new(p))),
            Kind::Jxl => decode_jxl(&file).map(|p| Ready::Picture(Arc::new(p))),
            Kind::Mask => decode_pbm(&file).map(|m| Ready::Mask(Arc::new(m))),
            Kind::Font => Some(Ready::Font(Arc::new(file))),
        }
    }
}

impl Ready {
    fn picture(self) -> Option<Arc<Image>> {
        if let Ready::Picture(p) = self { Some(p) } else { None }
    }

    fn mask(self) -> Option<Arc<Mask>> {
        if let Ready::Mask(m) = self { Some(m) } else { None }
    }

    fn bytes(&self) -> usize {
        match self {
            Ready::Picture(p) => p.pixels.len() * 4,
            Ready::Mask(m) => m.bits.len(),
            Ready::Font(f) => f.len(),
        }
    }
}

/// A picture sent inline being worked out on a thread of its own, and what is
/// done with it once it is.
struct Decoding {
    picture: Receiver<Option<Ready>>,
    then: Then,
}

enum Then {
    /// Draw it, with these options (`DX=10`, `FX`...).
    Draw(Vec<String>),
    /// Keep it in pixel buffer 0 or 1.
    Load(usize),
    /// It is the mask buffer's.
    Mask,
}

/// What the BBS said about sound, in order, while a sound is being read or
/// made: a slot that is filled later than what was said after it would play
/// something else, or nothing.
enum Later {
    /// A slot's sound, once it is there; and the slot.
    Sound(Receiver<Option<(usize, Sound)>>, Option<usize>),
    /// Another `A;...`, its fields.
    Said(String),
    /// Which channels are playing (or whether one is) is to be answered.
    Report(Option<usize>, Sender<Vec<u8>>),
}

impl Later {
    fn weight(&self) -> usize {
        cache::LEAST + if let Later::Said(said) = self { said.len() } else { 0 }
    }
}

/// The files an APC needs, as they are found (None: not there, or no good),
/// and their names. One that is there and could not be read is not among them.
type Found = Vec<(Option<Ready>, File)>;
type File = (Kind, String);

/// What the cached files pictures were drawn with are, to be drawn with again;
/// and the names of those that are not there (None). None is looked for again
/// until the BBS stores it or asks what is here. More than [`KEPT`] of it, and
/// what was used longest ago goes.
#[derive(Default)]
struct Kept {
    /// By name: the file, and its last use (counting uses).
    files: HashMap<File, (Option<Ready>, u64)>,
    /// Their names by their last use.
    order: BTreeMap<u64, File>,
    bytes: usize,
    uses: u64,
}

impl Kept {
    /// What one takes: at least a kilobyte, so that there are never too many
    /// to go through.
    fn weight(file: &Option<Ready>) -> usize {
        1024 + file.as_ref().map_or(0, Ready::bytes)
    }

    fn has(&self, file: &File) -> bool {
        self.files.contains_key(file)
    }

    fn get(&mut self, kind: Kind, name: &str) -> Option<Ready> {
        let (ready, used) = self.files.get_mut(&(kind, name.to_string()))?;
        self.uses += 1;
        if let Some(file) = self.order.remove(&std::mem::replace(used, self.uses)) {
            self.order.insert(self.uses, file);
        }
        ready.clone()
    }

    /// Keep what was found. What had to go for it is returned: letting go of
    /// it takes time too.
    fn add(&mut self, found: Found) -> Vec<Ready> {
        let before = self.uses;
        for (ready, file) in found {
            self.remove(&file);
            self.uses += 1;
            self.bytes += Kept::weight(&ready);
            self.order.insert(self.uses, file.clone());
            self.files.insert(file, (ready, self.uses));
        }
        let mut gone = Vec::new();
        while self.bytes > KEPT {
            // (Not what was just found: it is about to be drawn with.)
            let Some((_, file)) = self.order.first_key_value().filter(|(used, _)| **used <= before) else { break };
            gone.extend(self.remove(&file.clone()));
        }
        gone
    }

    fn remove(&mut self, file: &File) -> Option<Ready> {
        let (ready, used) = self.files.remove(file)?;
        self.order.remove(&used);
        self.bytes -= Kept::weight(&ready);
        ready
    }

    fn remove_all(&mut self, which: impl Fn(&File, &Option<Ready>) -> bool) -> Vec<Ready> {
        let these: Vec<File> = self.files.iter().filter(|(f, r)| which(f, &r.0)).map(|(f, _)| f.clone()).collect();
        these.iter().filter_map(|f| self.remove(f)).collect()
    }

    /// The BBS stores `name`: what it was before (also under its name in
    /// another case, the same file to some systems) is not what it is now.
    fn forget(&mut self, name: &str) -> Vec<Ready> {
        self.remove_all(|(_, n), _| n.eq_ignore_ascii_case(name))
    }

    /// The BBS asks what is here, and goes by the answer: what was not there
    /// may be there now, and another call to it may have stored the rest anew.
    fn look_again(&mut self) -> Vec<Ready> {
        self.remove_all(|_, _| true)
    }
}

#[derive(Default)]
pub struct SyncTerm {
    /// Where this BBS's files are cached; no cache without one. Set before
    /// the BBS says anything.
    pub cache_dir: Option<PathBuf>,
    /// This is no call but a file that is looked at, and nobody polls the
    /// terminal: all is done as it is read, and nothing waits. Set before
    /// that.
    pub at_once: bool,
    /// The way to the cache, once it is needed ([`SyncTerm::open`]).
    keeper: Option<Keeper>,
    /// An APC that draws with cached files being read, and the files.
    wanted: Option<(Receiver<Found>, Vec<u8>)>,
    kept: Kept,
    /// What waits for a sound being read or made.
    later: VecDeque<Later>,
    /// What that is of [`SAID`], and whether it was too much.
    said: usize,
    dropping: bool,
    /// The slots that what was dropped was about: empty once all that waits
    /// is done, or the BBS would play what was in them before.
    lost: HashSet<usize>,
    /// Replies still being worked out: how many bytes of the replies so far
    /// go before each.
    places: VecDeque<(usize, Receiver<Vec<u8>>)>,
    /// The two pixel buffers (`B=0`, `B=1`).
    buffers: [Option<Arc<Image>>; 2],
    /// The mask buffer (`MBUF`).
    mask: Option<Arc<Mask>>,
    /// Sound slots and what the channels are playing.
    pub audio: Audio,
    /// Sound for the front end to play.
    pub audio_ops: Vec<AudioOp>,
    /// `A;Wait`: read nothing more from the BBS until then.
    pub hold: Option<Instant>,
    /// The most the cache may hold, in bytes: 0 for [`MAX_CACHE`].
    pub(crate) limit: u64,
    /// A picture sent inline decoding (see [`SyncTerm::poll`]).
    decoding: Option<Decoding>,
}

/// An APC's fields, after `SyncTERM:X;`.
struct Args<'a> {
    fields: Vec<&'a str>,
}

impl<'a> Args<'a> {
    /// `NAME=value`, as a number.
    fn num(&self, name: &str) -> Option<i64> {
        self.text(name).and_then(|v| v.trim().parse().ok())
    }

    fn text(&self, name: &str) -> Option<&'a str> {
        self.fields.iter().find_map(|f| f.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
    }

    /// A flag with no value (`FX`).
    fn flag(&self, name: &str) -> bool {
        self.fields.contains(&name)
    }
}

pub(crate) fn decode_b64(data: &str) -> Option<Vec<u8>> {
    if let Ok(bytes) = BASE64.decode(data.as_bytes()) {
        return Some(bytes);
    }
    let data: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    BASE64.decode(data.as_bytes()).or_else(|_| BASE64_NOPAD.decode(data.trim_end_matches('=').as_bytes())).ok()
}

/// Netpbm's header: the magic, then numbers, with `#` comments. Returns
/// the numbers and where the data starts.
fn pnm_header(data: &[u8], count: usize) -> Option<(Vec<usize>, usize)> {
    let mut i = 2;
    let mut nums = Vec::new();
    while nums.len() < count {
        while i < data.len() && (data[i].is_ascii_whitespace() || data[i] == b'#') {
            if data[i] == b'#' {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
        let start = i;
        while i < data.len() && data[i].is_ascii_digit() {
            i += 1;
        }
        nums.push(std::str::from_utf8(&data[start..i]).ok()?.parse().ok()?);
    }
    // One whitespace byte ends the header.
    Some((nums, i + 1))
}

/// The numbers of a plain (text) Netpbm file's data.
fn plain_numbers(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    data.split(|b| b.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| std::str::from_utf8(t).ok()?.parse().ok())
}

/// A PPM picture, raw (P6) or plain (P3).
fn decode_ppm(data: &[u8]) -> Option<Image> {
    let raw = match data.get(..2)? {
        b"P6" => true,
        b"P3" => false,
        _ => return None,
    };
    let (h, start) = pnm_header(data, 3)?;
    let (width, height, max) = (h[0], h[1], h[2]);
    // Two-byte samples (a maximum over 255) are refused, as SyncTERM does.
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || !(1..=255).contains(&max) {
        return None;
    }
    // A PPM's samples are BT.709's: to linear light, then to sRGB.
    let mut table = [0; 256];
    for (v, to) in table.iter_mut().enumerate() {
        *to = bt709_to_srgb(v.min(max) as f64 / max as f64);
    }
    let rgb = |[r, g, b]: [u8; 3]| solid(table[r as usize] << 16 | table[g as usize] << 8 | table[b as usize]);
    let n = width * height;
    let pixels: Vec<u32> = if raw {
        data.get(start..start + n * 3)?.as_chunks().0.iter().map(|&c| rgb(c)).collect()
    } else {
        let samples: Vec<u8> = plain_numbers(data.get(start - 1..)?).take(n * 3).map(|v| v.min(255) as u8).collect();
        samples.as_chunks().0.iter().map(|&c| rgb(c)).collect()
    };
    (pixels.len() == n).then_some(Image { width, height, pixels })
}

/// A BT.709 sample (0 to 1) as an 8-bit sRGB one, as CTerm says a PPM's
/// are to be shown.
fn bt709_to_srgb(v: f64) -> u32 {
    let linear = if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) };
    let srgb = if linear <= 0.003_130_8 { linear * 12.92 } else { 1.055 * linear.powf(1.0 / 2.4) - 0.055 };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u32
}

/// A PBM bitmap, raw (P4) or plain (P1): 1 (black) is set.
fn decode_pbm(data: &[u8]) -> Option<Mask> {
    let raw = match data.get(..2)? {
        b"P4" => true,
        b"P1" => false,
        _ => return None,
    };
    let (h, start) = pnm_header(data, 2)?;
    let (width, height) = (h[0], h[1]);
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return None;
    }
    if raw {
        // Rows are padded to whole bytes.
        let row = width.div_ceil(8);
        let bits = data.get(start..start + row * height)?.to_vec();
        return Some(Mask { width, height, row: row * 8, bits });
    }
    let (mut bits, mut n) = (vec![0; (width * height).div_ceil(8)], 0);
    for b in data.get(start - 1..)?.iter().filter(|b| matches!(b, b'0' | b'1')).take(width * height) {
        bits[n / 8] |= (b - b'0') << (7 - n % 8);
        n += 1;
    }
    (n == width * height).then_some(Mask { width, height, row: width, bits })
}

/// A JPEG XL picture, in sRGB. Its header is read first, and a picture too
/// big for any screen is refused before any of it is decoded; the decoder
/// may take only so much memory.
fn decode_jxl(data: &[u8]) -> Option<Image> {
    use jxl_oxide::{AllocTracker, EnumColourEncoding, InitializeResult, JxlImage, RenderingIntent};
    let mut uninit = JxlImage::builder().alloc_tracker(AllocTracker::with_limit(MAX_JXL_MEMORY)).build_uninit();
    let mut rest = data;
    let mut image = loop {
        let used = uninit.feed_bytes(rest).ok()?;
        rest = &rest[used..];
        match uninit.try_init().ok()? {
            InitializeResult::Initialized(image) => break image,
            InitializeResult::NeedMoreData(more) if used > 0 => uninit = more,
            InitializeResult::NeedMoreData(_) => return None,
        }
    };
    let (width, height) = (image.width() as usize, image.height() as usize);
    let extra = image.image_header().metadata.ec_info.len();
    if width == 0 || height == 0 || width > MAX_JXL_SIDE || height > MAX_JXL_SIDE || extra > MAX_JXL_EXTRA_CHANNELS {
        log::warn!("not drawing a {width}x{height} JPEG XL picture with {extra} extra channels");
        return None;
    }
    while !rest.is_empty() && !image.is_loading_done() {
        let used = image.feed_bytes(rest).ok()?;
        if used == 0 {
            break;
        }
        rest = &rest[used..];
    }
    image.finalize().ok()?;
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let render = image.render_frame(0).ok()?;
    let mut stream = render.stream_no_alpha();
    let (w, h, ch) = (stream.width() as usize, stream.height() as usize, stream.channels() as usize);
    let mut buf = vec![0u8; w * h * ch];
    stream.write_to_buffer(&mut buf);
    let pixels = buf
        .chunks(ch.max(1))
        .map(|c| match *c {
            [r, g, b, ..] => solid((r as u32) << 16 | (g as u32) << 8 | b as u32),
            [v, ..] => solid((v as u32) * 0x010101),
            [] => solid(0),
        })
        .collect();
    Some(Image { width: w, height: h, pixels })
}

impl SyncTerm {
    /// Start on the cache now, as the call is dialed, rather than when the
    /// BBS first asks: what it holds is then known by the time it does.
    /// `wake` is called (on another thread) when there is something for
    /// [`SyncTerm::poll`], once until that is called; without it that is
    /// found at the next poll.
    pub fn open(&mut self, wake: impl Fn() + Send + 'static) {
        self.keeper = Some(Keeper::start(self.cache_dir.clone(), self.max(), Some(Bell::new(wake)), self.at_once));
    }

    /// The call is over: what is not on the disk yet goes there, beside the
    /// window (see [`finish`]).
    pub fn close(&mut self) {
        self.keeper = None;
    }

    /// Letting go of a large picture takes a while: the cache's thread does.
    fn let_go(&mut self, gone: Vec<Ready>) {
        if !gone.is_empty() {
            self.keeper().tell(0, move |_| drop(gone));
        }
    }

    /// Have something of another emulation's done on the cache's thread, after
    /// all that was asked before it. It counts for `bytes` of what may wait.
    pub(crate) fn have_done(&mut self, bytes: usize, what: impl FnOnce() + Send + 'static) {
        self.keeper().tell(bytes, move |_| what());
    }

    /// The same, and what comes of it is to be had (or never is, if it could
    /// not be done): [`Terminal::poll`](crate::Terminal::poll) is due then.
    pub(crate) fn have_found<T: Send + 'static>(&mut self, what: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
        self.keeper().ask(0, move |_| what())
    }

    fn keeper(&mut self) -> &mut Keeper {
        let (dir, max, at_once) = (&self.cache_dir, self.max(), self.at_once);
        let keeper = self.keeper.get_or_insert_with(|| Keeper::start(dir.clone(), max, None, at_once));
        keeper.go_on();
        keeper
    }

    /// Handle an APC string (without `ESC _` and `ESC \`), which may be taken
    /// whole. Replies go in `replies`. Returns false if it isn't SyncTERM's.
    pub fn apc(&mut self, data: &mut Vec<u8>, screen: &mut Screen, replies: &mut Vec<u8>) -> bool {
        let is = |kinds: &[&[u8]]| kinds.iter().any(|k| data.starts_with(k));
        if is(&FILES) {
            // (What was drawn with it before is not what it is now.)
            if let Some(name) = data.split(|&b| b == b';').nth(2).and_then(|n| std::str::from_utf8(n).ok()) {
                let gone = self.kept.forget(name);
                self.let_go(gone);
            }
            let file = std::mem::take(data);
            self.keeper().tell(file.len(), move |cache| cache.take_in(&file));
            return true;
        }
        if is(&SOUNDS) {
            // (Nobody hears a file that is looked at.)
            if self.at_once {
                return true;
            }
            let sound = std::mem::take(data);
            let slot = audio::slot_of(&sound);
            if self.dropping {
                self.lost.extend(slot);
                return true;
            }
            let made = self.keeper().ask(sound.len(), move |cache| cache.sound(&sound));
            self.wait_for_sound(Later::Sound(made, slot));
            self.catch_up(Instant::now());
            return true;
        }
        self.run(data, screen, replies, false)
    }

    /// The rest of the APCs. `read`: the cached files it needs have been
    /// asked for already, and are here if they are there at all.
    fn run(&mut self, data: &mut Vec<u8>, screen: &mut Screen, replies: &mut Vec<u8>, read: bool) -> bool {
        let Ok(text) = std::str::from_utf8(data) else { return false };
        let Some(rest) = text.strip_prefix("SyncTERM:") else { return false };
        let mut fields: Vec<&str> = rest.split(';').collect();
        let kind = fields.remove(0);
        let verb = if fields.is_empty() { "" } else { fields.remove(0) };
        let files: Vec<File> = files_of(kind, verb, &fields).map(|(kind, name)| (kind, name.to_string())).collect();
        if !read && files.iter().any(|file| !self.kept.has(file)) {
            // (All it needs: making room for one may have another go.)
            use std::io::ErrorKind::{IsADirectory, NotADirectory, NotFound};
            let read = |cache: &mut cache::Cache, file: File| match cache.read(&file.1) {
                Ok(bytes) => Some((file.0.ready(bytes), file)),
                Err(e) if matches!(e.kind(), NotFound | IsADirectory | NotADirectory) => Some((None, file)),
                Err(e) => {
                    log::warn!("cache: {}: {e}", file.1);
                    None
                }
            };
            let files =
                self.keeper().ask(0, move |cache| files.into_iter().filter_map(|file| read(cache, file)).collect());
            self.wanted = Some((files, std::mem::take(data)));
            self.poll(Instant::now(), screen);
            return true;
        }
        match (kind, verb) {
            ("C", "L") => {
                let pattern = fields.first().copied().unwrap_or("*").to_string();
                let gone = self.kept.look_again();
                self.let_go(gone);
                let list = self.keeper().ask(0, move |cache| cache.list(&pattern));
                // (Not taken in: it is told at once that nothing is here.)
                match list.try_recv() {
                    Err(TryRecvError::Disconnected) => replies.extend([LIST, LIST_END].concat()),
                    Ok(list) => replies.extend(list),
                    Err(TryRecvError::Empty) => self.places.push_back((replies.len(), list)),
                }
            }
            (
                "C",
                "DrawPPM" | "DrawPPMBlob" | "DrawJXL" | "DrawJXLBlob" | "LoadPPM" | "LoadPPMBlob" | "LoadJXL"
                | "LoadJXLBlob" | "LoadPBM" | "LoadPBMBlob",
            ) => {
                let Some((&last, opts)) = fields.split_last() else { return true };
                let kind = kind_of(verb);
                let then = if verb.starts_with("Draw") {
                    Then::Draw(opts.iter().map(|o| o.to_string()).collect())
                } else if kind == Kind::Mask {
                    Then::Mask
                } else {
                    Then::Load(Args { fields: opts.to_vec() }.num("B").unwrap_or(0).clamp(0, 1) as usize)
                };
                if !verb.ends_with("Blob") {
                    let ready = self.kept.get(kind, last);
                    self.done(ready, then, screen);
                } else if kind != Kind::Jxl && last.len() <= AT_ONCE {
                    self.done(decode_b64(last).and_then(|b| kind.ready(b)), then, screen);
                } else {
                    let from = data.len() - last.len();
                    self.decode_later(std::mem::take(data), from, kind, then, screen);
                }
            }
            // A cached font into a font slot.
            ("C", "SetFont") => {
                let (Some(slot), Some(name)) = (fields.first(), fields.get(1)) else { return true };
                if let (Ok(slot), Some(Ready::Font(data))) =
                    (slot.trim().parse::<u8>(), self.kept.get(Kind::Font, name))
                    && !screen.look.load_font(slot, &data)
                {
                    log::debug!("not loading {name} ({} bytes) into font slot {slot}", data.len());
                }
            }
            ("P", "Copy") => {
                let args = Args { fields };
                let b = args.num("B").unwrap_or(0).clamp(0, 1) as usize;
                self.buffers[b] = Some(Arc::new(copy(screen, &args)));
            }
            ("P", "Paste") => {
                let args = Args { fields };
                let b = args.num("B").unwrap_or(0).clamp(0, 1) as usize;
                if let Some(img) = self.buffers[b].clone() {
                    self.draw(&img, &args, screen);
                }
            }
            // JPEG XL is always there.
            ("Q", "JXL") => replies.extend_from_slice(b"\x1b[=1;1-n"),
            // C;Append is here (feature 9001 of CTerm's feature query: far
            // from CTerm's own numbers, as 102 is its MIDI and 103 its
            // modules; BadTerm 0.4.15 to 1.2.1 said 102). A terminal without
            // it says nothing, so a BBS asks just before a query that is
            // always answered.
            ("Q", "CacheAppend") => replies.extend_from_slice(b"\x1b[=7;9001;1n"),
            ("A", _) => {
                // In its turn, after a sound that is still being read. (The
                // terminal's own channels play none of the BBS's sounds.)
                let own = Args { fields: fields.clone() }.num("C").is_some_and(|c| c < FIRST_APC_CHANNEL as i64);
                let said = [&[verb], &fields[..]].concat();
                if self.later.is_empty() || own {
                    if let Some(until) = self.audio.apc(&said, &mut self.audio_ops) {
                        self.hold = Some(until.min(Instant::now() + LONGEST_WAIT));
                    }
                } else if self.dropping {
                    self.lost.extend(audio::slot_of(data));
                } else {
                    self.wait_for_sound(Later::Said(said.join(";")));
                    if verb == "Wait" {
                        self.hold = Some(Instant::now());
                    }
                }
            }
            // Sound files: some formats (see audio::format_supported).
            ("Q", "libsndfile") => replies.extend_from_slice(b"\x1b[=7;100;1n"),
            ("Q", "libsndfileFormat") => {
                let id = |i: usize| crate::audio::parse_id(fields.get(i).copied().unwrap_or("0"));
                let (pm, ps) = (id(0), id(1));
                let ok = crate::audio::format_supported(pm, ps) as u8;
                replies.extend_from_slice(format!("\x1b[=7;101;{pm};{ps};{ok}n").as_bytes());
            }
            _ => log::debug!("unhandled SyncTERM APC {kind};{verb}"),
        }
        true
    }

    /// Work out a picture sent inline (an APC, its base64 `from` there on) on a
    /// thread of its own, holding the text after it until it is done (see
    /// [`SyncTerm::poll`]): a JPEG XL frame can take 50 ms or more, and the
    /// window goes on answering meanwhile. Where there are no threads (the
    /// web), here and now.
    fn decode_later(&mut self, apc: Vec<u8>, from: usize, kind: Kind, then: Then, screen: &mut Screen) {
        let ready = move || kind.ready(decode_b64(std::str::from_utf8(&apc[from..]).ok()?)?);
        if self.at_once || cfg!(target_family = "wasm") {
            return self.done(ready(), then, screen);
        }
        let (tx, picture) = channel();
        let bell = self.keeper.as_ref().and_then(Keeper::bell);
        let decoder = move || {
            // (A picture that is more than the decoder can take is none.)
            let ready = std::panic::catch_unwind(std::panic::AssertUnwindSafe(ready)).ok().flatten();
            let _ = tx.send(ready);
            bell.inspect(|b| b.ring());
        };
        match std::thread::Builder::new().name("picture".into()).spawn(decoder) {
            Ok(_) => {
                self.decoding = Some(Decoding { picture, then });
                self.hold = Some(Instant::now());
            }
            Err(e) => log::warn!("not drawing a picture: {e}"),
        }
    }

    /// A picture that is ready drawn, or kept in a buffer.
    fn done(&mut self, ready: Option<Ready>, then: Then, screen: &mut Screen) {
        match then {
            Then::Draw(opts) => {
                if let Some(img) = ready.and_then(Ready::picture) {
                    self.draw(&img, &Args { fields: opts.iter().map(String::as_str).collect() }, screen);
                }
            }
            Then::Load(b) => self.buffers[b] = ready.and_then(Ready::picture),
            Then::Mask => self.mask = ready.and_then(Ready::mask),
        }
    }

    /// Take up what has come of what was asked: a file to draw with, a sound
    /// for its slot and what was said after it, a picture decoded.
    /// Text that has to wait for one goes on waiting, a little at a time
    /// (`hold`), until it is there.
    pub fn poll(&mut self, now: Instant, screen: &mut Screen) {
        if let Some(keeper) = &self.keeper {
            keeper.looked();
        }
        self.catch_up(now);
        if let Some((files, _)) = &self.wanted {
            match files.try_recv() {
                Err(TryRecvError::Empty) => {}
                found => {
                    let gone = self.kept.add(found.unwrap_or_default());
                    self.let_go(gone);
                    if let Some((_, mut apc)) = self.wanted.take() {
                        self.hold = self.hold.map(|_| now);
                        self.run(&mut apc, screen, &mut Vec::new(), true);
                    }
                }
            }
        }
        if let Some(d) = &self.decoding {
            match d.picture.try_recv() {
                Err(TryRecvError::Empty) => {}
                // (Or the decoder gave up without a word.)
                picture => {
                    if let Some(d) = self.decoding.take() {
                        self.hold = Some(now);
                        self.done(picture.ok().flatten(), d.then, screen);
                    }
                }
            }
        }
        let wait = matches!(self.later.back(), Some(Later::Said(s)) if s.starts_with("Wait"));
        if wait || self.wanted.is_some() || self.decoding.is_some() {
            self.hold = Some(now + LOOK);
        }
    }

    /// All that was asked is answered (what is ready of the replies is
    /// returned), and what came is on the disk.
    #[cfg(test)]
    pub(crate) fn settle(&mut self, screen: &mut Screen, replies: &mut Vec<u8>) -> Vec<u8> {
        self.keeper().ask(0, |cache| cache.write_all()).recv().expect("the cache's thread is there");
        while self.sound_to_come() || self.wanted.is_some() {
            self.poll(Instant::now(), screen);
        }
        self.sendable(replies)
    }

    /// Whether something the BBS said about sound has yet to be done.
    pub fn sound_to_come(&self) -> bool {
        !self.later.is_empty()
    }

    /// `what` was said, and waits its turn.
    fn wait_for_sound(&mut self, what: Later) {
        self.said += what.weight();
        self.dropping = self.said > SAID;
        self.later.push_back(what);
    }

    /// Do what waited for a sound, as far as the sounds are there.
    fn catch_up(&mut self, now: Instant) {
        while let Some(first) = self.later.pop_front() {
            self.said -= first.weight();
            match first {
                Later::Sound(made, slot) => {
                    let before = match made.try_recv() {
                        Err(TryRecvError::Empty) => {
                            let first = Later::Sound(made, slot);
                            self.said += first.weight();
                            return self.later.push_front(first);
                        }
                        Ok(Some((slot, sound))) => self.audio.fill(slot, sound),
                        // (No such file, or no sound: the slot stays as it is.)
                        Ok(None) => None,
                        // It was not taken in, or went wrong.
                        Err(TryRecvError::Disconnected) => slot.and_then(|slot| self.audio.empty(slot)),
                    };
                    // Letting go of minutes of sound takes a while too.
                    if let Some(before) = before {
                        self.keeper().tell(0, move |_| drop(before));
                    }
                }
                Later::Said(said) => {
                    let fields: Vec<&str> = said.split(';').collect();
                    let until = self.audio.apc(&fields, &mut self.audio_ops);
                    if fields[0] == "Wait" {
                        self.hold = Some(until.map_or(now, |t| t.min(now + LONGEST_WAIT)));
                    }
                }
                Later::Report(of, reply) => {
                    let _ = reply.send(self.audio.report(of).into_bytes());
                }
            }
        }
        self.dropping = false;
        for slot in std::mem::take(&mut self.lost) {
            self.audio.empty(slot);
        }
    }

    /// The audio state report (see [`Audio::report`]), in its place among
    /// `replies`.
    pub fn report(&mut self, of: Option<usize>, replies: &mut Vec<u8>) {
        // (Too much waits: it is told how things are now.)
        if self.later.is_empty() || self.dropping {
            return replies.extend_from_slice(self.audio.report(of).as_bytes());
        }
        let (tx, rx) = channel();
        self.wait_for_sound(Later::Report(of, tx));
        self.places.push_back((replies.len(), rx));
    }

    /// What of `replies` can go to the BBS: all of it, up to the first that is
    /// still being worked out. The BBS gets its replies in the order it
    /// asked, and the screen does not wait for them.
    pub fn sendable(&mut self, replies: &mut Vec<u8>) -> Vec<u8> {
        if self.places.is_empty() {
            return std::mem::take(replies);
        }
        let (mut out, mut from) = (Vec::new(), 0);
        while let Some((at, answer)) = self.places.front() {
            let answer = match answer.try_recv() {
                Err(TryRecvError::Empty) => break,
                Ok(answer) => answer,
                // (It could not be done: nothing is here.)
                Err(TryRecvError::Disconnected) => [LIST, LIST_END].concat(),
            };
            out.extend_from_slice(&replies[from..*at]);
            out.extend_from_slice(&answer);
            from = *at;
            self.places.pop_front();
        }
        let to = self.places.front().map_or(replies.len(), |p| p.0);
        out.extend_from_slice(&replies[from..to]);
        replies.drain(..to);
        self.places.iter_mut().for_each(|p| p.0 -= to);
        out
    }

    fn max(&self) -> u64 {
        if self.limit == 0 { MAX_CACHE } else { self.limit }
    }

    /// Draw `img` as DrawPPM's options say.
    fn draw(&mut self, img: &Image, args: &Args, screen: &mut Screen) {
        let num = |n: &str, d: i64| args.num(n).unwrap_or(d);
        let sx = num("SX", 0).clamp(0, img.width as i64) as usize;
        let sy = num("SY", 0).clamp(0, img.height as i64) as usize;
        // A size of 0 (or none) is the rest of the picture, as in SyncTERM.
        let rest = |n: &str, have: usize| match num(n, 0) {
            0 => have,
            v => v.clamp(0, have as i64) as usize,
        };
        let (sw, sh) = (rest("SW", img.width - sx), rest("SH", img.height - sy));
        // A zoom of 0 draws nothing; any other is taken (the screen clips).
        let (zx, zy) = (num("ZX", 1), num("ZY", 1));
        if zx <= 0 || zy <= 0 {
            return;
        }
        let (zx, zy) = (zx.min(MAX_ZOOM) as usize, zy.min(MAX_ZOOM) as usize);
        let (fx, fy) = (args.flag("FX"), args.flag("FY"));
        let place = |n: &str| num(n, 0).clamp(i32::MIN.into(), i32::MAX.into()) as isize;
        let (dx, dy) = (place("DX"), place("DY"));
        let (mx, my) = (num("MX", 0).max(0) as usize, num("MY", 0).max(0) as usize);
        // A mask asked for and not to be had draws nothing, as in SyncTERM.
        let mask = if args.flag("MBUF") {
            self.mask.clone()
        } else if let Some(file) = args.text("MFILE") {
            match self.kept.get(Kind::Mask, file).and_then(Ready::mask) {
                Some(m) if m.width >= sw && m.height >= sh => Some(m),
                _ => return log::debug!("not drawing a picture: its mask {file:?} is missing or small"),
            }
        } else if let Some(bits) = args.text("MASK") {
            // Its size is the part drawn's, unless given.
            let size = |n: &str, d: usize| match num(n, 0) {
                v @ 1.. => (v as usize).min(MAX_SIDE),
                _ => d,
            };
            let (w, h) = (size("MW", sw), size("MH", sh));
            match decode_b64(bits) {
                Some(bits) if bits.len() * 8 >= (w * h).max(sw * sh) => {
                    Some(Arc::new(Mask { width: w, height: h, row: w, bits }))
                }
                _ => return log::debug!("not drawing a picture: its mask is short"),
            }
        } else {
            None
        };
        if sw == 0 || sh == 0 {
            return;
        }
        // Which of the picture's columns and rows each of the screen's shows,
        // from the first that does.
        let (across, down) = screen.size_px();
        let shown = |at: isize, n: usize, zoom: usize, flip: bool, all: usize| -> (isize, Vec<usize>) {
            let (from, to) = (at.max(0), (at + (n * zoom) as isize).min(all as isize));
            let of = |x| (x - at) as usize / zoom;
            (from, (from..to).map(|x| if flip { n - 1 - of(x) } else { of(x) }).collect())
        };
        let (left, columns) = shown(dx, sw, zx, fx, across);
        let (top, rows) = shown(dy, sh, zy, fy, down);
        screen.draw_pixels((dx, dy, sw * zx, sh * zy), |x, y, to| {
            let (columns, j) = (&columns[(x - left) as usize..], rows[(y - top) as usize]);
            let row = &img.pixels[(sy + j) * img.width + sx..][..sw];
            if zx == 1 && !fx && mask.is_none() {
                return draw_over(to, &row[columns[0]..]);
            }
            let mut any = false;
            for (to, &i) in to.iter_mut().zip(columns) {
                if row[i] != 0 && mask.as_ref().is_none_or(|m| m.get(mx + i, my + j)) {
                    (*to, any) = (row[i], true);
                }
            }
            any
        });
    }
}

/// The cached files an APC (`kind;verb;fields`) draws with.
fn files_of<'a>(kind: &str, verb: &str, fields: &[&'a str]) -> impl Iterator<Item = (Kind, &'a str)> + use<'a> {
    let file = match (kind, verb) {
        ("C", "DrawJXL" | "LoadJXL" | "DrawPPM" | "LoadPPM" | "LoadPBM") => fields.last().map(|n| (kind_of(verb), *n)),
        ("C", "SetFont") => fields.get(1).map(|n| (Kind::Font, *n)),
        _ => None,
    };
    let draws = kind == "C" && verb.starts_with("Draw") || (kind, verb) == ("P", "Paste");
    let mask = Args { fields: fields.to_vec() }.text("MFILE").filter(|_| draws);
    file.into_iter().chain(mask.map(|n| (Kind::Mask, n)))
}

/// What a picture is, by the verb that draws or loads it.
fn kind_of(verb: &str) -> Kind {
    match verb.trim_end_matches("Blob") {
        "LoadPBM" => Kind::Mask,
        "DrawJXL" | "LoadJXL" => Kind::Jxl,
        _ => Kind::Ppm,
    }
}

/// Wait until the calls that are over have their last files on the disk, but
/// no longer than `most`: before the program ends.
pub fn finish(most: Duration) {
    cache::wait_for_ended(None, most, &false.into());
}

/// `P;Copy`: the screen's pixels in a rectangle.
fn copy(screen: &Screen, args: &Args) -> Image {
    let (w, h) = screen.size_px();
    let x = args.num("X").unwrap_or(0).clamp(0, w as i64) as usize;
    let y = args.num("Y").unwrap_or(0).clamp(0, h as i64) as usize;
    let cw = args.num("W").unwrap_or((w - x) as i64).clamp(0, (w - x) as i64) as usize;
    let ch = args.num("H").unwrap_or((h - y) as i64).clamp(0, (h - y) as i64) as usize;
    let mut pixels = Vec::with_capacity(cw * ch);
    for yy in y..y + ch {
        for xx in x..x + cw {
            pixels.push(solid(screen.pixel_at(xx, yy)));
        }
    }
    Image { width: cw, height: ch, pixels }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    thread_local! {
        /// How many files this thread got ready.
        pub(super) static READY_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Handled, and all that came of it done.
    pub(super) fn apc(st: &mut SyncTerm, screen: &mut Screen, s: &str) -> Vec<u8> {
        let mut replies = Vec::new();
        assert!(st.apc(&mut s.as_bytes().to_vec(), screen, &mut replies));
        st.settle(screen, &mut replies)
    }

    /// A 2x2 PPM: red, green / blue, white.
    const PPM: &[u8] = b"P6\n# a comment\n2 2\n255\n\xff\x00\x00\x00\xff\x00\x00\x00\xff\xff\xff\xff";

    #[test]
    fn pictures_decode() {
        let img = decode_ppm(PPM).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.pixels, [solid(0xFF0000), solid(0x00FF00), solid(0x0000FF), solid(0xFFFFFF)]);
        let plain = decode_ppm(b"P3 2 1 15  15 0 0  0 0 15").unwrap();
        assert_eq!(plain.pixels, [solid(0xFF0000), solid(0x0000FF)]);
        let m = decode_pbm(b"P4\n10 2\n\xc0\x40\x00\x00").unwrap();
        assert_eq!((m.width, m.height), (10, 2));
        assert!(m.get(0, 0) && m.get(1, 0) && !m.get(2, 0) && m.get(9, 0) && !m.get(0, 1));
        let m = decode_pbm(b"P1 3 1 1 0 1").unwrap();
        assert_eq!(
            [m.get(0, 0), m.get(1, 0), m.get(2, 0), m.get(3, 0), m.get(0, 1)],
            [true, false, true, false, false]
        );
        assert!(decode_pbm(b"P1 3 1 1 0").is_none() && decode_ppm(b"P3 2 1 15 15 0 0 0 0").is_none());
        assert!(decode_ppm(b"P6 99999 1 255 x").is_none());
    }

    /// What is kept of the files drawn with stays within its bounds, the names
    /// of files that are not there too, and what goes was used longest ago.
    #[test]
    fn what_is_drawn_with_is_kept_within_bounds() {
        let mut kept = Kept::default();
        let third = || Some(Ready::Font(Arc::new(vec![7; KEPT / 3])));
        let named = |n: &str| (Kind::Font, n.to_string());
        let file = |n: &str| (third(), named(n));
        assert!(kept.add(vec![file("a"), file("b")]).is_empty());
        assert!(kept.get(Kind::Font, "a").is_some() && kept.get(Kind::Font, "none").is_none());
        assert!(!kept.has(&(Kind::Mask, "a".into())), "it is no mask yet");
        assert_eq!(kept.add(vec![file("c")]).len(), 1);
        assert!(kept.has(&named("a")) && !kept.has(&named("b")) && kept.has(&named("c")));
        // What an APC needs is all there, however large.
        assert_eq!(kept.add(vec![file("d"), file("e"), file("f"), file("g")]).len(), 2);
        assert!(["d", "e", "f", "g"].iter().all(|n| kept.get(Kind::Font, n).is_some()));
        for i in 0..KEPT / 1000 {
            kept.add(vec![(None, named(&i.to_string()))]);
        }
        assert_eq!((kept.bytes, kept.files.len(), kept.order.len()), (KEPT, KEPT / 1024, KEPT / 1024));
        assert!(!kept.has(&named("g")) && kept.has(&named(&(KEPT / 1000 - 1).to_string())));
        kept.add(vec![file("Here"), (None, named("there"))]);
        kept.forget("hERE");
        assert!(!kept.has(&named("Here")) && kept.has(&named("there")));
        kept.add(vec![file("Here")]);
        kept.look_again();
        assert_eq!((kept.files.len(), kept.order.len(), kept.bytes), (0, 0, 0));
    }

    #[test]
    fn cache_draw_zoom_flip_and_mask() {
        let dir = std::env::temp_dir().join(format!("badterm-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = SyncTerm { cache_dir: Some(dir.clone()), ..Default::default() };
        let mut s = Screen::new(80, 25, 0);
        let b64 = BASE64.encode(PPM);
        apc(&mut st, &mut s, &format!("SyncTERM:C;S;pic.ppm;{b64}"));
        // Bad names aren't stored.
        apc(&mut st, &mut s, &format!("SyncTERM:C;S;../evil;{b64}"));
        let list = String::from_utf8(apc(&mut st, &mut s, "SyncTERM:C;L;*.ppm")).unwrap();
        assert_eq!(list, format!("\x1b_SyncTERM:C;L\npic.ppm\t{:x}\n\x1b\\", md5::compute(PPM)));
        assert!(!dir.parent().unwrap().join("evil").exists());

        // Zoomed 2x at (10, 20), flipped across: green, red / white, blue.
        apc(&mut st, &mut s, "SyncTERM:C;DrawPPM;DX=10;DY=20;ZX=2;ZY=2;FX;pic.ppm");
        assert_eq!(s.pixel_at(10, 20), 0x00FF00);
        assert_eq!(s.pixel_at(11, 21), 0x00FF00);
        assert_eq!(s.pixel_at(12, 20), 0xFF0000);
        assert_eq!(s.pixel_at(10, 22), 0xFFFFFF);
        assert_eq!(s.pixel_at(14, 20), 0, "the background beyond");

        // Inline, off the top left edge, through a mask: only (1,1) shows.
        let mask = BASE64.encode(&[0b0001_0000]);
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;DX=-1;DY=-1;MW=2;MH=2;MASK={mask};{b64}"));
        assert_eq!(s.pixel_at(0, 0), 0xFFFFFF);
        assert_eq!(s.pixel_at(1, 0), 0);

        // Copy a piece of the screen and paste it elsewhere.
        apc(&mut st, &mut s, "SyncTERM:P;Copy;B=1;X=10;Y=20;W=4;H=4");
        apc(&mut st, &mut s, "SyncTERM:P;Paste;B=1;DX=100;DY=100");
        assert_eq!(s.pixel_at(100, 100), 0x00FF00);
        assert_eq!(s.pixel_at(103, 103), 0x0000FF);

        // Text written over a cell replaces its pixels.
        s.move_to(1, 1);
        s.put(b'x');
        assert_eq!(s.pixel_at(10, 20), 0);

        assert_eq!(apc(&mut st, &mut s, "SyncTERM:Q;JXL"), b"\x1b[=1;1-n");
        // A cached font into a font slot.
        apc(&mut st, &mut s, &format!("SyncTERM:C;S;my.fnt;{}", BASE64.encode(&[0x3Cu8; 2048])));
        apc(&mut st, &mut s, "SyncTERM:C;SetFont;50;my.fnt");
        assert_eq!(s.look.loaded_font(50).map(|f| f.height), Some(8));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `C;Append`: a file in pieces appears only with its last byte; a
    /// piece out of order drops what was kept; `C;L` never lists the pieces.
    #[test]
    fn cache_in_pieces() {
        let dir = std::env::temp_dir().join(format!("badterm-append-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = SyncTerm { cache_dir: Some(dir.clone()), ..Default::default() };
        let mut s = Screen::new(80, 25, 0);
        let file: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        let piece = |off: usize, end: usize| {
            format!("SyncTERM:C;Append;song.opus;{off};1000;{}", BASE64.encode(&file[off..end]))
        };
        apc(&mut st, &mut s, &piece(0, 300));
        apc(&mut st, &mut s, &piece(300, 600));
        assert!(!dir.join("song.opus").exists(), "no half a file in the cache");
        assert_eq!(apc(&mut st, &mut s, "SyncTERM:C;L;*"), b"\x1b_SyncTERM:C;L\n\x1b\\", "the pieces are not listed");
        apc(&mut st, &mut s, &piece(600, 1000));
        assert_eq!(std::fs::read(dir.join("song.opus")).unwrap(), file);
        assert!(!dir.join(".staging").join("song.opus").exists(), "moved, not copied");
        let list = String::from_utf8(apc(&mut st, &mut s, "SyncTERM:C;L;*")).unwrap();
        assert_eq!(list, format!("\x1b_SyncTERM:C;L\nsong.opus\t{:x}\n\x1b\\", md5::compute(&file)));

        // A piece that skips ahead drops what was kept, and offset 0 starts again.
        let piece2 =
            |off: usize, end: usize| format!("SyncTERM:C;Append;b.opus;{off};1000;{}", BASE64.encode(&file[off..end]));
        apc(&mut st, &mut s, &piece2(0, 300));
        apc(&mut st, &mut s, &piece2(600, 1000));
        assert!(!dir.join("b.opus").exists() && !dir.join(".staging").join("b.opus").exists());
        apc(&mut st, &mut s, &piece2(300, 600));
        assert!(!dir.join(".staging").join("b.opus").exists(), "nothing kept to follow");
        apc(&mut st, &mut s, &piece2(0, 500));
        apc(&mut st, &mut s, &piece2(0, 500));
        apc(&mut st, &mut s, &piece2(500, 1000));
        assert_eq!(std::fs::read(dir.join("b.opus")).unwrap(), file, "a restart at 0 starts over");

        // More than the total, a bad name, bad data: nothing.
        apc(&mut st, &mut s, &format!("SyncTERM:C;Append;c.opus;0;10;{}", BASE64.encode(&file[..20])));
        apc(&mut st, &mut s, &format!("SyncTERM:C;Append;../evil;0;3;{}", BASE64.encode(b"abc")));
        apc(&mut st, &mut s, &format!("SyncTERM:C;Append;.staging;0;3;{}", BASE64.encode(b"abc")));
        apc(&mut st, &mut s, "SyncTERM:C;Append;d.opus;0;3;!!!");
        assert!(!dir.join("c.opus").exists() && !dir.join("d.opus").exists());
        assert!(!dir.parent().unwrap().join("evil").exists());
        // A file of one piece, and an empty one.
        apc(&mut st, &mut s, &format!("SyncTERM:C;Append;one.wav;0;3;{}", BASE64.encode(b"abc")));
        assert_eq!(std::fs::read(dir.join("one.wav")).unwrap(), b"abc");
        // Asked, it says it takes pieces.
        assert_eq!(apc(&mut st, &mut s, "SyncTERM:Q;CacheAppend"), b"\x1b[=7;9001;1n");
        // A finished file plays from the cache.
        let mut s2 = Screen::new(80, 25, 0);
        apc(&mut st, &mut s2, "SyncTERM:A;Load;S=1;song.opus");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A WAV file of `n` frames of silence, mono, 8 kHz.
    pub(super) fn wav(n: usize) -> Vec<u8> {
        let mut f = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data".to_vec();
        f.extend_from_slice(&((n * 2) as u32).to_le_bytes());
        f.resize(f.len() + n * 2, 0);
        f
    }

    /// A cache of a test's own: no other's, whatever they are called (they run
    /// side by side, and one that is over takes its folder away).
    pub(super) fn scratch(name: &str) -> (PathBuf, SyncTerm) {
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let nth = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("badterm-cache-{name}-{}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = SyncTerm { cache_dir: Some(dir.clone()), ..Default::default() };
        (dir, st)
    }

    pub(super) fn store(st: &mut SyncTerm, s: &mut Screen, name: &str, bytes: &[u8]) {
        apc(st, s, &format!("SyncTERM:C;S;{name};{}", BASE64.encode(bytes)));
    }

    /// A door's sounds, in its own folders, as Synchronet's doors keep them:
    /// stored, listed by their own names, and played.
    #[test]
    fn names_with_folders() {
        let (dir, mut st) = scratch("folders");
        let mut s = Screen::new(80, 25, 0);
        let sound = wav(800);
        store(&mut st, &mut s, "door/sfx/3", &sound);
        store(&mut st, &mut s, "door/music/intro.wav", &sound);
        store(&mut st, &mut s, "top.wav", &sound);
        assert!(dir.join("door/sfx/3").is_file());
        let sum = format!("{:x}", md5::compute(&sound));
        let list = |st: &mut SyncTerm, s: &mut Screen, p: &str| {
            String::from_utf8(apc(st, s, &format!("SyncTERM:C;L;{p}"))).unwrap()
        };
        assert_eq!(list(&mut st, &mut s, "door/sfx/*"), format!("\x1b_SyncTERM:C;L\n3\t{sum}\n\x1b\\"));
        assert_eq!(
            list(&mut st, &mut s, "*"),
            format!("\x1b_SyncTERM:C;L\ntop.wav\t{sum}\n\x1b\\"),
            "a star stays in its folder"
        );
        apc(&mut st, &mut s, "SyncTERM:A;Load;S=1;door/sfx/3");
        apc(&mut st, &mut s, "SyncTERM:A;Queue;S=1;C=2");
        assert!(matches!(st.audio_ops[..], [crate::audio::AudioOp::Queue { channel: 2, .. }]), "the sound plays");
        // Its sum is kept, and taken again when the file changes.
        assert!(std::fs::read_to_string(dir.join(".sums")).unwrap().contains(&sum));
        std::thread::sleep(std::time::Duration::from_millis(20));
        let other = wav(801);
        store(&mut st, &mut s, "door/sfx/3", &other);
        assert!(list(&mut st, &mut s, "door/sfx/3").contains(&format!("{:x}", md5::compute(&other))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn masks_zoom_and_ppm_colors_as_syncterm_has_them() {
        let dir = std::env::temp_dir().join(format!("badterm-mask-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = SyncTerm { cache_dir: Some(dir.clone()), ..Default::default() };
        let mut s = Screen::new(80, 25, 0);
        let red = BASE64.encode(b"P6 1 1 255 \xff\x00\x00");
        // A mask that is missing or short draws nothing, not the whole.
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;ZX=10;ZY=10;MFILE=nothere.pbm;{red}"));
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;ZX=10;ZY=10;MASK=;{red}"));
        assert_eq!(s.pixel_at(1, 1), 0);
        // A mask without its size is the size of the part drawn.
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;DX=20;MASK={};{red}", BASE64.encode(&[0x80])));
        assert_eq!(s.pixel_at(20, 0), 0xFF0000);
        // A 1x1 picture zoomed to fill 640x400, the cheap filled box; zoom 0
        // draws nothing.
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;ZX=640;ZY=400;{red}"));
        assert_eq!((s.pixel_at(639, 399), s.pixel_at(320, 200)), (0xFF0000, 0xFF0000));
        let mut s = Screen::new(80, 25, 0);
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;ZX=0;{red}"));
        apc(&mut st, &mut s, &format!("SyncTERM:C;DrawPPMBlob;DX=9223372036854775807;{red}"));
        assert_eq!(s.pixel_at(0, 0), 0);
        // A PPM's grey is BT.709's: 128 shows as about 140 in sRGB. Two-
        // byte samples are refused.
        let grey = decode_ppm(b"P6 1 1 255 \x80\x80\x80").unwrap();
        assert_eq!(grey.pixels[0], solid(0x8C8C8C));
        assert!(decode_ppm(b"P6 1 1 65535 \x80\x00\x80\x00\x80\x00").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jxl_pictures_and_their_limits() {
        // Made with libjxl 0.11 (through ffmpeg): 4x2 green.
        let img = decode_jxl(include_bytes!("../tests/data/green4x2.jxl")).expect("decodes");
        assert_eq!((img.width, img.height), (4, 2));
        // Coded lossily, so near enough.
        let near = |p: u32, rgb: u32| {
            p.to_be_bytes()[1..].iter().zip(&rgb.to_be_bytes()[1..]).all(|(a, b)| a.abs_diff(*b) < 8)
        };
        assert!(near(img.pixels[0], 0x00FF00), "{:08X}", img.pixels[0]);
        // 2,185 bytes of plain red at 4096x4096, half a gigabyte to decode:
        // refused at its header, at once.
        let start = std::time::Instant::now();
        assert!(decode_jxl(include_bytes!("../tests/data/red4096.jxl")).is_none());
        assert!(start.elapsed() < std::time::Duration::from_millis(500), "{:?}", start.elapsed());
        // 2048 square is the most there is a screen for.
        let img = decode_jxl(include_bytes!("../tests/data/red2048.jxl")).expect("decodes");
        assert_eq!((img.width, img.height), (2048, 2048));
        assert!(near(img.pixels[2048 * 2048 - 1], 0xFF0000));
    }

    /// A JPEG XL file: `BADTERM_JXL=pic.jxl cargo test -p badterm-core jxl -- --ignored`
    #[test]
    #[ignore]
    fn jxl_decodes() {
        let data = std::fs::read(std::env::var("BADTERM_JXL").expect("set BADTERM_JXL")).unwrap();
        let img = decode_jxl(&data).expect("decodes");
        eprintln!("{}x{}", img.width, img.height);
        assert!(img.pixels.iter().any(|&p| p != solid(0)));
    }
}
