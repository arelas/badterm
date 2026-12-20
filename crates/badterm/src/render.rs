//! Software rasterizer: draws character cells with a bitmap font into a
//! native-resolution frame, then scales it into the window buffer, with an
//! optional CRT look (see [`crate::crt`]).

use std::iter::once;
use std::ops::Range;
use std::slice::from_ref;

use badterm_core::screen::{Cell, Color, Look, Tiles, flags};

use crate::crt::{Crt, CrtMode, Curvature, Glow, Scanlines};
use crate::selection::Selection;

/// An 8-pixel-wide bitmap font with 256 glyphs, indexed by byte (CP437 for
/// the VGA fonts, ISO-8859-1 for the Amiga ones).
#[derive(Clone, Copy)]
pub struct Font {
    pub height: usize,
    data: &'static [u8],
    /// The CTerm font ID.
    pub id: u8,
}

/// CTerm's built-in code-page fonts (IDs 1-31, as SyncTERM numbers them),
/// with short names and their languages: SyncTERM's own bitmaps, at 8x16
/// and 8x8 (see assets/fonts/README.md).
pub const CODEPAGE_FONTS: [(u8, &str, &str); 31] = [
    (1, "CP1251 swiss", "Cyrillic"),
    (2, "KOI8-R", "Russian"),
    (3, "ISO-8859-2", "Central European"),
    (4, "ISO-8859-4 wide9", "Baltic"),
    (5, "CP866 (c)", "Russian"),
    (6, "ISO-8859-9", "Turkish"),
    (7, "haik8", "Armenian"),
    (8, "ISO-8859-8", "Hebrew"),
    (9, "KOI8-U", "Ukrainian"),
    (10, "ISO-8859-15 thin", "West European"),
    (11, "ISO-8859-4 9bit", "Baltic"),
    (12, "KOI8-R (b)", "Russian"),
    (13, "ISO-8859-4 wide", "Baltic"),
    (14, "ISO-8859-5", "Cyrillic"),
    (15, "ARMSCII-8", "Armenian"),
    (16, "ISO-8859-15", "West European"),
    (17, "CP850 thin", "Latin I"),
    (18, "CP850", "Latin I"),
    (19, "CP865 thin", "Nordic"),
    (20, "CP1251", "Cyrillic"),
    (21, "ISO-8859-7", "Greek"),
    (22, "KOI8-R (c)", "Russian"),
    (23, "ISO-8859-4", "Baltic"),
    (24, "ISO-8859-1", "West European"),
    (25, "CP866", "Russian"),
    (26, "CP437 thin", "English"),
    (27, "CP866 (b)", "Russian"),
    (28, "CP865", "Nordic"),
    (29, "CP866U", "Ukrainian"),
    (30, "ISO-8859-1 thin", "West European"),
    (31, "CP1131 swiss", "Belarusian"),
];

/// The Amiga fonts BadTerm has, by CTerm font ID, with their names. All
/// are 8x16.
pub const EXTRA_FONTS: [(u8, &str); 6] = [
    (42, "Topaz"),
    (40, "Topaz Plus"),
    (41, "MicroKnight"),
    (39, "MicroKnight Plus"),
    (37, "P0T-NOoDLE"),
    (38, "mO'sOul"),
];

impl Font {
    pub fn vga_8x16() -> Font {
        Font { height: 16, data: include_bytes!("../assets/fonts/vga_8x16.bin"), id: 0 }
    }

    /// For the 28-line mode, as a VGA's 400 lines hold 28 of 14.
    pub fn vga_8x14() -> Font {
        Font { height: 14, data: include_bytes!("../assets/fonts/vga_8x14.bin"), id: 0 }
    }

    /// For 50-line modes.
    pub fn vga_8x8() -> Font {
        Font { height: 8, data: include_bytes!("../assets/fonts/vga_8x8.bin"), id: 0 }
    }

    /// The font with this CTerm ID, at the height of `base` (the screen
    /// mode's font: 16, 14 or 8 lines). IDs BadTerm lacks give `base`.
    pub fn cterm(id: u8, base: Font) -> Font {
        // The C64 (and C128) and Atari fonts are 8x8 whatever the mode:
        // their screens are laid out for them (see `Font::eight_only`).
        let eight: Option<&'static [u8]> = match id {
            32 | 34 => Some(include_bytes!("../assets/fonts/c64_upper.bin")),
            33 | 35 => Some(include_bytes!("../assets/fonts/c64_lower.bin")),
            36 => Some(include_bytes!("../assets/fonts/atari.bin")),
            _ => None,
        };
        if let Some(data) = eight {
            return Font { height: 8, data, id };
        }
        if id == badterm_core::viewdata::FONT {
            let f = Font::viewdata(base);
            return f.scaled_to(base.height);
        }
        // The code pages: 8x16, 8x14 in the 28-line mode, 8x8 in the 43-
        // and 50-line ones.
        if (1..=31).contains(&id) {
            static TALL: &[u8] = include_bytes!("../assets/fonts/codepages_8x16.bin");
            static MIDDLE: &[u8] = include_bytes!("../assets/fonts/codepages_8x14.bin");
            static SHORT: &[u8] = include_bytes!("../assets/fonts/codepages_8x8.bin");
            let i = id as usize - 1;
            return match base.height {
                8 => Font { height: 8, data: &SHORT[i * 2048..][..2048], id },
                14 => Font { height: 14, data: &MIDDLE[i * 3584..][..3584], id },
                _ => Font { height: 16, data: &TALL[i * 4096..][..4096], id },
            };
        }
        // The Amiga fonts at 8 and 14 lines.
        if (37..=42).contains(&id) && base.height != 16 {
            static SHORT: &[u8] = include_bytes!("../assets/fonts/amiga/amiga_8x8.bin");
            static MIDDLE: &[u8] = include_bytes!("../assets/fonts/amiga/amiga_8x14.bin");
            let i = id as usize - 37;
            return match base.height {
                8 => Font { height: 8, data: &SHORT[i * 2048..][..2048], id },
                14 => Font { height: 14, data: &MIDDLE[i * 3584..][..3584], id },
                _ => base,
            };
        }
        let data: &'static [u8] = match (id, base.height) {
            (42, 16) => include_bytes!("../assets/fonts/amiga/topaz_a1200.bin"),
            (40, 16) => include_bytes!("../assets/fonts/amiga/topazplus_a1200.bin"),
            (41, 16) => include_bytes!("../assets/fonts/amiga/microknight.bin"),
            (39, 16) => include_bytes!("../assets/fonts/amiga/microknightplus.bin"),
            (37, 16) => include_bytes!("../assets/fonts/amiga/p0t-noodle.bin"),
            (38, 16) => include_bytes!("../assets/fonts/amiga/mosoul.bin"),
            _ => return base,
        };
        Font { height: 16, data, id }
    }

    /// A font the BBS loaded, at the base's height: one of another height
    /// (8x14 on a 16-line screen, say) is stretched to it, once.
    pub fn loaded(f: badterm_core::screen::LoadedFont, base: Font) -> Font {
        Font { height: f.height as usize, data: f.data, id: f.slot }.scaled_to(base.height)
    }

    /// This font stretched (or squeezed) to `to` lines, once.
    fn scaled_to(self, to: usize) -> Font {
        let (from, f) = (self.height, self);
        if from == to {
            return f;
        }
        use std::collections::HashMap;
        use std::sync::Mutex;
        /// Stretched fonts, by the font's address and the height.
        type Scaled = HashMap<(usize, usize), &'static [u8]>;
        static SCALED: Mutex<Option<Scaled>> = Mutex::new(None);
        let mut cache = SCALED.lock().unwrap_or_else(|e| e.into_inner());
        let data = *cache.get_or_insert_with(HashMap::new).entry((f.data.as_ptr() as usize, to)).or_insert_with(|| {
            let scaled: Vec<u8> =
                (0..256).flat_map(|c| (0..to).map(move |y| f.data[c * from + y * from / to])).collect();
            Box::leak(scaled.into_boxed_slice())
        });
        Font { height: to, data, id: f.id }
    }

    /// Teletext's glyphs (see [`badterm_core::viewdata`]), at the base's height.
    fn viewdata(base: Font) -> Font {
        static TALL: std::sync::LazyLock<Vec<u8>> =
            std::sync::LazyLock::new(|| viewdata_font(include_bytes!("../assets/fonts/vga_8x16.bin"), 16));
        static SHORT: std::sync::LazyLock<Vec<u8>> =
            std::sync::LazyLock::new(|| viewdata_font(include_bytes!("../assets/fonts/vga_8x8.bin"), 8));
        let data: &'static [u8] = if base.height == 8 { &SHORT } else { &TALL };
        Font { height: base.height, data, id: badterm_core::viewdata::FONT }
    }

    /// Fonts that exist only at 8x8 (the C64's and Atari's): a screen in
    /// one is laid out in 8x8 cells.
    pub fn eight_only(id: u8) -> bool {
        matches!(id, 32..=36)
    }

    fn row(&self, ch: u8, y: usize) -> u8 {
        self.data[ch as usize * self.height + y]
    }

    /// A glyph's row as the screen draws it, for the terminal's copies of
    /// its pixels (see [`badterm_core::screen::Screen::glyphs`]): the cell's
    /// font in the look, at the cell's height.
    pub fn glyph_row(look: &badterm_core::screen::Look, font: u8, ch: u8, row: usize, height: usize) -> u8 {
        let base = match height {
            ..=8 => Font::vga_8x8(),
            14 => Font::vga_8x14(),
            _ => Font::vga_8x16(),
        };
        let f = match font {
            0 => base,
            id => match look.loaded_font(id) {
                Some(f) => Font::loaded(f, base),
                None => Font::cterm(id, base),
            },
        };
        f.row(ch, (row * f.height / height.max(1)).min(f.height - 1))
    }
}

/// The teletext font: the CP437 font `vga` (`h` rows a glyph) with the UK
/// set's own characters in the control-code slots, and the 2x3 mosaics,
/// contiguous at 0x80 + pattern and separated (with gaps) at 0xC0 +.
fn viewdata_font(vga: &[u8], h: usize) -> Vec<u8> {
    use badterm_core::viewdata as v;
    let mut f = vga[..256 * h].to_vec();
    let copy = |f: &mut Vec<u8>, to: u8, from: u8| {
        let src = vga[from as usize * h..][..h].to_vec();
        f[to as usize * h..][..h].copy_from_slice(&src);
    };
    copy(&mut f, v::GLYPH_POUND, 0x9C);
    copy(&mut f, v::GLYPH_HALF, 0xAB);
    copy(&mut f, v::GLYPH_QUARTER, 0xAC);
    copy(&mut f, v::GLYPH_BARS, 0xBA);
    copy(&mut f, v::GLYPH_DASH, 0xC4);
    copy(&mut f, v::GLYPH_BLOCK, 0xDB);
    copy(&mut f, v::GLYPH_DIVIDE, 0xF6);
    // ¾: ¼ with a small 3 over the stroke.
    copy(&mut f, v::GLYPH_THREE_QUARTERS, 0xAC);
    if h == 16 {
        let g = &mut f[v::GLYPH_THREE_QUARTERS as usize * h..][..h];
        for (row, three) in [0xE0u8, 0x10, 0x60, 0x10, 0xE0].iter().enumerate() {
            g[1 + row] = (g[1 + row] & 0x0F) | three;
        }
    }
    // Mosaics: three bands of two blocks.
    // Teletext's bands are 6, 8 and 6 lines of 20.
    let b1 = (h * 3 + 5) / 10;
    let bands = [(0, b1), (b1, h - b1), (h - b1, h)];
    for pattern in 0..64u8 {
        for (separated, base) in [(false, 0x80usize), (true, 0xC0)] {
            let g = &mut f[(base + pattern as usize) * h..][..h];
            for (band, &(top, bottom)) in bands.iter().enumerate() {
                let (left, right) = (pattern >> (band * 2) & 1 != 0, pattern >> (band * 2 + 1) & 1 != 0);
                // Separated blocks leave a gap on their right and below.
                let (lbits, rbits, last) = if separated { (0xE0u8, 0x0E, bottom - 1) } else { (0xF0, 0x0F, bottom) };
                for row in &mut g[top..bottom] {
                    *row = 0;
                }
                for row in &mut g[top..last] {
                    *row = if left { lbits } else { 0 } | if right { rbits } else { 0 };
                }
            }
        }
    }
    f
}

/// How the native frame is fitted to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scaling {
    /// The largest whole-number scale that fits, so every pixel is exact.
    Integer,
    /// As large as fits (keeping the aspect ratio), for fullscreen. Pixels
    /// stay sharp: only the seams between them, where a screen pixel
    /// straddles two frame pixels, are blended.
    Fill,
    /// The whole area, whatever its shape.
    Stretch,
}

/// How a frame is presented.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    pub scaling: Scaling,
    /// Height of a frame pixel relative to its width: 1.0 for square
    /// pixels, about 1.2 to show 640x400 at the 4:3 shape of a CRT.
    pub pixel_aspect: f64,
    pub crt: CrtMode,
    pub glow: Glow,
    pub scanlines: Scanlines,
    pub curvature: Curvature,
}

impl Default for Display {
    fn default() -> Display {
        Display {
            scaling: Scaling::Integer,
            pixel_aspect: 1.0,
            crt: CrtMode::Off,
            glow: Glow::Light,
            scanlines: Scanlines::Medium,
            curvature: Curvature::Off,
        }
    }
}

