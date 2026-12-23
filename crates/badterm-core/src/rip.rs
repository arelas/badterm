//! RIPscrip 1.54 graphics: the vector scenes, buttons and clickable mouse
//! regions of RIPterm-era BBSes, drawn on a 640x350 EGA canvas under the
//! 80x43 text screen.
//!
//! A RIP line starts with `!|` at the beginning of a line and holds commands
//! separated by `|`, each a command letter (with a level digit before it
//! for level 1 commands) and its parameters, mostly two-digit base-36
//! "MegaNums". A backslash at the end of a line continues it on the next;
//! `\|`, `\\` and `\!` are literal characters in text.
//!
//! Drawing follows the Borland BGI the format was built on, pixel for
//! pixel (see [`bgi`]): colors are indices into a 16-entry palette of the
//! EGA's 64 colors, lines have a style and thickness, areas are filled with
//! one of BGI's patterns, and circles are corrected for the EGA's tall
//! pixels. Text uses the 8x8 font, scaled up for larger sizes; BGI's ten
//! stroked fonts are Borland's files, read from the user's fonts folder
//! (see [`font`]), or else drawn in the 8x8 font at about their size.
//!
//! Icons (`1I`, `1W`), scenes (`1R`) and file queries (`1F`) use the
//! BBS's own folder, `RIP` in its file cache, as SyncTERM does; icons and
//! scenes are also looked for in the downloads folder, where a ZMODEM
//! download puts them. An icon is a BGI `getimage` image: its width and
//! height less one (16-bit, little-endian), then each row as four bit
//! planes, the intensity plane first.
//!
//! The disk is another thread's (see [`Want`]): a command that needs a file
//! waits for it, and what the BBS sent after it waits with it, so all is
//! drawn in the order it came.
//!
//! Text variables (see [`crate::ripvars`]): the built-in ones and the
//! user's own fill in what buttons and mouse areas send, and the BBS's
//! queries (`1 ESC`); `1D` defines one, asking the user when it must.
//!
//! Block-mode file transfers (`9 ESC`) are started by the session (see
//! [`BlockTransfer`]): files come to (and go from) the RIP folder.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::task::Poll;

use crate::palette::Rgb;
use crate::screen::{Cell, Screen};
use crate::syncterm::SyncTerm;

pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 350;

mod bgi;
mod font;
use font::StrokeFont;
/// The text screen over the canvas: 80x43 in the 8x8 font.
pub const COLS: usize = 80;
pub const ROWS: usize = 43;

/// What a RIP terminal answers to `ESC [ !`: RIPscrip, version 1.54.
pub const VERSION_REPLY: &[u8] = b"RIPSCRIP015400";

/// The user's saved text variables, in the BBS's RIP folder.
const VARS_FILE: &str = "variables.ini";

/// How deep scenes may play other scenes.
const MAX_SCENE_DEPTH: usize = 4;

/// The largest icon file read, or scene played.
const MAX_FILE: u64 = 4 << 20;

/// How many icons are read ahead of the commands that draw them, and how
/// large one may be: enough for the whole screen.
const AHEAD: usize = 32;
const MAX_AHEAD: u64 = 128 << 10;

/// What RIP needs from outside: where its files are, who reads and writes
/// them, and a way to answer.
pub struct Io<'a> {
    /// The BBS's file cache (RIP's own files are in `RIP` in it), and its
    /// thread.
    pub syncterm: &'a mut SyncTerm,
    /// Where downloads go, also searched for icons and scenes.
    pub downloads: Option<&'a Path>,
    /// The user's fonts: BGI's stroked fonts are looked for there.
    pub fonts: Option<&'a Path>,
    pub replies: &'a mut Vec<u8>,
}

impl Io<'_> {
    fn files(&self) -> Files {
        Files {
            cache: self.syncterm.cache_dir.clone(),
            downloads: self.downloads.map(Path::to_path_buf),
            fonts: self.fonts.map(Path::to_path_buf),
        }
    }

    /// Have it fetched. (With no folders at all there is nothing to look for,
    /// and nothing to wait for.)
    fn ask(&mut self, want: Want) -> Receiver<Got> {
        let files = self.files();
        if files.cache.is_none() && files.downloads.is_none() && files.fonts.is_none() {
            let (tx, got) = channel();
            let _ = tx.send(files.get(want));
            return got;
        }
        self.syncterm.have_found(move || files.get(want))
    }
}

/// A picture: its width and height, and a color a pixel.
type Icon = (usize, usize, Vec<u8>);

/// What a command needs from the disk before it can run.
enum Want {
    /// An icon, if its file is no larger than this.
    Icon(String, u64),
    Scene(String),
    /// Whether a file is there, its size and its time.
    About(String),
    /// One of BGI's stroked fonts.
    Font(usize),
    /// The user's saved text variables.
    Vars,
    /// That all that was to be written is: a transfer may send it.
    Written,
}

/// What came of it, ready to be used: None is a file that is not there.
enum Got {
    /// (None inside: it is no icon.)
    Icon(Option<Option<Icon>>),
    /// The icon is larger than was asked for.
    Larger,
    Scene(Option<Vec<u8>>),
    About(Option<std::fs::Metadata>),
    Font(Option<StrokeFont>),
    Vars(BTreeMap<String, String>),
    Written,
}

/// What a click (or a button's key) is to send once its variables are known,
/// and where it was.
struct Click {
    sends: Vec<u8>,
    at: Option<(usize, usize)>,
}

/// The folders RIP's files are in. All it does is for the disk's thread.
struct Files {
    cache: Option<PathBuf>,
    downloads: Option<PathBuf>,
    fonts: Option<PathBuf>,
}

impl Files {
    fn rip_dir(&self) -> Option<PathBuf> {
        Some(self.cache.as_ref()?.join("RIP"))
    }

    /// An existing file, by name in any case, in the RIP folder or the
    /// downloads.
    fn find(&self, name: &str) -> Option<PathBuf> {
        [self.rip_dir(), self.downloads.clone()].into_iter().flatten().find_map(|dir| {
            let exact = dir.join(name);
            if exact.is_file() {
                return Some(exact);
            }
            std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| {
                p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
        })
    }

    /// The file whole, if it is not too large.
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.find(name)?;
        let small = std::fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_FILE);
        small.then(|| std::fs::read(path).ok())?
    }

    fn get(&self, want: Want) -> Got {
        match want {
            Want::Icon(name, most) => {
                let large = |p: PathBuf| std::fs::metadata(p).is_ok_and(|m| m.len() > most);
                if most < MAX_FILE && self.find(&name).is_some_and(large) {
                    return Got::Larger;
                }
                Got::Icon(self.read(&name).map(|data| decode_icon(&data)))
            }
            Want::Scene(name) => Got::Scene(self.read(&name)),
            Want::About(name) => Got::About(self.find(&name).and_then(|p| std::fs::metadata(p).ok())),
            Want::Font(n) => Got::Font(self.fonts.as_ref().and_then(|dir| StrokeFont::find(dir, n))),
            Want::Vars => {
                Got::Vars(self.rip_dir().map(|dir| crate::ripvars::load(&dir.join(VARS_FILE))).unwrap_or_default())
            }
            Want::Written => Got::Written,
        }
    }

    fn save_icon(&self, name: &str, (w, h, px): &Icon) -> anyhow::Result<()> {
        let data = encode_icon(*w, *h, px);
        let dir = self.rip_dir().ok_or_else(|| anyhow::anyhow!("no file cache"))?;
        // The BBS's whole folder counts, less the file this one replaces.
        let path = dir.join(name);
        let replacing = std::fs::metadata(&path).map_or(0, |m| m.len());
        let used = self.cache.as_deref().map_or(0, folder_size).saturating_sub(replacing);
        anyhow::ensure!(used + data.len() as u64 <= MAX_FOLDER, "the folder for this BBS is full");
        std::fs::create_dir_all(&dir)?;
        Ok(std::fs::write(path, data)?)
    }

    fn save_var(&self, name: String, value: String) -> std::io::Result<()> {
        let Some(dir) = self.rip_dir() else { return Ok(()) };
        let path = dir.join(VARS_FILE);
        let mut saved = crate::ripvars::load(&path);
        saved.insert(name, value);
        crate::ripvars::save(&path, &saved)
    }
}

/// A command's level, its letter, and what follows that.
fn parts(cmd: &[u8]) -> Option<(u8, u8, Args<'_>)> {
    match cmd {
        [d @ b'1'..=b'9', op, args @ ..] => Some((d - b'0', *op, Args(args))),
        [op, args @ ..] => Some((0, *op, Args(args))),
        [] => None,
    }
}

/// The icon file `1I` or `1U` names, given what follows its letter.
fn icon_of(op: u8, mut args: Args) -> Option<String> {
    args.skip(if op == b'I' { 9 } else { 12 });
    let name = if op == b'I' { Some(args.0) } else { split_on(args.0, b"<>").next() };
    icon_file(name?)
}

fn icon_file(name: &[u8]) -> Option<String> {
    file_name(name).map(|n| if n.contains('.') { n } else { format!("{n}.ICN") })
}

/// The icons that RIP lines yet to come may draw, in their order: they are
/// read ahead, or each would be waited for in its turn.
fn icons_in(lines: &[u8]) -> Vec<String> {
    lines
        .split(|b| matches!(b, b'|' | b'\r' | b'\n'))
        .filter_map(|cmd| match parts(cmd)? {
            (1, op @ (b'I' | b'U'), args) => icon_of(op, args),
            _ => None,
        })
        .take(AHEAD)
        .collect()
}

/// A file name the BBS gave, if it is only a name: no folders, no `..`, no
/// device of Windows's.
fn file_name(text: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(text).ok()?.trim();
    let bad = |c: char| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control();
    let plain = !name.is_empty() && !name.contains("..") && !name.chars().any(bad) && !crate::files::is_device(name);
    plain.then(|| name.to_string())
}

/// An icon file: BGI's `getimage` layout, 16 colors in four planes.
fn decode_icon(data: &[u8]) -> Option<Icon> {
    let w = u16::from_le_bytes([*data.first()?, *data.get(1)?]) as usize + 1;
    let h = u16::from_le_bytes([*data.get(2)?, *data.get(3)?]) as usize + 1;
    let row = w.div_ceil(8);
    let body = data.get(4..4 + row * 4 * h)?;
    let mut px = Vec::with_capacity(w * h);
    for planes in body.chunks_exact(row * 4) {
        for x in 0..w {
            let bit = |p: usize| (planes[p * row + x / 8] >> (7 - (x & 7))) & 1;
            px.push(bit(0) << 3 | bit(1) << 2 | bit(2) << 1 | bit(3));
        }
    }
    Some((w, h, px))
}

fn encode_icon(w: usize, h: usize, px: &[u8]) -> Vec<u8> {
    let row = w.div_ceil(8);
    let mut out = Vec::with_capacity(4 + row * 4 * h);
    out.extend_from_slice(&(w.saturating_sub(1) as u16).to_le_bytes());
    out.extend_from_slice(&(h.saturating_sub(1) as u16).to_le_bytes());
    for line in px.chunks_exact(w.max(1)).take(h) {
        let mut planes = vec![0u8; row * 4];
        for (x, &c) in line.iter().enumerate() {
            for p in 0..4 {
                if c >> (3 - p) & 1 != 0 {
                    planes[p * row + x / 8] |= 0x80 >> (x & 7);
                }
            }
        }
        out.extend_from_slice(&planes);
    }
    out
}

/// A file's time as RIP gives it, `mm/dd/yy.hh:mm:ss` (local time).
fn rip_time(t: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("%m/%d/%y.%H:%M:%S").to_string()
}

/// The longest RIP line kept, continuations included.
const MAX_LINE: usize = 64 * 1024;

static FONT_8X8: &[u8; 2048] = include_bytes!("../assets/vga_8x8.bin");

/// The EGA's default palette: indices into its 64 colors.
const DEFAULT_PALETTE: [u8; 16] = [0, 1, 2, 3, 4, 5, 20, 7, 56, 57, 58, 59, 60, 61, 62, 63];

/// BGI's fill patterns, 8x8, most significant bit leftmost.
const FILL_PATTERNS: [[u8; 8]; 12] = [
    [0x00; 8],
    [0xFF; 8],
    [0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00],
    [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80],
    [0xE0, 0xC1, 0x83, 0x07, 0x0E, 0x1C, 0x38, 0x70],
    [0xF0, 0x78, 0x3C, 0x1E, 0x0F, 0x87, 0xC3, 0xE1],
    [0xA5, 0xD2, 0x69, 0xB4, 0x5A, 0x2D, 0x96, 0x4B],
    [0xFF, 0x88, 0x88, 0x88, 0xFF, 0x88, 0x88, 0x88],
    [0x81, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81],
    [0xCC, 0x33, 0xCC, 0x33, 0xCC, 0x33, 0xCC, 0x33],
    [0x80, 0x00, 0x08, 0x00, 0x80, 0x00, 0x08, 0x00],
    [0x88, 0x00, 0x22, 0x00, 0x88, 0x00, 0x22, 0x00],
];

/// BGI's line styles: solid, dotted, center and dashed (the first pixel
/// of a line is the lowest bit).
const LINE_STYLES: [u16; 4] = [0xFFFF, 0xCCCC, 0xFC78, 0xF8F8];

/// One of the EGA's 64 colors (bits: secondary R G B, primary R G B).
pub fn ega_rgb(c: u8) -> Rgb {
    let level = |hi: u8, lo: u8| (((c >> hi) & 1) * 0xAA + ((c >> lo) & 1) * 0x55) as u32;
    (level(2, 5) << 16) | (level(1, 4) << 8) | level(0, 3)
}

/// A clickable area: when clicked, `text` is sent to the BBS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MouseRegion {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
    /// Show the area inverted while it is clicked.
    pub invert: bool,
    /// How far round the area it is inverted too: a button's bevel.
    pub edge: usize,
    /// Clicked, it first makes the text window full-screen and clear.
    pub clear: bool,
    /// A button's key: typed, it sends `text` (255: any key).
    pub hotkey: Option<u8>,
    pub text: Vec<u8>,
    /// A radio button's or a check box's group, and whether it is selected.
    pub group: Option<Group>,
}

/// A radio button or a check box (RIPscrip 1.54's button groups).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    /// The button group (`1B`'s group number).
    pub number: usize,
    /// One of the group selected at a time (a radio button), or any of
    /// them (a check box).
    pub radio: bool,
    /// Selected: drawn inverted, as SyncTERM draws it.
    pub selected: bool,
}

/// The most mouse areas there are at once (RIPscrip 1.54's limit).
const MAX_REGIONS: usize = 128;

/// The most the BBS's folder in the file cache may hold, RIP's icons
/// and SkyPix's files included: BadTerm's README promises 256 MB.
const MAX_FOLDER: u64 = 256 << 20;

