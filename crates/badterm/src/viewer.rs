//! ANSI art files: loaded with their SAUCE details, for the viewer (Alt-F)
//! and for `badterm --render`, which draws one to a PNG as BadTerm would
//! show it (the website's screenshots come from it).

use std::path::Path;

use anyhow::{Context, Result};
use badterm_core::palette::ANSI_TO_VGA;
use badterm_core::sauce::{self, Sauce};
use badterm_core::screen::Wrap;
use badterm_core::{Cell, Color, Terminal};

use crate::bezel::Bezel;
use crate::crt::CrtMode;
use crate::render::{Display, Font, Frame, Renderer, Scaling};

#[derive(Default)]
pub struct RenderOptions {
    pub crt: CrtMode,
    pub nine_dot: bool,
    pub aspect: bool,
    /// Only the final 80x25 screen (for captured BBS sessions) rather than
    /// the whole file as one tall picture (for art).
    pub screen_only: bool,
    /// The font to start in (a CTerm font ID), e.g. Topaz for Amiga art.
    pub font: u8,
    /// A monitor bezel to draw around the screen.
    pub bezel: Option<Bezel>,
    /// How strong phosphor mode's glow and scanlines are, and how curved its
    /// glass.
    pub glow: crate::crt::Glow,
    pub scanlines: crate::crt::Scanlines,
    pub curvature: crate::crt::Curvature,
}

/// The rows art is played into at the least (room for whatever moves the
/// cursor down), and the tallest picture `--render` draws.
const MAX_ROWS: usize = 2000;

/// The most cells a file's art may take: 25,000 rows of 80 columns.
const MAX_CELLS: usize = 2_000_000;

/// The widest art the viewer lays out.
const MAX_COLS: usize = 1000;

/// A piece of art, played into a terminal as tall as it needs.
pub struct Art {
    pub term: Terminal,
    /// The rows it uses (at least a screen's worth).
    pub rows: usize,
    pub sauce: Option<Sauce>,
    /// The height of its font's cells, when it was drawn in an 8x8 or 8x14
    /// one (SAUCE's "IBM VGA50", "IBM EGA").
    pub font_height: Option<usize>,
}

impl Art {
    /// The letter spacing the art asks for, or `default` (the user's).
    pub fn cell_width(&self, default: usize) -> usize {
        self.sauce.as_ref().and_then(|s| s.spacing).map_or(default, usize::from)
    }
}

/// The VGA font for cells of this height: 8, 14 or 16 lines.
pub fn font_of_height(height: usize) -> Font {
    match height {
        8 => Font::vga_8x8(),
        14 => Font::vga_8x14(),
        _ => Font::vga_8x16(),
    }
}

/// Play `data` into a terminal: as wide as SAUCE says (80 otherwise), in
/// its font (unless `font` picks one) and with iCE colors if SAUCE or the
/// art asks. `screen_only` keeps just the last 80x25 screen, as of a
/// captured BBS session. Binary text (.BIN) and XBin are cells, put on the
/// screen as they are; an Avatar file (.AVT) is read as Avatar.
pub fn load_file(data: &[u8], name: &str, font: u8, screen_only: bool) -> Art {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let (cells, sauce) = sauce::split_binary(data);
    let data_type = sauce.as_ref().map(|s| s.data_type);
    if !screen_only {
        if data_type == Some(6) || data_type.is_none() && cells.starts_with(b"XBIN\x1a") {
            if let Some(art) = load_xbin(cells, sauce.clone()) {
                return art;
            }
        } else if data_type == Some(5) || data_type.is_none() && ext == "bin" {
            return load_bin(cells, sauce);
        }
    }
    let (content, sauce) = sauce::split(data);
    let ice = sauce.as_ref().is_some_and(|s| s.ice) || content.windows(5).any(|w| w == b"\x1b[?33");
    let cols = match sauce.as_ref().map(|s| s.width) {
        Some(w @ 1..) if !screen_only => (w as usize).min(MAX_COLS),
        _ => 80,
    };
    let font = if font != 0 { font } else { sauce.as_ref().map_or(0, Sauce::cterm_font) };
    let rows = if screen_only { 25 } else { art_rows(content, cols, sauce.as_ref().map_or(0, |s| s.lines.into())) };
    let mut term = Terminal::new(cols, rows, 0);
    term.syncterm.at_once = true;
    let avatar = sauce.as_ref().is_some_and(|s| s.data_type == 1 && s.file_type == 5) || ext == "avt";
    if avatar {
        term.encoding = badterm_core::Encoding::Avatar;
    }
    if !screen_only {
        // Art is read as the scene's viewers read it (ansilove, icy_view):
        // a full row and CR LF leave an empty row, as on a BBS, and only a
        // bare LF takes the wrap's place; a file with no CR in it (written
        // on Unix) has LF for a new line. A file narrower than the screen
        // never wrapped at its own width: there, CR LF ends a full row too.
        term.screen.wrap = Wrap::for_art(cols);
        term.screen.base_wrap = term.screen.wrap;
        term.lf_newline = !content.contains(&b'\r');
    }
    term.screen.ice_colors = ice;
    term.screen.base_ice = ice;
    term.screen.base_font = font;
    term.screen.look.fonts[0] = font;
    if screen_only {
        term.feed(content);
    } else {
        feed_keeping_top(&mut term, content);
    }
    let used = if screen_only { 25 } else { rows_used(&term) };
    let font_height = sauce.as_ref().and_then(Sauce::font_height);
    Art { term, rows: used, sauce, font_height }
}