/// One frame to draw: a list of rows of cells plus cursor state.
pub struct Frame<'a> {
    pub rows: Vec<&'a [Cell]>,
    /// Cursor cell, if it should be shown.
    pub cursor: Option<(usize, usize)>,
    pub ice: bool,
    /// Text selected with the mouse, drawn in inverse.
    pub selection: Option<Selection>,
    /// The palette and fonts for the first `look_rows` rows (the BBS's
    /// screen); the rest (the status bar) are drawn in the standard look.
    pub look: &'a Look,
    pub look_rows: usize,
    /// The look of the other rows: BadTerm's own screens and status bar,
    /// in the color theme's palette.
    pub ui_look: &'a Look,
    /// RIPscrip graphics under the BBS's screen: they show through cells
    /// left blank on black.
    pub graphics: Option<Graphics<'a>>,
    /// Pixel graphics (sixel) the BBS's cells show, by [`Cell::tile`].
    pub tiles: Option<&'a Tiles>,
}

/// A picture in 16 palette colors, stretched over the BBS's screen.
#[derive(Clone, Copy)]
pub struct Graphics<'a> {
    pub pixels: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub palette: [u32; 16],
}

impl<'a> Frame<'a> {
    /// Rows drawn in the standard look.
    pub fn plain(rows: Vec<&'a [Cell]>, cursor: Option<(usize, usize)>, ice: bool) -> Frame<'a> {
        Frame {
            rows,
            cursor,
            ice,
            selection: None,
            look: Look::standard(),
            look_rows: 0,
            ui_look: Look::standard(),
            graphics: None,
            tiles: None,
        }
    }
}

pub struct Renderer {
    font: Font,
    /// Cell width: 8, or 9 as on a VGA in text mode.
    cell_w: usize,
    cols: usize,
    rows: usize,
    native: Vec<u32>,
    crt: Crt,
    scaler: Scaler,
    /// What [`Renderer::show`] last drew: the window's whole picture, the
    /// native frame it is of, and what it was drawn for.
    picture: Vec<u32>,
    shown: Vec<u32>,
    shown_for: Option<Layout>,
}

/// All that places and colors a picture in a window, besides the frame.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    window: (usize, usize),
    area: (usize, usize, usize, usize),
    native: (usize, usize),
    display: Display,
    bezel: Option<u64>,
    /// Drawn by a GPU ([`Renderer::show_by_gpu`]), not here.
    by_gpu: bool,
}

/// What [`Renderer::show`] did.
pub struct Shown {
    /// Where the picture is in the window: (x, y, w, h).
    pub rect: (usize, usize, usize, usize),
    /// The window's rows that differ from the last time, in order.
    pub changed: Vec<Range<usize>>,
}

/// What [`Renderer::show_by_gpu`] did.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct ByGpu {
    /// Where the picture is in the window: (x, y, w, h).
    pub rect: (usize, usize, usize, usize),
    /// The rows of [`Renderer::gpu_frame`] that differ from the last time
    /// (all of them for a new layout), in order.
    pub dirty: Vec<Range<usize>>,
    /// Whether the window looks any different: new rows, or a new size or
    /// setting, which draws it again whole.
    pub changed: bool,
}

impl Renderer {
    pub fn new(font: Font, cols: usize, rows: usize) -> Renderer {
        let mut r = Renderer {
            font,
            cell_w: 8,
            cols: 0,
            rows: 0,
            native: Vec::new(),
            crt: Crt::default(),
            scaler: Scaler::default(),
            picture: Vec::new(),
            shown: Vec::new(),
            shown_for: None,
        };
        r.set_layout(font, 8, cols, rows);
        r
    }

    /// Change the font, cell width (8 or 9) or grid size.
    pub fn set_layout(&mut self, font: Font, cell_w: usize, cols: usize, rows: usize) {
        self.font = font;
        self.cell_w = cell_w;
        self.cols = cols;
        self.rows = rows;
        let len = self.native_width() * self.native_height();
        if self.native.len() != len {
            self.native = vec![0; len];
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn native_width(&self) -> usize {
        self.cols * self.cell_w
    }

    pub fn native_height(&self) -> usize {
        self.rows * self.font.height
    }

    /// Rasterize `frame` at native resolution. `blink_on` is the phase of
    /// blinking text, `cursor_on` the phase of the cursor.
    pub fn draw(&mut self, frame: &Frame, blink_on: bool, cursor_on: bool) {
        let nw = self.native_width();
        let (fh, cw) = (self.font.height, self.cell_w);
        let blank = Cell::default();
        for y in 0..self.rows {
            let row = frame.rows.get(y).copied().unwrap_or(&[]);
            for x in 0..self.cols {
                let cell = row.get(x).unwrap_or(&blank);
                // The BBS's rows in its look; BadTerm's own (its screens,
                // and dialogs over the BBS's) in the scheme's.
                let ui = y >= frame.look_rows || cell.is_ui();
                let look = if ui { frame.ui_look } else { frame.look };
                let (mut fg, mut bg, blinks) = cell.resolve_with(frame.ice, look);
                let font = match look.font_for(cell) {
                    0 => self.font,
                    id => match look.loaded_font(id) {
                        Some(f) => Font::loaded(f, self.font),
                        None => Font::cterm(id, self.font),
                    },
                };
                if frame.selection.is_some_and(|s| s.contains(x, y)) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let hide = blinks && !blink_on;
                // The C64's and Atari's cursor is the whole cell in reverse,
                // and the Atari's does not blink (as SyncTERM draws them); the
                // PC's is a VGA underline.
                let machine_cursor = (32..=36).contains(&font.id);
                let cursor_here = (cursor_on || font.id == 36) && frame.cursor == Some((x, y));
                let cursor_from = if machine_cursor { 0 } else { fh - 2 };
                // A VGA's ninth column repeats the eighth for the line-drawing
                // glyphs, so their lines join up; otherwise it is background.
                // The VGA does it by the code alone, in any font it is given,
                // as SyncTERM does; the 8-bit machines' and the Amiga's fonts
                // are not VGA fonts and have letters there.
                let teletext = font.id == badterm_core::viewdata::FONT;
                let extend = !teletext && !(32..=42).contains(&font.id) && (0xC0..=0xDF).contains(&cell.ch)
                    || teletext && (0x80..=0xBF).contains(&cell.ch);
                // Teletext double height: half the glyph, stretched.
                let glyph_row = |gy: usize| match cell.flags & (flags::DOUBLE_TOP | flags::DOUBLE_BOTTOM) {
                    flags::DOUBLE_TOP => gy / 2,
                    flags::DOUBLE_BOTTOM => (fh + gy) / 2,
                    _ => gy,
                };
                // Graphics show through a black background.
                let graphics = frame.graphics.filter(|_| {
                    !ui && cell.bg == Color::Pc(0) && cell.flags & flags::REVERSE == 0 && bg == look.rgb(Color::Pc(0))
                });
                let tile = frame.tiles.filter(|_| cell.tile != 0 && !ui).and_then(|t| t.get(cell.tile));
                for gy in 0..fh {
                    let mut bits = if hide { 0 } else { font.row(cell.ch, glyph_row(gy)) as u16 };
                    if cell.flags & flags::UNDERLINE != 0 && gy == fh - 1 && !hide {
                        bits = 0x1FF;
                    }
                    // A link (OSC 8): a dot every four pixels under it, in
                    // the text's color, as SyncTERM marks one.
                    if cell.link != 0 && !ui && gy == fh - 1 && !hide {
                        bits |= if cw == 9 { 0x188 } else { 0x88 };
                    }
                    // VGA-style underline cursor on the bottom two scan lines.
                    if cursor_here && gy >= cursor_from {
                        bits = if machine_cursor { !bits & 0x1FF } else { 0x1FF };
                    }
                    let base = (y * fh + gy) * nw + x * cw;
                    for gx in 0..8 {
                        self.native[base + gx] = if bits & (0x80 >> gx) != 0 { fg } else { bg };
                    }
                    if cw == 9 {
                        let on = bits & 0x100 != 0 || extend && bits & 1 != 0;
                        self.native[base + 8] = if on { fg } else { bg };
                    }
                    if let Some(g) = graphics {
                        let (text_w, text_h) = (self.cols * cw, frame.look_rows * fh);
                        let gyy = ((y * fh + gy) * g.height / text_h).min(g.height - 1);
                        for gx in 0..cw {
                            let on = gx < 8 && bits & (0x80 >> gx) != 0 || gx == 8 && self.native[base + 8] == fg;
                            if !on {
                                let gxx = ((x * cw + gx) * g.width / text_w).min(g.width - 1);
                                self.native[base + gx] = g.palette[g.pixels[gyy * g.width + gxx] as usize & 15];
                            }
                        }
                    }
                    // Pixel graphics over the cell, scaled to it (a 9-dot
                    // cell repeats the eighth column); the cursor stays seen.
                    if let Some(t) = tile.filter(|_| !(cursor_here && gy >= cursor_from)) {
                        let row = &t.pixels[(gy * t.height / fh).min(t.height - 1) * t.width..][..t.width];
                        for gx in 0..cw {
                            let p = row[(gx * t.width / cw).min(t.width - 1)];
                            if p != 0 {
                                self.native[base + gx] = p & 0x00FF_FFFF;
                            }
                        }
                    }
                }
            }
        }
    }

    /// A visual bell over the top `rows` text rows: each color a third of
    /// the way to its opposite. Seen, but gentler on the eyes than the whole
    /// screen turned over.
    pub fn flash(&mut self, rows: usize) {
        let n = (rows * self.font.height * self.native_width()).min(self.native.len());
        for p in &mut self.native[..n] {
            let toward = |shift: u32| ((((*p >> shift) & 0xFF) + 255) / 3) << shift;
            *p = toward(16) | toward(8) | toward(0);
        }
    }

    /// Where a point of the native frame is in a picture `width` x `height`
    /// stretched over the top `rows` text rows, if it is over them.
    pub fn graphics_point(
        &self,
        x: usize,
        y: usize,
        rows: usize,
        width: usize,
        height: usize,
    ) -> Option<(usize, usize)> {
        let (text_w, text_h) = (self.native_width(), rows * self.font.height);
        (x < text_w && y < text_h).then(|| (x * width / text_w, y * height / text_h))
    }

    /// The frame drawn by the last [`Renderer::draw`], as 0RGB pixels.
    pub fn pixels(&self) -> &[u32] {
        &self.native
    }

    /// Scale the native frame into `out` (a `width` x `height` buffer),
    /// centered, keeping its shape (with `display.pixel_aspect` applied).
    /// Returns the destination rectangle (x, y, w, h).
    pub fn blit(
        &mut self,
        out: &mut [u32],
        width: usize,
        height: usize,
        display: &Display,
    ) -> (usize, usize, usize, usize) {
        self.blit_in(out, width, height, (0, 0, width, height), display)
    }

    /// [`Renderer::blit`] into the `area` (x, y, w, h) of `out`, such as a
    /// bezel's screen; the rest of `out` is cleared to black.
    pub fn blit_in(
        &mut self,
        out: &mut [u32],
        width: usize,
        height: usize,
        area: (usize, usize, usize, usize),
        display: &Display,
    ) -> (usize, usize, usize, usize) {
        self.shown_for = None;
        let rect = self.place(width, height, area, display);
        self.prepare(rect, display, from_ref(&(0..self.native_height())));
        self.paint(out, width, rect, display, None, from_ref(&(0..height)));
        rect
    }

    /// Where the picture goes in the `area` of a window: (x, y, w, h).
    fn place(
        &self,
        width: usize,
        height: usize,
        area: (usize, usize, usize, usize),
        display: &Display,
    ) -> (usize, usize, usize, usize) {
        let (ax, ay) = (area.0.min(width - 1), area.1.min(height - 1));
        let (aw, ah) = (area.2.clamp(1, width - ax), area.3.clamp(1, height - ay));
        let (nw, nh) = (self.native_width(), self.native_height());
        let pa = display.pixel_aspect.max(0.1);
        let fit = (aw as f64 / nw as f64).min(ah as f64 / (nh as f64 * pa));
        let scale = match display.scaling {
            Scaling::Integer if fit >= 1.0 => fit.floor(),
            _ => fit,
        };
        let (dw, dh) = match display.scaling {
            Scaling::Stretch => (aw, ah),
            _ => (
                ((nw as f64 * scale).round() as usize).clamp(1, aw),
                ((nh as f64 * scale * pa).round() as usize).clamp(1, ah),
            ),
        };
        (ax + (aw - dw) / 2, ay + (ah - dh) / 2, dw, dh)
    }

    /// Ready the scaling and the CRT's light for a picture at `rect`, where
    /// only the native rows `dirty` differ from the last time.
    fn prepare(&mut self, rect: (usize, usize, usize, usize), display: &Display, dirty: &[Range<usize>]) {
        let (nw, nh) = (self.native_width(), self.native_height());
        self.scaler.set(nw, nh, rect.2, rect.3);
        if display.crt != CrtMode::Off {
            self.crt.light(display, &self.native, nw, nh, dirty);
            self.crt.bend(display, &self.scaler, nw, nh, (rect.2, rect.3), dirty);
        }
    }

    /// Paint the `rows` of a window (`width` pixels to a row of `out`):
    /// black, the picture at `rect`, and the bezel over it.
    fn paint(
        &self,
        out: &mut [u32],
        width: usize,
        rect: (usize, usize, usize, usize),
        display: &Display,
        bezel: Option<&[u32]>,
        rows: &[Range<usize>],
    ) {
        let (ox, oy, dw, dh) = rect;
        let (nw, crt_on) = (self.native_width(), display.crt != CrtMode::Off);
        let src: &[u32] = if crt_on { self.crt.lit() } else { &self.native };
        par_rows(out, width, rows, |band, rows| {
            let mut wide = Wide::new(dw);
            for (y, row) in rows.zip(band.chunks_mut(width)) {
                if y < oy || y >= oy + dh {
                    row.fill(0);
                } else {
                    row[..ox].fill(0);
                    row[ox + dw..].fill(0);
                    let dst = &mut row[ox..ox + dw];
                    if !crt_on || !self.crt.curved() {
                        self.scaler.row(src, nw, y - oy, &mut wide, dst);
                    }
                    if crt_on {
                        self.crt.shade_row(y - oy, dst);
                    }
                }
                if let Some(b) = bezel.and_then(|b| b.get(y * width..(y + 1) * width)) {
                    blend_over(row, b);
                }
            }
        });
    }

    /// Draw the frame for a window `width` x `height`, in its `area` (the
    /// bezel's screen, if there is one; the bezel's pixels come with a
    /// number that changes when they do). Only what differs from the last
    /// call is drawn again: the picture is kept, in [`Renderer::picture`].
    pub fn show(
        &mut self,
        width: usize,
        height: usize,
        area: (usize, usize, usize, usize),
        display: &Display,
        bezel: Option<(&[u32], u64)>,
    ) -> Shown {
        let rect = self.place(width, height, area, display);
        let (nw, nh) = (self.native_width(), self.native_height());
        let layout = Layout {
            window: (width, height),
            area,
            native: (nw, nh),
            display: *display,
            bezel: bezel.map(|(_, id)| id),
            by_gpu: false,
        };
        let fresh = self.shown_for != Some(layout) || self.shown.len() != self.native.len();
        let (dirty, changed): (Vec<_>, Vec<_>) = if fresh {
            self.picture.clear();
            self.picture.resize(width * height, 0);
            self.shown_for = Some(layout);
            (once(0..nh).collect(), once(0..height).collect())
        } else {
            let dirty = changed_rows(&self.shown, &self.native, nw);
            if dirty.is_empty() {
                return Shown { rect, changed: Vec::new() };
            }
            // The light of a row falls on its neighbours; the glass bends
            // rows of the picture over several of the window's.
            let spread = if display.crt == CrtMode::Off { 0 } else { crate::crt::spread(display.glow) };
            let lit = grow(&dirty, spread, nh);
            let changed = if display.crt != CrtMode::Off && display.curvature != crate::crt::Curvature::Off {
                self.crt.rows_showing(&self.scaler.rows_showing(&lit))
            } else {
                self.scaler.rows_showing(&lit)
            };
            (dirty, changed.into_iter().map(|r| r.start + rect.1..r.end + rect.1).collect())
        };
        self.shown.clone_from(&self.native);
        self.prepare(rect, display, &dirty);
        let mut picture = std::mem::take(&mut self.picture);
        self.paint(&mut picture, width, rect, display, bezel.map(|(b, _)| b), &changed);
        self.picture = picture;
        Shown { rect, changed }
    }

    /// The window's picture, as [`Renderer::show`] left it.
    pub fn picture(&self) -> &[u32] {
        &self.picture
    }

    /// [`Renderer::show`] for a GPU that scales the frame into the window
    /// itself, as the web build's does: nothing is drawn at the window's size
    /// here. The frame is readied at its own size ([`Renderer::gpu_frame`]:
    /// with phosphor mode on, tinted and glowing) and the picture placed;
    /// what is new is said. `bezel` is the number of the bezel's pixels.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn show_by_gpu(
        &mut self,
        width: usize,
        height: usize,
        area: (usize, usize, usize, usize),
        display: &Display,
        bezel: Option<u64>,
    ) -> ByGpu {
        let rect = self.place(width, height, area, display);
        let (nw, nh) = (self.native_width(), self.native_height());
        let layout = Layout { window: (width, height), area, native: (nw, nh), display: *display, bezel, by_gpu: true };
        let fresh = self.shown_for != Some(layout) || self.shown.len() != self.native.len();
        let dirty = if fresh { once(0..nh).collect() } else { changed_rows(&self.shown, &self.native, nw) };
        if dirty.is_empty() {
            return ByGpu { rect, dirty, changed: false };
        }
        self.shown_for = Some(layout);
        self.shown.clone_from(&self.native);
        let dirty = if display.crt == CrtMode::Off {
            dirty
        } else {
            // The light of a row falls on its neighbours.
            self.crt.light(display, &self.native, nw, nh, &dirty);
            grow(&dirty, crate::crt::spread(display.glow), nh)
        };
        ByGpu { rect, dirty, changed: true }
    }

    /// The frame a GPU scales into the window ([`Renderer::show_by_gpu`]),
    /// `native_width()` x `native_height()`: with phosphor mode on, its light.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn gpu_frame(&self, display: &Display) -> &[u32] {
        if display.crt == CrtMode::Off { &self.native } else { self.crt.lit() }
    }
}

