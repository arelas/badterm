//! The character-cell screen model: a grid of CP437 glyphs with attributes,
//! a cursor, a scrolling region and a scrollback buffer.

use std::collections::VecDeque;

use crate::palette::{self, Rgb, VGA};

/// A cell color. PC colors keep ANSI-BBS semantics (bold brightens the
/// foreground, blink brightens the background in iCE mode) by being resolved
/// at render time rather than when written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// VGA palette index 0-15.
    Pc(u8),
    /// xterm 256-color index.
    Xterm(u8),
    /// 24-bit color.
    Rgb(Rgb),
    /// VGA index 0-15 in the front end's own colors: what its screens and
    /// dialogs are drawn in, even over a BBS's screen (whose palette may
    /// differ); see [`Cell::is_ui`].
    Ui(u8),
}

pub mod flags {
    pub const BOLD: u8 = 1 << 0;
    pub const BLINK: u8 = 1 << 1;
    pub const UNDERLINE: u8 = 1 << 2;
    pub const REVERSE: u8 = 1 << 3;
    pub const CONCEAL: u8 = 1 << 4;
    pub const FAINT: u8 = 1 << 5;
    /// Teletext double height: the top half of the glyph, stretched.
    pub const DOUBLE_TOP: u8 = 1 << 6;
    /// And the bottom half, on the row below.
    pub const DOUBLE_BOTTOM: u8 = 1 << 7;
}

pub const DEFAULT_FG: Color = Color::Pc(7);
pub const DEFAULT_BG: Color = Color::Pc(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// CP437 glyph index.
    pub ch: u8,
    pub fg: Color,
    pub bg: Color,
    pub flags: u8,
    /// Pixel graphics over the cell (sixel and the like): an ID in the
    /// screen's [`Tiles`], or 0 for none. Writing to the cell replaces it.
    pub tile: u32,
    /// The web address the BBS made the text a link to (OSC 8): an ID in the
    /// screen's [`Links`], or 0 for none.
    pub link: u16,
    /// The CTerm font the cell keeps, whatever the slots hold later: set
    /// on every cell on the screen and in the scrollback when the BBS
    /// changes the fonts (`CSI SP D`, `CSI ?31h`, `CSI ?34h`), so text keeps
    /// the font it was written in, as SyncTERM keeps a font in every cell.
    /// `None` is drawn in the font the slots give it now: what was written
    /// since, and a screen whose font is changed whole (a C64's case, the
    /// entry's font).
    pub font: Option<u8>,
}

impl Default for Cell {
    fn default() -> Self {
        Cell { ch: b' ', fg: DEFAULT_FG, bg: DEFAULT_BG, flags: 0, tile: 0, link: 0, font: None }
    }
}

impl Cell {
    pub fn new(ch: u8, fg: Color, bg: Color) -> Self {
        Cell { ch, fg, bg, flags: 0, tile: 0, link: 0, font: None }
    }

    /// Drawn by the front end, not the BBS: in its own colors.
    pub fn is_ui(&self) -> bool {
        matches!(self.fg, Color::Ui(_)) || matches!(self.bg, Color::Ui(_))
    }

    pub fn is_blank(&self) -> bool {
        (self.ch == b' ' || self.ch == 0) && self.bg == DEFAULT_BG && self.flags & flags::REVERSE == 0 && self.tile == 0
    }

    /// Resolve to concrete (foreground, background, blinks) colors.
    ///
    /// With `ice` set, the blink attribute selects a high-intensity background
    /// instead of blinking text, as on a VGA with blink disabled.
    pub fn resolve(&self, ice: bool) -> (Rgb, Rgb, bool) {
        self.resolve_with(ice, Look::standard())
    }

    /// [`Cell::resolve`] with the palette and modes the BBS has set.
    pub fn resolve_with(&self, ice: bool, look: &Look) -> (Rgb, Rgb, bool) {
        let bold = self.flags & flags::BOLD != 0 && !look.bright_plain;
        let blink = self.flags & flags::BLINK != 0;
        let mut fg = match self.fg {
            Color::Pc(i) if bold && i < 8 => look.rgb(Color::Pc(i + 8)),
            c => look.rgb(c),
        };
        let mut bg = match self.bg {
            Color::Pc(i) if blink && ice && i < 8 => look.rgb(Color::Pc(i + 8)),
            c => look.rgb(c),
        };
        if self.flags & flags::REVERSE != 0 {
            std::mem::swap(&mut fg, &mut bg);
        }
        if self.flags & flags::CONCEAL != 0 {
            fg = bg;
        }
        (fg, bg, blink && !ice && !look.blink_steady)
    }
}

/// What a BBS can change about how cells are drawn, beyond their own
/// attributes: CTerm's palette (`OSC 4`) and font slots (`CSI n;m SP D`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// In xterm order: the 16 ANSI colors (black, red, green, ...), the
    /// 6x6x6 cube and the grays.
    pub palette: [Rgb; 256],
    /// CTerm font IDs for the normal, bright, blink and bright-blink slots.
    pub fonts: [u8; 4],
    /// `CSI ?31h`: bright text is drawn in font slot 1.
    pub bright_font: bool,
    /// `CSI ?32h`: bold does not brighten the color.
    pub bright_plain: bool,
    /// `CSI ?34h`: blinking text is drawn in font slot 2.
    pub blink_font: bool,
    /// `CSI ?35h`: blink does not make text blink.
    pub blink_steady: bool,
    /// Fonts the BBS has loaded (CTerm's loadable fonts), by slot.
    pub loaded: Vec<LoadedFont>,
}

/// A font a BBS sent: 256 glyphs, 8 pixels wide and `height` high.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedFont {
    pub slot: u8,
    pub height: u8,
    pub data: &'static [u8],
}

/// CTerm's built-in fonts are 0-42; loaded ones go in the slots after.
pub const FIRST_LOADABLE_FONT: u8 = 43;

/// The most memory pictures in the scrollback may take: past it, the
/// oldest lines lose their pictures (their text stays) down to half of it.
/// A film or slide show played in sixel would otherwise keep every frame.
pub const MAX_TILE_BYTES: usize = 64 << 20;

/// The slot a directory entry's own font file goes in.
pub const ENTRY_FONT: u8 = 255;

impl Default for Look {
    fn default() -> Look {
        Look::standard().clone()
    }
}