/// How tall a terminal art is played into: room for every line the file
/// can make (its line feeds, its long lines wrapping, SAUCE's count), so
/// that none scrolls away, and MAX_ROWS at least; within MAX_CELLS.
fn art_rows(content: &[u8], cols: usize, sauce_lines: usize) -> usize {
    let cols = cols.max(1);
    let lines = content.iter().filter(|&&b| b == b'\n').count() + content.len() / cols + 1;
    lines.max(sauce_lines).max(MAX_ROWS).min((MAX_CELLS / cols).max(MAX_ROWS))
}

/// Play art in, stopping before its first lines could scroll away: art
/// longer than the terminal loses its end, never its beginning (its title,
/// the group's logo), as art viewers show a file from the top.
fn feed_keeping_top(term: &mut Terminal, content: &[u8]) {
    const PIECE: usize = 1024;
    let mut rest = content;
    while !rest.is_empty() {
        let near = term.screen.cursor().1 + PIECE >= term.screen.rows();
        let n = if near { 1 } else { PIECE.min(rest.len()) };
        if near && term.screen.cursor().1 + 1 >= term.screen.rows() {
            break;
        }
        term.feed(&rest[..n]);
        rest = &rest[n..];
    }
}

/// The rows art uses, down to its last that isn't blank (a screen at least).
fn rows_used(term: &Terminal) -> usize {
    let sc = &term.screen;
    let last = (0..sc.rows()).rev().find(|&y| sc.row(y).iter().any(|c| !c.is_blank()));
    last.map_or(25, |y| (y + 1).max(25))
}

/// A cell from a PC character and attribute byte: the color in the low
/// nibble, the background in the next three bits, blink (or, with iCE
/// colors, a bright background) in the top one.
fn pc_cell(ch: u8, attr: u8) -> Cell {
    let flags = if attr & 0x80 != 0 { badterm_core::screen::flags::BLINK } else { 0 };
    Cell { flags, ..Cell::new(ch, Color::Pc(attr & 0x0F), Color::Pc((attr >> 4) & 7)) }
}

/// A terminal as wide as the art and as tall as `cells` fill.
fn cell_screen(cols: usize, cells: usize, ice: bool) -> Terminal {
    let rows = cells.div_ceil(cols.max(1)).clamp(25, MAX_ROWS);
    let mut term = Terminal::new(cols.max(1), rows, 0);
    term.screen.ice_colors = ice;
    term.screen.base_ice = ice;
    term
}

/// Binary text (.BIN): character and attribute pairs, 160 columns unless
/// SAUCE says.
fn load_bin(data: &[u8], sauce: Option<Sauce>) -> Art {
    let cols = sauce.as_ref().map_or(160, |s| s.width as usize).clamp(1, MAX_COLS);
    let ice = sauce.as_ref().is_some_and(|s| s.ice);
    let mut term = cell_screen(cols, data.len() / 2, ice);
    for (i, pair) in data.as_chunks::<2>().0.iter().enumerate().take(cols * MAX_ROWS) {
        if let Some(c) = term.screen.cell_mut(i % cols, i / cols) {
            *c = pc_cell(pair[0], pair[1]);
        }
    }
    let rows = rows_used(&term);
    Art { term, rows, sauce, font_height: None }
}

