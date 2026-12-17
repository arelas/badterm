//! Commodore 64 BBSes: PETSCII, on a 40x25 screen in the C64's colors;
//! and the Commodore 128's 80-column screen (its VDC chip): the same
//! PETSCII on 80x25, in the VDC's RGBI colors.
//!
//! Printable bytes become screen codes (the order the C64's characters are
//! stored in, which BadTerm's C64 fonts use; reverse video is the second
//! half of the font), and control bytes move the cursor, change the color,
//! switch between the upper case/graphics and lower/upper case sets, and so
//! on, as the C64's screen editor does.

use crate::ansi::TermEvent;
use crate::palette::Rgb;
use crate::screen::{Color, Screen};

pub const COLS: usize = 40;
pub const ROWS: usize = 25;
/// The CTerm font IDs of the two character sets (as SyncTERM numbers them).
pub const FONT_UPPER: u8 = 32;
pub const FONT_LOWER: u8 = 33;
/// The C128's, for its 80-column screen.
pub const C128_COLS: usize = 80;
pub const FONT_C128_UPPER: u8 = 34;
pub const FONT_C128_LOWER: u8 = 35;

/// The C64's 16 colors: Pepto's newer measurements (pepto.de's "colorvic"),
/// as SyncTERM has them; his older, darker ones were BadTerm's until 1.0.
pub const PALETTE: [Rgb; 16] = [
    0x000000, 0xFFFFFF, 0x813338, 0x75CEC8, 0x8E3C97, 0x56AC4D, 0x2E2C9B, 0xEDF171, 0x8E5029, 0x553800, 0xC46C71,
    0x4A4A4A, 0x7B7B7B, 0xA9FF9F, 0x706DEB, 0xB2B2B2,
];
/// The C128's 80-column colors, in the C64's order (RGBI, as on a CGA
/// monitor): black, white, dark red, light cyan, light purple, dark
/// green, dark blue, light yellow, dark purple, brown, light red, dark
/// cyan, dark gray, light green, light blue, light gray.
pub const VDC_PALETTE: [Rgb; 16] = [
    0x000000, 0xFFFFFF, 0xAA0000, 0x55FFFF, 0xFF55FF, 0x00AA00, 0x0000AA, 0xFFFF55, 0xAA00AA, 0xAA5500, 0xFF5555,
    0x00AAAA, 0x555555, 0x55FF55, 0x5555FF, 0xAAAAAA,
];
/// Light blue text on black, as C64 terminal programs start.
const DEFAULT_FG: usize = 14;

pub fn color(i: usize) -> Color {
    Color::Rgb(PALETTE[i & 15])
}

/// The C64 screen editor's state.
#[derive(Debug, Default)]
pub struct Petscii {
    reverse: bool,
    /// The C128's 80-column screen, not the C64's.
    c128: bool,
}

impl Petscii {
    pub fn c128() -> Petscii {
        Petscii { reverse: false, c128: true }
    }

    fn color(&self, i: usize) -> Color {
        Color::Rgb(if self.c128 { VDC_PALETTE[i & 15] } else { PALETTE[i & 15] })
    }

    fn fonts(&self) -> (u8, u8) {
        if self.c128 { (FONT_C128_UPPER, FONT_C128_LOWER) } else { (FONT_UPPER, FONT_LOWER) }
    }

    /// A fresh C64 screen: cleared, in the colors at power-on and the
    /// lower/upper case set, as C64 terminal programs (and SyncTERM) start.
    /// A BBS that wants the graphics set sends 0x8E; one that speaks plain
    /// ASCII until it has asked about graphics (Color 64) stays readable,
    /// its small letters showing as letters rather than graphics.
    pub fn start(&mut self, s: &mut Screen) {
        self.reverse = false;
        // The C128 starts light cyan in 80 columns.
        s.pen.fg = self.color(if self.c128 { 3 } else { DEFAULT_FG });
        s.pen.bg = self.color(0);
        let (_, lower) = self.fonts();
        s.look.fonts[0] = lower;
        s.base_font = lower;
        s.autowrap = true;
        s.erase_display(2);
        s.move_to(0, 0);
    }

    pub fn byte(&mut self, s: &mut Screen, b: u8, events: &mut Vec<TermEvent>) {
        let pal = if self.c128 { VDC_PALETTE } else { PALETTE };
        let ink = |s: &mut Screen, i: usize| s.pen.fg = Color::Rgb(pal[i & 15]);
        let (upper, lower) = self.fonts();
        match b {
            0x05 => ink(s, 1),
            0x07 => events.push(TermEvent::Bell),
            0x0D | 0x8D => {
                s.carriage_return();
                s.line_feed();
                self.reverse = false;
            }
            0x0E => s.look.fonts[0] = lower,
            0x8E => s.look.fonts[0] = upper,
            // Cursor down scrolls at the bottom, as on the C64.
            0x11 => s.line_feed(),
            0x91 => s.move_by(0, -1),
            0x1D => right(s),
            0x9D => left(s),
            0x12 => self.reverse = true,
            0x92 => self.reverse = false,
            0x13 => s.move_to(0, 0),
            0x93 => {
                s.erase_display(2);
                s.move_to(0, 0);
            }
            // DEL: back one, closing up the line; at the start of a row,
            // back to the end of the one above (rubbing out a line typed past
            // the edge), as the C64 and icy_term do.
            0x14 => {
                let (x, y) = s.cursor();
                if x > 0 {
                    s.move_by(-1, 0);
                    s.delete_chars(1);
                } else if y > 0 {
                    s.move_to(s.cols() - 1, y - 1);
                    s.delete_chars(1);
                }
            }
            0x94 => s.insert_chars(1),
            0x1C => ink(s, 2),
            0x1E => ink(s, 5),
            0x1F => ink(s, 6),
            0x81 => ink(s, 8),
            0x90 => ink(s, 0),
            0x95 => ink(s, 9),
            0x96 => ink(s, 10),
            0x97 => ink(s, 11),
            0x98 => ink(s, 12),
            0x99 => ink(s, 13),
            0x9A => ink(s, 14),
            0x9B => ink(s, 15),
            0x9C => ink(s, 4),
            0x9E => ink(s, 7),
            0x9F => ink(s, 3),
            _ => {
                if let Some(code) = screen_code(b) {
                    s.put(if self.reverse { code | 0x80 } else { code });
                }
            }
        }
    }
}