/// The rows (`width` pixels each) in which two images differ. Rows a few
/// apart count as one run.
fn changed_rows(a: &[u32], b: &[u32], width: usize) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (y, (a, b)) in a.chunks(width.max(1)).zip(b.chunks(width.max(1))).enumerate() {
        if a != b {
            match out.last_mut() {
                Some(r) if y < r.end + 4 => r.end = y + 1,
                _ => out.push(y..y + 1),
            }
        }
    }
    out
}

/// Each run of rows made `by` longer at both ends, within `0..len`, and
/// runs that then meet joined.
pub fn grow(runs: &[Range<usize>], by: usize, len: usize) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in runs {
        let r = r.start.saturating_sub(by)..(r.end + by).min(len);
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// How a `src` image is scaled to a size: upscaling uses sharp bilinear,
/// which is exact at whole multiples; shrinking for a too-small window uses
/// nearest-neighbour.
#[derive(Default)]
pub struct Scaler {
    size: (usize, usize, usize, usize),
    /// For each output column and row, the first source pixel it covers and
    /// that pixel's share of it ([`taps`]).
    xs: Vec<(usize, u32)>,
    ys: Vec<(usize, u32)>,
}

/// Two rows of the source at the output's width, kept while they are needed
/// (most output rows show the same ones as the row before).
pub struct Wide {
    rows: [Vec<u32>; 2],
    of: [usize; 2],
}

impl Wide {
    pub fn new(width: usize) -> Wide {
        Wide { rows: [vec![0; width], vec![0; width]], of: [usize::MAX; 2] }
    }
}

impl Scaler {
    pub fn set(&mut self, nw: usize, nh: usize, dw: usize, dh: usize) {
        if self.size == (nw, nh, dw, dh) {
            return;
        }
        self.size = (nw, nh, dw, dh);
        if dw >= nw && dh >= nh {
            (self.xs, self.ys) = (taps(nw, dw), taps(nh, dh));
        } else {
            self.xs = (0..dw).map(|x| (x * nw / dw, 256)).collect();
            self.ys = (0..dh).map(|y| (y * nh / dh, 256)).collect();
        }
    }

    /// For each output column, the first source pixel it shows and that
    /// pixel's share of it, in 256ths (256: it alone); for a GPU's shader.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn columns(&self) -> &[(usize, u32)] {
        &self.xs
    }

    /// The same for each output row.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn rows(&self) -> &[(usize, u32)] {
        &self.ys
    }

    /// Row `y` of the output.
    pub fn row(&self, src: &[u32], nw: usize, y: usize, wide: &mut Wide, dst: &mut [u32]) {
        let (sy, wy) = self.ys[y];
        if wy == 256 {
            let i = self.widen(src, nw, sy, usize::MAX, wide);
            return dst.copy_from_slice(&wide.rows[i]);
        }
        let below = (sy + 1).min(self.size.1 - 1);
        let a = self.widen(src, nw, sy, below, wide);
        let b = self.widen(src, nw, below, sy, wide);
        for ((d, &a), &b) in dst.iter_mut().zip(&wide.rows[a]).zip(&wide.rows[b]) {
            *d = mix(a, b, wy);
        }
    }

    /// Have source row `sy` at the output's width, not in place of row
    /// `keep`; which of the two it is.
    fn widen(&self, src: &[u32], nw: usize, sy: usize, keep: usize, wide: &mut Wide) -> usize {
        if let Some(i) = wide.of.iter().position(|&r| r == sy) {
            return i;
        }
        let i = usize::from(wide.of[0] == keep);
        let row = &src[sy * nw..][..nw];
        for (d, &(sx, wx)) in wide.rows[i].iter_mut().zip(&self.xs) {
            *d = if wx == 256 { row[sx] } else { mix(row[sx], row[(sx + 1).min(nw - 1)], wx) };
        }
        wide.of[i] = sy;
        i
    }

    /// The output rows that show any of the source's `rows`.
    pub fn rows_showing(&self, rows: &[Range<usize>]) -> Vec<Range<usize>> {
        let last = self.size.1.saturating_sub(1);
        runs(self.ys.iter().map(|&(sy, wy)| {
            let below = if wy == 256 { sy } else { (sy + 1).min(last) };
            rows.iter().any(|r| r.contains(&sy) || r.contains(&below))
        }))
    }
}