/// The font slots an XBin's own fonts go in.
const XBIN_FONT: u8 = 254;
const XBIN_FONT_2: u8 = 253;

/// XBin: its own width, palette and font (or two, for 512 characters), and
/// its cells, packed in runs.
fn load_xbin(data: &[u8], sauce: Option<Sauce>) -> Option<Art> {
    let header = data.get(..11).filter(|h| h.starts_with(b"XBIN\x1a"))?;
    let width = usize::from(u16::from_le_bytes([header[5], header[6]])).min(MAX_COLS);
    let height = usize::from(u16::from_le_bytes([header[7], header[8]])).min(MAX_ROWS);
    let font_height = match header[9] {
        0 => 16,
        h => usize::from(h),
    };
    let flags = header[10];
    let (palette, font, packed, ice, chars_512) =
        (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0, flags & 8 != 0, flags & 0x10 != 0);
    let mut o = 11;
    let mut term = cell_screen(width, width * height, ice);
    let look = &mut term.screen.look;
    if palette {
        let p = data.get(o..o + 48)?;
        for i in 0..16 {
            // Six bits a channel, as a VGA's DAC takes them.
            let c = |v: u8| u32::from((v & 63) << 2 | (v & 63) >> 4);
            let rgb = c(p[i * 3]) << 16 | c(p[i * 3 + 1]) << 8 | c(p[i * 3 + 2]);
            let ansi = ANSI_TO_VGA.iter().position(|&v| v == i as u8 & 7).unwrap_or(0) + (i & 8);
            look.palette[ansi] = rgb;
        }
        o += 48;
    }
    if font {
        let len = font_height * 256;
        let first = data.get(o..o + len)?;
        // Fonts of 8, 14 and 16 lines are drawn; others in the VGA's own.
        if look.load_font(XBIN_FONT, first) {
            look.fonts[0] = XBIN_FONT;
            term.screen.base_font = XBIN_FONT;
        }
        o += len;
        if chars_512 {
            let second = data.get(o..o + len)?;
            // The bright half of the colors picks the second font, and is
            // not bright: as on a VGA set up for 512 characters.
            let look = &mut term.screen.look;
            if look.load_font(XBIN_FONT_2, second) {
                look.fonts[1] = XBIN_FONT_2;
                look.bright_font = true;
                look.bright_plain = true;
            }
            o += len;
        }
    }
    let mut cells = Vec::with_capacity(width * height);
    let mut rest = data.get(o..)?;
    if packed {
        while cells.len() < width * height {
            let Some((&run, more)) = rest.split_first() else { break };
            let n = usize::from(run & 0x3F) + 1;
            rest = more;
            match run >> 6 {
                0 => {
                    let pairs = rest.get(..n * 2).unwrap_or(rest);
                    cells.extend(pairs.as_chunks::<2>().0.iter().map(|&[c, a]| (c, a)));
                    rest = &rest[pairs.len()..];
                }
                1 | 2 => {
                    let Some((&same, more)) = rest.split_first() else { break };
                    let others = more.get(..n).unwrap_or(more);
                    cells.extend(others.iter().map(|&b| if run >> 6 == 1 { (same, b) } else { (b, same) }));
                    rest = &more[others.len()..];
                }
                _ => {
                    let Some(pair) = rest.get(..2) else { break };
                    cells.extend(std::iter::repeat_n((pair[0], pair[1]), n));
                    rest = &rest[2..];
                }
            }
        }
    } else {
        cells.extend(rest.as_chunks::<2>().0.iter().map(|&[c, a]| (c, a)));
    }
    let bright_font = term.screen.look.bright_font;
    for (i, &(ch, attr)) in cells.iter().take(width * height).enumerate() {
        if let Some(c) = term.screen.cell_mut(i % width.max(1), i / width.max(1)) {
            *c = pc_cell(ch, attr);
            if bright_font && attr & 8 != 0 {
                c.fg = Color::Pc(attr & 7);
                c.flags |= badterm_core::screen::flags::BOLD;
            }
        }
    }
    let rows = rows_used(&term);
    let font_height = (font_height != 16 && font).then_some(font_height);
    Some(Art { term, rows, sauce, font_height })
}