/// Cursor right, on to the next line at the end of one.
fn right(s: &mut Screen) {
    let (x, y) = s.cursor();
    if x + 1 < s.cols() {
        s.move_by(1, 0);
    } else if y + 1 < s.rows() {
        s.move_to(0, y + 1);
    } else {
        s.carriage_return();
        s.line_feed();
    }
}

/// Cursor left, back to the end of the line above at the start of one.
fn left(s: &mut Screen) {
    let (x, y) = s.cursor();
    if x > 0 {
        s.move_by(-1, 0);
    } else if y > 0 {
        s.move_to(s.cols() - 1, y - 1);
    }
}

/// The screen code of a printable PETSCII byte; None for the controls.
pub fn screen_code(b: u8) -> Option<u8> {
    Some(match b {
        0x20..=0x3F => b,
        0x40..=0x5F => b - 0x40,
        0x60..=0x7F => b - 0x20,
        0xA0..=0xBF => b - 0x40,
        0xC0..=0xFE => b - 0x80,
        0xFF => 0x5E,
        _ => return None,
    })
}

/// What a typed character sends to a C64 BBS: lower-case letters the
/// unshifted codes and capitals the shifted ones, as a C64's keyboard
/// does (in the lower/upper case set they show as typed; in the upper
/// case set the unshifted ones show as capitals).
pub fn encode_char(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some(c as u8 - b'a' + 0x41),
        'A'..='Z' => Some(c as u8 - b'A' + 0xC1),
        ' '..='@' | '[' | ']' => Some(c as u8),
        '\u{a3}' => Some(0x5C),
        '\u{2191}' | '^' => Some(0x5E),
        '\u{2190}' | '_' => Some(0x5F),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Screen;

    fn run(bytes: &[u8]) -> (Screen, Petscii) {
        let mut s = Screen::new(COLS, ROWS, 0);
        let mut p = Petscii::default();
        p.start(&mut s);
        let mut ev = Vec::new();
        for &b in bytes {
            p.byte(&mut s, b, &mut ev);
        }
        (s, p)
    }

    #[test]
    fn text_colors_and_reverse() {
        // "HI" in white, then reversed red "A", then a newline.
        let (s, _) = run(b"\x05HI\x1c\x12A\x92\x0dX");
        let row = s.row(0);
        assert_eq!((row[0].ch, row[1].ch), (0x08, 0x09));
        assert_eq!(row[0].fg, color(1));
        assert_eq!((row[2].ch, row[2].fg), (0x01 | 0x80, color(2)));
        assert_eq!(s.row(1)[0].ch, 0x18);
        assert_eq!(s.cursor(), (1, 1));
    }

    /// The C64's screen editor: it wraps at once, cursor down scrolls, and
    /// DEL at the start of a row goes back to the end of the one above.
    #[test]
    fn the_edges_of_the_screen() {
        let (s, _) = run(&[b"TOP".as_slice(), &[0x11; 30]].concat());
        assert!(s.row(0).iter().all(|c| c.ch == b' '), "scrolled away");
        assert_eq!(s.cursor(), (3, 24));
        let full = [b'A'; 40];
        let (s, _) = run(&[&full[..], b"\x0dX"].concat());
        assert_eq!((s.row(2)[0].ch, s.row(1)[0].ch), (0x18, b' '));
        let (s, _) = run(&[&full[..], b"\x9d"].concat());
        assert_eq!(s.cursor(), (39, 0));
        let (s, _) = run(&[&full[..], b"\x14"].concat());
        assert_eq!((s.cursor(), s.row(0)[39].ch, s.row(0)[38].ch), ((39, 0), b' ', 0x01));
        let (s, _) = run(b"\x14");
        assert_eq!(s.cursor(), (0, 0));
    }

    #[test]
    fn cursor_clear_and_charsets() {
        // Starts in lower/upper case, so plain ASCII before any switch is readable.
        assert_eq!(run(b"").0.look.fonts[0], FONT_LOWER);
        assert_eq!(run(b"\x8e").0.look.fonts[0], FONT_UPPER);
        let (s, _) = run(b"\x8eABC\x9d\x9d\x14\x13\x11\x1d*\x0e");
        // On B, DEL takes the A before it and closes up the line.
        assert_eq!((s.row(0)[0].ch, s.row(0)[1].ch), (0x02, 0x03));
        assert_eq!(s.row(1)[1].ch, b'*');
        assert_eq!(s.look.fonts[0], FONT_LOWER);
        let (s, _) = run(b"ABC\x93");
        assert!(s.row(0).iter().all(|c| c.ch == b' '));
        assert_eq!(s.cursor(), (0, 0));
        // Graphics: shifted bytes and their copies land on the same glyph.
        assert_eq!(screen_code(0xC1), screen_code(0x61));
        assert_eq!(screen_code(0xA0), Some(0x60));
        assert_eq!((encode_char('a'), encode_char('A'), encode_char('1')), (Some(0x41), Some(0xC1), Some(b'1')));
    }
}
