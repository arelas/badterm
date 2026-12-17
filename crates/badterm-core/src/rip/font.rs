//! BGI's stroked fonts (`.CHR`), RIP's text fonts 1 to 10: each character a
//! list of pen moves, drawn as lines at one of ten sizes. The fonts are
//! Borland's and BadTerm does not ship them; a user who has them (they
//! came with every Borland compiler, and SyncTERM and RIPterm carry them)
//! puts the files in BadTerm's fonts folder. Without them, text in these
//! fonts is drawn in the 8x8 font at about their size (see [`nominal`] and
//! [`nominal_width`]).
//!
//! The reader follows icy_engine's (MIT or Apache-2.0) and Borland's
//! format: a text header ended by 0x1A, a header giving the characters'
//! count, the first one and the heights, then a table of where each
//! character's strokes are and how wide it is.

use std::path::Path;

/// BGI's sizes 1 to 10 as fractions of the font's own size (4 is 1:1).
pub const SCALE_UP: [i32; 11] = [1, 6, 2, 3, 1, 4, 5, 2, 5, 3, 4];
pub const SCALE_DOWN: [i32; 11] = [1, 10, 3, 4, 1, 3, 3, 1, 2, 1, 1];

/// The file each RIP font number is, as Borland named them.
const FILES: [&str; 11] = [
    "", "TRIP.CHR", "LITT.CHR", "SANS.CHR", "GOTH.CHR", "SCRI.CHR", "SIMP.CHR", "TSCR.CHR", "LCOM.CHR", "EURO.CHR",
    "BOLD.CHR",
];

/// Each font's height (top of a capital to the bottom of a descender) at
/// its own size, for drawing it in the 8x8 font when the file is missing.
const NOMINAL_HEIGHT: [i32; 11] = [8, 31, 9, 32, 32, 37, 35, 31, 35, 55, 60];
/// And its letters' average advance (printable ASCII) at its own size, so
/// the 8x8 stand-in takes about the room the font would: a label stays in
/// its button and a title on the screen.
const NOMINAL_WIDTH: [i32; 11] = [8, 17, 6, 18, 17, 17, 16, 18, 20, 27, 28];

/// The largest font file read.
const MAX_FILE: u64 = 256 << 10;

/// A size number made safe: 1 to 10.
pub fn size_index(size: usize) -> usize {
    size.clamp(1, 10)
}

/// `v` at BGI size `size`.
pub fn scale(v: i32, size: usize) -> i32 {
    let s = size_index(size);
    v * SCALE_UP[s] / SCALE_DOWN[s]
}

/// The height font `font` would be drawn at `size`, in pixels, whether or
/// not its file is here.
pub fn nominal(font: usize, size: usize) -> i32 {
    scale(NOMINAL_HEIGHT[font.min(10)], size).max(1)
}

