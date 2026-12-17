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

/// A cache file name the BBS gave: a plain name, no folders.
pub(crate) fn safe_name(name: &str) -> Option<&str> {
    let ok = !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control());
    ok.then_some(name)
}

/// The bytes the cache in `dir` holds: its files, not its folders (the
/// RIP and SkyPix folders, `.staging`), and not `replacing`, a file about
/// to be written over.
fn used(dir: &Path, replacing: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| e.path() != replacing)
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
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

/// glob(3)'s `*` and `?`.
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&pattern[1..], name) || !name.is_empty() && glob(pattern, &name[1..]),
        (Some(b'?'), Some(_)) => glob(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) if p == n => glob(&pattern[1..], &name[1..]),
        _ => false,
    }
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
            // C;Append is here (feature 102 of CTerm's feature query; 100 and
            // 101 are libsndfile's). A terminal without it says nothing, so a
            // BBS asks just before a query that is always answered.
            ("Q", "CacheAppend") => replies.extend_from_slice(b"\x1b[=7;102;1n"),
            ("A", _) => {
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
    fn load(&self, verb: &str, arg: &str) -> Option<Image> {
        let bytes = if verb.ends_with("Blob") { decode_b64(arg)? } else { self.read_cached(arg)? };
        if verb.contains("JXL") { decode_jxl(&bytes) } else { decode_ppm(&bytes) }
    }

    fn cache_path(&self, name: &str) -> Option<PathBuf> {
        Some(self.cache_dir.as_ref()?.join(safe_name(name)?))
    }

    fn read_cached(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.cache_path(name)?).ok()
    }

    /// `C;S;name;base64`: store a file in the cache.
    fn store(&self, fields: &[&str]) {
        let (Some(name), Some(data)) = (fields.first(), fields.get(1)) else { return };
        let (Some(path), Some(bytes)) = (self.cache_path(name), decode_b64(data)) else {
            return log::warn!("not caching {name:?}: a bad name or data");
        };
        let dir = path.parent().unwrap_or(Path::new("."));
        if used(dir, &path) + bytes.len() as u64 > MAX_CACHE {
            return log::warn!("not caching {name}: the cache for this BBS is full");
        }
        if let Err(e) = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, &bytes)) {
            log::warn!("caching {}: {e}", path.display());
        }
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
    fn append(&self, fields: &[&str]) {
        let [name, offset, total, data] = fields else {
            return log::warn!("not caching a piece: {} fields, not 4", fields.len());
        };
        let (Some(path), Ok(offset), Ok(total)) =
            (self.cache_path(name), offset.trim().parse::<u64>(), total.trim().parse::<u64>())
        else {
            return log::warn!("not caching a piece of {name:?}: a bad name, offset or length");
        };
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let staging = dir.join(STAGING);
        let part = staging.join(safe_name(name).unwrap_or("piece"));
        let Some(bytes) = decode_b64(data) else {
            let _ = std::fs::remove_file(&part);
            return log::warn!("not caching {name}: a piece's data is bad");
        };
        if total > MAX_CACHE {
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
        if used(&dir, &path) + total > MAX_CACHE {
            let _ = std::fs::remove_file(&part);
            return log::warn!("not caching {name}: the cache for this BBS is full");
        }
        if let Err(e) = std::fs::rename(&part, &path) {
            let _ = std::fs::remove_file(&part);
            log::warn!("caching {}: {e}", path.display());
        }
    }

    /// `C;L[;pattern]`: the cached files and their MD5 sums.
    fn list(&self, pattern: &str, replies: &mut Vec<u8>) {
        let mut out = b"\x1b_SyncTERM:C;L\n".to_vec();
        if let Some(dir) = &self.cache_dir {
            let mut names: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
                .filter(|(n, _)| glob(pattern.as_bytes(), n.as_bytes()))
                .collect();
            names.sort();
            for (name, path) in names {
                if let Ok(bytes) = std::fs::read(&path) {
                    out.extend_from_slice(format!("{name}\t{:x}\n", md5::compute(&bytes)).as_bytes());
                }
            }
        }
        out.extend_from_slice(b"\x1b\\");
        replies.extend_from_slice(&out);
    }

    /// Draw `img` as DrawPPM's options say.
    fn draw(&self, img: &Image, args: &Args, screen: &mut Screen) {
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
        assert_eq!(apc(&mut st, &mut s, "SyncTERM:Q;CacheAppend"), b"\x1b[=7;102;1n");
        // A finished file plays from the cache.
        let mut s2 = Screen::new(80, 25, 0);
        apc(&mut st, &mut s2, "SyncTERM:A;Load;S=1;song.opus");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn globbing() {
        assert!(glob(b"*", b"a.ppm") && glob(b"*.ppm", b"a.ppm") && glob(b"a?ppm", b"a.ppm"));
        assert!(!glob(b"*.jxl", b"a.ppm") && !glob(b"a", b"ab"));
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