/// The runs of `true`.
pub fn runs(on: impl Iterator<Item = bool>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, _) in on.enumerate().filter(|(_, on)| *on) {
        match out.last_mut() {
            Some(r) if r.end == i => r.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// Run `f` over the `rows` of `out` (`stride` pixels each), shared among a
/// few cores when there is enough to do: a core for each million pixels,
/// and never more than four, as the rest of the computer needs some too.
/// `f` gets a band of whole rows, and which rows they are.
pub fn par_rows(out: &mut [u32], stride: usize, rows: &[Range<usize>], f: impl Fn(&mut [u32], Range<usize>) + Sync) {
    static CORES: std::sync::LazyLock<usize> =
        std::sync::LazyLock::new(|| std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4));
    let total: usize = rows.iter().map(|r| r.len()).sum();
    let bands = (total * stride).div_ceil(1_000_000).clamp(1, *CORES);
    let per = total.div_ceil(bands).max(1);
    // The rows as pieces of `out`, dealt to bands of `per` rows.
    let mut work: Vec<Vec<(&mut [u32], Range<usize>)>> = vec![Vec::new()];
    let (mut rest, mut at, mut room) = (out, 0, per);
    for r in rows {
        let mut start = r.start;
        while start < r.end {
            if room == 0 {
                work.push(Vec::new());
                room = per;
            }
            let end = r.end.min(start + room);
            let (_, tail) = rest.split_at_mut((start - at) * stride);
            let (piece, tail) = tail.split_at_mut((end - start) * stride);
            work.last_mut().expect("never empty").push((piece, start..end));
            room -= end - start;
            (rest, at, start) = (tail, end, end);
        }
    }
    let run = |band: Vec<(&mut [u32], Range<usize>)>| band.into_iter().for_each(|(piece, rows)| f(piece, rows));
    let mut work = work.into_iter();
    let first = work.next();
    std::thread::scope(|scope| {
        for band in work {
            scope.spawn(|| run(band));
        }
        first.into_iter().for_each(run);
    });
}

/// Blend `over` (0xAARRGGBB) onto the pixels of `out`.
pub fn blend_over(out: &mut [u32], over: &[u32]) {
    for (o, &b) in out.iter_mut().zip(over) {
        let a = b >> 24;
        if a == 0 {
            continue;
        }
        if a == 255 {
            *o = b & 0xFF_FFFF;
            continue;
        }
        let mix = |shift: u32| {
            let (f, s) = ((b >> shift) & 0xFF, (*o >> shift) & 0xFF);
            ((f * a + s * (255 - a)) / 255) << shift
        };
        *o = mix(16) | mix(8) | mix(0);
    }
}

/// For each of `dst` output pixels covering `src` frame pixels (`dst` >=
/// `src`): the first frame pixel it covers, and that pixel's share of it in
/// 256ths (256 when it lies entirely within one frame pixel).
pub(crate) fn taps(src: usize, dst: usize) -> Vec<(usize, u32)> {
    (0..dst)
        .map(|d| {
            // The output pixel spans [d, d + 1) * src / dst in frame pixels;
            // in units of 1/dst that is [d * src, (d + 1) * src).
            let (start, end) = (d * src, (d + 1) * src);
            let first = start / dst;
            let boundary = (first + 1) * dst;
            if end <= boundary { (first, 256) } else { (first, ((boundary - start) * 256 / src) as u32) }
        })
        .collect()
}

/// Blend two 0RGB pixels: `w`/256 of `a`, the rest `b`.
pub fn mix(a: u32, b: u32, w: u32) -> u32 {
    // Red and blue at once, then green: each has room for its product.
    let rb = ((a & 0xFF00FF) * w + (b & 0xFF00FF) * (256 - w)) >> 8;
    let g = (((a >> 8) & 0xFF) * w + ((b >> 8) & 0xFF) * (256 - w)) & 0xFF00;
    rb & 0xFF00FF | g
}

#[cfg(test)]
mod tests {
    use super::*;
    use badterm_core::{Directory, Entry, Terminal};

    use crate::ui::dialer::DialerUi;

    /// A visual bell moves each color a third of the way to its opposite:
    /// black to a dark grey, white to a light one.
    #[test]
    fn the_flash_is_a_soft_one() {
        let mut r = Renderer::new(Font::vga_8x16(), 80, 26);
        r.set_layout(Font::vga_8x16(), 8, 80, 26);
        let w = r.native_width();
        r.native[w * 16] = 0x00FF_FF00;
        r.flash(25);
        assert_eq!((r.native[0], r.native[w * 16]), (0x0055_5555, 0x00AA_AA55));
        // Not the status bar.
        assert_eq!(r.native[w * 16 * 25], 0);
    }

    fn write_ppm(r: &mut Renderer, path: &std::path::Path) {
        let (w, h) = (r.native_width() * 2, r.native_height() * 2);
        let mut out = vec![0u32; w * h];
        r.blit(&mut out, w, h, &Display::default());
        let mut data = format!("P6 {w} {h} 255\n").into_bytes();
        for px in out {
            data.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8]);
        }
        std::fs::write(path, data).unwrap();
    }

    /// The dialing directory and settings in some of the color schemes, as PNGs:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm theme_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn theme_snapshot() {
        use crate::ui::theme;
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, _) in theme::SCHEMES {
            let bc = theme::SCHEMES.iter().find(|(n, _)| *n == name).unwrap().1;
            let prefix = name.to_lowercase().replace(' ', "");
            theme::set_current(bc);
            let look = theme::ui_look();
            let mut d = Directory::default();
            d.merge(
                vec![
                    Entry {
                        name: "Example BBS".into(),
                        comment: "Runs Synchronet".into(),
                        group: "Favorites".into(),
                        ..Entry::from_address("bbs.example.org").unwrap()
                    },
                    Entry::from_address("ssh://secure.example.net:2222").unwrap(),
                    Entry::from_address("telnet://another.example.com:2323").unwrap(),
                ],
                false,
            );
            d.offer_defaults();
            d.sort();
            let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
            let shot = |r: &mut Renderer, s: &badterm_core::Screen, cursor, name: &str| {
                let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
                r.draw(&Frame { ui_look: &look, ..Frame::plain(rows, cursor, true) }, true, true);
                let png = crate::png::encode(r.pixels(), r.native_width(), r.native_height());
                std::fs::write(dir.join(name), png).unwrap();
            };
            let mut ui = DialerUi::new(dir.clone(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
            let mut s = badterm_core::Screen::new(80, 25, 0);
            ui.draw(&mut s, &d);
            shot(&mut r, &s, None, &format!("{prefix}-dialer.png"));
            ui.handle_key(crate::input::Key::Char('e'), crate::input::Mods::default(), &mut d);
            let cursor = ui.draw(&mut s, &d);
            shot(&mut r, &s, cursor, &format!("{prefix}-edit.png"));
            // The form's last fields, scrolled to.
            ui.handle_key(crate::input::Key::Up, crate::input::Mods::default(), &mut d);
            let cursor = ui.draw(&mut s, &d);
            shot(&mut r, &s, cursor, &format!("{prefix}-edit-end.png"));
            ui.handle_key(crate::input::Key::Escape, crate::input::Mods::default(), &mut d);
            // One group.
            ui.handle_key(crate::input::Key::Char('g'), crate::input::Mods::default(), &mut d);
            ui.draw(&mut s, &d);
            shot(&mut r, &s, None, &format!("{prefix}-group.png"));
            ui.handle_key(crate::input::Key::Char('g'), crate::input::Mods::default(), &mut d);
            let mut settings = crate::settings::Settings { colors: bc, ..Default::default() };
            settings.colors = bc;
            let mut sui = crate::ui::settings::SettingsUi::default();
            sui.open(Vec::new(), Vec::new(), vec![std::path::PathBuf::from("/home/sysop/Downloads"); 5]);
            let cursor = sui.draw(&mut s, &settings, None, None);
            shot(&mut r, &s, cursor, &format!("{prefix}-settings.png"));
            crate::ui::splash::draw(&mut s);
            shot(&mut r, &s, None, &format!("{prefix}-splash.png"));
            // The hotkeys, one of them moved.
            settings.hotkeys = [("D".to_string(), "Y".to_string())].into();
            crate::hotkeys::set(&settings.hotkeys);
            for k in [crate::input::Key::Tab, crate::input::Key::End, crate::input::Key::Enter] {
                sui.handle_key(k, crate::input::Mods::default(), &mut settings);
            }
            let cursor = sui.draw(&mut s, &settings, None, None);
            shot(&mut r, &s, cursor, &format!("{prefix}-hotkeys.png"));
            sui.handle_key(crate::input::Key::Escape, crate::input::Mods::default(), &mut settings);
            for _ in 0..3 {
                sui.handle_key(crate::input::Key::Up, crate::input::Mods::default(), &mut settings);
            }
            let cursor = sui.draw(&mut s, &settings, None, None);
            shot(&mut r, &s, cursor, &format!("{prefix}-general.png"));
            crate::hotkeys::set(&Default::default());
        }
        theme::set_current(theme::Theme::default());
    }

    /// The yes/no questions, as PNGs:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm confirm_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn confirm_snapshot() {
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = Directory::default();
        d.offer_defaults();
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        let shot = |r: &mut Renderer, s: &badterm_core::Screen, name: &str| {
            let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
            r.draw(&Frame::plain(rows, None, true), true, true);
            std::fs::write(dir.join(name), crate::png::encode(r.pixels(), r.native_width(), r.native_height()))
                .unwrap();
        };
        let mut ui = DialerUi::new(dir.clone(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
        let mut s = badterm_core::Screen::new(80, 25, 0);
        ui.draw(&mut s, &d);
        crate::ui::confirm_box(
            &mut s,
            "Exit BadTerm?",
            "This hangs up the call to The Vortex BBS.",
            &[("Y", "Exit"), ("N", "Stay")],
        );
        shot(&mut r, &s, "confirm-exit-call.png");
        ui.draw(&mut s, &d);
        crate::ui::confirm_box(&mut s, "Exit BadTerm?", "", &[("Y", "Exit"), ("N", "Stay")]);
        shot(&mut r, &s, "confirm-exit.png");
        ui.handle_key(crate::input::Key::Delete, crate::input::Mods::default(), &mut d);
        ui.draw(&mut s, &d);
        shot(&mut r, &s, "confirm-delete.png");
    }

    /// Previews of the themes and bezels offered on the website, from
    /// `extras/`, into `extras/previews`:
    /// `cargo test -p badterm make_extra_previews -- --ignored`
    #[test]
    #[ignore]
    fn make_extra_previews() {
        use crate::ui::theme;
        let extras = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras");
        let out_dir = extras.join("previews");
        std::fs::create_dir_all(&out_dir).unwrap();
        let png = |pixels: &[u32], w: usize, h: usize, path: std::path::PathBuf| {
            let rgb: Vec<u8> = pixels.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
            let mut out = Vec::new();
            {
                let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
                enc.set_color(png::ColorType::Rgb);
                enc.set_compression(png::Compression::High);
                enc.write_header().unwrap().write_image_data(&rgb).unwrap();
            }
            std::fs::write(path, out).unwrap();
        };
        let mut d = Directory::default();
        d.merge(
            vec![
                Entry {
                    name: "Example BBS".into(),
                    comment: "Runs Synchronet".into(),
                    ..Entry::from_address("bbs.example.org").unwrap()
                },
                Entry::from_address("ssh://secure.example.net:2222").unwrap(),
                Entry::from_address("telnet://another.example.com:2323").unwrap(),
            ],
            false,
        );
        d.offer_defaults();
        d.sort();
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        let mut s = badterm_core::Screen::new(80, 25, 0);
        let mut themes: Vec<_> = std::fs::read_dir(extras.join("themes")).unwrap().map(|e| e.unwrap().path()).collect();
        themes.sort();
        for path in themes.iter().filter(|p| p.extension().is_some_and(|x| x == "toml")) {
            theme::set_current(theme::ThemeFile::load(path).unwrap().colors);
            let look = theme::ui_look();
            let mut ui =
                DialerUi::new(std::env::temp_dir(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
            ui.draw(&mut s, &d);
            let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
            r.draw(&Frame { ui_look: &look, ..Frame::plain(rows, None, true) }, true, true);
            let stem = path.file_stem().unwrap().to_string_lossy();
            png(r.pixels(), r.native_width(), r.native_height(), out_dir.join(format!("theme-{stem}.png")));
        }
        // Each bezel around the splash screen, in the default colors.
        theme::set_current(theme::Theme::default());
        crate::ui::splash::draw(&mut s);
        let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
        r.draw(&Frame::plain(rows, None, true), true, true);
        let mut bezels: Vec<_> = std::fs::read_dir(extras.join("bezels")).unwrap().map(|e| e.unwrap().path()).collect();
        bezels.sort();
        for path in bezels.iter().filter(|p| p.extension().is_some_and(|x| x == "png")) {
            let bezel = crate::bezel::Bezel::load(path).unwrap();
            let (w, h) = (640, 560);
            let frame = bezel.render(w, h);
            let mut out = vec![0u32; w * h];
            let display = Display { scaling: Scaling::Fill, crt: CrtMode::Color, ..Display::default() };
            r.blit_in(&mut out, w, h, frame.screen, &display);
            crate::bezel::composite(&mut out, &frame.pixels);
            let stem = path.file_stem().unwrap().to_string_lossy().to_lowercase().replace(' ', "-");
            png(&out, w, h, out_dir.join(format!("bezel-{stem}.png")));
        }
    }

    #[test]
    fn code_page_fonts() {
        // KOI8-R (2) puts Cyrillic in the top half, where CP437 has box
        // drawing: the same byte, another glyph.
        let vga = Font::vga_8x16();
        let koi = Font::cterm(2, vga);
        assert_eq!((koi.height, koi.id), (16, 2));
        assert!((0..16).any(|y| koi.row(0xC1, y) != vga.row(0xC1, y)));
        // ASCII is the same shape in both, near enough to have glyphs.
        assert!((0..16).any(|y| koi.row(b'A', y) != 0));
        // 8-line modes get the 8x8 (made from the 8x16 where SyncTERM has none).
        let small = Font::cterm(1, Font::vga_8x8());
        assert_eq!(small.height, 8);
        assert!((0..8).any(|y| small.row(b'A', y) != 0));
    }

    #[test]
    fn the_terminal_copies_text_in_the_fonts_drawn() {
        let look = badterm_core::screen::Look::default();
        let (vga, c64) = (Font::vga_8x16(), Font::cterm(32, Font::vga_8x16()));
        for row in 0..16 {
            assert_eq!(Font::glyph_row(&look, 0, b'A', row, 16), vga.row(b'A', row));
            // The C64's 8x8 font on a 16-line screen: each row twice.
            assert_eq!(Font::glyph_row(&look, 32, 1, row, 16), c64.row(1, row / 2));
        }
    }

    #[test]
    fn loaded_fonts_are_drawn_and_stretched() {
        let mut t = Terminal::new(80, 25, 0);
        // An 8x14 font whose every glyph is a single column at the left.
        let mut old = b"\x1b[=43;1{".to_vec();
        old.extend(vec![0x80u8; 3584]);
        old.extend(b"\x1b[0;43 DA");
        t.feed(&old);
        let lines: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        r.draw(&Frame { look: &t.screen.look, look_rows: 25, ..Frame::plain(lines, None, true) }, true, true);
        let (px, nw) = (r.pixels(), r.native_width());
        // Stretched to the 16-line cell: the column runs all the way down.
        let fg = t.screen.look.rgb(badterm_core::screen::DEFAULT_FG);
        assert!((0..16).all(|y| px[y * nw] == fg));
        assert!((0..16).all(|y| px[y * nw + 1] != fg));
    }

    /// A dialog over a BBS's screen (the exit question, say) is in the
    /// scheme's colors, not the BBS's palette.
    #[test]
    fn dialogs_over_the_bbs_are_in_the_schemes_colors() {
        use crate::ui::theme;
        let dracula = theme::SCHEMES.iter().find(|(n, _)| *n == "Dark Dracula").unwrap().1;
        theme::set_current(dracula);
        let ui_look = theme::ui_look();
        // A BBS's screen, then the question over it, as the app draws them.
        let mut t = Terminal::new(80, 25, 0);
        t.feed(b"\x1b[44;31mBBS text in blue and red");
        let mut s = badterm_core::Screen::new(80, 25, 0);
        for y in 0..25 {
            for (x, c) in t.screen.row(y).iter().enumerate() {
                *s.cell_mut(x, y).unwrap() = *c;
            }
        }
        crate::ui::confirm_box(&mut s, "Exit BadTerm?", "", &[("Y", "Exit"), ("N", "Stay")]);
        let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        r.draw(
            &Frame { look: &t.screen.look, look_rows: 25, ui_look: &ui_look, ..Frame::plain(rows, None, true) },
            true,
            true,
        );
        let px = r.pixels();
        let nw = r.native_width();
        // The middle of the screen is the dialog: Dracula's black panel,
        // not the VGA's blue; the BBS's own text keeps its blue.
        let mid = px[(12 * 16 + 8) * nw + 40 * 8 + 4];
        assert_eq!(mid, 0x0A0A0A, "{mid:06x}");
        assert_eq!(px[2], t.screen.look.rgb(Color::Pc(1)));
        theme::set_current(theme::Theme::default());
        if let Ok(dir) = std::env::var("BADTERM_SNAPSHOT_DIR") {
            std::fs::write(
                std::path::Path::new(&dir).join("exit-dracula.png"),
                crate::png::encode(px, nw, r.native_height()),
            )
            .unwrap();
        }
    }

    #[test]
    fn fonts_at_every_height() {
        // The 8x14 VGA font, and code-page and Amiga fonts at 8, 14 and 16.
        assert_eq!(Font::vga_8x14().data.len(), 256 * 14);
        for base in [Font::vga_8x8(), Font::vga_8x14(), Font::vga_8x16()] {
            for id in [2, 25, 37, 42] {
                let f = Font::cterm(id, base);
                assert_eq!((f.height, f.data.len(), f.id), (base.height, 256 * base.height, id), "{id}");
                assert!((0..f.height).any(|y| f.row(b'A', y) != 0), "{id} at {}", base.height);
            }
            // The C128's fonts are the C64's, 8x8 whatever the mode.
            assert_eq!(Font::cterm(34, base).height, 8);
            // The teletext font follows the mode too.
            assert_eq!(Font::cterm(badterm_core::viewdata::FONT, base).height, base.height);
        }
    }

    /// How fast a recorded session is shown: the terminal's parsing, the
    /// frame, and its scaling to a 1920x1080 window, each frame being what
    /// arrived in a 60th of a second:
    /// `BADTERM_REC=vortex.rec cargo test --release -p badterm display_bench -- --ignored --nocapture`
    /// (a .rec file is chunks of: u32 ms, u32 length, then the bytes).
    #[test]
    #[ignore]
    fn display_bench() {
        use std::time::{Duration, Instant};
        let data = std::fs::read(std::env::var("BADTERM_REC").expect("set BADTERM_REC")).unwrap();
        let mut chunks = Vec::new();
        let mut at = 0;
        while at + 8 <= data.len() {
            let ms = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            let n = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
            chunks.push((ms, &data[at + 8..at + 8 + n]));
            at += 8 + n;
        }
        let total: usize = chunks.iter().map(|c| c.1.len()).sum();
        // Parsing alone.
        let mut t = Terminal::new(80, 25, 10_000);
        let start = Instant::now();
        for (_, c) in &chunks {
            t.feed(c);
        }
        let parse = start.elapsed();
        println!("parse: {total} bytes in {parse:?} ({:.1} MB/s)", total as f64 / parse.as_secs_f64() / 1e6);
        use crate::crt::{CrtMode, Glow};
        for (label, crt, glow) in [
            ("crt off", CrtMode::Off, Glow::Light),
            ("crt color, no glow", CrtMode::Color, Glow::Off),
            ("crt color", CrtMode::Color, Glow::Light),
        ] {
            let mut t = Terminal::new(80, 25, 10_000);
            let mut r = Renderer::new(Font::vga_8x16(), 80, 26);
            let (w, h) = (1920, 1080);
            let mut out = vec![0u32; w * h];
            let display = Display { scaling: Scaling::Fill, crt, glow, ..Display::default() };
            let (mut feed, mut draw, mut blit, mut frames) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, 0);
            let mut worst = Duration::ZERO;
            let mut i = 0;
            let mut frame_ms = 0u32;
            while i < chunks.len() {
                frame_ms += 16;
                let t0 = Instant::now();
                while i < chunks.len() && chunks[i].0 <= frame_ms {
                    t.feed(chunks[i].1);
                    i += 1;
                }
                let t1 = Instant::now();
                let status = vec![Cell::default(); 80];
                let mut rows: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
                rows.push(&status);
                r.draw(&Frame { look: &t.screen.look, look_rows: 25, ..Frame::plain(rows, None, true) }, true, true);
                let t2 = Instant::now();
                r.blit(&mut out, w, h, &display);
                let t3 = Instant::now();
                feed += t1 - t0;
                draw += t2 - t1;
                blit += t3 - t2;
                if frames > 0 {
                    worst = worst.max(t3 - t0);
                }
                frames += 1;
            }
            let per = |d: Duration| d / frames;
            println!(
                "{label}: {frames} frames; per frame: feed {:?}, draw {:?}, blit {:?}; worst {worst:?}",
                per(feed),
                per(draw),
                per(blit)
            );
        }
    }

    /// What a recording costs to show, in processor time, at big window
    /// sizes: every packet drawn whole, as it comes.
    /// `BADTERM_REC=board.rec cargo test --release -p badterm cost_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn cost_bench() {
        use crate::crt::{CrtMode, Glow};
        use std::time::{Duration, Instant};
        // User and system time of the whole process, threads and all.
        let cpu = || -> Duration {
            let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
            let f: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
            Duration::from_millis((f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()) * 10)
        };
        let data = std::fs::read(std::env::var("BADTERM_REC").expect("set BADTERM_REC")).unwrap();
        let (mut chunks, mut at) = (Vec::new(), 0);
        while at + 8 <= data.len() {
            let ms = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            let n = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
            chunks.push((ms, &data[at + 8..at + 8 + n]));
            at += 8 + n;
        }
        let secs = chunks.last().unwrap().0 as f64 / 1000.0;
        for (w, h) in [(1920, 1080), (3024, 1890), (5120, 2880)] {
            for (label, crt) in [("plain", CrtMode::Off), ("phosphor", CrtMode::Color)] {
                let mut t = Terminal::new(80, 25, 1000);
                let mut r = Renderer::new(Font::vga_8x16(), 80, 26);
                let mut out = vec![0u32; w * h];
                let display = Display { scaling: Scaling::Fill, crt, glow: Glow::Light, ..Display::default() };
                let (c0, t0, mut worst, mut n) = (cpu(), Instant::now(), Duration::ZERO, 0);
                for (_, c) in &chunks {
                    t.feed(c);
                    let status = vec![Cell::default(); 80];
                    let mut rows: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
                    rows.push(&status);
                    let f0 = Instant::now();
                    r.draw(
                        &Frame { look: &t.screen.look, look_rows: 25, ..Frame::plain(rows, None, true) },
                        true,
                        true,
                    );
                    let shown = r.show(w, h, (0, 0, w, h), &display, None);
                    for rows in &shown.changed {
                        let at = rows.start * w..rows.end * w;
                        out[at.clone()].copy_from_slice(&r.picture()[at]);
                    }
                    worst = worst.max(f0.elapsed());
                    n += 1;
                }
                let (c, wall) = ((cpu() - c0).as_secs_f64(), t0.elapsed().as_secs_f64());
                println!(
                    "{w}x{h} {label}: {n} draws in {secs:.0} s; {:.0}% of a core, {:.1} ms a draw (worst {:.0}), the drawing thread busy {:.0}%",
                    c / secs * 100.0,
                    wall * 1000.0 / n as f64,
                    worst.as_secs_f64() * 1000.0,
                    wall / secs * 100.0
                );
            }
        }
    }

    /// The directory through one loop of its fire, and dialogs over it, as
    /// PNGs: `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm loop_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn loop_snapshot() {
        use crate::ui::metal;
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = |name: &str, host: &str, calls: u32| Entry {
            name: name.into(),
            host: host.into(),
            calls,
            ..Entry::default()
        };
        let mut d = Directory::default();
        d.offer_defaults();
        d.merge(
            vec![
                entry("Example BBS", "bbs.example.org", 12),
                entry("Another Board", "another.example.com", 7),
                entry("The Night Shift", "night.example.net", 31),
                entry("Sysop's Corner", "corner.example.org", 2),
            ],
            false,
        );
        let mut ui = DialerUi::new(dir.clone(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        for k in 0..48 {
            metal::set_time(k as f64 / metal::FPS as f64 + 0.01);
            let mut s = badterm_core::Screen::new(80, 25, 0);
            ui.draw(&mut s, &d);
            let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
            r.draw(&Frame::plain(rows, None, true), true, true);
            let png = crate::png::encode(r.pixels(), r.native_width(), r.native_height());
            std::fs::write(dir.join(format!("loop-{k:02}.png")), png).unwrap();
        }
        metal::set_time(0.0);
    }

    /// Fonts at each mode's height, as PNGs:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm fonts_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn fonts_snapshot() {
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, rows, font, base) in [
            ("80x28-cp437", 28, 0, Font::vga_8x14()),
            ("80x28-koi8", 28, 2, Font::vga_8x14()),
            ("80x50-topaz", 50, 42, Font::vga_8x8()),
            ("80x28-topaz", 28, 42, Font::vga_8x14()),
        ] {
            let mut t = Terminal::new(80, rows, 0);
            t.feed(format!("\x1b[0;{font} D").as_bytes());
            t.feed(b"\x1b[1;33mThe quick brown fox \xc9\xcd\xcd\xbb \xb0\xb1\xb2\xdb\r\n\x1b[0m");
            t.feed(b"\x1b[36mABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789\r\n");
            for c in 128u8..=255 {
                t.feed(&[c]);
            }
            let lines: Vec<&[Cell]> = (0..rows).map(|y| t.screen.row(y)).collect();
            let mut r = Renderer::new(base, 80, rows);
            r.draw(&Frame { look: &t.screen.look, look_rows: rows, ..Frame::plain(lines, None, true) }, true, true);
            let png = crate::png::encode(r.pixels(), r.native_width(), r.native_height());
            std::fs::write(dir.join(format!("{name}.png")), png).unwrap();
        }
    }

    #[test]
    fn sixel_pictures_are_drawn_over_cells() {
        let mut t = Terminal::new(80, 25, 0);
        // An 8x6 red block at the top left, then text at row 2.
        t.feed(b"\x1bP0;1q\"1;1#1;2;100;0;0!8~\x1b\\\x1b[2;1HX");
        let lines: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
        for cw in [8, 9] {
            let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
            r.set_layout(Font::vga_8x16(), cw, 80, 25);
            let frame =
                Frame { look_rows: 25, tiles: Some(&t.screen.tiles), ..Frame::plain(lines.clone(), None, true) };
            r.draw(&frame, true, true);
            let px = r.pixels();
            let nw = r.native_width();
            assert_eq!(px[0], 0xFF0000);
            assert_eq!(px[5 * nw + cw - 1], 0xFF0000, "the whole cell's width");
            assert_eq!(px[6 * nw], 0, "below the picture, the cell shows through");
        }
    }

    /// A sixel file drawn as BadTerm shows it, as a PNG:
    /// `BADTERM_SIXEL=pic.six BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm sixel_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn sixel_snapshot() {
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        let data = std::fs::read(std::env::var("BADTERM_SIXEL").expect("set BADTERM_SIXEL")).unwrap();
        let mut t = Terminal::new(80, 25, 0);
        t.feed(&data);
        let lines: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        let frame =
            Frame { look_rows: 25, tiles: Some(&t.screen.tiles), ..Frame::plain(lines, Some(t.screen.cursor()), true) };
        r.draw(&frame, true, true);
        std::fs::write(dir.join("sixel.png"), crate::png::encode(r.pixels(), r.native_width(), r.native_height()))
            .unwrap();
    }

    /// A teletext page as BadTerm draws it, as a PNG at 2x:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm viewdata_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn viewdata_snapshot() {
        use badterm_core::{Encoding, viewdata};
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        let mut page: Vec<u8> = vec![0x0C];
        // A double-height title on blue, in yellow.
        page.extend(b"\x1bD\x1b]\x1bM\x1bCBADTERM VIEWDATA   \x1bG#1.50\r\n\r\n");
        // Mosaic stripes in each color, contiguous then separated.
        for (i, c) in b"QRSTUVW".iter().enumerate() {
            page.extend([0x1B, *c]);
            page.extend(std::iter::repeat_n(0x7F, 10 + i));
            page.extend([0x1B, b'Z']);
            page.extend(std::iter::repeat_n(0x7F, 8));
            page.extend(b"\r\n");
        }
        // A mosaic picture: diagonal ramps.
        page.extend(b"\x1bW");
        for b in [0x21u8, 0x23, 0x27, 0x2F, 0x3F, 0x7F, 0x7E, 0x7C, 0x78, 0x70, 0x60, 0x20] {
            page.push(b);
        }
        page.extend(b"\r\n\x1bAText in red, \x1bBgreen, \x1bHflashing\x1bI, \x1bFcyan.\r\n");
        page.extend(b"\x1bGThe UK set: # [ \\ ] ^ _ ` { | } ~ \x7f\r\n");
        page.extend(b"\r\n\x1bCType * and # to choose.");
        if let Ok(file) = std::env::var("BADTERM_VIEWDATA") {
            page = std::fs::read(file).unwrap();
        }
        let mut t = Terminal::new(viewdata::COLS, viewdata::ROWS, 0);
        t.encoding = Encoding::Viewdata;
        t.start_emulation();
        t.feed(&page);
        let rows = viewdata::ROWS;
        let lines: Vec<&[Cell]> = (0..rows).map(|y| t.screen.row(y)).collect();
        let mut r = Renderer::new(Font::vga_8x16(), viewdata::COLS, rows);
        r.draw(&Frame { look: &t.screen.look, look_rows: rows, ..Frame::plain(lines, None, true) }, true, true);
        let (w, h) = (r.native_width() * 2, r.native_height() * 2);
        let mut out = vec![0u32; w * h];
        r.blit(&mut out, w, h, &Display::default());
        std::fs::write(dir.join("viewdata.png"), crate::png::encode(&out, w, h)).unwrap();
    }

    /// An IGS (Atari ST) file as BadTerm draws it, as a PNG, with the
    /// pauses in it skipped (stopping before the first one with
    /// `BADTERM_IGS_PAUSES=1`):
    /// `BADTERM_IGS=a.ig BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm igs_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn igs_snapshot() {
        use badterm_core::{Encoding, igs};
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        let file = std::path::PathBuf::from(std::env::var("BADTERM_IGS").expect("set BADTERM_IGS"));
        let stop_at = std::env::var("BADTERM_IGS_PAUSES").ok().and_then(|v| v.parse::<usize>().ok());
        let mut t = Terminal::new(igs::COLS, igs::ROWS, 0);
        t.encoding = Encoding::Igs;
        t.start_emulation();
        t.feed(&std::fs::read(&file).unwrap());
        let mut pauses = 0;
        while let Some(at) = t.next_poll() {
            pauses += 1;
            if stop_at.is_some_and(|n| pauses >= n) {
                break;
            }
            t.poll(at);
        }
        let g = t.igs().unwrap();
        let rows = igs::ROWS;
        let lines: Vec<&[Cell]> = (0..rows).map(|y| t.screen.row(y)).collect();
        let graphics =
            Some(Graphics { pixels: g.pixels(), width: g.width(), height: g.height(), palette: g.palette() });
        let mut r = Renderer::new(Font::vga_8x16(), igs::COLS, rows);
        r.draw(&Frame { look_rows: rows, graphics, ..Frame::plain(lines, None, true) }, true, false);
        let name = format!("{}.png", file.file_stem().unwrap().to_string_lossy());
        std::fs::write(dir.join(name), crate::png::encode(r.pixels(), r.native_width(), r.native_height())).unwrap();
    }

    /// A SkyPix (Amiga) file as BadTerm draws it, as a PNG:
    /// `BADTERM_SKYPIX=a.ans BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm skypix_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn skypix_snapshot() {
        use badterm_core::{Encoding, skypix};
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        let file = std::path::PathBuf::from(std::env::var("BADTERM_SKYPIX").expect("set BADTERM_SKYPIX"));
        let mut t = Terminal::new(skypix::COLS, skypix::ROWS, 0);
        t.encoding = Encoding::Skypix;
        t.start_emulation();
        t.feed(&std::fs::read(&file).unwrap());
        while let Some(at) = t.next_poll() {
            t.poll(at);
        }
        let g = t.skypix().unwrap();
        let rows = skypix::ROWS;
        let lines: Vec<&[Cell]> = (0..rows).map(|y| t.screen.row(y)).collect();
        let graphics =
            Some(Graphics { pixels: g.pixels(), width: skypix::WIDTH, height: skypix::HEIGHT, palette: g.palette() });
        let mut r = Renderer::new(Font::vga_8x16(), skypix::COLS, rows);
        r.draw(&Frame { look_rows: rows, graphics, ..Frame::plain(lines, None, true) }, true, false);
        let name = format!("{}.png", file.file_stem().unwrap().to_string_lossy());
        std::fs::write(dir.join(name), crate::png::encode(r.pixels(), r.native_width(), r.native_height())).unwrap();
    }

    /// The C64 and Atari screens shown on the website, as PNGs at 4x:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm retro_site_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn retro_site_snapshot() {
        use badterm_core::Encoding;
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = |enc: Encoding, bytes: &[u8], name: &str| {
            let (cols, rows) = enc.screen_size().unwrap();
            let mut t = Terminal::new(cols, rows, 0);
            t.encoding = enc;
            t.start_emulation();
            t.feed(bytes);
            let lines: Vec<&[Cell]> = (0..rows).map(|y| t.screen.row(y)).collect();
            let mut r = Renderer::new(Font::vga_8x8(), cols, rows);
            r.draw(&Frame { look: &t.screen.look, look_rows: rows, ..Frame::plain(lines, None, true) }, true, true);
            let (w, h) = (r.native_width() * 4, r.native_height() * 4);
            let mut out = vec![0u32; w * h];
            r.blit(&mut out, w, h, &Display::default());
            std::fs::write(dir.join(name), crate::png::encode(&out, w, h)).unwrap();
        };
        // A C64 BBS: PETSCII colors, reverse video and line graphics.
        let menu = [
            ("M", "MESSAGE BASES"),
            ("F", "FILE AREAS"),
            ("D", "ONLINE GAMES"),
            ("C", "CHAT WITH SYSOP"),
            ("G", "GOODBYE"),
        ];
        let mut c = b"\x93\x9e\x12    THE BREADBIN BBS  *  NODE 1    \x92\r".to_vec();
        c.push(0x12);
        for color in [0x1c, 0x81, 0x9e, 0x1e, 0x9f, 0x1f, 0x9c, 0x96, 0x99] {
            c.extend([color, b' ', b' ', b' ', b' ']);
        }
        c.extend(b"\x92\r\r\x9f");
        c.push(0xb0);
        c.extend([0xc0; 35]);
        c.extend([0xae, b'\r']);
        for (key, what) in menu {
            c.extend([0x9f, 0xdd]);
            c.extend(b" \x9e[");
            c.extend(key.bytes());
            c.extend(b"]\x05 ");
            c.extend(format!("{what:<30}").into_bytes());
            c.extend([0x9f, 0xdd, b'\r']);
        }
        c.push(0xad);
        c.extend([0xc0; 35]);
        c.extend([0xbd, b'\r', b'\r']);
        c.extend(b"\x99 LAST CALLER: \x05RETRO RICK\r\x9a CALLS TODAY: \x05 42\r\r\x9b COMMAND \x9e> \x05");
        shot(Encoding::Petscii, &c, "site-c64.png");
        // The same on a C128's 80 columns.
        shot(Encoding::C128, &c, "c128.png");

        // An Atari BBS: ATASCII inverse video and line graphics.
        let inverse = |text: &str| text.bytes().map(|b| b | 0x80).collect::<Vec<u8>>();
        let mut a = vec![0x7d];
        a.extend(inverse("     ATARI BBS EXPRESS!  BOARD 1     "));
        a.extend(b"\x9b\x9b\x11");
        a.extend([0x12; 35]);
        a.extend([0x05, 0x9b]);
        for (key, what) in [("M", "MESSAGES"), ("F", "FILES AND UPLOADS"), ("B", "BULLETINS"), ("G", "GOODBYE")] {
            a.push(b'|');
            a.extend(b" ");
            a.extend(inverse(key));
            a.extend(format!(" {what:<32}|").into_bytes());
            a.push(0x9b);
        }
        a.push(0x1a);
        a.extend([0x12; 35]);
        a.extend([0x03, 0x9b, 0x9b]);
        a.extend(b"LAST CALLER: ANTIC FAN\x9bTIME LEFT: 60 MINUTES\x9b\x9bCOMMAND? ");
        shot(Encoding::Atascii, &a, "site-atari.png");
    }

    /// A RIPscrip scene under ANSI text, as a PNG:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm rip_snapshot -- --ignored`
    #[test]
    #[ignore]
    fn rip_snapshot() {
        use badterm_core::rip;
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut t = Terminal::new(rip::COLS, rip::ROWS, 0);
        t.encoding = badterm_core::Encoding::Rip;
        t.start_emulation();
        // A sky, ground, sun, hills, a framed title and two buttons.
        let scene: &[&str] = &[
            "!|*|S0109|B0000HR6Q|S0102|B006QHR9P|c0E|S010E|o8Q1E0U0O",
            "!|c02|S010A|i5A6Q00503C1E|iDE6Q0050461Q|c0F|=00000003|R0A0A6E1O|c0B|Y00000300|@0O0FBADTERM",
            "!|Y00000100|c0F|@0O1BThe badass terminal|c0C|S0104|C9W3K0Y|F9W3K0C",
            "!|1B000000000002000F0F0807000000000000|1U0A8C32960000<>Files<>F^M|1U3M8C6E960000<>Goodbye<>G^M",
        ];
        for line in scene {
            t.feed(line.as_bytes());
            t.feed(b"\r\n");
        }
        t.feed(b"\x1b[38;1H\x1b[1;37;44m Text over graphics: ANSI on a blue bar \x1b[0m");
        let r_rip = t.rip().unwrap();
        let graphics =
            Some(Graphics { pixels: r_rip.pixels(), width: rip::WIDTH, height: rip::HEIGHT, palette: r_rip.palette() });
        let mut r = Renderer::new(Font::vga_8x8(), rip::COLS, rip::ROWS);
        let rows: Vec<&[Cell]> = (0..rip::ROWS).map(|y| t.screen.row(y)).collect();
        let frame = Frame { look_rows: rip::ROWS, graphics, ..Frame::plain(rows, None, true) };
        r.draw(&frame, true, true);
        let png = crate::png::encode(r.pixels(), r.native_width(), r.native_height());
        std::fs::write(dir.join("rip.png"), png).unwrap();
    }

    /// Renders sample frames to PPM images for visual inspection:
    /// `BADTERM_SNAPSHOT_DIR=/tmp/shots cargo test -p badterm snapshot -- --ignored`
    #[test]
    #[ignore]
    fn snapshot() {
        use crate::input::Key;
        let dir = std::path::PathBuf::from(std::env::var("BADTERM_SNAPSHOT_DIR").expect("set BADTERM_SNAPSHOT_DIR"));
        std::fs::create_dir_all(&dir).unwrap();

        let mut t = Terminal::new(80, 25, 100);
        let mut ans = b"\x1b[2J\x1b[1;33;44m \xc9\xcd\xcd\xcd\xcd\xbb BadTerm test \x1b[0m\r\n".to_vec();
        for i in 0..8u8 {
            ans.extend_from_slice(format!("\x1b[0;{}m\u{0}", 30 + i).as_bytes());
            ans.extend_from_slice(&[0xDB, 0xDB, 0xB2, 0xB1, 0xB0]);
            ans.extend_from_slice(format!("\x1b[1;{}m", 30 + i).as_bytes());
            ans.extend_from_slice(&[0xDB, 0xDB, 0xB2, 0xB1, 0xB0]);
        }
        ans.extend_from_slice(b"\x1b[0m\r\n\r\n");
        for i in 0..8u8 {
            ans.extend_from_slice(format!("\x1b[0;5;{};30m iCE {i} ", 40 + i).as_bytes());
        }
        ans.extend_from_slice(b"\x1b[0m\r\n\r\n\x1b[38;2;255;128;0mTruecolor \x1b[38;5;45m256-color\x1b[0m ");
        ans.extend_from_slice(b"\x03\x04\x05\x06 \xdc\xdf\xdd\xde \xe0\xe1\xe2\xe3 \xab\xac\r\n");
        ans.extend_from_slice(b"\x1b[10;10H\x1b[4;37mUnderlined\x1b[0m at 10,10");
        t.feed(&ans);
        t.screen.ice_colors = true;

        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        let rows: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
        r.draw(&Frame::plain(rows, Some(t.screen.cursor()), true), true, true);
        write_ppm(&mut r, &dir.join("terminal.ppm"));

        let mut d = Directory::default();
        d.merge(
            vec![
                Entry {
                    name: "Example BBS".into(),
                    comment: "Runs Synchronet".into(),
                    ..Entry::from_address("bbs.example.org").unwrap()
                },
                Entry::from_address("ssh://secure.example.net:2222").unwrap(),
                Entry::from_address("telnet://another.example.com:2323").unwrap(),
            ],
            false,
        );
        d.offer_defaults();
        let mut over = badterm_core::Screen::new(80, 25, 0);
        for y in 0..25 {
            for (x, c) in t.screen.row(y).iter().enumerate() {
                *over.cell_mut(x, y).unwrap() = *c;
            }
        }
        let progress = badterm_core::transfer::Progress {
            direction: badterm_core::transfer::Direction::Download,
            file_name: "ACID-0897.ZIP".into(),
            file_bytes: 1_400_000,
            file_size: Some(3_100_000),
            files_done: 1,
            files_queued: 0,
            file_started: std::time::Instant::now() - std::time::Duration::from_secs(4),
            resumed_at: None,
        };
        crate::ui::transfer::draw_progress(&mut over, "ZMODEM", &progress);
        let rows: Vec<&[Cell]> = (0..25).map(|y| over.row(y)).collect();
        r.draw(&Frame::plain(rows, None, true), true, true);
        write_ppm(&mut r, &dir.join("transfer.ppm"));

        let mut prompt = crate::ui::transfer::UploadPrompt::new(false, std::env::current_dir().unwrap(), 1);
        let cursor = prompt.draw(&mut over);
        let rows: Vec<&[Cell]> = (0..25).map(|y| over.row(y)).collect();
        r.draw(&Frame::plain(rows, cursor, true), true, true);
        write_ppm(&mut r, &dir.join("upload.ppm"));

        let prompt = crate::ui::transfer::DownloadPrompt::new(3);
        let cursor = prompt.draw(&mut over);
        let rows: Vec<&[Cell]> = (0..25).map(|y| over.row(y)).collect();
        r.draw(&Frame::plain(rows, cursor, true), true, true);
        write_ppm(&mut r, &dir.join("download.ppm"));

        let mut ui = DialerUi::new(dir.clone(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
        let mut s = badterm_core::Screen::new(80, 25, 0);
        ui.draw(&mut s, &d);
        let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
        r.draw(&Frame::plain(rows, None, true), true, true);
        write_ppm(&mut r, &dir.join("dialer.ppm"));

        let mut edit = DialerUi::new(dir.clone(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
        let mut ed = d.clone();
        ed.entries[0].crt = Some(crate::crt::CrtMode::Green);
        edit.handle_key(crate::input::Key::Char('e'), crate::input::Mods::default(), &mut ed);
        let mut es = badterm_core::Screen::new(80, 25, 0);
        let cursor = edit.draw(&mut es, &ed);
        let rows: Vec<&[Cell]> = (0..25).map(|y| es.row(y)).collect();
        r.draw(&Frame::plain(rows, cursor, true), true, true);
        write_ppm(&mut r, &dir.join("edit.ppm"));

        ui.confirm_hang_up("Example BBS", "another.example.com", true);
        ui.draw(&mut s, &d);
        let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
        r.draw(&Frame::plain(rows, None, true), true, true);
        write_ppm(&mut r, &dir.join("hangup.ppm"));

        let idle = crate::app::idle_screen();
        let rows: Vec<&[Cell]> = (0..25).map(|y| idle.row(y)).collect();
        r.draw(&Frame::plain(rows, None, true), true, true);
        write_ppm(&mut r, &dir.join("idle.ppm"));

        for y in 0..25 {
            for (x, c) in t.screen.row(y).iter().enumerate() {
                *over.cell_mut(x, y).unwrap() = *c;
            }
        }
        let mut login = crate::ui::login::tests::sample(true);
        login.field.value = "hunter2".into();
        login.field.cursor = 7;
        login.remember = true;
        let cursor = login.draw(&mut over);
        let rows: Vec<&[Cell]> = (0..25).map(|y| over.row(y)).collect();
        r.draw(&Frame::plain(rows, Some(cursor), true), true, true);
        write_ppm(&mut r, &dir.join("login.ppm"));

        // A mouse selection over the terminal, and the same screen as a PNG.
        let rows: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
        let selection =
            Some(crate::selection::Selection { anchor: (20, 0), head: (9, 4), shape: crate::selection::Shape::Run });
        r.draw(&Frame { selection, ..Frame::plain(rows, None, true) }, true, true);
        write_ppm(&mut r, &dir.join("selection.ppm"));
        let png = crate::png::encode(r.pixels(), r.native_width(), r.native_height());
        std::fs::write(dir.join("selection.png"), png).unwrap();

        // Searching the directory.
        let mut ui = DialerUi::new(dir.clone(), std::rc::Rc::new(crate::secrets::tests::Memory::default()));
        for c in "/exa".chars() {
            ui.handle_key(crate::input::Key::Char(c), crate::input::Mods::default(), &mut d);
        }
        ui.draw(&mut s, &d);
        let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
        r.draw(&Frame::plain(rows, None, true), true, true);
        write_ppm(&mut r, &dir.join("find.ppm"));

        // Phosphor mode, 9-dot cells and 4:3, fullscreen on 1920x1080.
        let write_png = |r: &mut Renderer, display: &Display, name: &str| {
            let (w, h) = (1920, 1080);
            let mut out = vec![0u32; w * h];
            r.blit(&mut out, w, h, display);
            std::fs::write(dir.join(name), crate::png::encode(&out, w, h)).unwrap();
        };
        let rows: Vec<&[Cell]> = (0..25).map(|y| t.screen.row(y)).collect();
        let mut crt = Renderer::new(Font::vga_8x16(), 80, 25);
        crt.set_layout(Font::vga_8x16(), 9, 80, 25);
        crt.draw(&Frame::plain(rows, None, true), true, true);
        for (mode, name) in [
            (crate::crt::CrtMode::Off, "aspect.png"),
            (crate::crt::CrtMode::Color, "crt-color.png"),
            (crate::crt::CrtMode::Green, "crt-green.png"),
            (crate::crt::CrtMode::Amber, "crt-amber.png"),
        ] {
            let display =
                Display { scaling: Scaling::Fill, pixel_aspect: 720.0 / 400.0 * 0.75, crt: mode, ..Display::default() };
            write_png(&mut crt, &display, name);
        }

        // 80x50 with the 8x8 font.
        let mut t50 = Terminal::new(80, 50, 0);
        t50.feed(&ans);
        for y in 10..50 {
            t50.feed(format!("\x1b[{};1H\x1b[1;3{}mLine {y} of 50 ", y + 1, y % 7 + 1).as_bytes());
            t50.feed(&[0xB0, 0xB1, 0xB2, 0xDB]);
        }
        let rows: Vec<&[Cell]> = (0..50).map(|y| t50.screen.row(y)).collect();
        let mut r50 = Renderer::new(Font::vga_8x8(), 80, 50);
        r50.draw(&Frame::plain(rows, None, true), true, true);
        write_png(&mut r50, &Display { scaling: Scaling::Fill, pixel_aspect: 1.2, ..Display::default() }, "80x50.png");

        // The settings menu, the color editor and help.
        let page = |r: &mut Renderer, s: &badterm_core::Screen, name: &str| {
            let rows: Vec<&[Cell]> = (0..25).map(|y| s.row(y)).collect();
            r.set_layout(Font::vga_8x16(), 8, 80, 25);
            r.draw(&Frame::plain(rows, None, true), true, true);
            write_ppm(r, &dir.join(name));
        };
        let mut settings = crate::settings::Settings::default();
        let mut sui = crate::ui::settings::SettingsUi::default();
        let mut ps = badterm_core::Screen::new(80, 25, 0);
        sui.draw(&mut ps, &settings, Some("Green screen"), None);
        page(&mut r, &ps, "settings.ppm");
        let mut fui = crate::ui::settings::SettingsUi::default();
        fui.open(Vec::new(), Vec::new(), vec![std::path::PathBuf::from("/home/sysop/Downloads/BadTerm"); 5]);
        let mut fs = crate::settings::Settings::default();
        fs.folders.captures = Some("/home/sysop/BBS/captures".into());
        for k in [Key::Tab, Key::Tab, Key::Down] {
            fui.handle_key(k, crate::input::Mods::default(), &mut fs);
        }
        fui.draw(&mut ps, &fs, None, None);
        page(&mut r, &ps, "folders.ppm");
        for k in [
            Key::Tab,
            Key::Tab,
            Key::Tab,
            Key::Down,
            Key::Enter,
            Key::Down,
            Key::Down,
            Key::Down,
            Key::Down,
            Key::Enter,
            Key::Right,
        ] {
            sui.handle_key(k, crate::input::Mods::default(), &mut settings);
        }
        crate::ui::theme::set_current(settings.colors);
        sui.draw(&mut ps, &settings, None, None);
        page(&mut r, &ps, "colors.ppm");
        let mut mui = crate::ui::settings::SettingsUi::default();
        let mut ms = crate::settings::Settings::default();
        ms.macros[0] = "{user}^M~{password}^M".into();
        ms.macros[2] = "/x^M".into();
        for k in [Key::Tab, Key::Down, Key::Down, Key::Down, Key::Down, Key::Enter] {
            mui.handle_key(k, crate::input::Mods::default(), &mut ms);
        }
        crate::ui::theme::set_current(Default::default());
        mui.draw(&mut ps, &ms, None, None);
        page(&mut r, &ps, "macros.ppm");
        crate::ui::theme::set_current(crate::ui::theme::SCHEMES[2].1);
        crate::ui::help::draw(&mut ps);
        page(&mut r, &ps, "help.ppm");
        crate::ui::theme::set_current(Default::default());

        crate::ui::splash::draw(&mut ps);
        page(&mut r, &ps, "splash.ppm");

        // A C64 (PETSCII) and an Atari (ATASCII) screen.
        let retro = |enc: badterm_core::Encoding, bytes: &[u8], name: &str, r: &mut Renderer| {
            let (cols, rows) = enc.screen_size().unwrap();
            let mut t = Terminal::new(cols, rows, 0);
            t.encoding = enc;
            t.start_emulation();
            t.feed(bytes);
            let lines: Vec<&[Cell]> = (0..rows).map(|y| t.screen.row(y)).collect();
            r.set_layout(Font::vga_8x8(), 8, cols, rows);
            r.draw(&Frame { look: &t.screen.look, look_rows: rows, ..Frame::plain(lines, None, true) }, true, true);
            write_ppm(r, &dir.join(name));
        };
        let mut c64 =
            b"\x93\x05    **** COMMODORE 64 BASIC V2 ****\r\r\x9a 64K RAM SYSTEM  38911 BASIC BYTES FREE\r\r".to_vec();
        c64.extend_from_slice(b"READY.\r\x1c\x12 RED \x92 \x1eGREEN \x1fBLUE \x9eYELLOW \x9fCYAN \x9cPURPLE\r\r\x05");
        c64.extend((0xA0u8..=0xBF).chain(0xC0..=0xDF));
        c64.extend_from_slice(b"\r\r\x9a\x0eLower case: Hello, World! \x8e");
        retro(badterm_core::Encoding::Petscii, &c64, "petscii.ppm", &mut r);
        let mut atari = b"\x7dREADY\x9bATARI BBS \xc1\xd4\xc1\xd2\xc9 (inverse)\x9b\x9b".to_vec();
        atari.extend(0x00u8..0x1B);
        atari.extend_from_slice(b"\x1b\x1c\x1b\x1d\x1b\x1e\x1b\x1f\x9b`abcdefg{|\x1b}\x1b~\x1b\x7f\x9b");
        retro(badterm_core::Encoding::Atascii, &atari, "atascii.ppm", &mut r);

        // The ANSI viewer, with its SAUCE box.
        let art_path = dir.join("viewer-test.ans");
        let mut art = ans.clone();
        art.push(0x1A);
        let mut rec = vec![0u8; 128];
        rec[..7].copy_from_slice(b"SAUCE00");
        rec[7..18].copy_from_slice(b"BadTerm art");
        rec[42..48].copy_from_slice(b"arelas");
        rec[82..90].copy_from_slice(b"20261030");
        rec[94] = 1;
        rec[96..98].copy_from_slice(&80u16.to_le_bytes());
        rec[105] = 1;
        rec[106..113].copy_from_slice(b"IBM VGA");
        art.extend(rec);
        std::fs::write(&art_path, &art).unwrap();
        let mut view = crate::ui::art::ArtView::open(&art_path, 0).unwrap();
        view.handle_key(Key::Char('i'));
        let rows = view.rows();
        let look = &view.art.term.screen.look;
        r.set_layout(Font::vga_8x16(), 8, 80, 25);
        r.draw(&Frame { look, look_rows: 25, ..Frame::plain(rows, None, true) }, true, true);
        write_ppm(&mut r, &dir.join("viewer.ppm"));

        // 132x37, with a dialog centered over it.
        let mut t132 = Terminal::new(132, 37, 0);
        t132.feed(&ans);
        for y in 10..37 {
            t132.feed(format!("\x1b[{};1H\x1b[0;3{}m{}", y + 1, y % 7 + 1, "132 columns. ".repeat(10)).as_bytes());
        }
        let mut prompt = crate::ui::save::SavePrompt::new(std::path::Path::new("/tmp/badterm-scrollback.ans"));
        let cursor = prompt.draw(&mut t132.screen);
        let rows: Vec<&[Cell]> = (0..37).map(|y| t132.screen.row(y)).collect();
        let mut r132 = Renderer::new(Font::vga_8x16(), 132, 37);
        r132.draw(&Frame::plain(rows, cursor, true), true, true);
        write_ppm(&mut r132, &dir.join("132x37.ppm"));

        // Fullscreen on a 1920x1080 monitor.
        let (w, h) = (1920, 1080);
        let mut out = vec![0u32; w * h];
        r.blit(&mut out, w, h, &Display { scaling: Scaling::Fill, ..Display::default() });
        let mut data = format!("P6 {w} {h} 255\n").into_bytes();
        for px in out {
            data.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8]);
        }
        std::fs::write(dir.join("fullscreen.ppm"), data).unwrap();
    }

    /// A frame of colored letters, changed a little more each time.
    struct Show(u64);

    impl Show {
        fn rnd(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as usize % n
        }

        fn cell(&mut self) -> Cell {
            Cell::new(self.rnd(256) as u8, Color::Pc(self.rnd(16) as u8), Color::Pc(self.rnd(16) as u8))
        }
    }

    /// Every way a picture can be shown, at sizes from too small to big:
    /// whole, it is what the plain drawing makes; and after changes here and
    /// there, the picture kept is the same as one drawn whole, with every
    /// row that differs said to.
    #[test]
    fn only_changed_rows_are_drawn_and_nothing_is_missed() {
        use crate::reference;
        let mut rng = Show(7);
        let (cols, rows) = (80, 26);
        let bezel: Vec<u32> =
            (0..700 * 900).map(|i: u32| if i.is_multiple_of(3) { 0 } else { i.wrapping_mul(2_654_435_761) }).collect();
        let mut partial = 0;
        for (n, &(w, h)) in [(1280, 832), (1500, 1000), (700, 900), (600, 300), (1693, 1411)].iter().enumerate() {
            for crt in [CrtMode::Off, CrtMode::Color, CrtMode::Amber] {
                for (glow, scanlines, curvature) in [
                    (Glow::Off, Scanlines::Off, Curvature::Off),
                    (Glow::Light, Scanlines::Medium, Curvature::Off),
                    (Glow::Strong, Scanlines::Strong, Curvature::Medium),
                ] {
                    if crt == CrtMode::Off && glow != Glow::Off {
                        continue;
                    }
                    let scaling = [Scaling::Integer, Scaling::Fill, Scaling::Stretch][rng.rnd(3)];
                    let display = Display { scaling, pixel_aspect: 1.2, crt, glow, scanlines, curvature };
                    // A bezel, at the one size it is for.
                    let over = (n == 2).then_some((&bezel[..], 1));
                    let area = if n == 2 { (50, 60, 600, 700) } else { (0, 0, w, h) };
                    let mut r = Renderer::new(Font::vga_8x16(), cols, rows);
                    let mut grid = vec![vec![Cell::default(); cols]; rows];
                    grid.iter_mut().flatten().for_each(|c| *c = rng.cell());
                    let mut last: Vec<u32> = Vec::new();
                    for step in 0..7 {
                        // Nothing, a cell, two rows, or a lot.
                        for _ in 0..[0, 0, 1, 2, 1, 40, 400][step] {
                            let (x, y) = (rng.rnd(cols), rng.rnd(rows));
                            grid[y][x] = rng.cell();
                        }
                        r.draw(&Frame::plain(grid.iter().map(|r| &r[..]).collect(), None, true), true, true);
                        let shown = r.show(w, h, area, &display, over);
                        // Drawn whole, the old way.
                        let (ox, oy, dw, dh) = shown.rect;
                        let mut want = vec![0; w * h];
                        let (nw, nh) = (r.native_width(), r.native_height());
                        if crt == CrtMode::Off {
                            reference::scale_into(&r.native, nw, nh, &mut want, w, (ox, oy, dw, dh));
                        } else {
                            reference::Crt::default()
                                .present(crt, glow, scanlines, curvature, &r.native, nw, nh, &mut want, w, shown.rect);
                        }
                        if let Some((b, _)) = over {
                            blend_over(&mut want, b);
                        }
                        let what = format!("{w}x{h} {crt:?} {glow:?} {curvature:?} step {step}");
                        assert!(r.picture() == &want[..], "{what}: the picture");
                        for y in (0..h).filter(|_| step > 0) {
                            let same = last[y * w..][..w] == want[y * w..][..w];
                            assert!(same || shown.changed.iter().any(|r| r.contains(&y)), "{what}: row {y} unsaid");
                        }
                        let said: usize = shown.changed.iter().map(|r| r.len()).sum();
                        match step {
                            0 => assert_eq!(said, h, "{what}"),
                            1 => assert_eq!(said, 0, "{what}: nothing changed"),
                            2 if said < h / 4 => partial += 1,
                            _ => {}
                        }
                        last = want;
                    }
                }
            }
        }
        assert_eq!(partial, 5 * 7, "one cell is a small part of the window");
    }

    /// For a GPU that scales the frame itself (macOS): it is given the frame
    /// the CPU's own way would scale (in phosphor mode, the light), and the
    /// rows said to be new are all it lacks; nothing new, nothing is said; a
    /// new size, or the CPU's way in between, gives it all again.
    #[test]
    fn a_gpu_is_given_the_frame_and_all_that_is_new_in_it() {
        let mut rng = Show(11);
        let (cols, rows, w, h) = (80, 26, 1500, 1000);
        for crt in [CrtMode::Off, CrtMode::Color, CrtMode::Amber] {
            for glow in [Glow::Off, Glow::Strong] {
                if crt == CrtMode::Off && glow != Glow::Off {
                    continue;
                }
                let display = Display { scaling: Scaling::Fill, pixel_aspect: 1.2, crt, glow, ..Display::default() };
                let (mut r, mut cpu) =
                    (Renderer::new(Font::vga_8x16(), cols, rows), Renderer::new(Font::vga_8x16(), cols, rows));
                let mut grid = vec![vec![Cell::default(); cols]; rows];
                grid.iter_mut().flatten().for_each(|c| *c = rng.cell());
                let mut had: Vec<u32> = Vec::new();
                for step in 0..7 {
                    // Nothing, a cell, two rows, or a lot.
                    for _ in 0..[0, 0, 1, 2, 1, 40, 400][step] {
                        let (x, y) = (rng.rnd(cols), rng.rnd(rows));
                        grid[y][x] = rng.cell();
                    }
                    let frame = || Frame::plain(grid.iter().map(|r| &r[..]).collect(), None, true);
                    r.draw(&frame(), true, true);
                    cpu.draw(&frame(), true, true);
                    let s = r.show_by_gpu(w, h, (0, 0, w, h), &display, None);
                    let shown = cpu.show(w, h, (0, 0, w, h), &display, None);
                    let what = format!("{crt:?} {glow:?} step {step}");
                    assert_eq!(s.rect, shown.rect, "{what}: the same place");
                    let given = r.gpu_frame(&display);
                    let want = if crt == CrtMode::Off { &cpu.native[..] } else { cpu.crt.lit() };
                    assert!(given == want, "{what}: the frame the CPU would scale");
                    let nw = r.native_width();
                    if step == 0 {
                        let all: Vec<Range<usize>> = once(0..r.native_height()).collect();
                        assert!(s.changed && s.dirty == all, "{what}: all of it, at first");
                        had = given.to_vec();
                    }
                    for rows in &s.dirty {
                        had[rows.start * nw..rows.end * nw].copy_from_slice(&given[rows.start * nw..rows.end * nw]);
                    }
                    assert!(had == given, "{what}: a row unsaid");
                    if step == 1 {
                        assert!(!s.changed && s.dirty.is_empty(), "{what}: nothing new, nothing said");
                    }
                }
                let all: Vec<Range<usize>> = once(0..r.native_height()).collect();
                let s = r.show_by_gpu(w + 1, h, (0, 0, w + 1, h), &display, None);
                assert!(s.changed && s.dirty == all, "{crt:?}: a new size, all again");
                r.show(w + 1, h, (0, 0, w + 1, h), &display, None);
                let s = r.show_by_gpu(w + 1, h, (0, 0, w + 1, h), &display, None);
                assert!(s.changed && s.dirty == all, "{crt:?}: after the CPU's way, all again");
            }
        }
    }

    /// A setting changed with nothing new on screen: all of it is drawn
    /// again, as a window opened with that setting has it.
    #[test]
    fn a_changed_setting_draws_it_all_again() {
        let (w, h) = (900, 700);
        let mut rng = Show(3);
        let grid: Vec<Vec<Cell>> = (0..26).map(|_| (0..80).map(|_| rng.cell()).collect()).collect();
        let bezels = [vec![0x80FF_0000u32; w * h], vec![0x8000_FF00u32; w * h]];
        let plain = Display { scaling: Scaling::Fill, ..Display::default() };
        let crt = Display { crt: CrtMode::Color, ..plain };
        let looks: [(Display, Option<usize>); 9] = [
            (plain, None),
            (plain, Some(0)),
            (plain, Some(1)),
            (crt, Some(1)),
            (Display { crt: CrtMode::Green, ..crt }, None),
            (Display { glow: Glow::Strong, ..crt }, None),
            (Display { curvature: Curvature::Strong, ..crt }, None),
            (Display { scanlines: Scanlines::Off, ..crt }, None),
            (Display { pixel_aspect: 1.2, ..plain }, None),
        ];
        let show = |r: &mut Renderer, (display, bezel): &(Display, Option<usize>)| {
            r.draw(&Frame::plain(grid.iter().map(|r| &r[..]).collect(), None, true), true, true);
            let over = bezel.map(|b| (&bezels[b][..], b as u64));
            r.show(w, h, (0, 0, w, h), display, over).changed
        };
        let mut kept = Renderer::new(Font::vga_8x16(), 80, 26);
        for (i, look) in looks.iter().enumerate() {
            assert_eq!(show(&mut kept, look), once(0..h).collect::<Vec<_>>(), "look {i}");
            assert!(show(&mut kept, look).is_empty(), "look {i} again");
            let mut new = Renderer::new(Font::vga_8x16(), 80, 26);
            show(&mut new, look);
            assert!(kept.picture() == new.picture(), "look {i}");
        }
    }

    #[test]
    fn rows_are_shared_out_whole() {
        // More than one band's worth, in pieces with gaps.
        let (w, h) = (2000, 3000);
        let rows = [3..4, 10..1200, 1300..1301, 1500..2999];
        let mut out = vec![0u32; w * h];
        par_rows(&mut out, w, &rows, |piece, rows| {
            assert_eq!(piece.len(), rows.len() * w);
            for (y, row) in rows.zip(piece.chunks_mut(w)) {
                row.iter_mut().for_each(|p| *p += y as u32 + 1);
            }
        });
        for (y, row) in out.chunks(w).enumerate() {
            let want = if rows.iter().any(|r| r.contains(&y)) { y as u32 + 1 } else { 0 };
            assert!(row.iter().all(|&p| p == want), "row {y}");
        }
        par_rows(&mut out, w, &[], |_, _| panic!("no rows"));
    }

    #[test]
    fn integer_scaling_is_exact() {
        let mut r = Renderer::new(Font::vga_8x16(), 80, 25);
        let (w, h) = (1920, 1080);
        let mut out = vec![1u32; w * h];
        let fill = Display { scaling: Scaling::Fill, ..Display::default() };
        // 640x400 fits twice; the rest is black border.
        assert_eq!(r.blit(&mut out, w, h, &Display::default()), (320, 140, 1280, 800));
        assert_eq!(r.blit(&mut out, w, h, &fill), (96, 0, 1728, 1080));
        // 4:3: pixels 1.2 times as tall, so 640x400 shows as 1440x1080.
        assert_eq!(r.blit(&mut out, w, h, &Display { pixel_aspect: 1.2, ..fill }), (240, 0, 1440, 1080));
        // Stretch: the whole window, whatever the shape.
        let stretch = Display { scaling: Scaling::Stretch, ..Display::default() };
        assert_eq!(r.blit(&mut out, w, h, &stretch), (0, 0, w, h));
        // 9-dot cells: 720 wide.
        r.set_layout(Font::vga_8x16(), 9, 80, 25);
        assert_eq!(r.native_width(), 720);
    }

    /// The C64's cursor is the cell in reverse; the PC's an underline.
    #[test]
    fn a_c64_cursor_is_a_block() {
        let lit = |font: u8| {
            let mut look = badterm_core::screen::Look::default();
            look.fonts[0] = font;
            let row = [Cell::new(b' ', Color::Pc(7), Color::Pc(0))];
            let rows: Vec<&[Cell]> = vec![&row];
            // A C64 screen is laid out in its 8x8 font, as the app does.
            let base = if Font::eight_only(font) { Font::vga_8x8() } else { Font::vga_8x16() };
            let mut r = Renderer::new(base, 1, 1);
            r.draw(&Frame { look: &look, look_rows: 1, ..Frame::plain(rows, Some((0, 0)), false) }, true, true);
            r.pixels().iter().filter(|&&p| p & 0xFF_FFFF == 0xAA_AAAA).count()
        };
        assert_eq!(lit(32), 8 * 8, "every pixel is the cursor's");
        assert_eq!(lit(0), 2 * 8, "two lines at the bottom");
    }

    /// With 9-dot cells, lines join up in the code-page fonts too, and not
    /// in the Amiga's.
    #[test]
    fn the_ninth_column_in_every_vga_font() {
        let joined = |font: u8| {
            let mut look = badterm_core::screen::Look::default();
            look.fonts[0] = font;
            let row = [Cell::new(0xC4, Color::Pc(7), Color::Pc(0))];
            let rows: Vec<&[Cell]> = vec![&row];
            let mut r = Renderer::new(Font::vga_8x16(), 1, 1);
            r.set_layout(Font::vga_8x16(), 9, 1, 1);
            r.draw(&Frame { look: &look, look_rows: 1, ..Frame::plain(rows, None, false) }, true, false);
            let (px, w) = (r.pixels(), r.native_width());
            let bg = px[8];
            (0..16).any(|y| px[y * w + 7] != bg && px[y * w + 8] == px[y * w + 7])
        };
        assert!(joined(0) && joined(25) && joined(18), "CP437, CP866 and CP850 join");
        assert!(!joined(42), "Topaz has a letter there");
    }

    /// A link's text is marked with a dotted line under it, the text's
    /// color every four pixels of the cell's last row (as SyncTERM does).
    #[test]
    fn a_link_is_dotted_underneath() {
        let mut link = Cell::new(b' ', Color::Pc(14), Color::Pc(1));
        link.link = 1;
        let row = [link, Cell::new(b' ', Color::Pc(14), Color::Pc(1))];
        for cw in [8, 9] {
            let mut r = Renderer::new(Font::vga_8x16(), 2, 1);
            r.set_layout(Font::vga_8x16(), cw, 2, 1);
            r.draw(&Frame { look_rows: 1, ..Frame::plain(vec![&row], None, false) }, true, false);
            let (px, w) = (r.pixels(), r.native_width());
            let (fg, bg) = (badterm_core::palette::VGA[14], badterm_core::palette::VGA[1]);
            let last: Vec<bool> = px[15 * w..16 * w].iter().map(|&p| p == fg).collect();
            let dots: Vec<bool> = (0..2 * cw).map(|x| x < cw && x % 4 == 0).collect();
            assert_eq!(last, dots, "{cw} dots wide");
            assert!(px[..15 * w].iter().all(|&p| p == bg));
        }
    }

    #[test]
    fn fill_blends_only_the_seams() {
        // A 2.5x upscale: output pixels alternate between lying inside one
        // frame pixel and straddling two (half and half).
        assert_eq!(taps(2, 5), [(0, 256), (0, 256), (0, 128), (1, 256), (1, 256)]);
        // Exactly 3x never blends.
        assert!(taps(4, 12).iter().all(|&(_, w)| w == 256));
        assert_eq!(mix(0xFF0000, 0x0000FF, 128), 0x7F007F);
        assert_eq!(mix(0x123456, 0xABCDEF, 256), 0x123456);
    }
}
