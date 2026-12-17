//! Text from a UTF-8 BBS on BadTerm's CP437 screen: what a character
//! CP437 lacks is shown as, and how many columns each one takes, counted as
//! Synchronet counts them for its UTF-8 callers (`xpdev/unicode.c`), so the
//! board's rows and BadTerm's stay the same length.

/// How many cells a character takes: none for the marks that show nothing
/// and the accents that combine with the letter before them (as wcwidth
/// counts them), two for the wide ones (Chinese, Japanese and Korean,
/// emoji), one for the rest.
pub fn width(c: char) -> usize {
    if combining(c) {
        return 0;
    }
    match c as u32 {
        0x200B..=0x200D | 0x2060 | 0xFE00..=0xFE0F | 0xFEFF => 0,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE6F
        | 0xFF01..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x1FA70..=0x1FAFF
        | 0x20000..=0x2FFFD
        | 0x30000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// An accent or other mark that combines with the character before it:
/// the combining blocks, and Hebrew's, Arabic's and Thai's marks.
pub fn combining(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5
        | 0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0E31
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x20D0..=0x20FF
        | 0xFE20..=0xFE2F)
}

/// A letter and a combining accent as the one letter they make (`e` and
/// U+0301 are `é`), for the accents the PC's letters have.
pub fn compose(base: char, mark: char) -> Option<char> {
    let pairs = match mark {
        '\u{300}' => "AÀaàEÈeèIÌiìOÒoòUÙuù",
        '\u{301}' => "AÁaáEÉeéIÍiíOÓoóUÚuúYÝyý",
        '\u{302}' => "AÂaâEÊeêIÎiîOÔoôUÛuû",
        '\u{303}' => "AÃaãNÑnñOÕoõ",
        '\u{308}' => "AÄaäEËeëIÏiïOÖoöUÜuüYŸyÿ",
        '\u{30A}' => "AÅaå",
        '\u{327}' => "CÇcç",
        _ => return None,
    };
    let pairs: Vec<char> = pairs.chars().collect();
    pairs.chunks(2).find(|p| p[0] == base).map(|p| p[1])
}

/// The CP437 glyph nearest a character CP437 has not got, in one cell:
/// typographic quotes and dashes, the heavy, dashed and rounded box lines,
/// Greek letters, capitals whose accented form CP437 lacks (as small ones),
/// check marks, the fractional blocks, the full-width letters. Synchronet's
/// table, for its CP437 callers.
pub fn nearest(c: char) -> Option<u8> {
    let u = c as u32;
    Some(match c {
        '\u{B4}' | '\u{2018}' | '\u{2019}' | '\u{201B}' | '\u{2032}' => b'\'',
        '\u{201A}' => b',',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => b'"',
        '\u{A6}' => b'|',
        '\u{AF}' => b'~',
        '\u{2010}'..='\u{2013}' | '\u{2212}' => b'-',
        '\u{2014}' | '\u{2015}' | '\u{203E}' => 0xC4,
        '\u{2016}' => 0xBA,
        '\u{2017}' => b'=',
        '\u{2020}' => 0xC5,
        '\u{2026}' => b'.',
        '\u{2039}' | '\u{2329}' | '\u{27E8}' => b'<',
        '\u{203A}' | '\u{232A}' | '\u{27E9}' => b'>',
        '\u{25CF}' => 0xF9,
        '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => b' ',
        '\u{2103}' | '\u{2109}' => 0xF8,
        '\u{2713}' | '\u{2714}' => 0xFB,
        '\u{D7}' | '\u{2715}'..='\u{2718}' => b'x',
        '\u{2215}' => b'/',
        '\u{2216}' => b'\\',
        '\u{2217}' => b'*',
        '\u{25AA}' | '\u{25FC}' | '\u{25FE}' | '\u{2B1B}' | '\u{FFED}' => 0xFE,
        '\u{C0}' => 0x85,
        '\u{C1}' => 0xA0,
        '\u{C2}' => 0x83,
        '\u{C8}' => 0x8A,
        '\u{CA}' => 0x88,
        '\u{CB}' => 0x89,
        '\u{CC}' => 0x8D,
        '\u{CD}' => 0xA1,
        '\u{CE}' => 0x8C,
        '\u{CF}' => 0x8B,
        '\u{D2}' => 0x95,
        '\u{D3}' => 0xA2,
        '\u{D4}' => 0x93,
        '\u{D9}' => 0x97,
        '\u{DA}' => 0xA3,
        '\u{DB}' => 0x96,
        '\u{178}' => 0x98,
        // Greek: the CP437 letters, or the Latin ones that look the same.
        '\u{391}' | '\u{386}' => b'A',
        '\u{392}' => b'B',
        '\u{3B3}' => 0xE2,
        '\u{394}' => 0xEB,
        '\u{395}' | '\u{388}' | '\u{3AD}' => 0xEE,
        '\u{396}' => b'Z',
        '\u{397}' => b'H',
        '\u{3B8}' | '\u{3D1}' => 0xE9,
        '\u{399}' | '\u{3AA}' => b'I',
        '\u{39A}' => b'K',
        '\u{39C}' => b'M',
        '\u{39D}' => b'N',
        '\u{39F}' => b'O',
        '\u{3A0}' | '\u{3D6}' => 0xE3,
        '\u{3A1}' => b'P',
        '\u{3A4}' => b'T',
        '\u{3A5}' => b'Y',
        '\u{3A7}' => b'X',
        '\u{38F}' | '\u{3C9}' | '\u{3CE}' => 0xEA,
        '\u{3AB}' => 0x98,
        '\u{3AC}' => 0xE0,
        '\u{3B2}' => 0xE1,
        '\u{3BC}' => 0xE6,
        '\u{3BD}' => b'v',
        '\u{3BF}' => b'o',
        '\u{3CC}' => 0xA2,
        '\u{3C5}' => b'u',
        '\u{3CD}' => 0xA3,
        '\u{3CB}' | '\u{3B0}' => 0x81,
        '\u{3B9}' | '\u{3AF}' => b'i',
        '\u{3BA}' => b'k',
        '\u{3C7}' => b'x',
        '\u{3C2}' => 0xE5,
        '\u{3C1}' => b'p',
        '\u{3B6}' => b'z',
        '\u{3B7}' => b'n',
        // Box lines: heavy, dashed and rounded as the light ones.
        '\u{2501}' | '\u{2504}' | '\u{2505}' | '\u{2508}' | '\u{2509}' | '\u{254C}' | '\u{254D}' => 0xC4,
        '\u{2574}' | '\u{2576}' | '\u{2578}' | '\u{257A}' | '\u{257C}' | '\u{257E}' => 0xC4,
        '\u{2503}' | '\u{2506}' | '\u{2507}' | '\u{250A}' | '\u{250B}' => 0xB3,
        '\u{2575}' | '\u{2577}' | '\u{2579}' | '\u{257B}' | '\u{257D}' | '\u{257F}' => 0xB3,
        '\u{250D}'..='\u{250F}' | '\u{256D}' => 0xDA,
        '\u{2511}'..='\u{2513}' | '\u{256E}' => 0xBF,
        '\u{2515}'..='\u{2517}' | '\u{2570}' => 0xC0,
        '\u{2519}'..='\u{251B}' | '\u{256F}' => 0xD9,
        '\u{251D}'..='\u{2523}' => 0xC3,
        '\u{2525}'..='\u{252B}' => 0xB4,
        '\u{252D}'..='\u{2533}' => 0xC2,
        '\u{2535}'..='\u{253B}' => 0xC1,
        '\u{253D}'..='\u{254B}' => 0xC5,
        '\u{254E}' | '\u{254F}' => b'|',
        '\u{2571}' => b'/',
        '\u{2572}' => b'\\',
        '\u{2573}' => b'X',
        // The blocks in eighths, as the nearest halves.
        '\u{2581}' => b'_',
        '\u{2582}' | '\u{2583}' => 0x16,
        '\u{2585}'..='\u{2587}' => 0xDC,
        '\u{2589}' => 0xDB,
        '\u{258A}' | '\u{258B}' | '\u{258D}'..='\u{258F}' => 0xDD,
        '\u{2594}' => 0xDF,
        '\u{2595}' => 0xDE,
        _ if (0xFF01..=0xFF5E).contains(&u) => (u - 0xFF01) as u8 + b'!',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_as_synchronet_counts_them() {
        assert_eq!(width('a'), 1);
        assert_eq!(width('\u{2026}'), 1);
        assert_eq!(width('\u{200B}'), 0);
        assert_eq!(width('\u{FEFF}'), 0);
        assert_eq!(width('\u{2060}'), 0);
        assert_eq!(width('\u{4E2D}'), 2);
        assert_eq!(width('\u{1F600}'), 2);
        assert_eq!(width('\u{FF21}'), 2);
    }

    #[test]
    fn stand_ins() {
        let shown: Vec<u8> = "\u{201C}don\u{2019}t\u{201D} \u{2013} ok \u{2713} \u{256D}\u{2501}\u{256E} \u{FF21}"
            .chars()
            .map(|c| crate::cp437::from_unicode(c).or_else(|| nearest(c)).unwrap_or(b'?'))
            .collect();
        assert_eq!(shown, b"\"don't\" - ok \xFB \xDA\xC4\xBF A");
        // What CP437 has is not this table's.
        assert!((0..=255u8).all(|b| nearest(crate::cp437::to_unicode(b)).is_none() || b < 0x20 || b == 0x7F));
    }
}