impl Look {
    /// The VGA palette and font, with no CTerm modes set.
    pub fn standard() -> &'static Look {
        static STANDARD: std::sync::LazyLock<Look> = std::sync::LazyLock::new(|| Look {
            palette: std::array::from_fn(|i| palette::xterm256(i as u8)),
            fonts: [0; 4],
            bright_font: false,
            bright_plain: false,
            blink_font: false,
            blink_steady: false,
            loaded: Vec::new(),
        });
        &STANDARD
    }

    /// Load a font into a slot: 4096 bytes is 8x16, 3584 8x14, 2048 8x8.
    /// False if the slot is a built-in one or the size is none of those.
    pub fn load_font(&mut self, slot: u8, data: &[u8]) -> bool {
        let height = match data.len() {
            4096 => 16,
            3584 => 14,
            2048 => 8,
            _ => return false,
        };
        if slot < FIRST_LOADABLE_FONT {
            return false;
        }
        let font = LoadedFont { slot, height, data: intern(data) };
        self.loaded.retain(|f| f.slot != slot);
        self.loaded.push(font);
        true
    }

    /// A loaded font, by its slot (the ID `CSI n ; slot SP D` selects).
    pub fn loaded_font(&self, slot: u8) -> Option<LoadedFont> {
        self.loaded.iter().find(|f| f.slot == slot).copied()
    }

    pub fn rgb(&self, c: Color) -> Rgb {
        match c {
            // VGA order to xterm order.
            Color::Pc(i) | Color::Ui(i) => {
                let i = i & 15;
                let ansi = palette::ANSI_TO_VGA.iter().position(|&v| v == i & 7).unwrap_or(0) as u8;
                self.palette[(ansi + (i & 8)) as usize]
            }
            Color::Xterm(i) => self.palette[i as usize],
            Color::Rgb(rgb) => rgb,
        }
    }

    /// The CTerm font a cell is drawn in: its own, or the slot's.
    pub fn font_for(&self, cell: &Cell) -> u8 {
        if let Some(font) = cell.font {
            return font;
        }
        let bright = self.bright_font && cell.flags & flags::BOLD != 0;
        let blink = self.blink_font && cell.flags & flags::BLINK != 0;
        self.fonts[bright as usize | (blink as usize) << 1]
    }
}

/// A stop every 8 columns, as a terminal starts.
fn default_tab_stops(cols: usize) -> Vec<bool> {
    (0..cols).map(|x| x % 8 == 0 && x > 0).collect()
}

/// The height of a screen mode's cells: a VGA's 400 lines hold 25 rows of
/// 16 or 28 of 14, its 480 hold 30 of 16; 43, 50 and 60 rows are 8x8. As
/// SyncTERM's modes have them, and as BadTerm draws them.
pub fn cell_height(rows: usize) -> usize {
    match rows {
        43 | 50 | 60 => 8,
        28 => 14,
        _ => 16,
    }
}

/// Font data kept for the rest of the run, once for each different font
/// (BBSes send the same few again and again).
fn intern(data: &[u8]) -> &'static [u8] {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static FONTS: Mutex<Option<HashSet<&'static [u8]>>> = Mutex::new(None);
    let mut fonts = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    let set = fonts.get_or_insert_with(HashSet::new);
    if let Some(&have) = set.get(data) {
        return have;
    }
    let kept: &'static [u8] = Box::leak(data.to_vec().into_boxed_slice());
    set.insert(kept);
    kept
}

pub fn color_rgb(c: Color) -> Rgb {
    match c {
        Color::Pc(i) | Color::Ui(i) => VGA[(i & 15) as usize],
        Color::Xterm(i) => palette::xterm256(i),
        Color::Rgb(rgb) => rgb,
    }
}

/// What writing to the last column of a row does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wrap {
    /// The cursor goes to the start of the next row at once, as on ANSI.SYS,
    /// CTerm and SyncTERM, which is what BBSes and their art are drawn for:
    /// a full row and CR LF leave an empty row, and the last cell of the
    /// screen scrolls it.
    #[default]
    Immediate,
    /// The VT100's "last column flag": the cursor stays in the last column
    /// until the next glyph. Unix programs count on it (their terminal
    /// types say so); CTerm's `CSI = 4 h` asks for it, and RIPscrip has it.
    Vt,
    /// A document whose every row ends in a new line, a full one too: held
    /// as with [`Wrap::Vt`], but CR and LF both take the wrap's place (a
    /// full row and CR LF are one row); anything else, a glyph, a move or an
    /// erase, wraps first. An art file narrower than the 80-column screen it
    /// was shown on is one (a FILE_ID.DIZ, 45 wide: its full rows never
    /// wrapped there), and so is BadTerm's logo.
    Document,
    /// An art file of a screen's width, as the scene's viewers read one
    /// (ansilove, which 16colo.rs draws with, and icy_view): held, and only
    /// a bare LF takes its place (a file written on Unix has a full row and
    /// LF for one row); CR, a glyph, a move or an erase does it first. So a
    /// full row and CR LF leave an empty row, as on the BBS the art was
    /// drawn for, and art that goes back up with `ESC[A` after such a row
    /// lands where its artist put it.
    Art,
}

impl Wrap {
    /// How an art file `cols` wide is read: at the 80 columns of the screen
    /// art is drawn for, or wider, as art ([`Wrap::Art`]); narrower, its
    /// full rows never wrapped on that screen ([`Wrap::Document`]).
    pub fn for_art(cols: usize) -> Wrap {
        if cols >= 80 { Wrap::Art } else { Wrap::Document }
    }

    /// The rule a host expects of a terminal by its type. The Unix terminals'
    /// terminfo entries (xterm, linux, vt100, screen, ...) promise the VT's
    /// held wrap (`xenl`); "ansi", "pcansi", "syncterm" and the BBS ones
    /// promise an immediate one.
    pub fn for_terminal_type(name: &str) -> Wrap {
        const UNIX: [&str; 15] = [
            "xterm",
            "linux",
            "screen",
            "tmux",
            "rxvt",
            "putty",
            "st",
            "kitty",
            "foot",
            "alacritty",
            "konsole",
            "gnome",
            "wezterm",
            "iterm",
            "iterm2",
        ];
        let name = name.trim().to_ascii_lowercase();
        let family = name.split(['-', '+', '.']).next().unwrap_or("");
        let vt = family.strip_prefix("vt").and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n >= 100);
        if vt || UNIX.contains(&family) { Wrap::Vt } else { Wrap::Immediate }
    }
}

#[derive(Clone, Copy, Debug)]
struct SavedCursor {
    x: usize,
    y: usize,
}

