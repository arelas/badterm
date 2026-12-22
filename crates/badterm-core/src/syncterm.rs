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

use std::path::{Path, PathBuf};

use data_encoding::{BASE64, BASE64_NOPAD};

use crate::screen::Screen;
use crate::sixel::{Image, solid};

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
/// Where `C;Append` keeps a file until its last piece: a folder in the
/// BBS's cache that the BBS can neither list nor name (a cache name never
/// starts with a dot).
const STAGING: &str = ".staging";
/// A staged file nobody finished is swept after this long.
const STAGING_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Which pixels to draw: a bitmap, set where the source shows.
#[derive(Clone, Debug, Default)]
struct Mask {
    width: usize,
    height: usize,
    bits: Vec<bool>,
}

impl Mask {
    fn get(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.height && self.bits[y * self.width + x]
    }
}

/// A JPEG XL picture being decoded on a thread of its own, and what is
/// done with it once it is.
struct Decoding {
    picture: std::sync::mpsc::Receiver<Option<Image>>,
    then: Then,
}

enum Then {
    /// Draw it, with these options (`DX=10`, `FX`...).
    Draw(Vec<String>),
    /// Keep it in pixel buffer 0 or 1.
    Load(usize),
}

#[derive(Default)]
pub struct SyncTerm {
    /// Where this BBS's files are cached; no cache without one.
    pub cache_dir: Option<PathBuf>,
    /// The two pixel buffers (`B=0`, `B=1`).
    buffers: [Option<Image>; 2],
    /// The mask buffer (`MBUF`).
    mask: Option<Mask>,
    /// Sound slots and what the channels are playing.
    pub audio: crate::audio::Audio,
    /// Sound for the front end to play.
    pub audio_ops: Vec<crate::audio::AudioOp>,
    /// `A;Wait`: read nothing more from the BBS until then.
    pub hold: Option<std::time::Instant>,
    /// The files the BBS has been told are here, this call: stored, used or
    /// listed by `C;L`. Never dropped to make room, as a BBS that has been
    /// told does not send them again (Synchronet lists its sounds once a
    /// call and from then on only plays them).
    touched: std::collections::HashSet<String>,
    /// What the cache holds, once it has been asked.
    held: Option<Held>,
    /// The most the cache may hold, in bytes: 0 for [`MAX_CACHE`].
    pub(crate) limit: u64,
    /// A JPEG XL picture decoding (see [`SyncTerm::finish_decoding`]).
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
    let data: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    BASE64.decode(data.as_bytes()).or_else(|_| BASE64_NOPAD.decode(data.trim_end_matches('=').as_bytes())).ok()
}

/// Where in the cache a name the BBS gave is: `door/sfx/3`, folders and
/// all, as Synchronet's doors name their sounds and SyncTERM keeps them.
/// Every part is a plain name that goes nowhere else: none empty, none
/// starting with a dot (`..`, and BadTerm's own `.staging` and records),
/// none of Windows's device names, and not BadTerm's own `RIP` folder,
/// which holds what a caller typed.
pub(crate) fn safe_path(name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.split('/').collect();
    let plain = |p: &str| {
        let stem = p.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
        !p.is_empty()
            && !p.starts_with('.')
            && !p.ends_with(['.', ' '])
            && !device
            && !p.chars().any(|c| matches!(c, '\\' | ':' | '\0') || c.is_control())
    };
    let ok = name.len() <= 255
        && parts.len() <= 8
        && parts.iter().all(|p| plain(p))
        && !parts[0].eq_ignore_ascii_case("RIP");
    ok.then(|| parts.iter().collect())
}

/// Whether `rel` (in the cache `dir`) can be written without going
/// somewhere else: no part of it that is there already is a link.
fn stays_in(dir: &Path, rel: &Path) -> bool {
    let mut at = dir.to_path_buf();
    rel.components().all(|c| {
        at.push(c);
        std::fs::symlink_metadata(&at).map_or(true, |m| !m.file_type().is_symlink())
    })
}