/// Render `input` to `output`; returns the size of the image.
pub fn render_file(input: &Path, output: &Path, opts: RenderOptions) -> Result<(usize, usize)> {
    let data = std::fs::read(input).with_context(|| format!("reading {}", input.display()))?;
    let name = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let art = load_file(&data, &name, opts.font, opts.screen_only);
    let cell_w = art.cell_width(if opts.nine_dot { 9 } else { 8 });
    let base = font_of_height(art.font_height.unwrap_or(16));
    let Art { term, rows: used, .. } = art;
    let ice = term.screen.ice_colors;
    let cols = term.screen.cols();

    // From the top, as tall as a picture is drawn.
    if used > MAX_ROWS {
        log::warn!("{} is {used} lines; the picture shows the first {MAX_ROWS}", input.display());
    }
    let used = used.min(MAX_ROWS);
    let lines: Vec<&[Cell]> = (0..used).map(|y| term.screen.row(y)).collect();
    let mut r = Renderer::new(base, cols, used);
    r.set_layout(base, cell_w, cols, used);
    // The art's own palette and fonts (CTerm sequences), if it sets any.
    let look = &term.screen.look;
    r.draw(&Frame { look, look_rows: used, ..Frame::plain(lines, None, ice) }, true, false);

    let (nw, nh) = (r.native_width(), r.native_height());
    let (w, h, pixels) = if let Some(bezel) = &opts.bezel {
        // The bezel, about as large as a 4:3 monitor at twice the size.
        let (w, h) = (nw * 2 + nw / 2, nw * 2);
        let frame = bezel.render(w, h);
        let (sw, sh) = (frame.screen.2.max(1) as f64, frame.screen.3.max(1) as f64);
        let pixel_aspect = sh / sw * nw as f64 / nh as f64;
        let mut out = vec![0; w * h];
        r.blit_in(
            &mut out,
            w,
            h,
            frame.screen,
            &Display {
                scaling: Scaling::Fill,
                pixel_aspect,
                crt: opts.crt,
                glow: opts.glow,
                scanlines: opts.scanlines,
                curvature: opts.curvature,
            },
        );
        crate::bezel::composite(&mut out, &frame.pixels);
        (w, h, out)
    } else if opts.crt == CrtMode::Off && !opts.aspect {
        (nw, nh, r.pixels().to_vec())
    } else {
        // Effects need room: twice the size, and taller for 4:3.
        let pixel_aspect = if opts.aspect { nw as f64 / 400.0 * 0.75 } else { 1.0 };
        let (w, h) = (nw * 2, (nh as f64 * 2.0 * pixel_aspect).round() as usize);
        let mut out = vec![0; w * h];
        r.blit(
            &mut out,
            w,
            h,
            &Display {
                scaling: Scaling::Fill,
                pixel_aspect,
                crt: opts.crt,
                glow: opts.glow,
                scanlines: opts.scanlines,
                curvature: opts.curvature,
            },
        );
        (w, h, out)
    };
    std::fs::write(output, crate::png::encode(&pixels, w, h))
        .with_context(|| format!("writing {}", output.display()))?;
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use badterm_core::Screen;

    #[test]
    fn sauce_sets_width_font_and_ice() {
        let mut file = b"\x1b[1;31mART\x1b[0m".to_vec();
        file.push(0x1A);
        let mut r = vec![0u8; 128];
        r[..7].copy_from_slice(b"SAUCE00");
        r[94] = 1;
        r[96..98].copy_from_slice(&132u16.to_le_bytes());
        r[105] = 1;
        r[106..120].copy_from_slice(b"Amiga Topaz 2+");
        file.extend(r);
        let art = load_file(&file, "", 0, false);
        assert_eq!(art.term.screen.cols(), 132);
        assert!(art.term.screen.ice_colors);
        assert_eq!(art.term.screen.look.fonts[0], 40);
        assert_eq!(art.rows, 25);
        assert_eq!(load_file(&file, "", 42, false).term.screen.look.fonts[0], 42);
    }

    /// Art is drawn as the scene's viewers draw it (ansilove, icy_view).
    #[test]
    fn art_is_read_as_a_document() {
        let at = |data: &[u8], ch: u8| {
            let art = load_file(data, "", 0, false);
            let s = &art.term.screen;
            (0..s.rows()).find_map(|y| s.row(y).iter().position(|c| c.ch == ch).map(|x| (x, y)))
        };
        let full = [b'#'; 80];
        // A skip at the start of the next row, as PabloDraw writes it.
        assert_eq!(at(&[&full[..], b"\x1b[5CX"].concat(), b'X'), Some((5, 1)));
        // A full row and CR LF leave an empty row, as ansilove and a BBS
        // show them; a full row and a bare LF are one row.
        assert_eq!(at(&[&full[..], b"\r\nX"].concat(), b'X'), Some((0, 2)));
        assert_eq!(at(&[&full[..], b"\nX"].concat(), b'X'), Some((0, 1)));
        assert_eq!(at(&[&full[..], b"\r\nab\nX"].concat(), b'X'), Some((2, 3)));
        // Art drawn for DOS (acme1295's ACM_POLI.ANS, 1995): a glyph in the
        // last column, CR LF, up one and on along the row the wrap made. The
        // full row keeps its glyph and the next row gets the new one.
        let poli = b"\x1b[79C\x1b[1m\xdf\x1b[0m\r\n\x1b[A\x1b[47m\xdb\xdb\r\n\x1b[A\x1b[2CZ";
        let art = load_file(poli, "", 0, false);
        let row = |y: usize| art.term.screen.row(y).iter().map(|c| c.ch).collect::<Vec<u8>>();
        assert_eq!((row(0)[79], &row(1)[..3]), (0xDF, &b"\xdb\xdbZ"[..]));
        // A file narrower than the screen: its full rows never wrapped on
        // the 80 columns it was shown on, so CR LF ends one (a FILE_ID.DIZ).
        let mut diz = [&[b'#'; 45][..], b"\r\nX"].concat();
        diz.push(0x1A);
        let mut r = vec![0u8; 128];
        r[..7].copy_from_slice(b"SAUCE00");
        r[94] = 1;
        r[96..98].copy_from_slice(&45u16.to_le_bytes());
        diz.extend(r);
        assert_eq!(at(&diz, b'X'), Some((0, 1)));
        // A file written on Unix: LF alone is a new line, not a staircase.
        assert_eq!(at(b"a\nb\nc", b'c'), Some((0, 2)));
        // One with CR LF keeps a lone LF's column.
        assert_eq!(at(b"ab\r\ncd\nX", b'X'), Some((2, 2)));
        // A captured call is shown as the call was.
        let call = load_file(&[&full[..], b"\r\nX"].concat(), "", 0, true);
        assert_eq!(call.term.screen.row(2)[0].ch, b'X');
    }

    /// The scene's other two formats: binary text and XBin, cells as
    /// they are (Ctrl-Z and all), XBin's runs, palette and font.
    /// A file longer than 2000 lines is shown from its first line to its
    /// last; and `--render` draws it from the top.
    #[test]
    fn long_art_keeps_its_top() {
        let mut file: Vec<u8> = (1..=2500).flat_map(|i| format!("line {i}\r\n").into_bytes()).collect();
        let art = load_file(&file, "tall.ans", 0, false);
        let line = |art: &Art, y: usize| Screen::row_text(art.term.screen.row(y));
        assert_eq!((art.rows, line(&art, 0), line(&art, 2499)), (2500, "line 1".into(), "line 2500".into()));
        // Longer than it can hold: the end goes, not the beginning.
        file = (1..=30_000).flat_map(|i| format!("{i}\n").into_bytes()).collect();
        let art = load_file(&file, "huge.asc", 0, false);
        assert_eq!((art.term.screen.rows(), line(&art, 0)), (25_000, "1".into()));
    }

    #[test]
    fn bin_and_xbin() {
        // A 2x2 .BIN (SAUCE: 2 columns), whose cells hold Ctrl-Z and ESC.
        let mut bin = vec![b'A', 0x1F, 0x1A, 0x4E, 0x1B, 0x07, b'B', 0x9C];
        let mut r = vec![0u8; 128];
        r[..7].copy_from_slice(b"SAUCE00");
        (r[94], r[95], r[105]) = (5, 1, 1);
        bin.push(0x1A);
        bin.extend(r);
        let art = load_file(&bin, "x.bin", 0, false);
        let sc = &art.term.screen;
        assert_eq!(sc.cols(), 2);
        assert!(sc.ice_colors);
        let c = |x, y| sc.row(y)[x];
        assert_eq!((c(0, 0).ch, c(0, 0).fg, c(0, 0).bg), (b'A', Color::Pc(15), Color::Pc(1)));
        assert_eq!((c(1, 0).ch, c(1, 0).fg, c(1, 0).bg), (0x1A, Color::Pc(14), Color::Pc(4)));
        assert_eq!((c(0, 1).ch, c(1, 1).ch, c(1, 1).flags), (0x1B, b'B', badterm_core::screen::flags::BLINK));
        // Without SAUCE a .bin is 160 columns.
        assert_eq!(load_file(&[b'x', 7], "y.BIN", 0, false).term.screen.cols(), 160);

        // A 4x2 XBin: a palette whose color 1 is orange, a font of 8 lines,
        // and its cells in each kind of run.
        let mut xb = b"XBIN\x1a".to_vec();
        xb.extend([4, 0, 2, 0, 8, 1 | 2 | 4]);
        let mut pal = [0u8; 48];
        pal[3..6].copy_from_slice(&[63, 32, 0]);
        xb.extend(pal);
        xb.extend([0xFFu8; 8 * 256]);
        // Two plain pairs; two of one char; two of one attr; two the same.
        xb.extend([0x01, b'a', 0x01, b'b', 0x02]);
        xb.extend([0x41, b'c', 0x03, 0x04]);
        xb.extend([0x81, 0x05, b'd', b'e']);
        xb.extend([0xC1, b'f', 0x06]);
        let art = load_file(&xb, "z.xb", 0, false);
        let sc = &art.term.screen;
        assert_eq!((sc.cols(), art.font_height), (4, Some(8)));
        let text: Vec<u8> = (0..2).flat_map(|y| sc.row(y).iter().map(|c| c.ch)).collect();
        assert_eq!(text, b"abccdeff");
        assert_eq!((sc.row(0)[1].fg, sc.row(0)[3].fg, sc.row(1)[0].fg), (Color::Pc(2), Color::Pc(4), Color::Pc(5)));
        assert_eq!(sc.look.rgb(Color::Pc(1)), 0xFF8200);
        assert_eq!(sc.look.fonts[0], XBIN_FONT);
        assert!(sc.look.loaded_font(XBIN_FONT).is_some_and(|f| f.height == 8));
        // Cut short, it shows what there is.
        assert!(load_file(&xb[..xb.len() - 3], "z.xb", 0, false).term.screen.row(0)[0].ch == b'a');
    }

    /// SAUCE's width, letter spacing and font, and an Avatar file.
    #[test]
    fn what_sauce_and_the_name_say() {
        let mut file = b"\x16\x01\x1eHi".to_vec();
        let art = load_file(&file, "a.avt", 0, false);
        assert_eq!((art.term.screen.row(0)[0].ch, art.term.screen.row(0)[0].fg), (b'H', Color::Pc(14)));
        file = b"abcdefghijklmnopqrstuvwxyz".to_vec();
        file.push(0x1A);
        let mut r = vec![0u8; 128];
        r[..7].copy_from_slice(b"SAUCE00");
        (r[94], r[95], r[105]) = (1, 1, 2 << 1);
        r[96..98].copy_from_slice(&13u16.to_le_bytes());
        r[106..115].copy_from_slice(b"IBM VGA50");
        file.extend(r);
        let art = load_file(&file, "n.ans", 0, false);
        assert_eq!((art.term.screen.cols(), art.font_height, art.cell_width(8)), (13, Some(8), 9));
        assert_eq!(Screen::row_text(art.term.screen.row(1)), "nopqrstuvwxyz");
    }

    #[test]
    fn renders_a_file() {
        let dir = std::env::temp_dir().join(format!("badterm-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ans = dir.join("a.ans");
        std::fs::write(&ans, b"\x1b[1;32mHello\r\n".repeat(30)).unwrap();
        let png = dir.join("a.png");
        // The whole file: 30 lines.
        assert_eq!(render_file(&ans, &png, RenderOptions::default()).unwrap(), (640, 30 * 16));
        let opts = RenderOptions { crt: CrtMode::Green, screen_only: true, ..RenderOptions::default() };
        assert_eq!(render_file(&ans, &png, opts).unwrap(), (1280, 800));
        let bezel = Some(Bezel::find("Beige, 1980s", &dir).unwrap());
        let opts = RenderOptions { screen_only: true, bezel, ..RenderOptions::default() };
        assert_eq!(render_file(&ans, &png, opts).unwrap(), (1600, 1280));
        assert!(std::fs::read(&png).unwrap().starts_with(b"\x89PNG"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