pub struct Screen {
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
    x: usize,
    y: usize,
    /// Set when a glyph was written to the last column and the wrap is held
    /// ([`Wrap::Vt`], [`Wrap::Document`]).
    pending_wrap: bool,
    /// What writing to the last column does now.
    pub wrap: Wrap,
    /// What a reset (or `CSI = 4 l`) goes back to: the entry's rule.
    pub base_wrap: Wrap,
    /// CTerm's forced last column flag (`CSI = 5 h`, RIPscrip): VT wrap
    /// whatever the BBS says later, until the call ends.
    pub wrap_forced: bool,
    /// The tab stops, a column each: every 8 until the BBS sets its own.
    tab_stops: Vec<bool>,
    /// Attributes applied to newly written glyphs (`ch` is unused).
    pub pen: Cell,
    saved: Option<SavedCursor>,
    scroll_top: usize,
    scroll_bottom: usize,
    /// Where a line starts: the column a line that wraps goes on in, and a
    /// carriage return goes back to. 0, or a RIP text window's left edge.
    pub left_edge: usize,
    pub autowrap: bool,
    /// DECOM (`CSI ? 6 h`): positions count from the scrolling region's
    /// top, and stay in it.
    pub origin: bool,
    pub cursor_visible: bool,
    pub ice_colors: bool,
    /// The palette and fonts the BBS has chosen.
    pub look: Look,
    /// The font (CTerm ID) a reset returns to: the entry's choice.
    pub base_font: u8,
    /// Whether a reset leaves iCE colors on: the entry's choice.
    pub base_ice: bool,
    scrollback: VecDeque<Vec<Cell>>,
    /// How many of the scrollback's newest lines came in since the cells
    /// were last given their fonts ([`Screen::keep_fonts`]).
    scrollback_unkept: usize,
    /// How many lines have gone into the scrollback, ever: a view of it
    /// stays on the same lines as more come in.
    scrollback_pushed: u64,
    /// Which scrollback lines show any pictures, so looking for the tiles
    /// in use skips the (many) lines of text.
    scrollback_pictured: VecDeque<bool>,
    scrollback_limit: usize,
    /// The pixel graphics cells show (see [`Cell::tile`]).
    pub tiles: Tiles,
    /// The addresses of the links on the screen (see [`Cell::link`]).
    links: Links,
    /// The glyphs text is drawn in, as the front end draws them, for
    /// copying the screen's pixels (see [`Screen::pixel_at`]); without, the
    /// VGA's.
    pub glyphs: Option<GlyphRows>,
}

/// A glyph's row of pixels, most significant bit leftmost: in the screen's
/// look, font (a CTerm ID), character, row and cell height.
pub type GlyphRows = fn(look: &Look, font: u8, ch: u8, row: usize, height: usize) -> u8;

/// The VGA's glyphs, whatever the font: 8x8, or 8x16 stretched to the
/// cell's height.
fn vga_glyph_row(_: &Look, _: u8, ch: u8, row: usize, height: usize) -> u8 {
    static TALL: &[u8; 4096] = include_bytes!("../assets/vga_8x16.bin");
    static SHORT: &[u8; 2048] = include_bytes!("../assets/vga_8x8.bin");
    match height {
        ..=8 => SHORT[ch as usize * 8 + row.min(7)],
        _ => TALL[ch as usize * 16 + (row * 16 / height).min(15)],
    }
}