/// The bytes in `dir` and the folders below it (links are not followed).
fn folder_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => folder_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// `1B`: how buttons are drawn.
#[derive(Clone, Copy, Debug, Default)]
struct ButtonStyle {
    width: usize,
    height: usize,
    /// Where the label goes: 0 above, 1 left, 2 in the middle, 3 right,
    /// 4 below.
    orientation: usize,
    flags: usize,
    bevel: usize,
    /// The label, its shadow, the light and dark edges, the surface.
    dfore: u8,
    dback: u8,
    bright: u8,
    dark: u8,
    surface: u8,
    /// The button group, for radio buttons and check boxes.
    group: usize,
    flags2: usize,
    /// The hot key's underline or highlight; the corners of the edges.
    underline: u8,
    corner: u8,
}

/// RIP_BUTTON_STYLE's flags.
mod button {
    pub const CLIPBOARD: usize = 1;
    pub const INVERT: usize = 2;
    pub const CHISEL: usize = 8;
    pub const RECESS: usize = 16;
    pub const SHADOW: usize = 32;
    pub const ICON: usize = 128;
    pub const PLAIN: usize = 256;
    pub const BEVEL: usize = 512;
    pub const MOUSE: usize = 1024;
    pub const UNDERLINE: usize = 2048;
    pub const RADIO: usize = 16384;
    pub const SUNKEN: usize = 32768;
    // The second flags.
    pub const CHECK_BOX: usize = 1;
    pub const HIGHLIGHT: usize = 2;
    pub const LEFT: usize = 8;
    pub const RIGHT: usize = 16;
}

#[derive(Clone, Copy, Debug)]
struct Viewport {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

const FULL: Viewport = Viewport { x0: 0, y0: 0, x1: WIDTH - 1, y1: HEIGHT - 1 };

/// A text block being laid out (`1T` ... `1E`).
struct TextBlock {
    x0: i32,
    x1: i32,
    y: i32,
}

pub struct Rip {
    pixels: Vec<u8>,
    /// Palette entry -> EGA color.
    palette: [u8; 16],
    color: u8,
    fill_color: u8,
    fill: [u8; 8],
    /// The fill pattern is the BBS's own (`s`), which BGI floods its own way.
    user_fill: bool,
    line_style: u16,
    thick: bool,
    xor: bool,
    view: Viewport,
    /// The drawing position (for text), relative to the viewport.
    pos: (i32, i32),
    /// The text font: 0 the 8x8, 1-10 BGI's stroked ones.
    font: usize,
    font_size: usize,
    vertical: bool,
    /// The stroked fonts looked for so far (None inside: not found).
    stroke_fonts: [Option<Option<Arc<StrokeFont>>>; 11],
    button: ButtonStyle,
    regions: Vec<MouseRegion>,
    clipboard: Option<Icon>,
    text_block: Option<TextBlock>,
    /// User text variables, the saved ones read in once: those are on their
    /// way.
    vars: BTreeMap<String, String>,
    vars_loaded: bool,
    vars_to_come: Option<Receiver<Got>>,
    /// Clicks from before then.
    clicks: Vec<Click>,
    /// Commands yet to run: the first waits for this.
    todo: VecDeque<Vec<u8>>,
    waiting: Option<Receiver<Got>>,
    /// Icons read ahead, in the order they will be drawn.
    ahead: VecDeque<(String, Receiver<Got>)>,
    /// Something is being written that a file transfer may send.
    writing: bool,
    /// Where the graphics were clicked, while what the click sends is
    /// filled in (`$X$` and the like); otherwise they say where the pointer
    /// is.
    mouse: Option<(usize, usize)>,
    /// The mouse pointer on the graphics, where it was last seen.
    pointer: (usize, usize),
    /// A click held down: on a mouse area (shown inverted while it is held,
    /// if it inverts), or None inside for a query waiting for a click.
    held: Option<Option<MouseRegion>>,
    /// A query to answer when the graphics are clicked outside buttons.
    deferred: Option<Vec<u8>>,
    /// A question for the user (taken by [`Rip::take_question`]), and what
    /// to do with the answer.
    question: Option<Question>,
    pending: Option<Pending>,
    /// `$BEEP$` and the other sounds, for the effects channel.
    pub audio: Vec<crate::audio::AudioOp>,
    /// `ESC [ 1 !` turns RIP off (lines are text), `ESC [ 2 !` back on.
    pub enabled: bool,
    /// Buttons' hot keys work (`$HKEYON$`, `$HKEYOFF$`).
    hotkeys: bool,
    /// The byte before this one: a Ctrl-A or Ctrl-B after a backslash is
    /// not a RIP line's start.
    last: u8,
    /// A file transfer the BBS started, for the session.
    pub block: Option<BlockTransfer>,
    /// The text window, in text cells (x0, y0, x1, y1).
    text_window: (usize, usize, usize, usize),
    /// `w` with all four corners 0: text is not shown, escapes included.
    text_hidden: bool,
    /// The RIP line being read, from its `!`.
    line: Option<Vec<u8>>,
    /// A RIP line just ended with CR: its LF goes too.
    pub(crate) eat_lf: bool,
    /// A scene file (`1R`) to play before what follows.
    scene: Option<Vec<u8>>,
    /// How many scenes are playing inside each other.
    pub scene_depth: usize,
    /// Changed since the front end last looked.
    pub dirty: bool,
}

/// `RIP_ENTER_BLOCK_MODE`: the BBS starts a file transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockTransfer {
    pub upload: bool,
    /// 0-3: XMODEM (checksum, CRC, 1K, 1K-G), 4 Kermit, 5 YMODEM, 6
    /// YMODEM-G, 7 ZMODEM.
    pub protocol: u8,
    /// 0: RIP files to show; 1-4: files to keep (RIP, icons, help...); 5:
    /// to keep and show.
    pub file_type: u8,
    /// The file's name, safe to use (needed for XMODEM, Kermit uploads).
    pub name: Option<String>,
}

impl BlockTransfer {
    /// RIP files received are played as they arrive.
    pub fn shows(&self) -> bool {
        matches!(self.file_type, 0 | 5)
    }
}

/// Something to ask the user for a text variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub name: String,
    pub prompt: String,
    /// What the answer starts as.
    pub value: String,
    pub width: usize,
}

/// What an answer to a [`Question`] is for.
#[derive(Debug)]
enum Pending {
    /// `1D`: keep it (saved to disk if `save`); `required`: not blank.
    Define { name: String, save: bool, required: bool, question: Question },
    /// A query or host command waiting for the variable: send it after.
    Send { name: String, text: Vec<u8> },
}

/// What [`Rip::byte`] did with a byte.
pub enum Feed {
    /// Not RIP: handle it as text.
    Pass,
    /// Taken.
    Done,
    /// It turned out not to be a RIP line: show these bytes as text.
    Text(Vec<u8>),
}

impl Default for Rip {
    fn default() -> Self {
        Rip {
            pixels: vec![0; WIDTH * HEIGHT],
            palette: DEFAULT_PALETTE,
            color: 15,
            fill_color: 15,
            fill: FILL_PATTERNS[1],
            user_fill: false,
            line_style: 0xFFFF,
            thick: false,
            xor: false,
            view: FULL,
            pos: (0, 0),
            font: 0,
            font_size: 1,
            vertical: false,
            stroke_fonts: Default::default(),
            button: ButtonStyle::default(),
            regions: Vec::new(),
            clipboard: None,
            text_block: None,
            vars: Default::default(),
            vars_loaded: false,
            vars_to_come: None,
            clicks: Vec::new(),
            todo: VecDeque::new(),
            waiting: None,
            ahead: VecDeque::new(),
            writing: false,
            mouse: None,
            pointer: (0, 0),
            held: None,
            deferred: None,
            question: None,
            pending: None,
            audio: Vec::new(),
            enabled: true,
            hotkeys: true,
            last: 0,
            block: None,
            text_window: (0, 0, COLS - 1, ROWS - 1),
            text_hidden: false,
            line: None,
            eat_lf: false,
            scene: None,
            scene_depth: 0,
            dirty: true,
        }
    }
}

impl Rip {
    /// The canvas: `WIDTH` x `HEIGHT` palette indices.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// The colors of the 16 palette entries.
    pub fn palette(&self) -> [Rgb; 16] {
        self.palette.map(ega_rgb)
    }

    pub fn regions(&self) -> &[MouseRegion] {
        &self.regions
    }

    /// A click on the canvas at (x, y), down and up at once: what it
    /// sends (see [`Rip::up`]).
    pub fn press(&mut self, s: &mut Screen, x: usize, y: usize, io: &mut Io) -> Option<Vec<u8>> {
        if !self.down(x, y) {
            return None;
        }
        self.up(s, Some((x, y)), io)
    }

    /// The mouse button went down on the canvas at (x, y). A mouse area
    /// there that inverts is shown inverted until it comes up, as in
    /// RIPterm and SyncTERM. True if letting go can send something: an area
    /// is there, or a query waits for a click (`1 ESC`, modes 1 and 2).
    pub fn down(&mut self, x: usize, y: usize) -> bool {
        self.let_go();
        let area = self.region_at(x, y).cloned();
        if area.is_none() && self.deferred.is_none() {
            return false;
        }
        if let Some(r) = area.as_ref().filter(|r| held_looks_otherwise(r)) {
            self.invert_area(r);
        }
        self.held = Some(area);
        true
    }

    /// The mouse button came up, at (x, y) on the canvas or off it (None):
    /// what the click sends, with its text variables filled in. A mouse
    /// area's command, if it comes up on the area it went down on (sliding
    /// off it is how to change your mind), or else the query waiting for a
    /// click. None if nothing, or if the user must answer a question first
    /// (see [`Rip::take_question`]).
    pub fn up(&mut self, s: &mut Screen, at: Option<(usize, usize)>, io: &mut Io) -> Option<Vec<u8>> {
        let area = self.let_go()?;
        let (x, y) = at?;
        let text = match area {
            Some(r) if (r.x0..=r.x1).contains(&x) && (r.y0..=r.y1).contains(&y) => {
                if r.clear {
                    // The area asks for a full, clear text window before it
                    // sends.
                    self.text_window = (0, 0, COLS - 1, ROWS - 1);
                    s.set_scroll_region(0, s.rows() - 1);
                    s.left_edge = 0;
                    self.action(s, "ETW");
                }
                if let Some(g) = r.group {
                    self.choose(&r, g);
                }
                r.text
            }
            Some(_) => return None,
            None => self.deferred.clone()?,
        };
        self.mouse = Some((x, y));
        let out = self.expand_or_ask(s, text, io);
        self.mouse = None;
        out
    }

    /// Where the mouse pointer is on the canvas, for `$X$`, `$Y$` and the
    /// like.
    pub fn pointer(&mut self, x: usize, y: usize) {
        self.pointer = (x.min(WIDTH - 1), y.min(HEIGHT - 1));
    }

    /// A held click let go of: its area drawn back as it was.
    fn let_go(&mut self) -> Option<Option<MouseRegion>> {
        let held = self.held.take()?;
        if let Some(r) = held.as_ref().filter(|r| held_looks_otherwise(r)) {
            self.invert_area(r);
        }
        Some(held)
    }

    /// A radio button or a check box clicked: a radio button is selected and
    /// the one selected before in its group is not; a check box turns on or
    /// off. Drawn so, as in SyncTERM.
    fn choose(&mut self, clicked: &MouseRegion, g: Group) {
        let Some(i) = self.regions.iter().rposition(|r| r == clicked) else { return };
        if g.radio && g.selected {
            return;
        }
        let others: Vec<usize> = (0..self.regions.len())
            .filter(|&j| j != i)
            .filter(|&j| {
                self.regions[j].group.is_some_and(|o| g.radio && o.radio && o.number == g.number && o.selected)
            })
            .collect();
        for j in others.into_iter().chain([i]) {
            let r = self.regions[j].clone();
            self.invert_area(&r);
            if let Some(o) = self.regions[j].group.as_mut() {
                o.selected = !o.selected;
            }
        }
    }

    /// The mouse areas taken away (one held is drawn back first, and its
    /// click does nothing).
    fn kill_regions(&mut self) {
        self.let_go();
        self.regions.clear();
    }

    /// An area (and its button's bevel) in the opposite colors: each
    /// palette entry n as 15 - n, as SyncTERM inverts it.
    fn invert_area(&mut self, r: &MouseRegion) {
        self.invert_box((r.x0, r.y0, r.x1, r.y1), r.edge);
    }

    /// [`Rip::invert_area`], of a box and the `edge` round it.
    fn invert_box(&mut self, (x0, y0, x1, y1): (usize, usize, usize, usize), edge: usize) {
        let (x0, y0) = (x0.saturating_sub(edge), y0.saturating_sub(edge));
        let (x1, y1) = ((x1 + edge).min(WIDTH - 1), (y1 + edge).min(HEIGHT - 1));
        for y in y0..=y1 {
            for x in x0..=x1.max(x0) {
                if x < WIDTH && y < HEIGHT {
                    self.pixels[y * WIDTH + x] ^= 0x0F;
                }
            }
        }
        self.dirty = true;
    }

    pub fn has_question(&self) -> bool {
        self.question.is_some()
    }

    /// The question for the user, if a text variable needs one.
    pub fn take_question(&mut self) -> Option<Question> {
        self.question.take()
    }

    /// The user's answer to the last question (None: cancelled).
    pub fn answer(&mut self, s: &mut Screen, answer: Option<String>, io: &mut Io) {
        let Some(pending) = self.pending.take() else { return };
        let Some(answer) = answer else { return };
        match pending {
            Pending::Define { name, save, required, question } => {
                if required && answer.trim().is_empty() {
                    self.ask(question.clone(), Pending::Define { name, save, required, question });
                    return;
                }
                self.set_var(&name, &answer, save, io);
            }
            Pending::Send { name, text } => {
                self.set_var(&name, &answer, false, io);
                if let Some(out) = self.expand_or_ask(s, text, io) {
                    io.replies.extend(out);
                }
            }
        }
    }

    fn ask(&mut self, q: Question, pending: Pending) {
        self.question = Some(q);
        self.pending = Some(pending);
    }