/// The BBS's files in the cache `dir`, with their names as the BBS gave them
/// (`door/sfx/3`), in its folders too. Not BadTerm's own: `RIP`, and
/// anything starting with a dot (`.staging`, the records).
fn cached_files(dir: &Path) -> Vec<(String, PathBuf, std::fs::Metadata)> {
    fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, PathBuf, std::fs::Metadata)>) {
        let Ok(d) = std::fs::read_dir(dir) else { return };
        for e in d.filter_map(|e| e.ok()) {
            let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
            let own = name.starts_with('.') || (depth == 0 && name.eq_ignore_ascii_case("RIP"));
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else { continue };
            if own || meta.file_type().is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if meta.is_dir() && depth < 8 {
                walk(&e.path(), &rel, depth + 1, out);
            } else if meta.is_file() {
                out.push((rel, e.path(), meta));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", 0, &mut out);
    out
}

/// The bytes the BBS's files in the cache `dir` take, but `replacing`, a
/// file about to be written over.
#[cfg(test)]
fn used(dir: &Path, replacing: &Path) -> u64 {
    cached_files(dir).iter().filter(|(_, p, _)| p != replacing).map(|(_, _, m)| m.len()).sum()
}

/// Staged files (`C;Append`) older than STAGING_AGE: pieces of a file
/// whose call ended before its last one.
fn sweep(staging: &Path) {
    let Ok(d) = std::fs::read_dir(staging) else { return };
    for e in d.filter_map(|e| e.ok()) {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STAGING_AGE);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// glob(3): `*` and `?` (neither crossing a `/`), and `[...]` with ranges
/// and `!` or `^`. It goes back only to the last `*`, so no pattern takes
/// long whatever the BBS sends.
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    /// Whether the class at the start of `p` (after its `[`) takes `c`, and
    /// how long the class is; None if it is not closed.
    fn class(p: &[u8], c: u8) -> Option<(bool, usize)> {
        let not = matches!(p.first(), Some(b'!' | b'^'));
        let mut i = usize::from(not);
        let mut hit = false;
        let mut first = true;
        while i < p.len() && (first || p[i] != b']') {
            first = false;
            if i + 2 < p.len() && p[i + 1] == b'-' && p[i + 2] != b']' {
                hit |= (p[i]..=p[i + 2]).contains(&c);
                i += 3;
            } else {
                hit |= p[i] == c;
                i += 1;
            }
        }
        (i < p.len()).then_some((hit != not && c != b'/', i + 1))
    }
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        let c = name[n];
        let step = match pattern.get(p) {
            Some(b'*') => {
                star = Some((p + 1, n));
                p += 1;
                continue;
            }
            Some(b'?') if c != b'/' => Some(1),
            Some(b'[') => match class(&pattern[p + 1..], c) {
                Some((true, len)) => Some(1 + len),
                Some((false, _)) => None,
                None => (c == b'[').then_some(1),
            },
            Some(&q) if q == c => Some(1),
            _ => None,
        };
        match (step, star) {
            (Some(len), _) => {
                p += len;
                n += 1;
            }
            // Back to the last star, which takes one more, if not a `/`.
            (None, Some((sp, sn))) if name[sn] != b'/' => {
                star = Some((sp, sn + 1));
                (p, n) = (sp, sn + 1);
            }
            _ => return false,
        }
    }
    pattern[p..].iter().all(|&q| q == b'*')
}

/// What this BBS's cache keeps of its own: when each file was last used,
/// and each file's MD5 sum with the size and time it was taken at, so `C;L`
/// need not read every file each time. In files the BBS cannot name.
#[derive(Default)]
struct Records {
    /// Name -> seconds since 1970.
    used: std::collections::HashMap<String, u64>,
    /// Name -> (size, modified in nanoseconds, MD5 in hex).
    sums: std::collections::HashMap<String, (u64, u128, String)>,
}

const USED: &str = ".used";
const SUMS: &str = ".sums";

impl Records {
    fn load(dir: &Path) -> Records {
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
        let used = read(USED)
            .lines()
            .filter_map(|l| {
                let (name, at) = l.rsplit_once('\t')?;
                Some((name.to_string(), at.parse().ok()?))
            })
            .collect();
        let sums = read(SUMS)
            .lines()
            .filter_map(|l| {
                let mut f = l.rsplitn(4, '\t');
                let (sum, time, size, name) = (f.next()?, f.next()?, f.next()?, f.next()?);
                Some((name.to_string(), (size.parse().ok()?, time.parse().ok()?, sum.to_string())))
            })
            .collect();
        Records { used, sums }
    }

    fn save(&self, dir: &Path) {
        let mut used: Vec<String> = self.used.iter().map(|(n, t)| format!("{n}\t{t}\n")).collect();
        let mut sums: Vec<String> = self.sums.iter().map(|(n, (s, t, m))| format!("{n}\t{s}\t{t}\t{m}\n")).collect();
        used.sort();
        sums.sort();
        for (file, lines) in [(USED, used), (SUMS, sums)] {
            let part = dir.join(format!("{file}.new"));
            if std::fs::write(&part, lines.concat()).and_then(|_| std::fs::rename(&part, dir.join(file))).is_err() {
                let _ = std::fs::remove_file(&part);
            }
        }
    }
}

/// One change of a cache's records at a time: they are read, changed and
/// written whole.
static RECORDS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// How often a call's uses of its files go to disk, at most (and when it
/// ends).
const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// What a BBS's cache holds, read from the disk once and kept up from then
/// on. A BBS may send dozens of sounds a second while its picture moves, and
/// a cache holds thousands: looking at every file for each that came, and
/// writing the records again, held the window up for longer than a frame.
/// (Another BadTerm on the same BBS may add or drop files meanwhile: the
/// count is then off by those until the next `C;L` or call.)
struct Held {
    dir: PathBuf,
    /// Name -> its bytes, and when it was last used (seconds since 1970).
    files: std::collections::HashMap<String, (u64, u64)>,
    bytes: u64,
    /// Uses the records on disk do not have yet.
    unsaved: std::collections::HashMap<String, u64>,
    saved: std::time::Instant,
}

impl Held {
    /// `files` as [`cached_files`] found them in `dir`.
    fn new(dir: &Path, files: &[(String, PathBuf, std::fs::Metadata)], records: &Records) -> Held {
        let files: std::collections::HashMap<_, _> = files
            .iter()
            .map(|(name, _, meta)| {
                let when = records.used.get(name).copied().unwrap_or((stamp(meta).1 / 1_000_000_000) as u64);
                (name.clone(), (meta.len(), when))
            })
            .collect();
        Held {
            dir: dir.to_path_buf(),
            bytes: files.values().map(|f| f.0).sum(),
            files,
            unsaved: Default::default(),
            saved: std::time::Instant::now(),
        }
    }

    /// `name` is there now, `len` bytes of it, or is gone.
    fn set(&mut self, name: &str, len: Option<u64>) {
        let when = self.files.get(name).map_or(0, |f| f.1);
        let before = match len {
            Some(len) => {
                self.bytes += len;
                self.files.insert(name.to_string(), (len, when))
            }
            None => self.files.remove(name),
        };
        self.bytes -= before.map_or(0, |f| f.0);
    }

    /// `name` was used just now. Noted at most once an hour for a file, as
    /// a door may play one sound a second.
    fn used_now(&mut self, name: &str) {
        let now = now_secs();
        if let Some(f) = self.files.get_mut(name)
            && now.saturating_sub(f.1) > 3600
        {
            f.1 = now;
            self.unsaved.insert(name.to_string(), now);
        }
        if self.saved.elapsed() >= SAVE_EVERY
            && let Some(save) = self.save()
        {
            // Beside the window, not in its way. (No threads on the web,
            // and no disk.)
            #[cfg(not(target_family = "wasm"))]
            let _ = std::thread::Builder::new().name("cache".into()).spawn(save);
            #[cfg(target_family = "wasm")]
            save();
        }
    }

    /// What puts the uses the disk does not have there, if there are any.
    fn save(&mut self) -> Option<impl FnOnce() + Send + 'static> {
        self.saved = std::time::Instant::now();
        let uses = std::mem::take(&mut self.unsaved);
        let dir = self.dir.clone();
        (!uses.is_empty()).then_some(move || {
            let _one = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
            let mut records = Records::load(&dir);
            records.used.extend(uses);
            records.save(&dir);
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(save) = self.save() {
            save();
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A file's size and modification time, which a cached sum must match.
fn stamp(meta: &std::fs::Metadata) -> (u64, u128) {
    let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    (meta.len(), time.map_or(0, |d| d.as_nanos()))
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
    let table: Vec<u32> = (0..=max).map(|v| bt709_to_srgb(v as f64 / max as f64)).collect();
    let scale = |v: usize| table[v.min(max)];
    let n = width * height;
    let samples: Vec<usize> = if raw {
        data.get(start..start + n * 3)?.iter().map(|&b| b as usize).collect()
    } else {
        plain_numbers(data.get(start - 1..)?).take(n * 3).collect()
    };
    if samples.len() < n * 3 {
        return None;
    }
    let pixels = samples.chunks(3).map(|c| solid(scale(c[0]) << 16 | scale(c[1]) << 8 | scale(c[2]))).collect();
    Some(Image { width, height, pixels })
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
    let bits = if raw {
        // Rows are padded to whole bytes.
        let row = width.div_ceil(8);
        let d = data.get(start..start + row * height)?;
        (0..height).flat_map(|y| (0..width).map(move |x| d[y * row + x / 8] & (0x80 >> (x % 8)) != 0)).collect()
    } else {
        let bits: Vec<bool> = data
            .get(start - 1..)?
            .iter()
            .filter(|b| matches!(b, b'0' | b'1'))
            .take(width * height)
            .map(|&b| b == b'1')
            .collect();
        if bits.len() < width * height {
            return None;
        }
        bits
    };
    Some(Mask { width, height, bits })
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
    /// Handle an APC string (without `ESC _` and `ESC \`). Replies go in
    /// `replies`. Returns false if it isn't SyncTERM's.
    pub fn apc(&mut self, data: &[u8], screen: &mut Screen, replies: &mut Vec<u8>) -> bool {
        let Ok(text) = std::str::from_utf8(data) else { return false };
        let Some(rest) = text.strip_prefix("SyncTERM:") else { return false };
        let mut fields: Vec<&str> = rest.split(';').collect();
        let kind = fields.remove(0);
        let verb = if fields.is_empty() { "" } else { fields.remove(0) };
        match (kind, verb) {
            ("C", "S") => self.store(&fields),
            // BadTerm's own (0.4.14): a file sent in pieces, each its own APC.
            ("C", "Append") => self.append(&fields),
            ("C", "L") => self.list(fields.first().copied().unwrap_or("*"), replies),
            ("C", "DrawJXL" | "DrawJXLBlob") => {
                let Some((&last, opts)) = fields.split_last() else { return true };
                let bytes = if verb.ends_with("Blob") { decode_b64(last) } else { self.read_cached(last) };
                if let Some(bytes) = bytes {
                    self.decode_later(bytes, Then::Draw(opts.iter().map(|o| o.to_string()).collect()), screen);
                }
            }
            ("C", "LoadJXL" | "LoadJXLBlob") => {
                let Some((&last, opts)) = fields.split_last() else { return true };
                let b = Args { fields: opts.to_vec() }.num("B").unwrap_or(0).clamp(0, 1) as usize;
                let bytes = if verb.ends_with("Blob") { decode_b64(last) } else { self.read_cached(last) };
                match bytes {
                    Some(bytes) => self.decode_later(bytes, Then::Load(b), screen),
                    None => self.buffers[b] = None,
                }
            }
            ("C", "DrawPPM" | "DrawPPMBlob") => {
                let Some((&last, opts)) = fields.split_last() else { return true };
                let args = Args { fields: opts.to_vec() };
                if let Some(img) = self.load(verb, last) {
                    self.draw(&img, &args, screen);
                }
            }
            ("C", "LoadPPM" | "LoadPPMBlob") => {
                let Some((&last, opts)) = fields.split_last() else { return true };
                let args = Args { fields: opts.to_vec() };
                let b = args.num("B").unwrap_or(0).clamp(0, 1) as usize;
                self.buffers[b] = self.load(verb, last);
            }
            // A cached font into a font slot.
            ("C", "SetFont") => {
                let (Some(slot), Some(name)) = (fields.first(), fields.get(1)) else { return true };
                if let (Ok(slot), Some(data)) = (slot.trim().parse::<u8>(), self.read_cached(name))
                    && !screen.look.load_font(slot, &data)
                {
                    log::debug!("not loading {name} ({} bytes) into font slot {slot}", data.len());
                }
            }
            ("C", "LoadPBM" | "LoadPBMBlob") => {
                let Some(&last) = fields.last() else { return true };
                let bytes = if verb == "LoadPBMBlob" { decode_b64(last) } else { self.read_cached(last) };
                self.mask = bytes.and_then(|b| decode_pbm(&b));
            }
            ("P", "Copy") => {
                let args = Args { fields };
                let b = args.num("B").unwrap_or(0).clamp(0, 1) as usize;
                self.buffers[b] = Some(copy(screen, &args));
            }
            ("P", "Paste") => {
                let args = Args { fields };
                let b = args.num("B").unwrap_or(0).clamp(0, 1) as usize;
                if let Some(img) = self.buffers[b].take() {
                    self.draw(&img, &args, screen);
                    self.buffers[b] = Some(img);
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
                // A sound from the cache is a use of it.
                if verb == "Load"
                    && let Some(name) = fields.iter().rfind(|f| !f.starts_with("S="))
                    && self.cache_path(name).is_some_and(|p| p.is_file())
                {
                    self.used_now(name);
                }
                let mut all = vec![verb];
                all.extend(&fields);
                if let Some(until) = self.audio.apc(&all, self.cache_dir.as_ref(), &mut self.audio_ops) {
                    // At most a minute, in case of a sound that never ends.
                    self.hold = Some(until.min(std::time::Instant::now() + std::time::Duration::from_secs(60)));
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

    /// Decode a JPEG XL picture on a thread of its own, holding the text
    /// after it until it is done (see [`SyncTerm::finish_decoding`]): a
    /// frame can take 50 ms or more, and the window goes on answering
    /// meanwhile. Where there are no threads (the web), here and now.
    #[cfg(not(target_family = "wasm"))]
    fn decode_later(&mut self, bytes: Vec<u8>, then: Then, _screen: &mut Screen) {
        let (tx, rx) = std::sync::mpsc::channel();
        let decoder = move || {
            let _ = tx.send(decode_jxl(&bytes));
        };
        match std::thread::Builder::new().name("jxl".into()).spawn(decoder) {
            Ok(_) => {
                self.decoding = Some(Decoding { picture: rx, then });
                self.hold = Some(std::time::Instant::now());
            }
            Err(e) => log::warn!("not drawing a JPEG XL picture: {e}"),
        }
    }

    #[cfg(target_family = "wasm")]
    fn decode_later(&mut self, bytes: Vec<u8>, then: Then, screen: &mut Screen) {
        let picture = decode_jxl(&bytes);
        self.done(picture, then, screen);
    }

    /// A decoded picture drawn, or kept in a buffer.
    fn done(&mut self, picture: Option<Image>, then: Then, screen: &mut Screen) {
        match then {
            Then::Draw(opts) => {
                if let Some(img) = picture {
                    self.draw(&img, &Args { fields: opts.iter().map(String::as_str).collect() }, screen);
                }
            }
            Then::Load(b) => self.buffers[b] = picture,
        }
    }

    /// Draw (or keep) a JPEG XL picture that has been decoded. False while
    /// one is still decoding: the text after it must go on waiting.
    pub fn finish_decoding(&mut self, screen: &mut Screen) -> bool {
        let Some(d) = &self.decoding else { return true };
        let picture = match d.picture.try_recv() {
            Ok(picture) => picture,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            // The decoder gave up without a word.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        if let Some(d) = self.decoding.take() {
            self.done(picture, d.then, screen);
        }
        true
    }

    /// A picture by verb: a cached file's name, or a base64 blob.
    fn load(&mut self, verb: &str, arg: &str) -> Option<Image> {
        let bytes = if verb.ends_with("Blob") { decode_b64(arg)? } else { self.read_cached(arg)? };
        if verb.contains("JXL") { decode_jxl(&bytes) } else { decode_ppm(&bytes) }
    }

    fn max(&self) -> u64 {
        if self.limit == 0 { MAX_CACHE } else { self.limit }
    }

    /// Where a name the BBS gave is in its cache, if it can be.
    fn cache_path(&self, name: &str) -> Option<PathBuf> {
        let dir = self.cache_dir.as_ref()?;
        let rel = safe_path(name)?;
        stays_in(dir, &rel).then(|| dir.join(rel))
    }

    /// A cached file, for a picture, a font or a sound: it is used now.
    fn read_cached(&mut self, name: &str) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.cache_path(name)?).ok()?;
        self.used_now(name);
        Some(bytes)
    }

    /// What the cache `dir` holds: read from the disk the first time.
    fn held(&mut self, dir: &Path) -> &mut Held {
        if self.held.as_ref().is_some_and(|h| h.dir != dir) {
            self.held = None;
        }
        self.held.get_or_insert_with(|| Held::new(dir, &cached_files(dir), &Records::load(dir)))
    }

    /// `name` was used just now.
    fn used_now(&mut self, name: &str) {
        self.touched.insert(name.to_string());
        if let Some(dir) = self.cache_dir.clone() {
            self.held(&dir).used_now(name);
        }
    }

    /// `name`, `len` bytes, was stored in the cache `dir` just now.
    fn stored(&mut self, dir: &Path, name: &str, len: u64) {
        self.held(dir).set(name, Some(len));
        self.used_now(name);
    }

    /// Make room for `need` more bytes in the cache `dir` (writing over
    /// `replacing`): the files used longest ago go, but never one this call
    /// has stored or used. Whether there is room now.
    fn make_room(&mut self, dir: &Path, replacing: &str, need: u64) -> bool {
        let max = self.max();
        self.held(dir);
        let (Some(held), touched) = (&mut self.held, &self.touched) else { return false };
        let mut have = held.bytes - held.files.get(replacing).map_or(0, |f| f.0);
        if have + need <= max {
            return true;
        }
        let mut old: Vec<(u64, String, u64)> = held
            .files
            .iter()
            .filter(|(name, _)| *name != replacing && !touched.contains(*name))
            .map(|(name, &(len, when))| (when, name.clone(), len))
            .collect();
        old.sort();
        let freeable: u64 = old.iter().map(|o| o.2).sum();
        if have + need > max + freeable {
            return false;
        }
        let mut dropped = 0;
        for (_, name, len) in old {
            if have + need <= max {
                break;
            }
            // (Gone already: another BadTerm dropped it.)
            let gone = match std::fs::remove_file(dir.join(&name)) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if gone {
                held.set(&name, None);
                have -= len;
                dropped += 1;
                log::debug!("cache: dropped {name}, the least lately used, to make room");
            }
        }
        if dropped > 0 {
            log::info!("cache: dropped {dropped} files used longest ago, to make room");
        }
        have + need <= max
    }

    /// `C;S;name;base64`: store a file in the cache. An empty one leaves the
    /// file empty, which frees its room however full the cache is.
    fn store(&mut self, fields: &[&str]) {
        let (Some(name), Some(data)) = (fields.first(), fields.get(1)) else { return };
        let (Some(path), Some(bytes), Some(dir)) = (self.cache_path(name), decode_b64(data), self.cache_dir.clone())
        else {
            return log::warn!("not caching {name:?}: a bad name or data");
        };
        if !self.make_room(&dir, name, bytes.len() as u64) {
            return log::warn!("not caching {name}: the cache for this BBS is full of what this call uses");
        }
        let folder = path.parent().unwrap_or(&dir);
        if let Err(e) = std::fs::create_dir_all(folder).and_then(|_| std::fs::write(&path, &bytes)) {
            return log::warn!("caching {}: {e}", path.display());
        }
        self.stored(&dir, name, bytes.len() as u64);
    }

    /// `C;Append;name;offset;total;base64` (BadTerm's own, 0.4.14): one
    /// piece of a file of `total` bytes, its bytes from `offset`. A file
    /// sent whole in `C;S` is one string, and the screen waits behind all
    /// of it; in pieces, a BBS can send a large file between the frames of
    /// an animation, each piece small enough not to hold the picture.
    ///
    /// The pieces are kept aside (`.staging`) and the file appears in the
    /// cache, under its name, only with its last byte - so `C;L` and
    /// `A;Load` never see half a file. Offset 0 starts the file again; a
    /// piece that does not follow the last one (not at the length kept so
    /// far) or runs past `total` drops what was kept, and the BBS starts
    /// again at 0. SyncTERM ignores the verb; a BBS sends it only to a
    /// BadTerm that says (XTVERSION) it is 0.4.14 or later.
    fn append(&mut self, fields: &[&str]) {
        let [name, offset, total, data] = fields else {
            return log::warn!("not caching a piece: {} fields, not 4", fields.len());
        };
        let (Some(path), Ok(offset), Ok(total)) =
            (self.cache_path(name), offset.trim().parse::<u64>(), total.trim().parse::<u64>())
        else {
            return log::warn!("not caching a piece of {name:?}: a bad name, offset or length");
        };
        let Some(dir) = self.cache_dir.clone() else { return };
        let staging = dir.join(STAGING);
        // One flat folder: a name's own folders are written into its name.
        let part = staging.join(name.replace('%', "%25").replace('/', "%2F"));
        let Some(bytes) = decode_b64(data) else {
            let _ = std::fs::remove_file(&part);
            return log::warn!("not caching {name}: a piece's data is bad");
        };
        if total > self.max() {
            return log::warn!("not caching {name}: {total} bytes is more than the cache holds");
        }
        let have = if offset == 0 { 0 } else { std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0) };
        if offset != have || offset + bytes.len() as u64 > total {
            let _ = std::fs::remove_file(&part);
            return log::warn!(
                "not caching {name}: a piece at {offset} ({} bytes of {total}), with {have} kept",
                bytes.len()
            );
        }
        if offset == 0 {
            sweep(&staging);
        }
        let wrote = std::fs::create_dir_all(&staging).and_then(|_| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(offset > 0)
                .truncate(offset == 0)
                .open(&part)?;
            f.write_all(&bytes)
        });
        if let Err(e) = wrote {
            let _ = std::fs::remove_file(&part);
            return log::warn!("caching {}: {e}", part.display());
        }
        if offset + (bytes.len() as u64) < total {
            return;
        }
        if !self.make_room(&dir, name, total) {
            let _ = std::fs::remove_file(&part);
            return log::warn!("not caching {name}: the cache for this BBS is full of what this call uses");
        }
        let folder = path.parent().unwrap_or(&dir);
        if let Err(e) = std::fs::create_dir_all(folder).and_then(|_| std::fs::rename(&part, &path)) {
            let _ = std::fs::remove_file(&part);
            return log::warn!("caching {}: {e}", path.display());
        }
        self.stored(&dir, name, total);
    }

    /// `C;L[;pattern]`: the cached files and their MD5 sums. Each by its
    /// own name, without its folders, as SyncTERM answers. Listing a file
    /// is not using it (it is no fresher for the next call's room), but the
    /// BBS has been told it is here: this call keeps it. Its sum is worked
    /// out again only if it changed.
    fn list(&mut self, pattern: &str, replies: &mut Vec<u8>) {
        let mut out = b"\x1b_SyncTERM:C;L\n".to_vec();
        if let Some(dir) = &self.cache_dir {
            // (What was held is let go first: its uses go to disk.)
            self.held = None;
            let mut files = cached_files(dir);
            let _one = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
            let mut records = Records::load(dir);
            self.held = Some(Held::new(dir, &files, &records));
            files.retain(|(n, ..)| glob(pattern.as_bytes(), n.as_bytes()));
            files.sort_by(|a, b| a.0.cmp(&b.0));
            let mut changed = false;
            for (name, path, meta) in files {
                let (size, time) = stamp(&meta);
                let sum = match records.sums.get(&name) {
                    Some((s, t, sum)) if (*s, *t) == (size, time) => sum.clone(),
                    _ => {
                        let Ok(bytes) = std::fs::read(&path) else { continue };
                        let sum = format!("{:x}", md5::compute(&bytes));
                        records.sums.insert(name.clone(), (size, time, sum.clone()));
                        changed = true;
                        sum
                    }
                };
                let leaf = name.rsplit('/').next().unwrap_or(&name);
                out.extend_from_slice(format!("{leaf}\t{sum}\n").as_bytes());
                self.touched.insert(name);
            }
            if changed {
                records.sums.retain(|n, _| dir.join(n).is_file());
                records.save(dir);
            }
        }
        out.extend_from_slice(b"\x1b\\");
        replies.extend_from_slice(&out);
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
            match self.read_cached(file).and_then(|b| decode_pbm(&b)) {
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
                Some(b) if b.len() * 8 >= (w * h).max(sw * sh) => Some(Mask {
                    width: w,
                    height: h,
                    bits: (0..w * h).map(|i| b[i / 8] & (0x80 >> (i % 8)) != 0).collect(),
                }),
                _ => return log::debug!("not drawing a picture: its mask is short"),
            }
        } else {
            None
        };
        if sw == 0 || sh == 0 {
            return;
        }
        screen.draw_pixels((dx, dy, sw * zx, sh * zy), |x, y| {
            let (i, j) = ((x - dx) as usize / zx, (y - dy) as usize / zy);
            let (i, j) = (if fx { sw - 1 - i } else { i }, if fy { sh - 1 - j } else { j });
            if mask.as_ref().is_some_and(|m| !m.get(mx + i, my + j)) {
                return 0;
            }
            img.pixels[(sy + j) * img.width + sx + i]
        });
    }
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

    fn apc(st: &mut SyncTerm, screen: &mut Screen, s: &str) -> Vec<u8> {
        let mut replies = Vec::new();
        assert!(st.apc(s.as_bytes(), screen, &mut replies));
        replies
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
        assert_eq!(m.bits, [true, false, true]);
        assert!(decode_ppm(b"P6 99999 1 255 x").is_none());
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
        assert!(!dir.join(STAGING).join("song.opus").exists(), "moved, not copied");
        let list = String::from_utf8(apc(&mut st, &mut s, "SyncTERM:C;L;*")).unwrap();
        assert_eq!(list, format!("\x1b_SyncTERM:C;L\nsong.opus\t{:x}\n\x1b\\", md5::compute(&file)));

        // A piece that skips ahead drops what was kept, and offset 0 starts again.
        let piece2 =
            |off: usize, end: usize| format!("SyncTERM:C;Append;b.opus;{off};1000;{}", BASE64.encode(&file[off..end]));
        apc(&mut st, &mut s, &piece2(0, 300));
        apc(&mut st, &mut s, &piece2(600, 1000));
        assert!(!dir.join("b.opus").exists() && !dir.join(STAGING).join("b.opus").exists());
        apc(&mut st, &mut s, &piece2(300, 600));
        assert!(!dir.join(STAGING).join("b.opus").exists(), "nothing kept to follow");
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

    #[test]
    fn globbing() {
        assert!(glob(b"*", b"a.ppm") && glob(b"*.ppm", b"a.ppm") && glob(b"a?ppm", b"a.ppm"));
        assert!(!glob(b"*.jxl", b"a.ppm") && !glob(b"a", b"ab"));
        // Classes, and nothing but a star or a class crossing a folder.
        assert!(glob(b"[a-c]x", b"bx") && !glob(b"[!a-c]x", b"bx") && glob(b"[^a]x", b"zx") && glob(b"[]]", b"]"));
        assert!(
            glob(b"door/sfx/*", b"door/sfx/3") && !glob(b"*", b"door/sfx/3") && !glob(b"door?sfx/3", b"door/sfx/3")
        );
        assert!(glob(b"*/*/3", b"door/sfx/3") && glob(b"**", b"") && glob(b"a*", b"a") && !glob(b"[ab", b"a"));
        // A pattern made to take for ever takes nothing.
        let (name, pattern) = ("a".repeat(255), "*a".repeat(30) + "b");
        let start = std::time::Instant::now();
        assert!(!glob(pattern.as_bytes(), name.as_bytes()));
        assert!(start.elapsed() < std::time::Duration::from_millis(10), "{:?}", start.elapsed());
    }

    /// A WAV file of `n` frames of silence, mono, 8 kHz.
    fn wav(n: usize) -> Vec<u8> {
        let mut f = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data".to_vec();
        f.extend_from_slice(&((n * 2) as u32).to_le_bytes());
        f.resize(f.len() + n * 2, 0);
        f
    }

    fn scratch(name: &str) -> (PathBuf, SyncTerm) {
        let dir = std::env::temp_dir().join(format!("badterm-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = SyncTerm { cache_dir: Some(dir.clone()), ..Default::default() };
        (dir, st)
    }

    fn store(st: &mut SyncTerm, s: &mut Screen, name: &str, bytes: &[u8]) {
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
        assert!(std::fs::read_to_string(dir.join(SUMS)).unwrap().contains(&sum));
        std::thread::sleep(std::time::Duration::from_millis(20));
        let other = wav(801);
        store(&mut st, &mut s, "door/sfx/3", &other);
        assert!(list(&mut st, &mut s, "door/sfx/3").contains(&format!("{:x}", md5::compute(&other))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Names that would reach outside the cache, or into BadTerm's own
    /// files, are written nowhere.
    #[test]
    fn names_that_go_elsewhere() {
        let (dir, mut st) = scratch("elsewhere");
        let mut s = Screen::new(80, 25, 0);
        let outside = dir.with_extension("outside");
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        let bad = [
            "door/../../evil",
            "/etc/x",
            "a//b",
            "a/",
            ".staging/x",
            "door/.hidden",
            "RIP/variables.ini",
            "rip/x",
            "CON",
            "nul.txt",
            "com1",
            "LPT9.dat",
            "trailing.",
            "trailing ",
            "a\\b",
            "c:x",
            "1/2/3/4/5/6/7/8/9",
        ];
        // (Only where the link could be made: elsewhere it is a plain folder.)
        let through_the_link = cfg!(unix).then_some("link/x");
        for name in bad.into_iter().chain(through_the_link) {
            store(&mut st, &mut s, name, b"x");
            apc(&mut st, &mut s, &format!("SyncTERM:C;Append;{name};0;1;{}", BASE64.encode(b"x")));
        }
        let left: Vec<_> = cached_files(&dir).into_iter().map(|f| f.0).collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none(), "written through the link");
        assert!(!dir.join("RIP").exists() && !dir.parent().unwrap().join("evil").exists());
        // An ordinary name is fine, and so is a long folder path within bounds.
        store(&mut st, &mut s, "1/2/3/4/5/6/7/8", b"x");
        assert!(dir.join("1/2/3/4/5/6/7/8").is_file());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// A full cache makes room by dropping what was used longest ago, and
    /// never a file this call has stored, used or listed; an empty file
    /// always fits.
    #[test]
    fn a_full_cache_makes_room() {
        let (dir, mut old) = scratch("room");
        let mut s = Screen::new(80, 25, 0);
        old.limit = 1000;
        for name in ["a", "b", "c"] {
            store(&mut old, &mut s, name, &[1; 300]);
        }
        // An earlier call's: a used longest ago, then b, then c.
        let mut r = Records::load(&dir);
        r.used.extend([("a".to_string(), 100), ("b".to_string(), 200), ("c".to_string(), 300)]);
        r.save(&dir);
        let mut st = SyncTerm { cache_dir: Some(dir.clone()), limit: 1000, ..Default::default() };
        let names = || {
            let mut n: Vec<String> = cached_files(&dir).into_iter().map(|f| f.0).collect();
            n.sort();
            n
        };
        // A file listed has been told to the BBS, which will not send it
        // again (Synchronet lists its sounds once a call, then only plays
        // them): this call keeps it, and the stalest of the rest goes.
        let listed = apc(&mut st, &mut s, "SyncTERM:C;L;a");
        assert!(String::from_utf8_lossy(&listed).contains("a\t"));
        store(&mut st, &mut s, "d", &[2; 300]);
        assert_eq!(names(), ["a", "c", "d"]);
        // Listed is not used: it is no fresher for the next call's room.
        assert_eq!(Records::load(&dir).used.get("a"), Some(&100));
        // Playing one keeps it too: c stays, and with nothing left that this
        // call has not told, a new file is refused, nothing dropped.
        apc(&mut st, &mut s, "SyncTERM:C;LoadPBM;c");
        store(&mut st, &mut s, "e", &[2; 300]);
        assert_eq!(names(), ["a", "c", "d"]);
        // An empty store frees a file's room, however full.
        store(&mut st, &mut s, "d", b"");
        assert_eq!(std::fs::metadata(dir.join("d")).unwrap().len(), 0);
        store(&mut st, &mut s, "f", &[3; 200]);
        assert_eq!(names(), ["a", "c", "d", "f"]);
        // BadTerm's own files are not counted.
        std::fs::create_dir_all(dir.join("RIP")).unwrap();
        std::fs::write(dir.join("RIP/big.icn"), [0; 900]).unwrap();
        assert_eq!(used(&dir, Path::new("")), 800);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cache is looked through once, not for every file that comes: what
    /// is held is kept count of, right through storing, replacing, pieces and
    /// making room, and the uses are on disk when the call ends.
    #[test]
    fn a_file_that_comes_does_not_have_the_cache_looked_through() {
        let (dir, mut st) = scratch("held");
        let mut s = Screen::new(80, 25, 0);
        st.limit = 1000;
        std::fs::create_dir_all(dir.join("door/sfx")).unwrap();
        std::fs::write(dir.join("door/sfx/old"), [0; 200]).unwrap();
        let count = |st: &SyncTerm| st.held.as_ref().unwrap().bytes;
        store(&mut st, &mut s, "a", &[1; 300]);
        assert_eq!((count(&st), used(&dir, Path::new(""))), (500, 500));
        store(&mut st, &mut s, "a", &[1; 100]);
        assert_eq!((count(&st), used(&dir, Path::new(""))), (300, 300));
        for off in [0, 200] {
            apc(&mut st, &mut s, &format!("SyncTERM:C;Append;b;{off};400;{}", BASE64.encode(&[2; 200])));
        }
        assert_eq!((count(&st), used(&dir, Path::new(""))), (700, 700));
        // Put there by something else, it is not seen until the BBS asks what
        // is here: nothing looked.
        std::fs::write(dir.join("stray"), [0; 50]).unwrap();
        store(&mut st, &mut s, "c", &[3; 100]);
        assert_eq!(count(&st), 800);
        apc(&mut st, &mut s, "SyncTERM:C;L;c");
        assert_eq!((count(&st), used(&dir, Path::new(""))), (850, 850));
        // Room is made from the count too (what this call has not stored,
        // used or listed goes), a file already gone among it.
        std::fs::remove_file(dir.join("stray")).unwrap();
        store(&mut st, &mut s, "d", &[4; 400]);
        assert!(!dir.join("door/sfx/old").exists());
        assert_eq!((count(&st), used(&dir, Path::new(""))), (1000, 1000));
        drop(st);
        let used = Records::load(&dir).used;
        assert!(["a", "b", "c", "d"].iter().all(|n| used.contains_key(*n)), "{used:?}");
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