impl Screen {
    pub fn new(cols: usize, rows: usize, scrollback_limit: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Screen {
            cols,
            rows,
            cells: vec![Cell::default(); cols * rows],
            x: 0,
            y: 0,
            pending_wrap: false,
            wrap: Wrap::Immediate,
            base_wrap: Wrap::Immediate,
            wrap_forced: false,
            tab_stops: default_tab_stops(cols),
            pen: Cell::default(),
            saved: None,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            left_edge: 0,
            autowrap: true,
            origin: false,
            cursor_visible: true,
            ice_colors: false,
            look: Look::default(),
            base_font: 0,
            base_ice: false,
            scrollback: VecDeque::new(),
            scrollback_unkept: 0,
            scrollback_pushed: 0,
            scrollback_pictured: VecDeque::new(),
            scrollback_limit,
            tiles: Tiles::default(),
            links: Links::default(),
            glyphs: None,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cursor(&self) -> (usize, usize) {
        (self.x, self.y)
    }

    pub fn row(&self, y: usize) -> &[Cell] {
        &self.cells[y * self.cols..(y + 1) * self.cols]
    }

    pub fn cell_mut(&mut self, x: usize, y: usize) -> Option<&mut Cell> {
        if x < self.cols && y < self.rows { Some(&mut self.cells[y * self.cols + x]) } else { None }
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Line `i` of the scrollback, 0 being the oldest.
    pub fn scrollback_line(&self, i: usize) -> &[Cell] {
        &self.scrollback[i]
    }

    pub fn clear_scrollback(&mut self) {
        self.scrollback.clear();
        self.scrollback_pictured.clear();
    }

    /// Full reset (RIS): clears the screen and modes but keeps scrollback.
    pub fn reset(&mut self) {
        self.pen = Cell::default();
        self.cells.fill(Cell::default());
        self.x = 0;
        self.y = 0;
        self.pending_wrap = false;
        self.saved = None;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.left_edge = 0;
        self.autowrap = true;
        self.origin = false;
        self.tab_stops = default_tab_stops(self.cols);
        self.wrap = if self.wrap_forced { Wrap::Vt } else { self.base_wrap };
        self.cursor_visible = true;
        self.ice_colors = self.base_ice;
        // The scrollback keeps the fonts it was written in.
        let l = &self.look;
        if l.fonts != [self.base_font, 0, 0, 0] || l.bright_font || l.blink_font {
            self.keep_fonts();
        }
        // A reset keeps the fonts the BBS loaded, as CTerm does.
        let loaded = std::mem::take(&mut self.look.loaded);
        self.look = Look { loaded, ..Look::default() };
        self.look.fonts[0] = self.base_font;
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        let mut cells = vec![Cell::default(); cols * rows];
        for y in 0..rows.min(self.rows) {
            let n = cols.min(self.cols);
            cells[y * cols..y * cols + n].copy_from_slice(&self.row(y)[..n]);
        }
        self.cells = cells;
        self.cols = cols;
        self.rows = rows;
        self.x = self.x.min(cols - 1);
        self.y = self.y.min(rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.pending_wrap = false;
        // New columns get a stop every 8, as a terminal starts.
        let old = self.tab_stops.len();
        self.tab_stops.resize(cols, false);
        for (x, stop) in self.tab_stops.iter_mut().enumerate().skip(old) {
            *stop = x % 8 == 0;
        }
    }

    /// The cell used when erasing: a space in the current colors (ANSI.SYS
    /// and ANSI-BBS erase with the current background).
    /// Bold is kept too: in reverse video it is what makes the background
    /// bright, and an erased bar is the color of the text's.
    fn blank(&self) -> Cell {
        Cell { ch: b' ', flags: self.pen.flags & (flags::BLINK | flags::REVERSE | flags::BOLD), link: 0, ..self.pen }
    }

    /// CTerm's last column flag (`CSI = 4 h` and `l`); a forced one stays.
    pub fn set_last_column_flag(&mut self, on: bool) {
        if on {
            self.wrap = Wrap::Vt;
        } else if !self.wrap_forced && self.wrap == Wrap::Vt {
            self.wrap = if self.base_wrap == Wrap::Vt { Wrap::Immediate } else { self.base_wrap };
        }
    }

    /// Text written from now on links to `uri`, or (with none) to nothing:
    /// OSC 8. The same address again is the same link, so that one drawn in
    /// pieces is one.
    pub fn set_link(&mut self, uri: Option<&str>) {
        self.pen.link = match uri {
            None => 0,
            Some(uri) => {
                if self.links.full() {
                    let mut used = std::collections::HashSet::new();
                    used.extend(self.cells.iter().map(|c| c.link));
                    used.extend(self.scrollback.iter().flatten().map(|c| c.link));
                    self.links.collect(&used);
                }
                self.links.add(uri)
            }
        };
    }

    /// The address of a link (a cell's [`Cell::link`]).
    pub fn link(&self, id: u16) -> Option<&str> {
        self.links.get(id)
    }

    /// Write a glyph at the cursor and advance.
    pub fn put(&mut self, ch: u8) {
        if self.pending_wrap {
            self.pending_wrap = false;
            self.x = self.line_start();
            self.line_feed();
        }
        let idx = self.y * self.cols + self.x;
        self.cells[idx] = Cell { ch, ..self.pen };
        if self.x + 1 < self.cols {
            self.x += 1;
        } else if self.autowrap {
            if self.wrap == Wrap::Immediate {
                self.x = self.line_start();
                self.line_feed();
            } else {
                self.pending_wrap = true;
            }
        }
    }

    /// The column a line starts in (see [`Screen::left_edge`]).
    fn line_start(&self) -> usize {
        self.left_edge.min(self.cols - 1)
    }

    /// Where the glyph just written is, the cursor having moved on from it
    /// (to the next row, if it was the last of one).
    pub fn last_written(&self) -> Option<(usize, usize)> {
        match (self.x, self.y) {
            _ if self.pending_wrap => Some((self.x, self.y)),
            (0, 0) => None,
            (0, y) => Some((self.cols - 1, y - 1)),
            (x, y) => Some((x - 1, y)),
        }
    }

    /// Whether a held wrap is done before what is not a new line: in a
    /// document or art file it is; in VT mode it is dropped.
    fn held_for_a_file(&self) -> bool {
        matches!(self.wrap, Wrap::Document | Wrap::Art)
    }

    /// Something other than a glyph, CR or LF, while a wrap is held: in a
    /// document the wrap is done first; in VT mode it is dropped.
    fn settle(&mut self) {
        if std::mem::take(&mut self.pending_wrap) && self.held_for_a_file() {
            self.x = self.line_start();
            self.line_feed();
        }
    }

    /// [`Screen::settle`] for what has always kept a VT wrap held (an erase
    /// of characters, an insert, a save): only a document's is done.
    fn settle_document(&mut self) {
        if self.held_for_a_file() {
            self.settle();
        }
    }

    /// To the start of the row. In an art file a held wrap is done first:
    /// a full row and CR LF leave an empty row ([`Wrap::Art`]).
    pub fn carriage_return(&mut self) {
        if self.wrap == Wrap::Art {
            self.settle();
        }
        self.x = self.line_start();
        self.pending_wrap = false;
    }

    /// Move down one line, scrolling the region if at its bottom. In a
    /// document, a line feed after a full row takes the place of the wrap.
    pub fn line_feed(&mut self) {
        if std::mem::take(&mut self.pending_wrap) && self.held_for_a_file() {
            self.x = self.line_start();
        }
        if self.y == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.y + 1 < self.rows {
            self.y += 1;
        }
    }

    /// Move up one line, scrolling the region down if at its top (ESC M).
    pub fn reverse_index(&mut self) {
        self.settle();
        if self.y == self.scroll_top {
            self.scroll_down(1);
        } else if self.y > 0 {
            self.y -= 1;
        }
    }

    pub fn backspace(&mut self) {
        self.settle();
        self.x = self.x.saturating_sub(1);
    }

    /// To the next tab stop; with none left on the line, to the start of
    /// the next line, scrolling at the bottom of the region, as CTerm does
    /// (and as DOS, which writes spaces up to the stop, ends up).
    pub fn tab(&mut self) {
        self.settle();
        match (self.x + 1..self.cols).find(|&x| self.tab_stops[x]) {
            Some(x) => self.x = x,
            None => {
                self.x = self.line_start();
                self.line_feed();
            }
        }
    }

    /// Back `n` tab stops (CBT), to the first column at most.
    pub fn back_tab(&mut self, n: usize) {
        self.settle();
        for _ in 0..n.min(self.cols) {
            self.x = (0..self.x).rev().find(|&x| self.tab_stops[x]).unwrap_or(0);
        }
    }

    /// HTS (`ESC H`): a tab stop at the cursor.
    pub fn set_tab_stop(&mut self) {
        let x = self.x;
        self.tab_stops[x] = true;
    }

    /// TBC (`CSI g`): the tab stop at the cursor goes, or all of them; and
    /// TSR (`CSI Pn SP d`) takes one away by its column.
    pub fn clear_tab_stops(&mut self, all: bool) {
        if all {
            self.tab_stops.fill(false);
        } else {
            let x = self.x;
            self.tab_stops[x] = false;
        }
    }

    pub fn remove_tab_stop(&mut self, x: usize) {
        if let Some(stop) = self.tab_stops.get_mut(x) {
            *stop = false;
        }
    }

    /// The columns with tab stops, from 1, for DECTABSR.
    pub fn tab_stop_columns(&self) -> Vec<usize> {
        (0..self.cols).filter(|&x| self.tab_stops[x]).map(|x| x + 1).collect()
    }

    /// SL and SR (`CSI Pn SP @`, `CSI Pn SP A`): the scrolling region's rows
    /// move `n` columns left (or right), blanks coming in.
    pub fn scroll_sideways(&mut self, n: usize, left: bool) {
        let blank = self.blank();
        let n = n.min(self.cols);
        for y in self.scroll_top..=self.scroll_bottom {
            let row = &mut self.cells[y * self.cols..(y + 1) * self.cols];
            if left {
                row.rotate_left(n);
                let cols = row.len();
                row[cols - n..].fill(blank);
            } else {
                row.rotate_right(n);
                row[..n].fill(blank);
            }
        }
    }

    /// Absolute move, 0-based, clamped to the screen.
    pub fn move_to(&mut self, x: usize, y: usize) {
        self.settle();
        self.x = x.min(self.cols - 1);
        self.y = y.min(self.rows - 1);
    }

    /// A relative move. Inside the scrolling region it stops at the
    /// region's edges ("the last line of the window" is `CSI 99 B`); from
    /// outside it, it may go in but not out the other side, as on a VT100.
    pub fn move_by(&mut self, dx: isize, dy: isize) {
        self.settle();
        let x = (self.x as isize + dx).max(0) as usize;
        let top = if self.y >= self.scroll_top { self.scroll_top } else { 0 };
        let bottom = if self.y <= self.scroll_bottom { self.scroll_bottom } else { self.rows - 1 };
        let y = (self.y as isize + dy).clamp(top as isize, bottom as isize) as usize;
        self.move_to(x, y);
    }

    /// An absolute move a BBS asked for (CUP, VPA): from the region's top,
    /// and within the region, in origin mode.
    pub fn go_to(&mut self, x: usize, y: usize) {
        if self.origin {
            self.move_to(x, (self.scroll_top + y).min(self.scroll_bottom));
        } else {
            self.move_to(x, y);
        }
    }

    /// The cursor as a position report gives it: from the region's top in
    /// origin mode.
    pub fn reported_cursor(&self) -> (usize, usize) {
        (self.x, if self.origin { self.y.saturating_sub(self.scroll_top) } else { self.y })
    }

    /// The scrolling region, top and bottom rows from 0.
    pub fn scroll_region(&self) -> (usize, usize) {
        (self.scroll_top, self.scroll_bottom)
    }

    pub fn set_scroll_region(&mut self, top: usize, bottom: usize) {
        let bottom = bottom.min(self.rows - 1);
        if top < bottom {
            self.scroll_top = top;
            self.scroll_bottom = bottom;
        } else {
            self.scroll_top = 0;
            self.scroll_bottom = self.rows - 1;
        }
        self.go_to(0, 0);
    }

    pub fn save_cursor(&mut self) {
        self.settle_document();
        self.saved = Some(SavedCursor { x: self.x, y: self.y });
    }

    /// Back to the saved position (`CSI u`, `ESC 8`): the colors stay as
    /// they are now, as in ANSI.SYS and CTerm.
    pub fn restore_cursor(&mut self) {
        if let Some(s) = self.saved {
            self.move_to(s.x, s.y);
        }
    }

    /// Every cell keeps the font it is drawn in now, before the BBS changes
    /// the fonts: a font selection applies to what is written after it.
    /// (SyncTERM fixes a cell's font when it is written.)
    pub fn keep_fonts(&mut self) {
        let look = &self.look;
        let keep = |c: &mut Cell| {
            if c.font.is_none() {
                c.font = Some(look.font_for(c));
            }
        };
        self.cells.iter_mut().for_each(keep);
        let n = self.scrollback_unkept.min(self.scrollback.len());
        self.scrollback.iter_mut().rev().take(n).flatten().for_each(keep);
        self.scrollback_unkept = 0;
    }

    /// How many lines have gone into the scrollback since the screen was
    /// made (the oldest may have left it since).
    pub fn scrollback_pushed(&self) -> u64 {
        self.scrollback_pushed
    }

    fn push_scrollback(&mut self, line: Vec<Cell>) {
        if self.scrollback_limit == 0 {
            return;
        }
        self.scrollback_pushed += 1;
        self.scrollback_unkept += 1;
        if self.scrollback.len() >= self.scrollback_limit {
            self.scrollback.pop_front();
            self.scrollback_pictured.pop_front();
        }
        self.scrollback_pictured.push_back(line.iter().any(|c| c.tile != 0));
        self.scrollback.push_back(line);
    }

    /// Scroll the region up `n` lines. The lines leaving its top go to the
    /// scrollback, whatever row it starts on, as in CTerm: a chat or a
    /// message reader under a title keeps its history too.
    pub fn scroll_up(&mut self, n: usize) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let n = n.min(bottom - top + 1);
        for y in top..top + n {
            let line = self.row(y).to_vec();
            self.push_scrollback(line);
        }
        let c = self.cols;
        self.cells.copy_within((top + n) * c..(bottom + 1) * c, top * c);
        let blank = self.blank();
        self.cells[(bottom + 1 - n) * c..(bottom + 1) * c].fill(blank);
    }

    pub fn scroll_down(&mut self, n: usize) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let n = n.min(bottom - top + 1);
        let c = self.cols;
        self.cells.copy_within(top * c..(bottom + 1 - n) * c, (top + n) * c);
        let blank = self.blank();
        self.cells[top * c..(top + n) * c].fill(blank);
    }

    /// ED: 0 = cursor to end, 1 = start to cursor, 2 = whole screen. 3
    /// (xterm's "erase saved lines") and the rest do nothing: a BBS may not
    /// wipe the caller's scrollback.
    ///
    /// Clearing the whole screen saves its content to scrollback first, so
    /// BBS screens that are wiped between menus can still be reviewed, and,
    /// like ANSI.SYS, homes the cursor.
    pub fn erase_display(&mut self, mode: u32) {
        self.settle();
        let blank = self.blank();
        let pos = self.y * self.cols + self.x;
        match mode {
            0 => self.cells[pos..].fill(blank),
            1 => self.cells[..=pos].fill(blank),
            2 => {
                let used = (0..self.rows).rev().find(|&y| self.row(y).iter().any(|c| !c.is_blank()));
                if let Some(last) = used {
                    for y in 0..=last {
                        let line = self.row(y).to_vec();
                        self.push_scrollback(line);
                    }
                }
                self.cells.fill(blank);
                self.move_to(0, 0);
            }
            _ => {}
        }
    }

    /// EL: 0 = cursor to end of line, 1 = start to cursor, 2 = whole line.
    pub fn erase_line(&mut self, mode: u32) {
        self.settle();
        let blank = self.blank();
        let start = self.y * self.cols;
        let (a, b) = match mode {
            0 => (self.x, self.cols),
            1 => (0, self.x + 1),
            _ => (0, self.cols),
        };
        self.cells[start + a..start + b].fill(blank);
    }

    /// ECH: blank `n` cells from the cursor without moving it.
    pub fn erase_chars(&mut self, n: usize) {
        self.settle_document();
        let blank = self.blank();
        let start = self.y * self.cols;
        let end = (self.x + n).min(self.cols);
        self.cells[start + self.x..start + end].fill(blank);
    }

    /// ICH: insert `n` blanks at the cursor, shifting the rest of the line right.
    pub fn insert_chars(&mut self, n: usize) {
        self.settle_document();
        let blank = self.blank();
        let start = self.y * self.cols;
        let n = n.min(self.cols - self.x);
        let line = &mut self.cells[start..start + self.cols];
        line.copy_within(self.x..self.cols - n, self.x + n);
        line[self.x..self.x + n].fill(blank);
    }

    /// DCH: delete `n` cells at the cursor, shifting the rest of the line left.
    pub fn delete_chars(&mut self, n: usize) {
        self.settle_document();
        let blank = self.blank();
        let start = self.y * self.cols;
        let n = n.min(self.cols - self.x);
        let line = &mut self.cells[start..start + self.cols];
        line.copy_within(self.x + n.., self.x);
        let cols = self.cols;
        line[cols - n..].fill(blank);
    }

    /// IL: insert `n` lines at the cursor row (within the scroll region).
    /// The cursor keeps its column, as in CTerm and icy_term.
    pub fn insert_lines(&mut self, n: usize) {
        self.settle_document();
        if self.y < self.scroll_top || self.y > self.scroll_bottom {
            return;
        }
        let top = self.scroll_top;
        self.scroll_top = self.y;
        self.scroll_down(n);
        self.scroll_top = top;
    }

    /// DL: delete `n` lines at the cursor row (within the scroll region).
    pub fn delete_lines(&mut self, n: usize) {
        self.settle_document();
        if self.y < self.scroll_top || self.y > self.scroll_bottom {
            return;
        }
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        // Temporarily narrow the region so scroll_up never feeds scrollback.
        self.scroll_top = self.y;
        let n = n.min(bottom - self.y + 1);
        let c = self.cols;
        self.cells.copy_within((self.y + n) * c..(bottom + 1) * c, self.y * c);
        let blank = self.blank();
        self.cells[(bottom + 1 - n) * c..(bottom + 1) * c].fill(blank);
        self.scroll_top = top;
    }

    /// Write a string of CP437 glyphs directly at a position without moving
    /// the cursor; used by the built-in text-mode UI.
    pub fn draw_text(&mut self, x: usize, y: usize, text: &[u8], fg: Color, bg: Color) {
        for (i, &ch) in text.iter().enumerate() {
            if let Some(c) = self.cell_mut(x + i, y) {
                *c = Cell::new(ch, fg, bg);
            }
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, cell: Cell) {
        for yy in y..(y + h).min(self.rows) {
            for xx in x..(x + w).min(self.cols) {
                self.cells[yy * self.cols + xx] = cell;
            }
        }
    }

    /// The size of a cell in pixels, for pixel graphics (see
    /// [`cell_height`]).
    pub fn cell_px(&self) -> (usize, usize) {
        (8, cell_height(self.rows))
    }

    /// The screen's size in pixels, for pixel graphics.
    pub fn size_px(&self) -> (usize, usize) {
        let (w, h) = self.cell_px();
        (self.cols * w, self.rows * h)
    }

    /// Put a picture on the screen with its top left at the cursor's cell,
    /// as sixel does: with `scrolling`, the screen scrolls to make room for
    /// the `drawn` pixels at its top and the cursor ends on the row below
    /// their last full band, at the column it started in; the rest of the
    /// picture (an opaque sixel's background, declared and not drawn) is
    /// painted where it falls on the screen, as CTerm does. Without
    /// `scrolling`, it goes at the top left of the screen, what doesn't fit
    /// is cut off and the cursor stays put.
    pub fn place_image(&mut self, img: &crate::sixel::Image, drawn: usize, scrolling: bool) {
        if img.width == 0 || img.height == 0 {
            return;
        }
        let (tw, th) = self.cell_px();
        let rows = img.height.div_ceil(th);
        let cols = img.width.div_ceil(tw);
        if !scrolling {
            for r in 0..rows.min(self.rows) {
                self.tile_row(img, r, 0, r, cols);
            }
            return;
        }
        self.settle();
        let cx = self.x;
        let last = drawn.min(img.height) / th;
        for r in 0..=last {
            if r > 0 {
                self.line_feed();
            }
            if r < rows {
                let y = self.y;
                self.tile_row(img, r, cx, y, cols);
            }
        }
        let y = self.y;
        for r in last + 1..rows {
            if y + r - last >= self.rows {
                break;
            }
            self.tile_row(img, r, cx, y + r - last, cols);
        }
        self.x = cx;
    }

    /// Row `r` of a picture's tiles onto screen row `y`, from column `x0`.
    fn tile_row(&mut self, img: &crate::sixel::Image, r: usize, x0: usize, y: usize, cols: usize) {
        let (tw, th) = self.cell_px();
        let (left, top) = ((x0 * tw) as isize, (y * th) as isize);
        let rect = (left, top, cols * tw, th);
        self.draw_pixels(rect, |px, py, to| {
            let (ix, iy) = ((px - left) as usize, (py - top) as usize + r * th);
            ix < img.width && iy < img.height && draw_over(to, &img.pixels[iy * img.width..][ix..img.width])
        });
    }

    /// Draw pixels over the screen in `rect` (x, y, w, h, in screen pixels;
    /// it may go off the screen, and that part is clipped): `run(x, y, to)`
    /// draws those from (x, y) on to the right over the ones in `to`
    /// (0xFFRRGGBB each), and says whether it drew any.
    pub fn draw_pixels(&mut self, rect: (isize, isize, usize, usize), run: impl Fn(isize, isize, &mut [u32]) -> bool) {
        let (tw, th) = self.cell_px();
        let (sw, sh) = self.size_px();
        let (x0, y0) = (rect.0.max(0) as usize, rect.1.max(0) as usize);
        let x1 = ((rect.0 + rect.2 as isize).max(0) as usize).min(sw);
        let y1 = ((rect.1 + rect.3 as isize).max(0) as usize).min(sh);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for cy in y0 / th..y1.div_ceil(th) {
            for cx in x0 / tw..x1.div_ceil(tw) {
                let idx = cy * self.cols + cx;
                let mut px = match self.tiles.get(self.cells[idx].tile) {
                    Some(t) if (t.width, t.height) == (tw, th) => t.pixels.clone(),
                    _ => vec![0; tw * th].into(),
                };
                // The part of the cell that is in `rect`.
                let (left, top) = (cx * tw, cy * th);
                let (from, to) = (x0.max(left), x1.min(left + tw));
                let mut any = false;
                let rows = px.chunks_exact_mut(tw).enumerate();
                for (ty, row) in rows.take(y1 - top).skip(y0.saturating_sub(top)) {
                    any |= run(from as isize, (top + ty) as isize, &mut row[from - left..to - left]);
                }
                if !any {
                    continue;
                }
                if self.tiles.full() {
                    self.collect_tiles();
                }
                self.cells[idx].tile = self.tiles.add(Tile { width: tw, height: th, pixels: px });
            }
        }
        self.limit_tiles();
    }

    /// Free the tiles no cell shows, on the screen or in the scrollback.
    fn collect_tiles(&mut self) {
        let mut used = std::collections::HashSet::new();
        used.extend(self.cells.iter().map(|c| c.tile));
        let pictured = self.scrollback.iter().zip(&self.scrollback_pictured).filter(|(_, p)| **p);
        used.extend(pictured.flat_map(|(line, _)| line.iter().map(|c| c.tile)));
        self.tiles.collect(&used);
    }

    /// Past MAX_TILE_BYTES, the oldest scrollback lines lose their
    /// pictures (their text stays), down to half of it.
    fn limit_tiles(&mut self) {
        if self.tiles.bytes <= MAX_TILE_BYTES {
            return;
        }
        self.collect_tiles();
        let mut left = self.tiles.bytes;
        for (line, pictured) in self.scrollback.iter_mut().zip(self.scrollback_pictured.iter_mut()) {
            if left <= MAX_TILE_BYTES / 2 {
                break;
            }
            if !*pictured {
                continue;
            }
            for cell in line.iter_mut().filter(|c| c.tile != 0) {
                left = left.saturating_sub(self.tiles.get(cell.tile).map_or(0, Tile::bytes));
                cell.tile = 0;
            }
            *pictured = false;
        }
        self.collect_tiles();
    }

    /// The color of a screen pixel, as pixel operations (`P;Copy`) see it:
    /// the cell's pixel graphics, else its text as drawn (in the glyphs
    /// the front end gives, see [`Screen::glyphs`]; blinking text shown,
    /// the underline too), else its background.
    pub fn pixel_at(&self, x: usize, y: usize) -> crate::palette::Rgb {
        let (tw, th) = self.cell_px();
        let Some(cell) = self.cells.get((y / th) * self.cols + x / tw).filter(|_| x / tw < self.cols) else {
            return 0;
        };
        if let Some(t) = self.tiles.get(cell.tile) {
            let p = t.pixels.get((y % th) * t.width + x % tw).copied().unwrap_or(0);
            if p != 0 {
                return p & 0x00FF_FFFF;
            }
        }
        let (fg, bg, _) = cell.resolve_with(self.ice_colors, &self.look);
        let row = y % th;
        let mut bits = if cell.flags & flags::UNDERLINE != 0 && row == th - 1 {
            0xFF
        } else {
            (self.glyphs.unwrap_or(vga_glyph_row))(&self.look, self.look.font_for(cell), cell.ch, row, th)
        };
        // A link's dotted line, as it is drawn.
        if cell.link != 0 && row == th - 1 {
            bits |= 0x88;
        }
        if bits & (0x80 >> (x % tw)) != 0 { fg } else { bg }
    }

    /// Plain-text contents of a row, trailing blanks trimmed.
    pub fn row_text(row: &[Cell]) -> String {
        let s: String = row.iter().map(|c| crate::cp437::to_unicode(c.ch.max(b' '))).collect();
        s.trim_end().to_string()
    }
}

/// Draw `from`, pixels of a picture, over those in `to`: 0 leaves what is
/// there. Whether any was drawn.
pub fn draw_over(to: &mut [u32], from: &[u32]) -> bool {
    let mut any = 0;
    for (to, &p) in to.iter_mut().zip(from) {
        *to = if p != 0 { p } else { *to };
        any |= p;
    }
    any != 0
}

/// One cell's pixel graphics: 0xFFRRGGBB pixels, 0 where the cell's own
/// text and background show through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tile {
    pub width: usize,
    pub height: usize,
    pub pixels: Box<[u32]>,
}

/// The most links a screen and its scrollback hold; then the oldest that no
/// cell shows any more are forgotten.
const MAX_LINKS: usize = 1024;

/// The addresses links go to, by ID.
#[derive(Debug, Default)]
struct Links {
    store: Vec<Option<String>>,
}

impl Links {
    fn get(&self, id: u16) -> Option<&str> {
        id.checked_sub(1).and_then(|i| self.store.get(i as usize)).and_then(|l| l.as_deref())
    }

    fn full(&self) -> bool {
        self.store.len() >= MAX_LINKS && self.store.iter().all(Option::is_some)
    }

    fn collect(&mut self, used: &std::collections::HashSet<u16>) {
        for (i, l) in self.store.iter_mut().enumerate() {
            if !used.contains(&(i as u16 + 1)) {
                *l = None;
            }
        }
    }

    /// The ID of `uri`'s link, new if need be; 0 if there is no room.
    fn add(&mut self, uri: &str) -> u16 {
        let at = |i: usize| i as u16 + 1;
        if let Some(i) = self.store.iter().position(|l| l.as_deref() == Some(uri)) {
            return at(i);
        }
        let i = match self.store.iter().position(Option::is_none) {
            Some(i) => i,
            None if self.store.len() < MAX_LINKS => {
                self.store.push(None);
                self.store.len() - 1
            }
            None => return 0,
        };
        self.store[i] = Some(uri.to_string());
        at(i)
    }
}

impl Tile {
    /// The memory its pixels take.
    pub fn bytes(&self) -> usize {
        self.pixels.len() * std::mem::size_of::<u32>()
    }
}

/// The tiles the screen's cells (and scrollback) show, by ID. Ones no cell
/// shows any more are reused once there are many.
#[derive(Debug, Default)]
pub struct Tiles {
    store: Vec<Option<Tile>>,
    free: Vec<u32>,
    /// Look for unused tiles once there are this many.
    next_collect: usize,
    /// The memory the tiles kept take.
    bytes: usize,
}

impl Tiles {
    pub fn get(&self, id: u32) -> Option<&Tile> {
        id.checked_sub(1).and_then(|i| self.store.get(i as usize)).and_then(|t| t.as_ref())
    }

    /// The memory the tiles kept take, those no cell shows any more and
    /// not yet freed included.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn full(&self) -> bool {
        self.free.is_empty() && self.store.len() >= self.next_collect.max(4096)
    }

    /// Free every tile not in `used`.
    fn collect(&mut self, used: &std::collections::HashSet<u32>) {
        self.free.clear();
        for (i, t) in self.store.iter_mut().enumerate() {
            let id = i as u32 + 1;
            if !used.contains(&id) {
                self.bytes -= t.take().map_or(0, |t| t.bytes());
                self.free.push(id);
            }
        }
        self.next_collect = (self.store.len() - self.free.len()) * 2;
    }

    fn add(&mut self, tile: Tile) -> u32 {
        self.bytes += tile.bytes();
        match self.free.pop() {
            Some(id) => {
                self.store[id as usize - 1] = Some(tile);
                id
            }
            None => {
                self.store.push(Some(tile));
                self.store.len() as u32
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &Screen, y: usize) -> String {
        Screen::row_text(s.row(y))
    }

    fn write(s: &mut Screen, text: &[u8]) {
        for &b in text {
            s.put(b);
        }
    }

    /// As CTerm, SyncTERM and ANSI.SYS: on to the next row at once, so a
    /// full row and CR LF leave an empty one, and the last cell scrolls.
    #[test]
    fn immediate_wrap_at_last_column() {
        let mut s = Screen::new(4, 3, 10);
        write(&mut s, b"abcd");
        assert_eq!(s.cursor(), (0, 1));
        s.move_by(1, 0);
        s.put(b'x');
        assert_eq!(text(&s, 1), " x");
        s.move_to(0, 2);
        write(&mut s, b"efgh");
        assert_eq!(
            (text(&s, 0), text(&s, 1), text(&s, 2), s.cursor()),
            (" x".into(), "efgh".into(), "".into(), (0, 2))
        );
        assert_eq!(s.scrollback_len(), 1);
        // Without autowrap the last column is written over.
        s.autowrap = false;
        write(&mut s, b"12345");
        assert_eq!((text(&s, 2), s.cursor()), ("1235".into(), (3, 2)));
    }

    #[test]
    fn delayed_wrap_at_last_column() {
        let mut s = Screen::new(4, 3, 10);
        s.wrap = Wrap::Vt;
        write(&mut s, b"abcd");
        assert_eq!(s.cursor(), (3, 0));
        s.carriage_return();
        s.line_feed();
        s.put(b'e');
        assert_eq!(text(&s, 0), "abcd");
        assert_eq!(text(&s, 1), "e");
        // A move takes the held wrap away.
        write(&mut s, b"fgh");
        s.move_by(-1, 0);
        s.put(b'!');
        assert_eq!((text(&s, 1), s.cursor()), ("ef!h".into(), (3, 1)));
    }

    /// An art file as ansilove and icy_view read it: only a bare LF takes
    /// the held wrap's place; CR and anything else do the wrap first, so a
    /// full row and CR LF leave an empty row and a move back up after them
    /// lands on the row the wrap made, not on the full one.
    #[test]
    fn art_wraps_before_anything_but_a_bare_line_feed() {
        let art = || {
            let mut s = Screen::new(4, 5, 0);
            s.wrap = Wrap::Art;
            write(&mut s, b"abcd");
            s
        };
        // A full row and CR LF: an empty row, as on a BBS.
        let mut s = art();
        s.carriage_return();
        s.line_feed();
        s.put(b'e');
        assert_eq!((text(&s, 1), text(&s, 2), s.cursor()), ("".into(), "e".into(), (1, 2)));
        // A full row and LF alone (a file from Unix): one row.
        let mut s = art();
        s.line_feed();
        s.put(b'e');
        assert_eq!((text(&s, 1), s.cursor()), ("e".into(), (1, 1)));
        // CR LF, up one and on: art drawn for DOS draws the row the wrap
        // made, and the full row keeps its last glyph.
        let mut s = art();
        s.carriage_return();
        s.line_feed();
        s.move_by(0, -1);
        s.put(b'e');
        assert_eq!((text(&s, 0), text(&s, 1)), ("abcd".into(), "e".into()));
        // A glyph or a move does the wrap first, as in a document.
        let mut s = art();
        s.move_by(2, 0);
        s.put(b'e');
        assert_eq!(text(&s, 1), "  e");
        // Not full: CR is only CR.
        let mut s = Screen::new(4, 5, 0);
        s.wrap = Wrap::Art;
        write(&mut s, b"abc");
        s.carriage_return();
        s.line_feed();
        s.put(b'e');
        assert_eq!((text(&s, 1), s.cursor()), ("e".into(), (1, 1)));
        // Art 80 columns wide or wider is art; a narrower file never
        // wrapped at its own width.
        assert_eq!((Wrap::for_art(80), Wrap::for_art(160)), (Wrap::Art, Wrap::Art));
        assert_eq!((Wrap::for_art(45), Wrap::for_art(79)), (Wrap::Document, Wrap::Document));
    }

    /// A document: CR and LF take the held wrap away, anything else does it.
    #[test]
    fn a_document_wraps_before_anything_but_a_new_line() {
        let doc = || {
            let mut s = Screen::new(4, 4, 0);
            s.wrap = Wrap::Document;
            write(&mut s, b"abcd");
            s
        };
        let mut s = doc();
        s.carriage_return();
        s.line_feed();
        s.put(b'e');
        assert_eq!((text(&s, 1), s.cursor()), ("e".into(), (1, 1)));
        let mut s = doc();
        s.line_feed();
        s.put(b'e');
        assert_eq!((text(&s, 1), s.cursor()), ("e".into(), (1, 1)));
        let mut s = doc();
        s.move_by(2, 0);
        s.put(b'e');
        assert_eq!(text(&s, 1), "  e");
        let mut s = doc();
        s.save_cursor();
        s.move_to(3, 3);
        s.restore_cursor();
        s.put(b'e');
        assert_eq!(text(&s, 1), "e");
        let mut s = doc();
        s.erase_line(0);
        assert_eq!((text(&s, 0), s.cursor()), ("abcd".into(), (0, 1)));
    }

    #[test]
    fn a_terminal_type_says_how_it_wraps() {
        for name in
            ["xterm", "xterm-256color", "XTERM", "linux", "vt100", "vt220", "screen.xterm-256color", "tmux-256color"]
        {
            assert_eq!(Wrap::for_terminal_type(name), Wrap::Vt, "{name}");
        }
        for name in ["ANSI", "ansi-bbs", "pcansi", "syncterm", "PETSCII", "vt52", "", "stuff", "dumb"] {
            assert_eq!(Wrap::for_terminal_type(name), Wrap::Immediate, "{name}");
        }
    }

    #[test]
    fn scrolling_feeds_scrollback() {
        let mut s = Screen::new(4, 2, 10);
        for &b in b"ab" {
            s.put(b);
            s.carriage_return();
            s.line_feed();
        }
        assert_eq!(s.scrollback_len(), 1);
        assert_eq!(Screen::row_text(s.scrollback_line(0)), "a");
        assert_eq!(text(&s, 0), "b");
    }

    /// A board with a status line at the bottom still leaves something to
    /// scroll back to.
    #[test]
    fn a_region_at_the_top_feeds_scrollback() {
        let mut s = Screen::new(4, 5, 100);
        s.draw_text(0, 4, b"stat", DEFAULT_FG, DEFAULT_BG);
        s.set_scroll_region(0, 3);
        for i in 0..10u8 {
            s.put(b'0' + i);
            s.carriage_return();
            s.line_feed();
        }
        assert_eq!(s.scrollback_len(), 7);
        assert_eq!(Screen::row_text(s.scrollback_line(0)), "0");
        assert_eq!(text(&s, 4), "stat");
        // A region under a title keeps its lines as well (as CTerm does).
        s.clear_scrollback();
        s.draw_text(0, 0, b"head", DEFAULT_FG, DEFAULT_BG);
        s.set_scroll_region(1, 3);
        s.move_to(0, 3);
        for i in 0..5u8 {
            s.carriage_return();
            s.line_feed();
            s.put(b'a' + i);
        }
        assert_eq!(s.scrollback_len(), 5);
        assert_eq!(Screen::row_text(s.scrollback_line(3)), "a");
        assert_eq!((text(&s, 0), text(&s, 3)), ("head".to_string(), "e".to_string()));
    }

    /// A tab with no stop left on the line goes on to the next one, as in
    /// CTerm: from the last stop's column on, and every tab once the stops
    /// are cleared; at the bottom it scrolls.
    #[test]
    fn a_tab_past_the_last_stop_goes_to_the_next_line() {
        let mut s = Screen::new(80, 3, 10);
        for _ in 0..9 {
            s.tab();
        }
        assert_eq!(s.cursor(), (72, 0));
        s.tab();
        assert_eq!(s.cursor(), (0, 1));
        s.move_to(79, 1);
        s.tab();
        assert_eq!(s.cursor(), (0, 2));
        s.clear_tab_stops(true);
        s.put(b'x');
        s.tab();
        assert_eq!((s.cursor(), s.scrollback_len(), text(&s, 1)), ((0, 2), 1, "x".to_string()));
    }

    #[test]
    fn clear_screen_saves_to_scrollback() {
        let mut s = Screen::new(4, 3, 10);
        s.put(b'x');
        s.erase_display(2);
        assert_eq!(s.scrollback_len(), 1);
        assert_eq!(s.cursor(), (0, 0));
    }

    #[test]
    fn insert_delete_chars() {
        let mut s = Screen::new(5, 1, 0);
        s.draw_text(0, 0, b"abcde", DEFAULT_FG, DEFAULT_BG);
        s.move_to(1, 0);
        s.delete_chars(2);
        assert_eq!(text(&s, 0), "ade");
        s.insert_chars(1);
        assert_eq!(text(&s, 0), "a de");
    }

    #[test]
    fn ice_colors_resolve() {
        let c = Cell { flags: flags::BOLD | flags::BLINK, ..Cell::new(b'A', Color::Pc(1), Color::Pc(4)) };
        assert_eq!(c.resolve(false), (VGA[9], VGA[4], true));
        assert_eq!(c.resolve(true), (VGA[9], VGA[12], false));
    }
}
