//! SAUCE, the record at the end of most ANSI art: title, artist, group,
//! date, the width it was drawn at, its font and whether it uses iCE
//! colors, plus any comment lines (<https://www.acid.org/info/sauce/sauce.htm>).

use crate::cp437;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sauce {
    pub title: String,
    pub author: String,
    pub group: String,
    /// CCYYMMDD.
    pub date: String,
    /// Columns (character art), 0 if not given.
    pub width: u16,
    /// Lines, 0 if not given.
    pub lines: u16,
    /// The blink bit is a bright background ("non-blink mode").
    pub ice: bool,
    /// The letter spacing the art was drawn with, 8 or 9 pixels, if it says.
    pub spacing: Option<u8>,
    /// Drawn for a screen of tall pixels (true: stretch it, as a CRT did)
    /// or square ones (false), if it says.
    pub stretch: Option<bool>,
    /// What the file holds: 1 character art (ANSI, Avatar...), 5 binary
    /// text (.BIN), 6 XBin.
    pub data_type: u8,
    /// For character art, which kind: 1 ANSI, 5 Avatar, ...
    pub file_type: u8,
    /// The font's name, e.g. "IBM VGA" or "Amiga Topaz 2+".
    pub font: String,
    pub comments: Vec<String>,
}

impl Sauce {
    /// The date as YYYY-MM-DD, if it looks like one.
    pub fn date_text(&self) -> Option<String> {
        let d = self.date.trim();
        (d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]))
    }

    /// The CTerm font ID for the font named, if BadTerm has it (0 for the
    /// IBM fonts in code page 437, and for any it hasn't): the Amiga's, the
    /// C64's and the Atari's, and the IBM ones in another code page
    /// ("IBM VGA 866").
    pub fn cterm_font(&self) -> u8 {
        let f = self.font.to_ascii_lowercase();
        let code_page = f.strip_prefix("ibm ").and_then(|f| f.rsplit(' ').next()).and_then(|n| n.parse::<u16>().ok());
        match () {
            _ if f.contains("topaz") && f.contains('+') => 40,
            _ if f.contains("topaz") => 42,
            _ if f.contains("microknight") && f.contains('+') => 39,
            _ if f.contains("microknight") => 41,
            _ if f.contains("noodle") => 37,
            _ if f.contains("mosoul") || f.contains("mo'soul") => 38,
            _ if f.starts_with("c64") && f.contains("unshifted") => 32,
            _ if f.starts_with("c64") => 33,
            _ if f.contains("atascii") => 36,
            _ => match code_page {
                Some(819) => 24,
                Some(850 | 858) => 18,
                Some(865) => 28,
                Some(866) => 25,
                _ => 0,
            },
        }
    }

    /// The record as a file ends with it, after art of `size` bytes: Ctrl-Z,
    /// then the 128 bytes, its text in CP437 and cut to each field.
    pub fn to_bytes(&self, size: usize) -> Vec<u8> {
        let mut r = vec![0u8; 128];
        r[..7].copy_from_slice(b"SAUCE00");
        let mut put = |at: usize, len: usize, text: &str, pad: u8| {
            let mut field = cp437::encode(text);
            field.resize(len, pad);
            r[at..at + len].copy_from_slice(&field[..len]);
        };
        put(7, 35, &self.title, b' ');
        put(42, 20, &self.author, b' ');
        put(62, 20, &self.group, b' ');
        put(82, 8, &self.date, b' ');
        put(106, 22, &self.font, 0);
        r[90..94].copy_from_slice(&u32::try_from(size).unwrap_or(u32::MAX).to_le_bytes());
        (r[94], r[95]) = (self.data_type, self.file_type);
        r[96..98].copy_from_slice(&self.width.to_le_bytes());
        r[98..100].copy_from_slice(&self.lines.to_le_bytes());
        let spacing = match self.spacing {
            Some(8) => 1,
            Some(9) => 2,
            _ => 0,
        };
        let shape = match self.stretch {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        };
        r[105] = u8::from(self.ice) | spacing << 1 | shape << 3;
        [&[0x1A][..], &r].concat()
    }

    /// The height of the font's cells for the IBM fonts named for a mode
    /// with more lines (VGA50 and EGA43 are 8x8, EGA 8x14), if not 16.
    pub fn font_height(&self) -> Option<usize> {
        let f = self.font.to_ascii_lowercase();
        match () {
            _ if f.starts_with("ibm vga50") || f.starts_with("ibm ega43") => Some(8),
            _ if f.starts_with("ibm ega") => Some(14),
            _ => None,
        }
    }
}