    /// The saved variables read in, once: true when they are here.
    fn load_vars(&mut self, io: &mut Io) -> bool {
        if self.vars_loaded {
            return true;
        }
        match self.vars_to_come.get_or_insert_with(|| io.ask(Want::Vars)).try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(Got::Vars(vars)) => self.vars = vars,
            _ => {}
        }
        (self.vars_loaded, self.vars_to_come) = (true, None);
        true
    }

    fn set_var(&mut self, name: &str, value: &str, save: bool, io: &mut Io) {
        self.vars.insert(name.to_string(), value.to_string());
        if save && io.syncterm.cache_dir.is_some() {
            let (files, name, value) = (io.files(), name.to_string(), value.to_string());
            self.writing = true;
            io.syncterm.have_done(name.len() + value.len(), move || {
                if let Err(e) = files.save_var(name, value) {
                    log::warn!("saving RIP variables: {e}");
                }
            });
        }
    }

    /// `text` with its variables filled in; if one is the user's and not
    /// yet known, None, and a question for the user, after which the text
    /// is sent. (None too while the saved ones are still being read: it is
    /// sent then.)
    fn expand_or_ask(&mut self, s: &mut Screen, text: Vec<u8>, io: &mut Io) -> Option<Vec<u8>> {
        if !self.load_vars(io) {
            self.clicks.push(Click { sends: text, at: self.mouse });
            return None;
        }
        match self.expand(s, &text) {
            Ok(out) => Some(out),
            Err(name) => {
                let q =
                    Question { prompt: format!("Enter {name}"), name: name.clone(), value: String::new(), width: 60 };
                self.ask(q, Pending::Send { name, text });
                None
            }
        }
    }

    /// Fill in `$NAME$`s: built-in values, actions (done, and gone), and
    /// user variables; Err with the name of one not yet known.
    fn expand(&mut self, s: &mut Screen, text: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(text.len());
        let mut i = 0;
        while i < text.len() {
            if text[i] == b'$'
                && let Some(len) = text[i + 1..].iter().position(|&c| c == b'$')
            {
                let name = String::from_utf8_lossy(&text[i + 1..i + 1 + len]).to_ascii_uppercase();
                if crate::ripvars::is_name(&name) {
                    // A click's own place and button while what it sends is
                    // filled in; the pointer otherwise.
                    let (x, y) = self.mouse.unwrap_or(self.pointer);
                    let buttons = if self.mouse.is_some() || self.held.is_some() { 1 } else { 0 };
                    let value = match crate::ripvars::builtin(&name, (x, y, buttons)) {
                        Some(v) => Some(v),
                        None if self.action(s, &name) => Some(String::new()),
                        None => self.vars.get(&name).cloned(),
                    };
                    match value {
                        Some(v) => out.extend_from_slice(v.as_bytes()),
                        None => return Err(name),
                    }
                    i += len + 2;
                    continue;
                }
            }
            out.push(text[i]);
            i += 1;
        }
        Ok(out)
    }

    /// The active variables: do it, and say whether `name` is one.
    fn action(&mut self, s: &mut Screen, name: &str) -> bool {
        match name {
            "RESET" => self.reset(s),
            "EGW" => {
                let v = self.view;
                for y in v.y0..=v.y1 {
                    self.pixels[y * WIDTH + v.x0..=y * WIDTH + v.x1].fill(0);
                }
            }
            "ETW" => {
                let (x0, y0, x1, y1) = self.text_window;
                s.fill_rect(x0, y0, x1 - x0 + 1, y1 - y0 + 1, Cell { ch: b' ', link: 0, ..s.pen });
                s.move_to(x0, y0);
            }
            "MKILL" => self.kill_regions(),
            // SyncTERM's six sounds, one after another on its effects
            // channel.
            "BEEP" | "BLIP" | "MUSIC" | "ALARM" | "PHASER" | "REVPHASER" => {
                if let Some(sound) = crate::audio::rip_effect(name) {
                    self.audio.push(crate::audio::AudioOp::Queue {
                        channel: crate::audio::EFFECTS_CHANNEL,
                        sound,
                        fade_in: 0,
                        fade_out: 0,
                        crossfade: false,
                        looped: false,
                        volume: (0.0, 0.0),
                    });
                }
            }
            "HKEYON" | "HKEYOFF" => self.hotkeys = name == "HKEYON",
            "CON" => s.cursor_visible = true,
            "COFF" => s.cursor_visible = false,
            // The rest (saving screens, the status bar, keyboard modes...)
            // do nothing here, but aren't the user's.
            "SAVEALL" | "RESTOREALL" | "SAVE" | "RESTORE" | "SMF" | "RMF" | "DTW" | "STW" | "RTW" | "SCB" | "RCB"
            | "PCB" | "SBARON" | "SBAROFF" | "VT102ON" | "VT102OFF" | "DWAYON" | "DWAYOFF" | "TABON" | "TABOFF"
            | "OFF" => {}
            n if n.starts_with("SAVE") || n.starts_with("RESTORE") || n.starts_with("APP") => {}
            _ => return false,
        }
        self.dirty = true;
        true
    }

    /// What clicking the canvas at (x, y) sends, if it is in a mouse region
    /// (the last defined wins, as they are drawn over each other).
    pub fn click(&self, x: usize, y: usize) -> Option<Vec<u8>> {
        self.region_at(x, y).map(|r| r.text.clone())
    }

    fn region_at(&self, x: usize, y: usize) -> Option<&MouseRegion> {
        self.regions.iter().rev().find(|r| (r.x0..=r.x1).contains(&x) && (r.y0..=r.y1).contains(&y))
    }

    /// Take a byte at the text level: `at_line_start` says whether it
    /// begins a line, where a RIP line may start.
    pub fn byte(&mut self, s: &mut Screen, b: u8, at_line_start: bool, io: &mut Io) -> Feed {
        let prev = std::mem::replace(&mut self.last, b);
        if std::mem::take(&mut self.eat_lf) && b == b'\n' {
            return Feed::Done;
        }
        let Some(line) = self.line.as_mut() else {
            // `!` at the start of a line; Ctrl-A or Ctrl-B anywhere, but
            // not after a backslash (RIPscrip's rule 12).
            let starts = at_line_start && b == b'!' || matches!(b, 0x01 | 0x02) && prev != b'\\';
            if self.enabled && starts {
                self.line = Some(vec![b]);
                return Feed::Done;
            }
            // With no text window, what is not RIP is not shown.
            return if self.enabled && self.text_hidden { Feed::Done } else { Feed::Pass };
        };
        // `!` must be followed by `|`; otherwise it was text.
        if line.len() == 1 && b != b'|' {
            let mut text = self.line.take().unwrap_or_default();
            text.push(b);
            return Feed::Text(text);
        }
        match b {
            b'\r' | b'\n' => {
                // A backslash before the end of the line continues it.
                if line.last() == Some(&b'\\') && !line.ends_with(b"\\\\") {
                    line.pop();
                    line.push(0);
                    return Feed::Done;
                }
                if line.last() == Some(&0) {
                    // The LF of a continued line's CR LF.
                    return Feed::Done;
                }
                let line = self.line.take().unwrap_or_default();
                self.run_line(s, &line, io);
                // The line's end is not shown: RIP lines are invisible.
                self.eat_lf = b == b'\r';
                Feed::Done
            }
            // A bar not escaped ends a command: it runs now, as SyncTERM
            // runs it, so a scene draws as it comes and one ending in
            // `|#|#|#` with no line end is drawn.
            b'|' if line.iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 0 => {
                if line.last() == Some(&0) {
                    line.pop();
                }
                if line.len() > 2 {
                    let first = line[0];
                    let done = std::mem::replace(line, vec![first]);
                    self.run_line(s, &done, io);
                    if let Some(line) = self.line.as_mut() {
                        line.push(b'|');
                    }
                } else {
                    line.push(b'|');
                }
                Feed::Done
            }
            _ => {
                if line.last() == Some(&0) {
                    line.pop();
                }
                if line.len() < MAX_LINE {
                    line.push(b);
                }
                Feed::Done
            }
        }
    }

    /// The text window's left column, where a carriage return goes.
    pub fn text_left(&self) -> usize {
        self.text_window.0
    }

    /// A scene file a `1R` asked for: the caller plays it as if it came
    /// from the BBS, before the rest of what did.
    pub fn take_scene(&mut self) -> Option<Vec<u8>> {
        self.scene.take()
    }

    fn run_line(&mut self, s: &mut Screen, line: &[u8], io: &mut Io) {
        // Split on unescaped bars; the first piece is the `!`.
        let mut cmds: Vec<Vec<u8>> = vec![Vec::new()];
        let mut i = 1;
        while i < line.len() {
            match line[i] {
                b'\\' if i + 1 < line.len() => {
                    cmds.last_mut().expect("never empty").push(line[i + 1]);
                    i += 1;
                }
                b'|' => cmds.push(Vec::new()),
                c => cmds.last_mut().expect("never empty").push(c),
            }
            i += 1;
        }
        // (Read in good time for the first click.)
        self.load_vars(io);
        self.todo.extend(cmds.into_iter().filter(|c| !c.is_empty()));
        self.go_on(s, io);
        self.dirty = true;
    }

    /// Whether a command waits for the disk: nothing more is to be read from
    /// the BBS, or shown, until [`Rip::poll`] has run it.
    pub fn waits(&self) -> bool {
        !self.todo.is_empty()
    }

    /// Go on with what waited, as far as what it waited for is here.
    /// Whether a command did.
    pub fn poll(&mut self, s: &mut Screen, io: &mut Io) -> bool {
        if !self.clicks.is_empty() && self.load_vars(io) {
            for Click { sends, at } in std::mem::take(&mut self.clicks) {
                self.mouse = at;
                let out = self.expand_or_ask(s, sends, io);
                self.mouse = None;
                io.replies.extend(out.unwrap_or_default());
            }
        }
        let waited = self.waits();
        self.go_on(s, io);
        waited
    }

    /// Run the commands there are, up to one that has to wait.
    fn go_on(&mut self, s: &mut Screen, io: &mut Io) {
        while let Some(cmd) = self.todo.pop_front() {
            let Poll::Ready(got) = self.needs(&cmd, io) else { return self.todo.push_front(cmd) };
            self.command(s, &cmd, got, io);
            self.dirty = true;
        }
    }

    /// What `cmd` needs from the disk, if anything, once it is here. (None too
    /// if it could not be had.)
    fn needs(&mut self, cmd: &[u8], io: &mut Io) -> Poll<Option<Got>> {
        let Some((level, op, args)) = parts(cmd) else { return Poll::Ready(None) };
        if matches!((level, op), (1, b'D' | b'U' | 0x1B)) && !self.load_vars(io) {
            return Poll::Pending;
        }
        loop {
            let waiting = match self.waiting.take() {
                Some(waiting) => waiting,
                None => {
                    let Some(want) = self.want(level, op, Args(args.0)) else { return Poll::Ready(None) };
                    self.read_ahead(&want).unwrap_or_else(|| io.ask(want))
                }
            };
            match waiting.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.waiting = Some(waiting);
                    return Poll::Pending;
                }
                // (Too large to be read ahead, it is asked for now.)
                Ok(Got::Larger) => self.ahead.clear(),
                got => return Poll::Ready(got.ok()),
            }
        }
    }

    /// What from the disk a command needs before it runs.
    fn want(&self, level: u8, op: u8, mut a: Args) -> Option<Want> {
        match (level, op) {
            (0, b'Y') => {
                Some(a.n2()).filter(|n| (1..=10).contains(n) && self.stroke_fonts[*n].is_none()).map(Want::Font)
            }
            (1, b'I') => icon_of(op, a).map(|n| Want::Icon(n, MAX_FILE)),
            (1, b'U') if self.button.flags & button::ICON != 0 => icon_of(op, a).map(|n| Want::Icon(n, MAX_FILE)),
            (1, b'R') if self.scene_depth < MAX_SCENE_DEPTH => {
                a.skip(8);
                file_name(a.rest()).map(Want::Scene)
            }
            (1, b'F') => {
                a.skip(6);
                file_name(a.rest()).map(Want::About)
            }
            (9, 0x1B) if self.writing => Some(Want::Written),
            _ => None,
        }
    }

    /// An icon that was read ahead. (Those before it were not drawn after
    /// all.)
    fn read_ahead(&mut self, want: &Want) -> Option<Receiver<Got>> {
        let Want::Icon(name, _) = want else { return None };
        let at = self.ahead.iter().position(|(n, _)| n == name)?;
        self.ahead.drain(..=at).next_back().map(|(_, icon)| icon)
    }

    /// A command waits, and `lines` come after it: have the icons they draw
    /// read now, or each would have what is after it wait. (Not while there
    /// are some still to be drawn.)
    pub fn look_ahead(&mut self, lines: &[u8], io: &mut Io) {
        if self.waits() && self.ahead.is_empty() {
            let icons = icons_in(&lines[..lines.len().min(MAX_LINE)]);
            self.ahead = icons.into_iter().map(|n| (n.clone(), io.ask(Want::Icon(n, MAX_AHEAD)))).collect();
        }
    }

    /// All there is has been drawn: what is read from here on is as it is then.
    pub fn caught_up(&mut self) {
        self.ahead.clear();
    }

    /// Run a command: `got` is what it needed ([`Rip::want`]).
    fn command(&mut self, s: &mut Screen, cmd: &[u8], got: Option<Got>, io: &mut Io) {
        let Some((level, op, mut a)) = parts(cmd) else { return };
        match (level, op) {
            (0, b'w') => {
                let (x0, y0, x1, y1) = (a.n2(), a.n2(), a.n2(), a.n2());
                // Its wrap, if it came (one cut short keeps the wrap there is).
                let wrap = (!a.rest().is_empty()).then(|| a.n1());
                // All four 0: no text window, and text is not shown at all.
                self.text_hidden = (x0, y0, x1, y1) == (0, 0, 0, 0);
                // A wrap that is neither 0 nor 1 leaves the window as it
                // was, as in SyncTERM.
                if self.text_hidden || wrap.is_some_and(|w| w > 1) {
                    return;
                }
                // Wrap 0: a line longer than the window is cut off, not
                // wrapped (SyncTERM turns autowrap off).
                if let Some(w) = wrap {
                    s.autowrap = w == 1;
                }
                // The corners come from the BBS: the first is clipped to the
                // screen before the second is held to it, as SyncTERM does.
                let (x0, y0) = (x0.min(COLS - 1), y0.min(ROWS - 1));
                let (x1, y1) = (x1.clamp(x0, COLS - 1), y1.clamp(y0, ROWS - 1));
                // The same window again leaves the cursor where it is.
                if self.text_window == (x0, y0, x1, y1) {
                    return;
                }
                self.text_window = (x0, y0, x1, y1);
                // A line that wraps goes on at the window's left edge.
                s.left_edge = x0;
                s.set_scroll_region(self.text_window.1, self.text_window.3);
                s.move_to(self.text_window.0, self.text_window.1);
            }
            (0, b'v') => {
                let (x0, y0, x1, y1) = (a.n2(), a.n2(), a.n2(), a.n2());
                self.view = Viewport {
                    x0: x0.min(WIDTH - 1),
                    y0: y0.min(HEIGHT - 1),
                    x1: x1.clamp(x0.min(WIDTH - 1), WIDTH - 1),
                    y1: y1.clamp(y0.min(HEIGHT - 1), HEIGHT - 1),
                };
            }
            (0, b'*') => self.reset(s),
            (0, b'e') => {
                let (x0, y0, x1, y1) = self.text_window;
                s.fill_rect(x0, y0, x1 - x0 + 1, y1 - y0 + 1, Cell { ch: b' ', link: 0, ..s.pen });
                s.move_to(x0, y0);
            }
            (0, b'E') => {
                let v = self.view;
                for y in v.y0..=v.y1 {
                    self.pixels[y * WIDTH + v.x0..=y * WIDTH + v.x1].fill(0);
                }
            }
            (0, b'g') => {
                let (x, y) = (a.n2(), a.n2());
                s.move_to(self.text_window.0 + x, self.text_window.1 + y);
            }
            (0, b'H') => s.move_to(self.text_window.0, self.text_window.1),
            (0, b'>') => s.erase_line(0),
            (0, b'c') => self.color = a.n2() as u8 & 15,
            (0, b'Q') => {
                for p in &mut self.palette {
                    *p = a.n2() as u8 & 63;
                }
            }
            (0, b'a') => {
                let (i, c) = (a.n2(), a.n2());
                self.palette[i & 15] = c as u8 & 63;
            }
            (0, b'W') => self.xor = a.n2() == 1,
            (0, b'm') => self.pos = (a.i2(), a.i2()),
            (0, b'T') => {
                let text = a.rest().to_vec();
                self.text(&text);
            }
            (0, b'@') => {
                self.pos = (a.i2(), a.i2());
                let text = a.rest().to_vec();
                self.text(&text);
            }
            (0, b'Y') => {
                let (font, dir, size) = (a.n2(), a.n2(), a.n2());
                self.font = if font <= 10 { font } else { 0 };
                self.vertical = dir == 1;
                self.font_size = size.clamp(1, 10);
                if self.font > 0 && self.stroke_fonts[self.font].is_none() {
                    let found = if let Some(Got::Font(found)) = got { found } else { None };
                    if found.is_none() {
                        log::info!("RIP font {} is not in the fonts folder: drawn in the 8x8 font", self.font);
                    }
                    self.stroke_fonts[self.font] = Some(found.map(Arc::new));
                }
            }
            (0, b'X') => {
                let (x, y) = (a.i2(), a.i2());
                self.plot(x, y, self.color);
            }
            (0, b'L') => {
                let (x0, y0, x1, y1) = (a.i2(), a.i2(), a.i2(), a.i2());
                self.line(x0, y0, x1, y1);
            }
            (0, b'R') => {
                let (x0, y0, x1, y1) = (a.i2(), a.i2(), a.i2(), a.i2());
                // Four lines, as BGI's rectangle() draws them.
                self.line(x0, y0, x1, y0);
                self.line(x0, y1, x1, y1);
                self.line(x1, y0, x1, y1);
                self.line(x0, y0, x0, y1);
            }
            (0, b'B') => {
                let (x0, y0, x1, y1) = (a.i2(), a.i2(), a.i2(), a.i2());
                self.bar(x0, y0, x1, y1);
            }
            (0, b'C') => {
                let (x, y, r) = (a.i2(), a.i2(), a.i2());
                self.ellipse(x, y, 0, 360, r, bgi::circle_ry(r));
            }
            (0, b'O' | b'V') => {
                let (x, y, st, end, xr, yr) = (a.i2(), a.i2(), a.i2(), a.i2(), a.i2(), a.i2());
                self.ellipse(x, y, st, end, xr, yr);
            }
            (0, b'o') => {
                let (x, y, xr, yr) = (a.i2(), a.i2(), a.i2(), a.i2());
                self.fill_ellipse(x, y, xr, yr);
            }
            (0, b'A') => {
                let (x, y, st, end, r) = (a.i2(), a.i2(), a.i2(), a.i2(), a.i2());
                self.ellipse(x, y, st, end, r, bgi::circle_ry(r));
            }
            (0, b'I') => {
                let (x, y, st, end, r) = (a.i2(), a.i2(), a.i2(), a.i2(), a.i2());
                self.pie(x, y, st, end, r, bgi::circle_ry(r));
            }
            (0, b'i') => {
                let (x, y, st, end, xr, yr) = (a.i2(), a.i2(), a.i2(), a.i2(), a.i2(), a.i2());
                self.pie(x, y, st, end, xr, yr);
            }
            (0, b'Z') => {
                let p = [(a.i2(), a.i2()), (a.i2(), a.i2()), (a.i2(), a.i2()), (a.i2(), a.i2())];
                let n = a.n2() as i32;
                self.bezier(p, n);
            }
            (0, b'P' | b'p' | b'l') => {
                let n = a.n2();
                let pts: Vec<(i32, i32)> = (0..n).map(|_| (a.i2(), a.i2())).collect();
                if op == b'p' {
                    self.fill_polygon(&pts);
                }
                self.polyline(&pts, op != b'l');
            }
            (0, b'F') => {
                let (x, y, border) = (a.i2(), a.i2(), a.n2() as u8);
                self.flood(x, y, border & 15);
            }
            (0, b'=') => {
                let (style, user, thick) = (a.n2(), a.n4(), a.n2());
                self.line_style = LINE_STYLES.get(style).copied().unwrap_or(user as u16);
                self.thick = thick >= 3;
            }
            (0, b'S') => {
                let (pattern, color) = (a.n2(), a.n2());
                self.fill = FILL_PATTERNS.get(pattern).copied().unwrap_or(FILL_PATTERNS[1]);
                self.fill_color = color as u8 & 15;
                self.user_fill = false;
            }
            (0, b's') => {
                for row in self.fill.iter_mut() {
                    *row = a.n2() as u8;
                }
                self.fill_color = a.n2() as u8 & 15;
                self.user_fill = true;
            }
            (0, b'#') => {}
            (1, b'M') => {
                let (_num, x0, y0, x1, y1, clk, clr) = (a.n2(), a.n2(), a.n2(), a.n2(), a.n2(), a.n1(), a.n1());
                a.skip(5);
                let text = host_command(a.rest());
                // In the viewport's coordinates, as buttons are.
                let v = self.view;
                self.region((x0 + v.x0, y0 + v.y0, x1 + v.x0, y1 + v.y0), clk == 1, clr == 1, text);
            }
            (1, b'K') => self.kill_regions(),
            (1, b'T') => {
                let (x0, y0, x1) = (a.i2(), a.i2(), a.i2());
                self.text_block = Some(TextBlock { x0, x1, y: y0 });
            }
            (1, b't') => {
                let _justify = a.n1();
                let text = a.rest().to_vec();
                let height = self.text_height();
                if let Some(tb) = self.text_block.as_mut() {
                    let (x0, x1, y) = (tb.x0, tb.x1, tb.y);
                    tb.y += height;
                    // As much of the line as fits in the block, at least
                    // a character.
                    let fits = (1..=text.len()).take_while(|&n| self.text_width(&text[..n]) <= (x1 - x0).max(0)).last();
                    self.pos = (x0, y);
                    self.text(&text[..fits.unwrap_or(1).min(text.len())]);
                }
            }
            (1, b'E') => self.text_block = None,
            (1, b'C') => {
                let (x0, y0, x1, y1) = (a.i2(), a.i2(), a.i2(), a.i2());
                self.copy_to_clipboard(x0, y0, x1, y1);
            }
            (1, b'P') => {
                let (x, y, mode) = (a.i2(), a.i2(), a.n2());
                self.paste(x, y, mode);
            }
            (1, b'G') => {
                let (x0, y0, x1, y1) = (a.i2(), a.i2(), a.i2(), a.i2());
                a.skip(2);
                let dest = a.i2();
                self.copy_rows(x0, y0, x1, y1, dest);
            }
            (1, b'B') => {
                let (width, height, orientation, flags, bevel) = (a.n2(), a.n2(), a.n2(), a.n4(), a.n2());
                let mut color = || a.n2() as u8 & 15;
                let (dfore, dback, bright, dark, surface) = (color(), color(), color(), color(), color());
                let group = a.n2();
                let flags2 = a.n2();
                let mut color = || a.n2() as u8 & 15;
                let (underline, corner) = (color(), color());
                self.button = ButtonStyle {
                    width,
                    height,
                    orientation,
                    flags,
                    bevel,
                    dfore,
                    dback,
                    bright,
                    dark,
                    surface,
                    group,
                    flags2,
                    underline,
                    corner,
                };
            }
            (1, b'U') => {
                let (x0, y0, x1, y1, hotkey, flags) = (a.i2(), a.i2(), a.i2(), a.i2(), a.n2(), a.n1());
                a.skip(1);
                let text = a.rest().to_vec();
                let selected = flags & 1 != 0;
                let icon = if let Some(Got::Icon(Some(icon))) = got { icon } else { None };
                // A radio button or a check box drawn selected has its host
                // command processed at once (RIPscrip 1.54, as SyncTERM).
                if let Some(command) = self.draw_button((x0, y0, x1, y1), hotkey.min(255) as u8, selected, &text, icon)
                    && let Some(out) = self.expand_or_ask(s, command, io)
                {
                    io.replies.extend(out);
                }
            }
            (1, b'I') => {
                let (x, y, mode, clip) = (a.i2(), a.i2(), a.n2(), a.n1() == 1);
                a.skip(2);
                if let Some(name) = icon_file(a.rest()) {
                    let icon = if let Some(Got::Icon(icon)) = got { icon } else { None };
                    self.draw_icon(x, y, mode, clip, &name, icon);
                }
            }
            (1, b'W') => {
                a.skip(1);
                if let (Some(name), Some(icon)) = (file_name(a.rest()), self.clipboard.clone()) {
                    // (It may be one that was read ahead.)
                    self.ahead.clear();
                    self.writing = true;
                    let files = io.files();
                    io.syncterm.have_done(icon.2.len(), move || {
                        if let Err(e) = files.save_icon(&name, &icon) {
                            log::warn!("RIP icon {name}: {e:#}");
                        }
                    });
                }
            }
            (1, b'R') => {
                a.skip(8);
                match got {
                    _ if self.scene_depth >= MAX_SCENE_DEPTH => log::warn!("RIP scenes nested too deep"),
                    Some(Got::Scene(Some(data))) => self.scene = Some(data),
                    _ => log::info!("RIP scene {:?} not found", String::from_utf8_lossy(a.rest())),
                }
            }
            (9, 0x1B) => {
                let (mode, protocol, file_type) = (a.n1(), a.n1(), a.n2());
                a.skip(4);
                let rest = a.rest();
                let name = rest.strip_suffix(b"<>").unwrap_or(rest);
                self.writing = false;
                self.block = Some(BlockTransfer {
                    upload: mode == 1,
                    protocol: protocol.min(7) as u8,
                    file_type: file_type.min(5) as u8,
                    name: file_name(name),
                });
            }
            (1, b'D') => {
                let flags = a.digits(3);
                a.skip(2);
                let Some(d) = crate::ripvars::Define::parse(a.rest()) else { return };
                let now = self.vars.get(&d.name).cloned();
                let (save, required, quiet) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                // Not asking: a known variable takes the default, if any.
                if quiet && now.is_some() {
                    if !d.default.is_empty() {
                        self.set_var(&d.name, &d.default, save, io);
                    }
                    return;
                }
                let value = if d.default.is_empty() { now.unwrap_or_default() } else { d.default.clone() };
                let q = Question { name: d.name.clone(), prompt: d.prompt(), value, width: d.width };
                self.ask(q.clone(), Pending::Define { name: d.name, save, required, question: q });
            }
            (1, 0x1B) => {
                let mode = a.n1();
                a.skip(3);
                let text = host_command(a.rest());
                if text.eq_ignore_ascii_case(b"$OFF$") {
                    self.deferred = None;
                } else if mode == 0 {
                    if let Some(out) = self.expand_or_ask(s, text, io) {
                        io.replies.extend(out);
                    }
                } else {
                    self.deferred = Some(text);
                }
            }
            (1, b'F') => {
                let mode = a.n2();
                a.skip(4);
                let Some(name) = file_name(a.rest()) else { return };
                let meta = if let Some(Got::About(meta)) = got { meta } else { None };
                let reply = match (mode, meta) {
                    (0, m) => if m.is_some() { "1" } else { "0" }.to_string(),
                    (1, m) => if m.is_some() { "1\r\n" } else { "0\r\n" }.to_string(),
                    (_, None) => "0\r\n".to_string(),
                    (2, Some(m)) => format!("1.{}\r\n", m.len()),
                    (3, Some(m)) => {
                        format!("1.{}.{}\r\n", m.len(), rip_time(m.modified().unwrap_or(std::time::UNIX_EPOCH)))
                    }
                    (_, Some(m)) => {
                        let t = rip_time(m.modified().unwrap_or(std::time::UNIX_EPOCH));
                        format!("1.{}.{}.{t}\r\n", name.to_ascii_uppercase(), m.len())
                    }
                };
                io.replies.extend_from_slice(reply.as_bytes());
            }
            _ => log::debug!("unhandled RIP command {level}{}", op as char),
        }
    }

    /// `RIP_RESET_WINDOWS`: the windows, palette, mouse areas and screen
    /// back as they start. As in RIPterm (SyncTERM checked it against
    /// RIPterm), the drawing color, the line and fill styles, the font
    /// and the clipboard stay as they were; a font that was missing is
    /// looked for again at its next `|Y`.
    fn reset(&mut self, s: &mut Screen) {
        *self = Rip {
            line: self.line.take(),
            eat_lf: self.eat_lf,
            scene_depth: self.scene_depth,
            vars: std::mem::take(&mut self.vars),
            vars_loaded: self.vars_loaded,
            vars_to_come: self.vars_to_come.take(),
            clicks: std::mem::take(&mut self.clicks),
            todo: std::mem::take(&mut self.todo),
            ahead: std::mem::take(&mut self.ahead),
            writing: self.writing,
            color: self.color,
            fill_color: self.fill_color,
            fill: self.fill,
            user_fill: self.user_fill,
            line_style: self.line_style,
            thick: self.thick,
            xor: self.xor,
            font: self.font,
            font_size: self.font_size,
            vertical: self.vertical,
            // A font found missing is looked for again: the user may
            // have put it in the fonts folder since.
            stroke_fonts: std::mem::take(&mut self.stroke_fonts).map(|f| f.filter(Option::is_some)),
            button: self.button,
            clipboard: self.clipboard.take(),
            pointer: self.pointer,
            ..Rip::default()
        };
        s.set_scroll_region(0, s.rows() - 1);
        (s.left_edge, s.autowrap) = (0, true);
        s.erase_display(2);
        s.move_to(0, 0);
    }

    /// Set a pixel, at viewport coordinates, clipped to the viewport.
    fn plot(&mut self, x: i32, y: i32, c: u8) {
        let v = self.view;
        let (x, y) = (x + v.x0 as i32, y + v.y0 as i32);
        if x < v.x0 as i32 || y < v.y0 as i32 || x > v.x1 as i32 || y > v.y1 as i32 {
            return;
        }
        let p = &mut self.pixels[y as usize * WIDTH + x as usize];
        *p = if self.xor { *p ^ c } else { c };
    }

    fn get(&self, x: i32, y: i32) -> Option<u8> {
        let v = self.view;
        let (x, y) = (x + v.x0 as i32, y + v.y0 as i32);
        (x >= v.x0 as i32 && y >= v.y0 as i32 && x <= v.x1 as i32 && y <= v.y1 as i32)
            .then(|| self.pixels[y as usize * WIDTH + x as usize])
    }

    /// A pixel of the fill pattern: the fill color where its bit is set,
    /// the background (0) elsewhere.
    fn fill_at(&mut self, x: i32, y: i32) {
        let v = self.view;
        let bit = self.fill[(y + v.y0 as i32).rem_euclid(8) as usize] & (0x80 >> (x + v.x0 as i32).rem_euclid(8));
        let c = if bit != 0 { self.fill_color } else { 0 };
        self.plot(x, y, c);
    }

    /// The current font, if it is a stroked font the user has.
    fn stroke_font(&self) -> Option<Arc<StrokeFont>> {
        self.stroke_fonts.get(self.font)?.clone()?
    }

    /// Text's height in the current font and size.
    fn text_height(&self) -> i32 {
        match (self.font, self.stroke_font()) {
            (0, _) => 8 * self.font_size as i32,
            (_, Some(f)) => font::scale(f.height(), self.font_size),
            (n, None) => font::nominal(n, self.font_size),
        }
    }

    /// Text's width in the current font and size.
    fn text_width(&self, text: &[u8]) -> i32 {
        match (self.font, self.stroke_font()) {
            (0, _) => text.len() as i32 * 8 * self.font_size as i32,
            (_, Some(f)) => f.width(text, self.font_size),
            (n, None) => text.len() as i32 * font::nominal_width(n, self.font_size),
        }
    }

    /// Draw text at the drawing position in the current font, leaving the
    /// background, and move the position past it. Vertical text reads
    /// upwards from the position's row plus the text's length, as RIPterm
    /// puts it.
    fn text(&mut self, text: &[u8]) {
        match (self.font, self.stroke_font()) {
            (0, _) => {
                let h = 8 * self.font_size as i32;
                self.bitmap_text(text, h, h)
            }
            (_, Some(f)) => self.stroke_text(&f, text),
            // Without the font's file: the 8x8 font at about its size, as
            // high and about as wide, so a title is not three times too big
            // and a label stays in its button.
            (n, None) => {
                let (w, h) = (font::nominal_width(n, self.font_size), font::nominal(n, self.font_size));
                self.bitmap_text(text, w, h)
            }
        }
    }

    /// The 8x8 font, each character `w` pixels wide and `h` high.
    fn bitmap_text(&mut self, text: &[u8], w: i32, h: i32) {
        // Glyph pixel `i` covers [i * w / 8, (i + 1) * w / 8) across and
        // [i * h / 8, (i + 1) * h / 8) down.
        let span = |i: i32, n: i32| i * n / 8..(i + 1) * n / 8;
        let (x0, y0) = self.pos;
        let total = text.len() as i32 * w;
        let mut at = if self.vertical { y0 + total } else { x0 };
        for &ch in text {
            for gy in 0..8 {
                let bits = FONT_8X8[ch as usize * 8 + gy as usize];
                for gx in 0..8 {
                    if bits & (0x80 >> gx) == 0 {
                        continue;
                    }
                    for sy in span(gy, h) {
                        for sx in span(gx, w) {
                            // Vertical text is turned a quarter left, its
                            // baseline on the left.
                            let (px, py) = if self.vertical { (x0 + sy - h, at - sx - 1) } else { (at + sx, y0 + sy) };
                            self.plot(px, py, self.color);
                        }
                    }
                }
            }
            at += if self.vertical { -w } else { w };
        }
        self.pos = if self.vertical { (x0 + total, y0) } else { (at, y0) };
    }

    /// A stroked font: each character's strokes as solid thin lines.
    fn stroke_text(&mut self, f: &StrokeFont, text: &[u8]) {
        let size = self.font_size;
        let saved = (self.thick, self.line_style);
        (self.thick, self.line_style) = (false, 0xFFFF);
        let (x0, y0) = self.pos;
        let total = f.width(text, size);
        let mut at = if self.vertical { y0 + total } else { x0 };
        for &ch in text {
            let (ox, oy) = if self.vertical { (x0, at) } else { (at, y0) };
            let mut pen = (ox, oy);
            for stroke in f.strokes(ch, size) {
                let (font::Stroke::Move(sx, sy) | font::Stroke::Line(sx, sy)) = stroke;
                let to = if self.vertical { (ox + sy, oy - sx) } else { (ox + sx, oy + sy) };
                if let font::Stroke::Line(..) = stroke {
                    self.line(pen.0, pen.1, to.0, to.1);
                }
                pen = to;
            }
            at += if self.vertical { -f.advance(ch, size) } else { f.advance(ch, size) };
        }
        (self.thick, self.line_style) = saved;
        self.pos = if self.vertical { (x0 + total, y0) } else { (at, y0) };
    }

    /// A mouse area at (x0, y0, x1, y1) on the screen.
    fn region(&mut self, (x0, y0, x1, y1): (usize, usize, usize, usize), invert: bool, clear: bool, text: Vec<u8>) {
        if self.regions.len() >= MAX_REGIONS {
            return log::debug!("RIP: more than {MAX_REGIONS} mouse areas");
        }
        let (x1, y1) = (x1.max(x0).min(WIDTH - 1), y1.max(y0).min(HEIGHT - 1));
        self.regions.push(MouseRegion { x0, y0, x1, y1, invert, edge: 0, clear, hotkey: None, text, group: None });
    }

    fn copy_to_clipboard(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        let (w, h) = ((x1 - x0 + 1).max(0) as usize, (y1 - y0 + 1).max(0) as usize);
        let data = (0..h as i32)
            .flat_map(|dy| (0..w as i32).map(move |dx| (dx, dy)))
            .map(|(dx, dy)| self.get(x0 + dx, y0 + dy).unwrap_or(0))
            .collect();
        self.clipboard = Some((w, h, data));
    }

    /// Put the clipboard at (x, y): copied, XORed, ORed, ANDed or inverted.
    fn paste(&mut self, x: i32, y: i32, mode: usize) {
        let Some((w, h, data)) = self.clipboard.clone() else { return };
        self.stamp(x, y, mode, w, h, &data);
    }

    /// `1I`: an icon file stamped at (x, y) as [`Rip::paste`] does, and
    /// put on the clipboard too if asked. An icon that would not fit in
    /// the viewport is not drawn; a missing one is a box saying so.
    fn draw_icon(&mut self, x: i32, y: i32, mode: usize, clip: bool, name: &str, icon: Option<Option<Icon>>) {
        match icon {
            Some(icon) => {
                let Some((w, h, px)) = icon else {
                    log::warn!("RIP icon {name}: not an icon file");
                    return;
                };
                let v = self.view;
                if v.x0 + x as usize + w - 1 > v.x1 || v.y0 + y as usize + h - 1 > v.y1 {
                    return;
                }
                self.stamp(x, y, mode, w, h, &px);
                if clip {
                    self.clipboard = Some((w, h, px));
                }
            }
            None => {
                let label = format!("Icon {}", name.to_ascii_uppercase());
                let saved =
                    (self.color, self.line_style, self.thick, self.font, self.font_size, self.vertical, self.xor);
                (self.color, self.line_style, self.thick, self.font, self.font_size, self.vertical, self.xor) =
                    (12, 0xCCCC, false, 0, 1, false, false);
                let width = 8 * label.len().max(13) as i32;
                let (x1, y1) = (x + width + 24, y + 37);
                self.polyline(&[(x, y), (x1, y), (x1, y1), (x, y1)], true);
                for (text, dy) in [(label.as_bytes(), 6), (b"not available".as_slice(), 20)] {
                    self.pos = (x + (x1 - x + 1 - 8 * text.len() as i32) / 2, y + dy);
                    self.text(text);
                }
                (self.color, self.line_style, self.thick, self.font, self.font_size, self.vertical, self.xor) = saved;
                if clip {
                    self.copy_to_clipboard(x, y, x1, y1);
                }
            }
        }
    }

    fn stamp(&mut self, x: i32, y: i32, mode: usize, w: usize, h: usize, data: &[u8]) {
        let xor = self.xor;
        self.xor = false;
        for dy in 0..h {
            for dx in 0..w {
                let (px, py) = (x + dx as i32, y + dy as i32);
                let (src, dst) = (data[dy * w + dx], self.get(px, py).unwrap_or(0));
                let c = match mode {
                    1 => dst ^ src,
                    2 => dst | src,
                    3 => dst & src,
                    4 => !src & 15,
                    _ => src,
                };
                self.plot(px, py, c);
            }
        }
        self.xor = xor;
    }

    /// `1G`: copy lines y0..=y1 (columns x0..=x1) to start at line `dest`.
    fn copy_rows(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, dest: i32) {
        let clipboard = self.clipboard.take();
        self.copy_to_clipboard(x0, y0, x1, y1);
        self.paste(x0, dest, 0);
        self.clipboard = clipboard;
    }

    /// `1U`: a button in the current style (see [`ButtonStyle`]), with a
    /// mouse area when it has a host command. Its text is
    /// `icon<>label<>command`, and `icon` the icon it names. Drawn as
    /// icy_engine and SyncTERM draw them. A radio button or a check box (the
    /// style's group) may be drawn `selected`, inverted; then its command is
    /// returned, to be processed at once. (Other buttons ignore `selected`,
    /// as RIPscrip says.)
    fn draw_button(
        &mut self,
        (x0, y0, x1, y1): (i32, i32, i32, i32),
        hotkey: u8,
        selected: bool,
        text: &[u8],
        icon: Option<Icon>,
    ) -> Option<Vec<u8>> {
        let st = self.button;
        let mut parts = split_on(text, b"<>").skip(1);
        let (label, command) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let clip = if st.flags & button::CLIPBOARD != 0 {
            // A clipboard button with nothing on the clipboard is not drawn.
            Some(self.clipboard.clone()?)
        } else {
            None
        };
        // A size from the style; else the corner given; else the picture's.
        let picture = icon.as_ref().or(clip.as_ref()).map(|(w, h, _)| (*w as i32, *h as i32));
        let (x1, y1) = if st.width > 0 && st.height > 0 {
            (x0 + st.width as i32 - 1, y0 + st.height as i32 - 1)
        } else {
            let (w, h) = picture.unwrap_or((st.width as i32, st.height as i32));
            (if x1 != 0 { x1 } else { x0 + w - 1 }, if y1 != 0 { y1 } else { y0 + h - 1 })
        };
        let (width, height) = (x1 - x0 + 1, y1 - y0 + 1);
        let saved = (self.fill, self.fill_color, self.color, self.line_style, self.thick, self.xor, self.vertical);
        (self.fill, self.line_style, self.thick, self.xor, self.vertical) =
            (FILL_PATTERNS[1], 0xFFFF, false, false, false);
        let (br, dk, cc) = (st.bright, st.dark, st.corner);
        // The bevel: light along the top and left, dark along the others.
        if st.flags & button::BEVEL != 0 {
            for i in 1..=st.bevel as i32 {
                self.edge((x0 - i, y0 - i, x1 + i, y1 + i), br, dk, cc);
            }
        }
        self.fill_color = st.surface;
        self.bar(x0, y0, x1, y1);
        if let Some((w, h, px)) = icon.or(clip) {
            self.stamp(x0, y0, 0, w, h, &px);
        }
        if st.flags & button::SUNKEN != 0 {
            self.edge((x0, y0, x1, y1), dk, br, cc);
        }
        if st.flags & button::CHISEL != 0 {
            let (xi, yi) = chisel_inset(height);
            let (l, t, r, b) = (x0 + xi, y0 + yi, x1 - xi, y1 - yi);
            for (a, b2, c) in [
                ((l, t), (r, t), dk),
                ((l, t), (l, b), dk),
                ((l + 1, b - 1), (r - 1, b - 1), dk),
                ((r - 1, t + 2), (r - 1, b - 1), dk),
                ((l + 1, t + 1), (r, t + 1), br),
                ((l + 1, t + 1), (l + 1, b), br),
                ((l + 1, b), (r, b), br),
                ((r, t + 1), (r, b), br),
            ] {
                self.color = c;
                self.line(a.0, a.1, b2.0, b2.1);
            }
        }
        // A recess round the whole button, its bevel included.
        if st.flags & button::RECESS != 0 {
            let e = if st.flags & button::BEVEL != 0 { st.bevel as i32 } else { 0 } + 2;
            let (l, t, r, b) = (x0 - e, y0 - e, x1 + e, y1 + e);
            self.edge((l, t, r, b), dk, br, cc);
            self.color = 0;
            self.polyline(&[(l + 1, t + 1), (r - 1, t + 1), (r - 1, b - 1), (l + 1, b - 1)], true);
        }
        if !label.is_empty() {
            let (lw, lh) = (self.text_width(label), self.text_height());
            let across = |w: i32| {
                if st.flags2 & button::LEFT != 0 {
                    x0
                } else if st.flags2 & button::RIGHT != 0 {
                    x0 + w - lw
                } else {
                    x0 + (w - lw) / 2
                }
            };
            let pictured = st.flags & (button::CLIPBOARD | button::ICON) != 0;
            let (tx, ty) = match st.orientation {
                0 => (across(width), y0 - lh - 2),
                1 => (x0 - lw - 2, y0 + (height - lh) / 2),
                3 => (x0 + width + 2, y0 + (height - lh) / 2),
                4 => (across(width), y0 + height + if pictured { 4 } else { 2 }),
                _ => {
                    // Centred on the capitals, not the whole cell.
                    let (top, metric) = self.label_metrics();
                    let mut y = y0 + (height - metric) / 2 + 1;
                    let plain = st.flags & button::PLAIN != 0;
                    if st.flags & button::ICON != 0
                        || plain && st.flags & button::MOUSE == 0
                        || plain && self.font == 0 && height <= 10
                    {
                        y -= 1;
                    }
                    (x0 + (width - lw) / 2, y - top)
                }
            };
            self.button_label(label, (tx, ty), hotkey);
        }
        (self.fill, self.fill_color, self.color, self.line_style, self.thick, self.xor, self.vertical) = saved;
        let v = self.view;
        let at = |p: i32, o: usize| (p + o as i32).max(0) as usize;
        let area = (at(x0, v.x0), at(y0, v.y0), at(x1, v.x0), at(y1, v.y0));
        let edge = if st.flags & button::BEVEL != 0 { st.bevel } else { 0 };
        // A radio button, else a check box (a style can't be both).
        let group = match (st.flags & button::RADIO != 0, st.flags2 & button::CHECK_BOX != 0) {
            (false, false) => None,
            (radio, _) => Some(Group { number: st.group, radio, selected }),
        };
        // A button in a group is clicked to choose it, command or none.
        let mouse = group.is_some() && st.flags & button::MOUSE != 0;
        if !command.is_empty() || mouse {
            let invert = st.flags & button::INVERT != 0;
            self.region(area, invert, false, host_command(command));
            if let Some(r) = self.regions.last_mut() {
                r.hotkey = (hotkey != 0).then_some(hotkey);
                r.edge = edge;
                r.group = group;
            }
        }
        if !group.is_some_and(|g| g.selected) {
            return None;
        }
        self.invert_box(area, edge);
        // A template (RIPscrip's `[n:]`) is not BadTerm's yet: not sent.
        (!command.is_empty() && !command.starts_with(b"[")).then(|| host_command(command))
    }

    /// A rectangle's edges: `light` along the top and left, `dark` along
    /// the others, the corners in `corner`.
    fn edge(&mut self, (l, t, r, b): (i32, i32, i32, i32), light: u8, dark: u8, corner: u8) {
        for ((ax, ay), (bx, by), c) in
            [((l, t), (r, t), light), ((l, t), (l, b), light), ((r, b), (r, t), dark), ((r, b), (l, b), dark)]
        {
            self.color = c;
            self.line(ax, ay, bx, by);
        }
        for (x, y) in [(l, t), (r, t), (l, b), (r, b)] {
            self.plot(x, y, corner);
        }
    }

    /// The label's top and height for centring: the capitals', as RIPterm
    /// centres them.
    fn label_metrics(&self) -> (i32, i32) {
        match (self.font, self.stroke_font()) {
            (0, _) => (0, 7 * self.font_size as i32),
            (_, Some(f)) => {
                let s = self.font_size;
                let height = font::scale(f.height(), s);
                let top = height - font::scale(f.capital_height(), s);
                let base = height - font::scale(f.base_height(), s);
                (top, base - top + 1)
            }
            (n, None) => (0, font::nominal(n, self.font_size)),
        }
    }

    /// A button's label in its colors: its shadow, if the style has one,
    /// and its hot key underlined or highlighted.
    fn button_label(&mut self, label: &[u8], (tx, ty): (i32, i32), hotkey: u8) {
        let st = self.button;
        if st.flags & button::SHADOW != 0 {
            self.color = st.dback;
            self.pos = (tx + 1, ty + 1);
            self.text(label);
        }
        self.color = st.dfore;
        self.pos = (tx, ty);
        self.text(label);
        let marked = st.flags & button::UNDERLINE != 0 || st.flags2 & button::HIGHLIGHT != 0;
        let at = label.iter().position(|c| c.eq_ignore_ascii_case(&hotkey));
        let (Some(i), true) = (at.filter(|_| hotkey != 0 && hotkey != 255), marked) else { return };
        let (before, key) = (self.text_width(&label[..i]), &label[i..=i]);
        if st.flags2 & button::HIGHLIGHT != 0 {
            self.color = st.underline;
            self.pos = (tx + before, ty);
            self.text(key);
        }
        if st.flags & button::UNDERLINE != 0 {
            let kw = self.text_width(key);
            let y = match self.stroke_font().filter(|_| self.font != 0) {
                Some(f) => ty + font::scale(f.height(), self.font_size) + 2,
                None => ty + self.text_height() + 1,
            };
            if st.flags & button::SHADOW != 0 {
                self.color = st.dark;
                self.line(tx + before + 1, y + 1, tx + before + kw - 1, y + 1);
            }
            self.color = st.underline;
            self.line(tx + before, y, tx + before + kw - 2, y);
        }
    }

    /// A key the user typed, when RIP hot keys are on: what to send in its
    /// place, if it is a button's hot key (the button's command, its
    /// variables filled in).
    pub fn hotkey(&mut self, s: &mut Screen, key: u8, io: &mut Io) -> Option<Vec<u8>> {
        if !self.hotkeys || key == 0 {
            return None;
        }
        let text = self
            .regions
            .iter()
            .find(|r| r.hotkey.is_some_and(|h| h == 255 || h.eq_ignore_ascii_case(&key)))?
            .text
            .clone();
        // Taken: nothing is sent yet if the user must answer a question.
        Some(self.expand_or_ask(s, text, io).unwrap_or_default())
    }
}