/// How far a letter of font `font` moves the pen at `size`, on average,
/// whether or not its file is here.
pub fn nominal_width(font: usize, size: usize) -> i32 {
    scale(NOMINAL_WIDTH[font.min(10)], size).max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stroke {
    Move(i32, i32),
    Line(i32, i32),
}

#[derive(Clone, Debug, Default)]
struct Glyph {
    strokes: Vec<Stroke>,
    width: i32,
}

/// A stroked font, read from its file.
#[derive(Clone, Debug)]
pub struct StrokeFont {
    glyphs: Vec<Option<Glyph>>,
    /// Origin to the top of a capital (positive), and to the bottom of a
    /// descender (negative).
    org_to_cap: i32,
    org_to_dec: i32,
}

/// A signed 7-bit stroke coordinate.
fn coord(b: u8) -> i32 {
    if b & 0x40 != 0 { -((!b & 0x3F) as i32) - 1 } else { (b & 0x3F) as i32 }
}

impl StrokeFont {
    /// Font `n` (1-10) from `dir`, by Borland's file name in any case.
    pub fn find(dir: &Path, n: usize) -> Option<StrokeFont> {
        let want = FILES.get(n).filter(|f| !f.is_empty())?;
        let path = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.eq_ignore_ascii_case(want)))?;
        if std::fs::metadata(&path).ok()?.len() > MAX_FILE {
            return None;
        }
        let font = StrokeFont::parse(&std::fs::read(&path).ok()?);
        if font.is_none() {
            log::warn!("{}: not a BGI font", path.display());
        }
        font
    }

    /// A `.CHR` file's contents.
    pub fn parse(data: &[u8]) -> Option<StrokeFont> {
        let u16_at = |i: usize| Some(u16::from_le_bytes([*data.get(i)?, *data.get(i + 1)?]) as usize);
        let header = u16_at(data.iter().position(|&b| b == 0x1A)? + 1)?;
        let count = u16_at(header + 1)?;
        let first = *data.get(header + 4)? as usize;
        let org_to_cap = *data.get(header + 8)? as i8 as i32;
        let org_to_dec = *data.get(header + 10)? as i8 as i32;
        let offsets = header + 16;
        let widths = offsets + 2 * count;
        let strokes = widths + count;
        let mut glyphs = vec![None; first.min(256)];
        for i in 0..count.min(256usize.saturating_sub(first)) {
            let mut at = strokes + u16_at(offsets + 2 * i)?;
            let mut glyph = Glyph { strokes: Vec::new(), width: *data.get(widths + i)? as i32 };
            // Two bytes a stroke, the opcode in their top bits; to the end.
            while let (Some(&a), Some(&b)) = (data.get(at), data.get(at + 1)) {
                at += 2;
                let (x, y) = (coord(a), coord(b));
                match (a & 0x80 != 0, b & 0x80 != 0) {
                    (true, true) => glyph.strokes.push(Stroke::Line(x, y)),
                    (true, false) => glyph.strokes.push(Stroke::Move(x, y)),
                    _ => break,
                }
                if glyph.strokes.len() > 4096 {
                    return None;
                }
            }
            glyphs.push(Some(glyph));
        }
        Some(StrokeFont { glyphs, org_to_cap, org_to_dec })
    }

    fn glyph(&self, c: u8) -> Option<&Glyph> {
        self.glyphs.get(c as usize)?.as_ref()
    }

    /// The font's height at its own size.
    /// How high a capital (an E) reaches above the origin, and how far its
    /// bottom is from it: buttons centre their labels on these.
    pub fn capital_height(&self) -> i32 {
        self.e_extent().map_or(40, |(_, top)| top.abs())
    }

    pub fn base_height(&self) -> i32 {
        self.e_extent().map_or(0, |(bottom, _)| bottom.abs())
    }

    fn e_extent(&self) -> Option<(i32, i32)> {
        let ys = self.glyph(b'E')?.strokes.iter().map(|s| match *s {
            Stroke::Move(_, y) | Stroke::Line(_, y) => y,
        });
        ys.fold(None, |m, y| Some(m.map_or((y, y), |(lo, hi): (i32, i32)| (lo.min(y), hi.max(y)))))
    }

    pub fn height(&self) -> i32 {
        self.org_to_cap.abs() + self.org_to_dec.abs()
    }

    /// How far `c` moves the pen at `size`.
    pub fn advance(&self, c: u8, size: usize) -> i32 {
        self.glyph(c).map_or(0, |g| scale(g.width, size))
    }

    /// `text`'s width at `size`.
    pub fn width(&self, text: &[u8], size: usize) -> i32 {
        text.iter().map(|&c| self.advance(c, size)).sum()
    }

    /// `c`'s strokes at `size`, in pixels from its top left (horizontal)
    /// text: x right, y down.
    pub fn strokes(&self, c: u8, size: usize) -> Vec<Stroke> {
        let Some(g) = self.glyph(c) else { return Vec::new() };
        let height = scale(self.height(), size);
        let at = |x: i32, y: i32| (scale(x, size), height - scale(y, size));
        g.strokes
            .iter()
            .map(|s| match *s {
                Stroke::Move(x, y) => {
                    let (x, y) = at(x, y);
                    Stroke::Move(x, y)
                }
                Stroke::Line(x, y) => {
                    let (x, y) = at(x, y);
                    Stroke::Line(x, y)
                }
            })
            .collect()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A small font in BGI's format: 'A' is a caret, 'B' a bar.
    pub fn sample_font() -> Vec<u8> {
        let mut f = b"PK\x08\x08BGI Stroked Font V1.1\r\n\x1a".to_vec();
        let header_at = 0x80usize;
        // The header's size, the name, the file size, versions.
        f.extend((header_at as u16).to_le_bytes());
        f.extend(b"TEST");
        f.extend(0u16.to_le_bytes());
        f.extend([1, 0, 1, 0]);
        f.resize(header_at, 0);
        // '+', 2 characters from 'A', a byte, the offset to the strokes,
        // the scan flag, cap 20, baseline 0, descender -5, the name.
        f.push(b'+');
        f.extend(2u16.to_le_bytes());
        f.push(0);
        f.push(b'A');
        f.extend(0u16.to_le_bytes());
        f.push(0);
        f.extend([20u8, 0, (-5i8) as u8]);
        f.extend(b"TEST");
        f.push(0);
        // Offsets, widths, strokes.
        // A pen move has the first byte's top bit, a line both; 0 0 ends.
        let caret: &[u8] = &[0x80, 0x00, 0x85, 0x94, 0x8A, 0x80, 0, 0];
        let bar: &[u8] = &[0x80, 0x0A, 0x8C, 0x8A, 0, 0];
        f.extend(0u16.to_le_bytes());
        f.extend((caret.len() as u16).to_le_bytes());
        f.extend([12u8, 14]);
        f.extend(caret);
        f.extend(bar);
        f
    }

    #[test]
    fn reads_a_stroke_font() {
        let font = StrokeFont::parse(&sample_font()).expect("a font");
        assert_eq!(font.height(), 25);
        assert_eq!((font.advance(b'A', 4), font.advance(b'B', 4), font.advance(b'C', 4)), (12, 14, 0));
        // Size 1 is 6/10 of the font's own size; 10 is four times it.
        assert_eq!((font.advance(b'A', 1), font.advance(b'A', 10)), (7, 48));
        // Move to (0, 0), a line up to (5, 20), down to (10, 0): from the
        // top left, y grows down from the height (25).
        assert_eq!(font.strokes(b'A', 4), [Stroke::Move(0, 25), Stroke::Line(5, 5), Stroke::Line(10, 25)]);
        assert!(StrokeFont::parse(b"no header").is_none());
    }
}