/// SAUCE's name for a CTerm font, the way [`Sauce::cterm_font`] reads it
/// back: "IBM VGA" for CP437 and any font SAUCE has no name for.
pub fn font_name(id: u8) -> &'static str {
    match id {
        18 => "IBM VGA 850",
        24 => "IBM VGA 819",
        25 => "IBM VGA 866",
        28 => "IBM VGA 865",
        32 => "C64 PETSCII unshifted",
        33 => "C64 PETSCII shifted",
        36 => "Atari ATASCII",
        37 => "Amiga P0T-NOoDLE",
        38 => "Amiga mOsOul",
        39 => "Amiga MicroKnight+",
        40 => "Amiga Topaz 2+",
        41 => "Amiga MicroKnight",
        42 => "Amiga Topaz 2",
        _ => "IBM VGA",
    }
}

/// Split `data` into the art (without the SAUCE record, its comments, and
/// the Ctrl-Z before them) and the record, if there is one.
pub fn split(data: &[u8]) -> (&[u8], Option<Sauce>) {
    let (end, sauce) = record(data);
    // Ctrl-Z ends the art in files with SAUCE or comments.
    let end = data[..end].iter().position(|&b| b == 0x1A).unwrap_or(end);
    (&data[..end], sauce)
}

/// [`split`] for a file of cells (binary text, XBin), whose bytes may be
/// anything: only a Ctrl-Z just before the record is taken off.
pub fn split_binary(data: &[u8]) -> (&[u8], Option<Sauce>) {
    let (end, sauce) = record(data);
    let end = if sauce.is_some() && end > 0 && data[end - 1] == 0x1A { end - 1 } else { end };
    (&data[..end], sauce)
}