/// How far a chiselled button's groove is inside its edge, by its height.
fn chisel_inset(height: i32) -> (i32, i32) {
    const BY_HEIGHT: [(i32, (i32, i32)); 8] = [
        (12, (1, 1)),
        (25, (3, 2)),
        (40, (4, 3)),
        (75, (6, 5)),
        (150, (7, 5)),
        (200, (8, 6)),
        (250, (10, 7)),
        (300, (11, 8)),
    ];
    BY_HEIGHT.iter().find(|(below, _)| height < *below).map_or((13, 9), |(_, inset)| *inset)
}

/// A host command's text, with `^M`-style control characters made real.
/// Whether a mouse area looks otherwise while it is held down: inverted, if
/// it inverts; a radio button or a check box as it would be chosen (a radio
/// button already selected stays as it is).
fn held_looks_otherwise(r: &MouseRegion) -> bool {
    match r.group {
        Some(g) => !(g.radio && g.selected),
        None => r.invert,
    }
}

fn host_command(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        match (text[i], text.get(i + 1)) {
            (b'^', Some(&c)) if (b'@'..=b'_').contains(&c.to_ascii_uppercase()) => {
                out.push(c.to_ascii_uppercase() - b'@');
                i += 2;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn split_on<'a>(text: &'a [u8], sep: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
    let mut rest = Some(text);
    std::iter::from_fn(move || {
        let r = rest?;
        match r.windows(sep.len()).position(|w| w == sep) {
            Some(i) => {
                rest = Some(&r[i + sep.len()..]);
                Some(&r[..i])
            }
            None => {
                rest = None;
                Some(r)
            }
        }
    })
}

/// A command's parameters: MegaNums (base 36) and the text after them.
struct Args<'a>(&'a [u8]);

impl Args<'_> {
    fn digits(&mut self, n: usize) -> usize {
        let (head, tail) = self.0.split_at(n.min(self.0.len()));
        self.0 = tail;
        head.iter().fold(0, |v, &c| {
            let d = match c {
                b'0'..=b'9' => c - b'0',
                b'A'..=b'Z' => c - b'A' + 10,
                b'a'..=b'z' => c - b'a' + 10,
                _ => 0,
            };
            v * 36 + d as usize
        })
    }

    fn n1(&mut self) -> usize {
        self.digits(1)
    }

    fn n2(&mut self) -> usize {
        self.digits(2)
    }

    fn n4(&mut self) -> usize {
        self.digits(4)
    }

    fn i2(&mut self) -> i32 {
        self.n2() as i32
    }

    fn skip(&mut self, n: usize) {
        self.0 = &self.0[n.min(self.0.len())..];
    }

    fn rest(&self) -> &[u8] {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ansi::{Encoding, Terminal};

    fn term(data: &[u8]) -> Terminal {
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.feed(data);
        t
    }

    /// Fed, and all that came of it done: read, drawn and written.
    fn feed(t: &mut Terminal, data: &[u8]) {
        t.feed(data);
        let begun = std::time::Instant::now();
        while t.showing() {
            assert!(begun.elapsed().as_secs() < 20, "it never came");
            std::thread::sleep(std::time::Duration::from_micros(200));
            t.poll(std::time::Instant::now());
        }
        t.syncterm.have_found(|| ()).recv().unwrap();
        t.poll(std::time::Instant::now());
    }

    fn px(t: &Terminal, x: usize, y: usize) -> u8 {
        t.rip().expect("RIP is on").pixels()[y * WIDTH + x]
    }

    #[test]
    fn megnums_and_escapes() {
        let mut a = Args(b"0A1Z00hello\\|");
        assert_eq!((a.n2(), a.n2(), a.n2()), (10, 71, 0));
        assert_eq!(host_command(b"go^m"), b"go\r");
        assert_eq!(split_on(b"a<>b<>c", b"<>").collect::<Vec<_>>(), [b"a" as &[u8], b"b", b"c"]);
    }

    #[test]
    fn draws_lines_bars_and_text_beside_ansi() {
        // Yellow (14) line, a red bar, then text on the text screen.
        let t = term(b"!|c0E|L00000A00|S0104|B0A0A0F0F\r\nHello\r\n");
        assert_eq!((px(&t, 0, 0), px(&t, 10, 0), px(&t, 11, 0)), (14, 14, 0));
        assert_eq!((px(&t, 12, 12), px(&t, 16, 16)), (4, 0));
        assert_eq!(Screen::row_text(t.screen.row(0)).trim_end(), "Hello");
        // `!` not followed by `|` is just text.
        let t = term(b"!Hi\r\n");
        assert_eq!(Screen::row_text(t.screen.row(0)).trim_end(), "!Hi");
    }

    #[test]
    fn continuation_fill_and_reset() {
        // A rectangle, continued over a line break, then flood its inside.
        let t = term(b"!|c0F|R0A0A1414|S01\\\r\n02|F0F0F0F\r\n");
        assert_eq!((px(&t, 10, 10), px(&t, 15, 15), px(&t, 39, 39), px(&t, 50, 50)), (15, 2, 2, 0));
        let t = term(b"!|c0F|L00000Z00|*\r\n");
        assert_eq!(px(&t, 5, 0), 0);
    }

    #[test]
    fn buttons_and_mouse_regions() {
        // Bevelled (flag 512), 2 wide.
        let t = term(b"!|1B00000000E802000F0F0807000000000000|1U0A0A1E140000<>OK<>yes^M\r\n");
        let rip = t.rip().unwrap();
        assert_eq!(rip.click(15, 15), Some(b"yes\r".to_vec()));
        assert_eq!(rip.click(100, 100), None);
        // The surface is light gray (7), the bevel white above and left.
        assert_eq!(px(&t, 11, 19), 7);
        assert_eq!(px(&t, 9, 12), 15);
        let t = term(b"!|1M00000010101100000say hi\r\n");
        assert_eq!(t.rip().unwrap().click(5, 5), Some(b"say hi".to_vec()));
        let t = term(b"!|1M00000010101100000say hi\r\n!|1K\r\n");
        assert_eq!(t.rip().unwrap().click(5, 5), None);
    }

    #[test]
    fn icons_scenes_and_file_queries() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.syncterm.cache_dir = Some(dir.clone());
        // A 10x3 bar of color 9 (odd width: planes pad to a byte), copied
        // and written out as an icon.
        feed(&mut t, b"!|S0109|B00000902|1C00000902|1W0BAR.ICN\r\n");
        let icn = std::fs::read(dir.join("RIP/BAR.ICN")).unwrap();
        assert_eq!(icn.len(), 4 + 2 * 4 * 3);
        assert_eq!(decode_icon(&icn), Some((10, 3, vec![9; 30])));
        // Loaded elsewhere (any case, the extension added), XORed.
        feed(&mut t, b"!|*|S0103|B0K0K0K0K|1I0K0K01000bar\r\n");
        assert_eq!((px(&t, 20, 20), px(&t, 21, 20), px(&t, 29, 22), px(&t, 30, 22)), (3 ^ 9, 9, 9, 0));
        // Too near the edge: not drawn.
        feed(&mut t, b"!|1IHN0000000BAR\r\n");
        assert_eq!(px(&t, 636, 0), 0);
        // A missing icon is a dashed red box (a dash starts two pixels in).
        feed(&mut t, b"!|*|1I0A0A00000NONE\r\n");
        assert_eq!((px(&t, 10, 10), px(&t, 12, 10), px(&t, 10, 12)), (0, 12, 12));
        // File queries.
        let _ = t.take_replies();
        feed(&mut t, b"!|1F000000BAR.ICN|1F010000nope.icn|1F020000bar.icn\r\n");
        assert_eq!(t.take_replies(), b"10\r\n1.28\r\n");
        feed(&mut t, b"!|1F040000BAR.ICN|1F000000../x\r\n");
        let r = String::from_utf8(t.take_replies()).unwrap();
        assert!(r.starts_with("1.BAR.ICN.28.") && r.ends_with("\r\n") && r.len() == 13 + 17 + 2, "{r}");
        // A scene file plays inline, text and graphics, and what follows
        // comes after it.
        std::fs::write(dir.join("RIP/HELLO.RIP"), b"!|c0E|L00000500\r\nfrom the scene\r\n").unwrap();
        feed(&mut t, b"!|*|1R00000000hello.rip\r\nafter\r\n");
        assert_eq!(px(&t, 3, 0), 14);
        assert_eq!(Screen::row_text(t.screen.row(0)).trim_end(), "from the scene");
        assert_eq!(Screen::row_text(t.screen.row(1)).trim_end(), "after");
        // One that plays itself stops.
        std::fs::write(dir.join("RIP/LOOP.RIP"), b"!|1R00000000LOOP.RIP\r\n").unwrap();
        feed(&mut t, b"!|1R00000000LOOP.RIP\r\n");
        let _ = std::fs::remove_dir_all(&dir);
        // Local time: whatever the zone, its shape, and the minutes and
        // seconds (zones differ by whole quarter hours).
        let t = rip_time(std::time::UNIX_EPOCH + std::time::Duration::from_secs(951_782_400 + 3725));
        assert_eq!((t.len(), &t[2..3], &t[5..6], &t[8..9], &t[14..]), (17, "/", "/", ".", ":05"), "{t}");
        assert_eq!(file_name(b"a/b"), None);
        assert_eq!((file_name(b"COM1.ICN"), file_name(b"aux .icn")), (None, None));
        assert_eq!(file_name(b" x.icn "), Some("x.icn".into()));
    }

    /// What comes after an icon or a scene waits while that is read, wherever it
    /// is from, and is drawn over it: at the end all is as if it had been read
    /// at once.
    #[test]
    fn what_follows_a_file_waits_for_it() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("RIP")).unwrap();
        let nine = encode_icon(8, 8, &[9; 64]);
        std::fs::write(dir.join("RIP/NINE.ICN"), &nine).unwrap();
        std::fs::write(dir.join("RIP/LARGE.ICN"), encode_icon(640, 500, &[3; 640 * 500])).unwrap();
        std::fs::write(dir.join("RIP/variables.ini"), "NAME=Ann\n").unwrap();
        // A scene in a scene, each with a line over its icon, and text.
        let inner = b"in\r\n!|1I0K0000000NINE|c04|L0K000R00\r\nout\r\n";
        let outer = b"!|1I0A0000000NINE|1R00000000INNER.RIP\r\n!|c02|L0A000H00\r\nouter\r\n";
        std::fs::write(dir.join("RIP/INNER.RIP"), inner).unwrap();
        std::fs::write(dir.join("RIP/OUTER.RIP"), outer).unwrap();
        let script: &[&[u8]] = &[
            b"first\r\n!|1M000A0A10101000000hi $NAME$|1I000000000NINE|c01|L00000700\r\n",
            b"!|1R00000000OUTER.RIP\r\nafter\x1b[6n\r\n",
            // Written, then read; and what was there before is not what is.
            b"!|1C0A000H07|1W0NEW.ICN|1I100000000NEW|1C00000707|1W0NEW.ICN|1I1A0000000NEW|1F020000NEW.ICN\r\n",
            b"!|1I000000100LARGE|1I001000100LARGE|1R00000000NONE.RIP\r\nend",
        ];
        for at_once in [true, false] {
            let mut t = Terminal::new(COLS, ROWS, 0);
            t.encoding = Encoding::Rip;
            t.start_emulation();
            t.syncterm.cache_dir = Some(dir.clone());
            t.syncterm.at_once = at_once;
            let (gate, shut) = channel::<()>();
            if at_once {
                drop(gate);
            } else {
                t.syncterm.have_done(0, move || _ = shut.recv());
                script.iter().for_each(|s| t.feed(s));
                t.poll(std::time::Instant::now());
                // The first icon is not here: nothing after it is, either. A
                // click is not sent without the user's name.
                assert_eq!((px(&t, 0, 0), px(&t, 0, 1)), (0, 0));
                assert!(t.showing() && Screen::row_text(t.screen.row(1)).trim_end().is_empty());
                assert_eq!(t.rip_press(12, 12), None);
                assert!(t.take_replies().is_empty() && t.take_events().is_empty());
                drop(gate);
            }
            for s in script.iter().filter(|_| at_once) {
                t.feed(s);
            }
            feed(&mut t, b"");
            let rows: Vec<String> = (0..6).map(|y| Screen::row_text(t.screen.row(y)).trim_end().to_string()).collect();
            assert_eq!(rows, ["first", "in", "out", "outer", "after", "end"], "{at_once}");
            let colors = [(0, 0), (0, 1), (10, 0), (10, 1), (20, 0), (20, 1), (36, 0), (36, 1), (46, 0), (46, 1)];
            assert_eq!(colors.map(|(x, y)| px(&t, x, y)), [1, 9, 2, 9, 4, 9, 2, 9, 1, 9], "{at_once}");
            let replies = String::from_utf8(t.take_replies()).unwrap();
            let clicked = if at_once { "" } else { "hi Ann" };
            assert_eq!(replies, format!("{clicked}\x1b[5;6R1.{}\r\n", nine.len()), "{at_once}");
            assert_eq!(t.rip_press(12, 12), Some(b"hi Ann".to_vec()));
            assert_eq!(t.rip().unwrap().scene_depth, 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file transfer that starts behind an icon gets all that came after it,
    /// however much that is.
    #[test]
    fn a_transfer_has_all_that_came_after_it() {
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.syncterm.cache_dir = Some(std::env::temp_dir().join(format!("badterm-rip-rest-{}", std::process::id())));
        let (gate, shut) = channel::<()>();
        t.syncterm.have_done(0, move || _ = shut.recv());
        t.feed(b"text\r\n!|1I000000000NONE|9\x1b07000000<>\r\n");
        let rest: Vec<u8> = (0..50_000u32).flat_map(u32::to_le_bytes).collect();
        rest.chunks(9000).for_each(|part| t.feed(part));
        assert!(t.take_rip_block().is_none());
        drop(gate);
        feed(&mut t, b"");
        let (block, after) = t.take_rip_block().expect("it starts");
        assert!(!block.upload && after == rest, "{} of {}", after.len(), rest.len());
    }

    #[test]
    fn text_variables() {
        use crate::ansi::TermEvent;
        let dir = std::env::temp_dir().join(format!("badterm-ripvars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.syncterm.cache_dir = Some(dir.clone());
        // A query of built-in variables, answered at once.
        feed(&mut t, b"!|1\x1b0000$RIPVER$ at $XY$^m\r\n");
        assert_eq!(t.take_replies(), b"RIPSCRIP015400 at 0000:0000\r");
        // A defined variable, saved, asked about first.
        feed(&mut t, b"!|1D00100NAME,20:?Your name?Ann\r\n");
        let q = match t.take_events().pop() {
            Some(TermEvent::RipQuestion(q)) => q,
            other => panic!("{other:?}"),
        };
        assert_eq!((q.name.as_str(), q.prompt.as_str(), q.value.as_str(), q.width), ("NAME", "Your name", "Ann", 20));
        t.rip_answer(Some("Bob".into()));
        feed(&mut t, b"");
        assert!(std::fs::read_to_string(dir.join("RIP/variables.ini")).unwrap().contains("NAME=Bob"));
        // A button sends it, and the mouse position; it beeps.
        feed(&mut t, b"!|1M00000010101100000hi $name$ $X$$BEEP$\r\n");
        assert_eq!(t.rip_press(5, 7), Some(b"hi Bob 0005".to_vec()));
        assert!(matches!(&t.take_events()[..], [TermEvent::Audio(crate::audio::AudioOp::Queue { channel: 1, .. })]));
        // One not known yet is asked for, and the query sent after.
        feed(&mut t, b"!|1\x1b0000age=$AGE$\r\n");
        assert!(t.take_replies().is_empty());
        assert!(matches!(t.take_events().pop(), Some(TermEvent::RipQuestion(q)) if q.name == "AGE"));
        t.rip_answer(Some("42".into()));
        assert_eq!(t.take_replies(), b"age=42");
        // A new terminal reads the saved one; quietly defined, it stays.
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.syncterm.cache_dir = Some(dir.clone());
        feed(&mut t, b"!|1D00400NAME:\r\n!|1\x1b0000$NAME$\r\n");
        assert_eq!(t.take_replies(), b"Bob");
        // A deferred query goes with a click outside the buttons.
        feed(&mut t, b"!|1\x1b1000clicked $XY$\r\n");
        assert_eq!(t.rip_press(300, 200), Some(b"clicked 0300:0200".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn circles_are_bgis_so_fills_stay_inside() {
        // From dragon01.rip: an eye (a circle of radius 6), a black pixel the
        // artist put just below it, then the eye filled red. BGI's circle is
        // 4 high on the EGA, so the pixel is outside it and the fill stays in.
        let t = term(b"!|c0F|CEY1606|c00|XEX1B|S010C|FEY160F\r\n");
        assert_eq!(px(&t, 538, 42), 12);
        assert_eq!((px(&t, 0, 0), px(&t, 538, 60)), (0, 0), "the fill escaped");
        // Its pixels: 6 across and 4 down, as BGI's integer circle has them.
        assert_eq!((px(&t, 544, 42), px(&t, 545, 42), px(&t, 538, 46), px(&t, 538, 47)), (15, 0, 15, 0));
    }

    #[test]
    fn stroked_fonts_come_from_the_fonts_folder() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-fonts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Font 2 is Borland's LITT.CHR, found in any case.
        std::fs::write(dir.join("litt.chr"), font::tests::sample_font()).unwrap();
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.fonts_dir = Some(dir.clone());
        t.start_emulation();
        // 'A' is a caret 10 wide and 20 high (25 with the descender), 'B'
        // a bar; at size 4 they are their own size, from (10, 10).
        feed(&mut t, b"!|Y020004|@0A0AAB\r\n");
        assert_eq!((px(&t, 10, 35), px(&t, 15, 15), px(&t, 20, 35), px(&t, 15, 30)), (15, 15, 15, 0));
        assert_eq!((px(&t, 22, 25), px(&t, 34, 25)), (15, 15));
        let _ = std::fs::remove_dir_all(&dir);
        // Without the file, the 8x8 font at about the font's size (Small is
        // 9 high at size 4), not four times the 8x8 font's.
        let t = term(b"!|Y020004|@0A0AA\r\n");
        let lit = |y0: usize, y1: usize| (y0..y1).any(|y| (0..60).any(|x| px(&t, x, y) != 0));
        assert!(lit(10, 19) && !lit(19, 60));
    }

    #[test]
    fn a_held_click_shows_inverted_and_is_sent_when_let_go() {
        // A white bar, and over it an area shown inverted while it is held
        // (clk 1): (0, 0) to (10, 10).
        let mut t = term(b"!|c0F|S010F|B00002S2S|1M0000000A0A1000000one^m\r\n");
        let before = t.rip().unwrap().pixels().to_vec();
        let inverted = |t: &Terminal, (x0, y0, x1, y1): (usize, usize, usize, usize)| {
            let p = t.rip().unwrap().pixels();
            (0..HEIGHT).all(|y| {
                (0..WIDTH).all(|x| {
                    let inside = (x0..=x1).contains(&x) && (y0..=y1).contains(&y);
                    p[y * WIDTH + x] == if inside { before[y * WIDTH + x] ^ 0x0F } else { before[y * WIDTH + x] }
                })
            })
        };
        // Down: shown inverted, nothing sent yet.
        assert!(t.rip_down(5, 5));
        assert!(inverted(&t, (0, 0, 10, 10)), "not inverted while held");
        assert!(t.take_replies().is_empty());
        // Up on it: drawn back, and sent.
        assert_eq!(t.rip_up(Some((6, 6))), Some(b"one\r".to_vec()));
        assert_eq!(t.rip().unwrap().pixels(), &before[..]);
        // Slid off it before letting go, or off the graphics: drawn back,
        // and nothing is sent.
        for off in [Some((200, 200)), None] {
            assert!(t.rip_down(5, 5));
            assert_eq!(t.rip_up(off), None);
            assert_eq!(t.rip().unwrap().pixels(), &before[..]);
        }
        // Where there is nothing to click, nothing is held.
        assert!(!t.rip_down(300, 300));
        assert_eq!(t.rip_up(Some((300, 300))), None);
        // A button that inverts (flag 2) is inverted with its bevel (2).
        let mut t = term(b"!|1B00000200EA020F000F080700000000000000|1U1E0A2S1E0000<>B<>two^m\r\n");
        let before = t.rip().unwrap().pixels().to_vec();
        assert!(t.rip_down(75, 30));
        let p = t.rip().unwrap().pixels();
        let flipped = |x: usize, y: usize| p[y * WIDTH + x] == before[y * WIDTH + x] ^ 0x0F;
        assert!(flipped(48, 8) && flipped(102, 52) && flipped(75, 30) && !flipped(47, 8) && !flipped(103, 52));
        assert_eq!(t.rip_up(Some((75, 30))), Some(b"two\r".to_vec()));
        assert_eq!(t.rip().unwrap().pixels(), &before[..]);
        // Areas taken away while one is held: it is drawn back first.
        assert!(t.rip_down(75, 30));
        t.feed(b"!|1K\r\n");
        assert_eq!(t.rip().unwrap().pixels(), &before[..]);
        assert_eq!(t.rip_up(Some((75, 30))), None);
    }

    #[test]
    fn mouse_variables_say_where_the_pointer_is() {
        let mut t = term(b"");
        t.rip_pointer(320, 175);
        t.feed(b"!|1\x1b0000Q3 $X$ $Y$ $XY$ $XYM$ $M$^M\r\n");
        assert_eq!(t.take_replies(), b"Q3 0320 0175 0320:0175 0320:0175:000 000\r");
        // What a click sends has the click's own place, the left button
        // down.
        t.feed(b"!|1M0000000A0A0000000at $XY$ $M$\r\n");
        assert_eq!(t.rip_press(5, 6), Some(b"at 0005:0006 100".to_vec()));
        // And after it, the pointer's again.
        t.rip_pointer(7, 8);
        t.feed(b"!|1\x1b0000$XYM$\r\n");
        assert_eq!(t.take_replies(), b"0007:0008:000");
    }

    #[test]
    fn rip_sounds_are_syncterm_s_six_effects() {
        use crate::ansi::TermEvent;
        use crate::audio::{AudioOp, RATE};
        // What each one plays, on the effects channel (1): one channel of it.
        let heard = |name: &str| -> Vec<i16> {
            let mut t = term(b"");
            t.feed(format!("!|1\x1b0000${name}$\r\n").as_bytes());
            match &t.take_events()[..] {
                [TermEvent::Audio(AudioOp::Queue { channel: 1, sound, .. })] => {
                    // (Its length is said before it is made.)
                    let said = sound.frames();
                    assert_eq!(said, sound.wait().len() / 2, "{name}");
                    sound.wait().iter().step_by(2).copied().collect()
                }
                other => panic!("{name}: {other:?}"),
            }
        };
        // Its pitch over frames `a..b`, by upward zero crossings.
        let hz = |pcm: &[i16], a: usize, b: usize| {
            let up = pcm[a..b].windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
            (up * RATE as usize / (b - a)) as i32
        };
        let ms = |n: usize| n * RATE as usize / 1000;
        // $BEEP$ 1000 Hz for 75 ms; $BLIP$ 50 Hz for 25 ms.
        let beep = heard("BEEP");
        assert_eq!(beep.len(), ms(75));
        assert!((hz(&beep, 0, beep.len()) - 1000).abs() < 30, "{}", hz(&beep, 0, beep.len()));
        assert_eq!(heard("BLIP").len(), ms(25));
        // $ALARM$: three times 320 Hz for 200 ms, then 160 Hz for 425.
        let alarm = heard("ALARM");
        let (a, b) = (ms(200), ms(425));
        assert_eq!(alarm.len(), 3 * (a + b));
        for i in 0..3 {
            let at = i * (a + b);
            assert!((hz(&alarm, at, at + a) - 320).abs() < 15, "{}", hz(&alarm, at, at + a));
            assert!((hz(&alarm, at + a, at + a + b) - 160).abs() < 10, "{}", hz(&alarm, at + a, at + a + b));
        }
        // $MUSIC$: four warbles in 360 ms, each starting high.
        let music = heard("MUSIC");
        assert_eq!(music.len(), 15872);
        assert!(hz(&music, 0, 1000) > 1000 && hz(&music, 2000, 3000) < 1000);
        // $PHASER$ sweeps down, $REVPHASER$ up, a quarter second each.
        let (down, up) = (heard("PHASER"), heard("REVPHASER"));
        assert_eq!((down.len(), up.len()), (10760, 10760));
        assert!(hz(&down, 0, 1000) > 2000 && hz(&down, 9760, 10760) < 400);
        assert!(hz(&up, 0, 1000) < 400 && hz(&up, 9760, 10760) > 2000);
        // With the BBS's sounds off (Alt-M), nothing, not even the bell.
        let mut t = term(b"");
        t.music_enabled = false;
        t.feed(b"!|1\x1b0000$ALARM$\r\n");
        assert!(t.take_events().is_empty());
    }

    #[test]
    fn fonts_put_in_the_folder_during_a_call_are_used_by_the_next_scene() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-fonts-later-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.fonts_dir = Some(dir.clone());
        t.start_emulation();
        // Not there yet: the 8x8 stand-in (a solid block of an 'A' has
        // pixels where the caret's thin lines have none).
        let scene = b"!|*|Y020004|@0A0AA\r\n";
        feed(&mut t, scene);
        let caret = |t: &Terminal| (px(t, 10, 35), px(t, 15, 15), px(t, 20, 35), px(t, 15, 30));
        assert_ne!(caret(&t), (15, 15, 15, 0));
        // The user copies the font in; the BBS's next scene uses it.
        std::fs::write(dir.join("LITT.CHR"), font::tests::sample_font()).unwrap();
        feed(&mut t, scene);
        assert_eq!(caret(&t), (15, 15, 15, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_its_file_a_font_takes_about_its_own_room() {
        // Sans Serif at size 4 is 32 high and its letters average 18 wide.
        // Without the file, ten letters in the 8x8 font are drawn about
        // that size: 180 wide, not 320 (each letter as wide as it is tall).
        let t = term(b"!|Y030004|@0A0AWWWWWWWWWW\r\n");
        let lit = |x0: usize, x1: usize, y0: usize, y1: usize| (y0..y1).any(|y| (x0..x1).any(|x| px(&t, x, y) != 0));
        assert!(lit(10, 30, 10, 42), "nothing drawn");
        assert!(lit(150, 190, 10, 42) && !lit(190, 400, 0, 100), "not about 180 wide");
        assert!(!lit(0, 640, 42, 100), "taller than the font");
        // A button's label is centred on that width, so it stays in the
        // button: "Sample" in a 100-wide button, font 3 at size 1.
        let t = term(b"!|Y030001|1B0000020000000F000F0807000000000000000000|1U0A0A2S1E0000<>Sample<>\r\n");
        let lit = |x0: usize, x1: usize| (10..50).any(|y| (x0..x1).any(|x| px(&t, x, y) == 15));
        assert!(lit(20, 80), "no label");
        assert!(!lit(0, 10) && !lit(101, 200), "the label left its button");
    }

    #[test]
    fn a_rip_line_after_a_clear_screen_is_drawn() {
        // A prompt, then the screen cleared (or the cursor sent home), then
        // the menu: what a BBS sends on every screen.
        for before in [&b"hello\x1b[2J"[..], b"hello\x0c", b"hello\x1b[5;1H", b"hello\x1b[2J\x1b[H", b"hello\r\n"] {
            let t = term(&[before, b"!|c0F|B00001010\r\n"].concat());
            let shown = String::from_utf8_lossy(before).replace('\x1b', "ESC");
            assert_eq!(px(&t, 20, 20), 15, "after {shown}");
            assert!((0..ROWS).all(|y| !Screen::row_text(t.screen.row(y)).contains("!|")), "after {shown}");
        }
        // In the middle of a line it is text.
        let t = term(b"Prompt: !|c0F|B00001010\r\n");
        assert_eq!(Screen::row_text(t.screen.row(0)).trim_end(), "Prompt: !|c0F|B00001010");
        assert_eq!(px(&t, 20, 20), 0);
    }

    #[test]
    fn commands_run_as_their_bars_arrive() {
        // A scene that ends with |#|#|# and no line end is drawn.
        let mut t = term(b"!|c0F|B00001010|#|#|#");
        assert_eq!(px(&t, 20, 20), 15);
        // Each command as its bar comes, the last at the line's end; an
        // escaped bar is text.
        t.feed(b"!|c0E|L00000A00|@0K0KA\\|B");
        assert_eq!(px(&t, 5, 0), 14);
        t.feed(b"\r\n");
        assert!((20..27).all(|y| (20..60).any(|x| px(&t, x, y) == 14)));
        // "A|B": the bar is the third character.
        assert!((20..27).any(|y| (36..44).any(|x| px(&t, x, y) == 14)));
    }

    #[test]
    fn a_text_window_off_the_screen_is_clipped() {
        // x0 past the last column (legal for the 7-dot fonts) used to panic.
        for w in [&b"!|w2S000000\r\n"[..], b"!|w00ZZ0000\r\n", b"!|wZZZZZZZZ\r\n", b"!|w2S2S0000\r\nhi"] {
            let t = term(w);
            let (x, y) = t.screen.cursor();
            assert!(x < COLS && y < ROWS, "{:?}", String::from_utf8_lossy(w));
        }
    }

    #[test]
    fn the_text_window_hides_and_keeps_its_left_edge() {
        // All corners 0: no text is shown, escapes included, until a window.
        let t = term(b"!|w0000000000\r\nhidden\x1b[5;5Hx\r\n!|w00002G1600\r\nshown");
        assert!((0..ROWS).all(|y| !Screen::row_text(t.screen.row(y)).contains('x')));
        assert_eq!(Screen::row_text(t.screen.row(0)), "shown");
        // A window from column 10: a carriage return goes back to it.
        let t = term(b"!|w0A050K0A00\r\nabc\r\ndef\r\n!|w0A050K0A00\r\nx");
        assert_eq!(Screen::row_text(t.screen.row(5)), "          abc");
        assert_eq!(Screen::row_text(t.screen.row(6)), "          def");
        // The same window again left the cursor where it was.
        assert_eq!(Screen::row_text(t.screen.row(7)), "          x");
    }

    /// RIP_TEXT_WINDOW's wrap: a line longer than the window goes on in
    /// the window's next line, from its left edge (as SyncTERM makes the
    /// window the terminal's margins); with wrap 0 it is cut off at the
    /// edge. Text outside the window would be over the picture.
    #[test]
    fn a_line_wraps_inside_the_text_window() {
        let digits = b"0123456789".repeat(6);
        let mut t = term(b"!|w140U271610\r\n");
        t.feed(&digits);
        t.feed(b"|wrapped\r\nnext\r\n");
        let row = |t: &Terminal, y: usize| Screen::row_text(t.screen.row(y));
        let pad = " ".repeat(40);
        assert_eq!(row(&t, 30), format!("{pad}{}", String::from_utf8_lossy(&digits[..40])));
        assert_eq!(row(&t, 31), format!("{pad}{}|wrapped", String::from_utf8_lossy(&digits[40..])));
        assert_eq!(row(&t, 32), format!("{pad}next"));
        // Wrap 0: cut off at the window's right edge, the cursor held there.
        let mut t = term(b"!|w140U271600\r\n");
        t.feed(&digits);
        t.feed(b"!\r\nnext");
        assert_eq!(row(&t, 30), format!("{pad}{}!", String::from_utf8_lossy(&digits[..39])));
        assert_eq!(row(&t, 31), format!("{pad}next"));
        // A reset makes the whole screen the window again, wrapping.
        t.feed(b"\r\n!|*\r\n");
        t.feed(&b"x".repeat(90));
        assert_eq!(row(&t, 1), "x".repeat(10));
        // A window cut short of its wrap keeps the wrap there is.
        t.feed(b"\r\n!|w000A2G16\r\n");
        t.feed(&b"y".repeat(90));
        assert_eq!((row(&t, 10), row(&t, 11)), ("y".repeat(80), "y".repeat(10)));
    }

    /// Radio buttons and check boxes (RIPscrip 1.54's button groups), as
    /// SyncTERM has them: one sent selected is drawn inverted and its
    /// command processed at once; a click selects a radio button and
    /// deselects the one before it, or turns a check box on or off, and the
    /// buttons stay so. Their commands go as any button's.
    #[test]
    fn radio_buttons_and_check_boxes_show_what_is_chosen() {
        // Radio 1-3 in group 1 (Radio 2 sent selected), Check 1-2 in group 2;
        // their surfaces are 7, inverted 8.
        let mut t = term(
            b"!|*|e|1B0000020E0W020F000F080701000E00000000|1U14144G1Y0000<>Radio 1<>R1^M\
              |1U5K148W1Y0010<>Radio 2<>R2^M|1UA014DC1Y0000<>Radio 3<>R3^M\
              |1B00000201DS020F000F080702010E00000000|1U143C4G460000<>Check 1<>C1^M\
              |1U5K3C8W460000<>Check 2<>C2^M\r\n",
        );
        let radios = |t: &Terminal| [px(t, 45, 45), px(t, 205, 45), px(t, 365, 45)];
        let checks = |t: &Terminal| [px(t, 45, 125), px(t, 205, 125)];
        assert_eq!((radios(&t), checks(&t)), ([7, 8, 7], [7, 7]));
        assert_eq!(t.take_replies(), b"R2\r");
        // Radio 3 chosen, Radio 2 no longer; chosen again, it stays.
        assert_eq!(t.rip_press(365, 45), Some(b"R3\r".to_vec()));
        assert_eq!(radios(&t), [7, 7, 8]);
        assert_eq!(t.rip_press(365, 45), Some(b"R3\r".to_vec()));
        assert_eq!(radios(&t), [7, 7, 8]);
        // Check boxes go on and off, each as it is clicked.
        assert_eq!(t.rip_press(45, 125), Some(b"C1\r".to_vec()));
        assert_eq!(checks(&t), [8, 7]);
        t.rip_press(205, 125);
        assert_eq!(checks(&t), [8, 8]);
        t.rip_press(45, 125);
        assert_eq!((radios(&t), checks(&t)), ([7, 7, 8], [7, 8]));
        // Held down, Radio 1 shows chosen; let go off it, nothing changes.
        assert!(t.rip_down(45, 45));
        assert_eq!(radios(&t), [8, 7, 8]);
        assert_eq!(t.rip_up(Some((600, 300))), None);
        assert_eq!(radios(&t), [7, 7, 8]);
        // A button in no group ignores "selected": drawn as ever, not sent.
        let mut t = term(b"!|*|1B00000201DS020F000F080700000E00000000|1U14144G1Y0010<>Plain<>P^M\r\n");
        assert_eq!((px(&t, 45, 45), t.take_replies()), (7, Vec::new()));
    }

    #[test]
    fn button_styles_and_hot_keys() {
        // Sunken, its hot key underlined in red, inverted when clicked, the
        // label below: "Yes", hot key Y, sending "yes".
        let mut t = term(b"!|1B0000040QV6000F000F080700000C00|1U0A0A1E142H00<>Yes<>yes^M\r\n");
        // Dark along the top, light along the bottom, black corners.
        assert_eq!((px(&t, 20, 10), px(&t, 20, 40), px(&t, 10, 10), px(&t, 20, 20)), (8, 15, 0, 7));
        // The label two pixels below, centred; Y underlined under it.
        assert!((18..42).any(|x| px(&t, x, 43) == 15));
        assert_eq!((px(&t, 20, 52), px(&t, 30, 52)), (12, 0));
        assert!(t.rip().unwrap().regions()[0].invert);
        // Typing y sends the button's command, any other key itself.
        assert_eq!(t.rip_hotkey(b"y"), Some(b"yes\r".to_vec()));
        assert_eq!(t.rip_hotkey(b"q"), None);
        // Not when the BBS turns hot keys off.
        t.feed(b"!|1\x1b0000$HKEYOFF$\r\n");
        assert_eq!(t.rip_hotkey(b"y"), None);
        // A plain style draws no bevel, however wide it says.
        let t = term(b"!|1B00000000000A000F0F0807000000000000|1U0A0A1E140000<>OK<>yes^M\r\n");
        assert_eq!((px(&t, 9, 12), px(&t, 11, 19)), (0, 7));
    }

    #[test]
    fn rip_lines_start_with_ctrl_a_and_rip_turns_off() {
        // ESC [ 0 ! asks, and takes no character with it.
        let mut t = term(b"\x1b[0!Hello");
        assert_eq!(t.take_replies(), VERSION_REPLY);
        assert_eq!(Screen::row_text(t.screen.row(0)), "Hello");
        // Ctrl-A starts a RIP line anywhere, but not after a backslash.
        let t = term(b"abc\x01|c0F|B00001010\r\n");
        assert_eq!((px(&t, 20, 20), Screen::row_text(t.screen.row(0)).as_str()), (15, "abc"));
        let t = term(b"a\\\x02|c0F|B00001010\r\n");
        assert_eq!(px(&t, 20, 20), 0);
        // Off, a RIP line is text; on again, it draws.
        let t = term(b"\x1b[1!!|c0F|B00001010\r\n");
        assert_eq!((px(&t, 20, 20), Screen::row_text(t.screen.row(0)).as_str()), (0, "!|c0F|B00001010"));
        let t = term(b"\x1b[1!\x1b[2!!|c0F|B00001010\r\n");
        assert_eq!(px(&t, 20, 20), 15);
    }

    #[test]
    fn mouse_areas_are_in_the_viewport() {
        // A viewport from (100, 100); an area at its (0, 0)-(36, 36).
        let mut t = term(b"!|v2S2S4G4G|1M00000010101000000abc^M\r\n");
        assert_eq!((t.rip().unwrap().click(5, 5), t.rip().unwrap().click(105, 105)), (None, Some(b"abc\r".to_vec())));
        // Back to the whole screen: one that asks for a clear text window
        // clears it when clicked.
        t.feed(b"!|v0000HR9P|1M00000010101100000go\r\nsome text");
        assert_eq!(t.rip_press(5, 5), Some(b"go".to_vec()));
        assert_eq!(Screen::row_text(t.screen.row(1)), "");
        // No more than 128 at once.
        let many: Vec<u8> = (0..200).flat_map(|_| b"!|1M00000010100000000x\r\n".iter().copied()).collect();
        assert_eq!(term(&many).rip().unwrap().regions().len(), MAX_REGIONS);
    }

    #[test]
    fn a_full_folder_takes_no_more_icons() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("music")).unwrap();
        let mut t = Terminal::new(COLS, ROWS, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.syncterm.cache_dir = Some(dir.clone());
        feed(&mut t, b"!|S0109|B00000902|1C00000902|1W0ONE.ICN\r\n");
        assert!(dir.join("RIP/ONE.ICN").exists());
        // The BBS's folder full (a sparse file, in a folder of its own).
        std::fs::File::create(dir.join("music/big")).unwrap().set_len(MAX_FOLDER).unwrap();
        feed(&mut t, b"!|1W0TWO.ICN\r\n");
        assert!(!dir.join("RIP/TWO.ICN").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_the_rip_query() {
        let mut t = term(b"\x1b[!");
        assert_eq!(t.take_replies(), VERSION_REPLY);
        assert_eq!(ega_rgb(63), 0xFFFFFF);
        assert_eq!(ega_rgb(20), 0xAA5500);
    }
}
