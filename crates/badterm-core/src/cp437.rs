//! IBM code page 437 <-> Unicode conversion.
//!
//! Glyph indices on screen are always CP437 bytes; these tables are used for
//! UTF-8 sessions, keyboard input and copying text out of the terminal.

/// Unicode equivalent of every CP437 glyph, including the "graphic" control
/// range 0x00-0x1F shown by the PC video BIOS.
#[rustfmt::skip]
pub const TO_UNICODE: [char; 256] = [
    '\u{0000}', '☺', '☻', '♥', '♦', '♣', '♠', '•', '◘', '○', '◙', '♂', '♀', '♪', '♫', '☼',
    '►', '◄', '↕', '‼', '¶', '§', '▬', '↨', '↑', '↓', '→', '←', '∟', '↔', '▲', '▼',
    ' ', '!', '"', '#', '$', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/',
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?',
    '@', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O',
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '[', '\\', ']', '^', '_',
    '`', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o',
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', '{', '|', '}', '~', '⌂',
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å',
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ',
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»',
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐',
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧',
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀',
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩',
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{00A0}',
];

/// Convert a CP437 glyph to Unicode.
pub fn to_unicode(b: u8) -> char {
    TO_UNICODE[b as usize]
}

/// Convert a Unicode scalar to its CP437 glyph, if one exists.
///
/// ASCII maps to itself; a few common look-alikes (e.g. U+00B7 vs U+2219) are
/// accepted in both directions.
pub fn from_unicode(c: char) -> Option<u8> {
    if (c as u32) < 0x80 {
        return Some(c as u8);
    }
    match c {
        '\u{00B7}' => return Some(0xFA),
        '\u{03B2}' => return Some(0xE1),
        '\u{03A3}' => return Some(0xE4),
        '\u{220E}' | '\u{25A0}' => return Some(0xFE),
        _ => {}
    }
    TO_UNICODE[0x80..]
        .iter()
        .position(|&u| u == c)
        .map(|i| (i + 0x80) as u8)
        .or_else(|| TO_UNICODE[1..0x20].iter().position(|&u| u == c).map(|i| (i + 1) as u8))
}

/// Decode a CP437 byte string into a Unicode `String`.
pub fn decode(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| to_unicode(b)).collect()
}

/// Encode a string as CP437: each character, or the nearest there is, or `?`.
pub fn encode(s: &str) -> Vec<u8> {
    encode_with(s, from_unicode, Some(b'?'))
}

/// A character typed or pasted, as a CP437 byte. Those whose byte is a
/// control code to the BBS (a bullet is 0x07, the bell; a left arrow 0x1B,
/// Esc) are not among them, nor is the no-break space of web pages, which
/// would look like a space and not be one.
pub fn to_send(c: char) -> Option<u8> {
    from_unicode(c).filter(|&b| c != '\u{A0}' && (b >= 0x20 || (c as u32) < 0x20))
}

/// Text in bytes: each character as `exact` has it, or else in the nearest
/// characters it has ([`plain`]), or else `other`.
pub fn encode_with(text: &str, exact: impl Fn(char) -> Option<u8>, other: Option<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in composed(text) {
        match (exact(c), plain(c)) {
            (Some(b), _) => out.push(b),
            (None, Some(p)) if p.chars().all(|c| exact(c).is_some()) => out.extend(p.chars().filter_map(&exact)),
            _ => out.extend(other),
        }
    }
    out
}

/// Accented letters: the accent, as Unicode puts it after a letter, then the
/// letters and the same with it.
#[rustfmt::skip]
const ACCENTS: [(char, &str, &str); 14] = [
    ('\u{300}', "AEIOUNaeioun", "ÀÈÌÒÙǸàèìòùǹ"),
    ('\u{301}', "AEIOUYCLNRSZaeiouyclnrsz", "ÁÉÍÓÚÝĆĹŃŔŚŹáéíóúýćĺńŕśź"),
    ('\u{302}', "AEIOUCGHJSWYaeioucghjswy", "ÂÊÎÔÛĈĜĤĴŜŴŶâêîôûĉĝĥĵŝŵŷ"),
    ('\u{303}', "ANOIUanoiu", "ÃÑÕĨŨãñõĩũ"),
    ('\u{304}', "AEIOUaeiou", "ĀĒĪŌŪāēīōū"),
    ('\u{306}', "AGUИУaguиу", "ĂĞŬЙЎăğŭйў"),
    ('\u{307}', "CEGIZcegz", "ĊĖĠİŻċėġż"),
    ('\u{308}', "AEIOUYЕІaeiouyеі", "ÄËÏÖÜŸЁЇäëïöüÿёї"),
    ('\u{30A}', "AUau", "ÅŮåů"),
    ('\u{30B}', "OUou", "ŐŰőű"),
    ('\u{30C}', "CDENRSTZcdenrstz", "ČĎĚŇŘŠŤŽčďěňřšťž"),
    ('\u{327}', "CSTcst", "ÇŞŢçşţ"),
    ('\u{328}', "AEIUaeiu", "ĄĘĮŲąęįų"),
    ('\u{338}', "OLDoldi", "ØŁĐøłđı"),
];