/// Where the art ends (before the record and its comments), and the record.
fn record(data: &[u8]) -> (usize, Option<Sauce>) {
    let mut end = data.len();
    let mut sauce = None;
    if data.len() >= 128 && data[data.len() - 128..].starts_with(b"SAUCE00") {
        let r = &data[data.len() - 128..];
        end = data.len() - 128;
        let field = |a: usize, b: usize| cp437::decode(&r[a..b]).trim_end_matches(['\0', ' ']).to_string();
        let u16_at = |a: usize| u16::from_le_bytes([r[a], r[a + 1]]);
        let (data_type, flags) = (r[94], r[105]);
        let mut s = Sauce {
            title: field(7, 42),
            author: field(42, 62),
            group: field(62, 82),
            date: field(82, 90),
            font: field(106, 128),
            ..Sauce::default()
        };
        s.data_type = data_type;
        s.file_type = r[95];
        // Character and binary-text art have widths and the flags.
        if matches!(data_type, 1 | 5) {
            s.width = if data_type == 5 { u16::from(r[95]) * 2 } else { u16_at(96) };
            s.lines = if data_type == 5 { 0 } else { u16_at(98) };
            s.ice = flags & 1 != 0;
            s.spacing = match (flags >> 1) & 3 {
                1 => Some(8),
                2 => Some(9),
                _ => None,
            };
            s.stretch = match (flags >> 3) & 3 {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            };
        }
        // Comments: "COMNT" and 64 bytes per line, just before the record.
        let n = r[104] as usize;
        let block = 5 + 64 * n;
        if n > 0 && end >= block && data[end - block..].starts_with(b"COMNT") {
            s.comments = data[end - block + 5..end]
                .chunks(64)
                .map(|c| cp437::decode(c).trim_end_matches(['\0', ' ']).to_string())
                .collect();
            end -= block;
        }
        sauce = Some(s);
    }
    (end, sauce)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sauce_record(title: &str, author: &str, width: u16, flags: u8, font: &str, comments: u8) -> Vec<u8> {
        let mut r = vec![0u8; 128];
        r[..7].copy_from_slice(b"SAUCE00");
        r[7..7 + title.len()].copy_from_slice(title.as_bytes());
        r[42..42 + author.len()].copy_from_slice(author.as_bytes());
        r[82..90].copy_from_slice(b"19960314");
        r[94] = 1;
        r[95] = 1;
        r[96..98].copy_from_slice(&width.to_le_bytes());
        r[98..100].copy_from_slice(&25u16.to_le_bytes());
        r[104] = comments;
        r[105] = flags;
        r[106..106 + font.len()].copy_from_slice(font.as_bytes());
        r
    }

    #[test]
    fn reads_the_record_and_comments() {
        let mut file = b"\x1b[1;31mART\x1b[0m".to_vec();
        let art_len = file.len();
        file.push(0x1A);
        file.extend_from_slice(b"COMNT");
        let mut line = b"Greets to the scene".to_vec();
        line.resize(64, b' ');
        file.extend_from_slice(&line);
        file.extend(sauce_record("Big Logo", "artist", 80, 1 | 4, "Amiga Topaz 2+", 1));
        let (art, sauce) = split(&file);
        assert_eq!(art.len(), art_len);
        let s = sauce.unwrap();
        assert_eq!((s.title.as_str(), s.author.as_str(), s.width, s.lines), ("Big Logo", "artist", 80, 25));
        assert!(s.ice);
        assert_eq!((s.spacing, s.stretch), (Some(9), None));
        assert_eq!(s.cterm_font(), 40);
        assert_eq!(s.date_text().as_deref(), Some("1996-03-14"));
        assert_eq!(s.comments, vec!["Greets to the scene".to_string()]);
        assert_eq!(split(b"plain"), (&b"plain"[..], None));
    }

    /// What is written is read back the same.
    #[test]
    fn writes_a_record() {
        let s = Sauce {
            title: "A BBS".into(),
            date: "20261217".into(),
            width: 132,
            lines: 60,
            ice: true,
            spacing: Some(9),
            font: font_name(25).into(),
            data_type: 1,
            file_type: 1,
            ..Sauce::default()
        };
        let file = [b"art".as_slice(), &s.to_bytes(3)].concat();
        assert_eq!(split(&file), (&b"art"[..], Some(s.clone())));
        assert_eq!(u32::from_le_bytes(file[4 + 90..4 + 94].try_into().unwrap()), 3);
        for id in [0, 18, 24, 25, 28, 32, 33, 36, 37, 38, 39, 40, 41, 42] {
            assert_eq!(Sauce { font: font_name(id).into(), ..Sauce::default() }.cterm_font(), id);
        }
    }

    /// The letter spacing, the shape, and the fonts by name.
    #[test]
    fn flags_and_font_names() {
        let s = |flags: u8, font: &str| split(&sauce_record("", "", 80, flags, font, 0)).1.unwrap();
        let a = s(0x0A, "IBM VGA");
        assert_eq!((a.spacing, a.stretch, a.cterm_font(), a.font_height()), (Some(8), Some(true), 0, None));
        let b = s(0x14, "IBM VGA50");
        assert_eq!((b.spacing, b.stretch, b.font_height()), (Some(9), Some(false), Some(8)));
        assert_eq!(s(0, "IBM EGA").font_height(), Some(14));
        assert_eq!(s(0, "IBM EGA43").font_height(), Some(8));
        assert_eq!(s(0, "IBM VGA 866").cterm_font(), 25);
        assert_eq!(s(0, "IBM VGA50 865").cterm_font(), 28);
        assert_eq!(s(0, "IBM VGA 437").cterm_font(), 0);
        assert_eq!(s(0, "C64 PETSCII unshifted").cterm_font(), 32);
        assert_eq!(s(0, "C64 PETSCII shifted").cterm_font(), 33);
        assert_eq!(s(0, "Atari ATASCII").cterm_font(), 36);
        assert_eq!(s(0, "Amiga Topaz 1").cterm_font(), 42);
        // A file of cells keeps its Ctrl-Z bytes: only the one before the record goes.
        let mut bin = vec![0x1A, 0x07, b'A', 0x1A, 0x1A];
        let mut r = sauce_record("", "", 0, 0, "", 0);
        (r[94], r[95]) = (5, 1);
        bin.extend(r);
        let (cells, sauce) = split_binary(&bin);
        assert_eq!((cells, sauce.map(|s| (s.data_type, s.width))), (&[0x1A, 0x07, b'A', 0x1A][..], Some((5, 2))));
    }
}