/// Text with each letter and the accent after it as one character, which is
/// how the code pages have them. (macOS writes file names in two parts.)
fn composed(text: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(text.len());
    for c in text.chars() {
        let Some((_, plain, with)) = ACCENTS.iter().find(|a| a.0 == c) else {
            out.push(c);
            continue;
        };
        // One on a letter that has none like it is left out.
        if let Some(last) = out.last_mut()
            && let Some(i) = plain.chars().position(|p| p == *last)
        {
            *last = with.chars().nth(i).unwrap_or(*last);
        }
    }
    out
}

/// A character in plainer ones, for a BBS that has not got it: the quotes,
/// dashes and dots that word processors and web pages make of the keys on a
/// keyboard, and letters without their accents.
pub fn plain(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{2018}'..='\u{201B}' | '\u{2032}' | '\u{2BC}' | '\u{B4}' => "'",
        '\u{201C}'..='\u{201F}' | '\u{2033}' | '«' | '»' => "\"",
        '\u{2039}' => "<",
        '\u{203A}' => ">",
        '\u{2010}'..='\u{2013}' | '\u{2212}' => "-",
        '\u{2014}' | '\u{2015}' => "--",
        '\u{2026}' => "...",
        '\u{2022}' | '\u{2023}' | '\u{2043}' | '\u{25CF}' => "*",
        '\u{A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => " ",
        // Marks that show nothing.
        '\u{AD}' | '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FE0E}' | '\u{FE0F}' | '\u{FEFF}' => "",
        '\u{2190}' => "<-",
        '\u{2192}' => "->",
        '\u{2194}' => "<->",
        '\u{21D0}' => "<=",
        '\u{21D2}' => "=>",
        '\u{2191}' => "^",
        '\u{2193}' => "v",
        '©' => "(c)",
        '®' => "(r)",
        '\u{2122}' => "TM",
        '\u{20AC}' => "EUR",
        '\u{2116}' => "No.",
        '¼' => "1/4",
        '½' => "1/2",
        '¾' => "3/4",
        '×' => "x",
        '\u{2044}' => "/",
        '\u{2C6}' => "^",
        '\u{2DC}' => "~",
        'Œ' => "OE",
        'œ' => "oe",
        'Æ' => "AE",
        'æ' => "ae",
        'ß' => "ss",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        _ => {
            return ACCENTS.iter().find_map(|(_, plain, with)| {
                let i = with.chars().position(|w| w == c)?;
                let (at, letter) = plain.char_indices().nth(i)?;
                Some(&plain[at..at + letter.len_utf8()])
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_high_half() {
        for b in 0x80..=0xFFu8 {
            assert_eq!(from_unicode(to_unicode(b)), Some(b), "byte {b:#x}");
        }
    }

    #[test]
    fn ascii_identity() {
        assert_eq!(encode("Hello"), b"Hello");
        assert_eq!(decode(&[0xDB, 0xB0]), "█░");
    }

    #[test]
    fn what_a_page_lacks_is_the_nearest_it_has() {
        let sent = |s: &str| String::from_utf8(encode_with(s, to_send, Some(b'?'))).unwrap();
        // As a word processor and a web page write it.
        assert_eq!(sent("\u{201C}It\u{2019}s here\u{201D} \u{2013} don\u{2019}t\u{2026}"), "\"It's here\" - don't...");
        assert_eq!(sent("a\u{A0}b\u{200B}c \u{2014} \u{20AC}5 \u{A9} \u{2122}"), "a bc -- EUR5 (c) TM");
        assert_eq!(sent("\u{4E00}"), "?");
        // No bell for a bullet, and no Esc for an arrow.
        assert_eq!(sent("\u{2022} a \u{2190} b"), "* a <- b");
        assert_eq!(encode("\u{2022}\u{2190}"), [0x07, 0x1B], "the screens draw those");
        assert_eq!(encode_with("a\r\x1b", to_send, None), b"a\r\x1b");
        // Letters in two parts, and ones without their accents.
        assert_eq!(encode_with("e\u{301}u\u{308}q\u{301}", to_send, None), [0x82, 0x81, b'q']);
        let bytes = encode_with("\u{C0} l\u{E0}? \u{141}\u{F3}d\u{17A}", to_send, Some(b'?'));
        assert_eq!(bytes, [b'A', b' ', b'l', 0x85, b'?', b' ', b'L', 0xA2, b'd', b'z']);
        assert!(ACCENTS.iter().all(|(_, a, b)| a.chars().count() == b.chars().count()));
    }
}
