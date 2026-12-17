//! ANSI music: the BASIC `PLAY` language that BBSes send between `ESC [ M`
//! (or `ESC [ N`, `ESC [ |`) and Ctrl-N, turned into tones to play.
//!
//! As CTerm (SyncTERM) plays it: notes `A`-`G` with `#`/`+` (sharp) or `-`
//! (flat), a length and dots, in any order; `O` octave, `<` and `>`; `L`
//! default length; `T` tempo; `P` pause; `N` note number; `MN`/`ML`/`MS`
//! normal, legato and staccato; `MF`/`MB`, whether the BBS's text waits for
//! it. A number out of range is taken as the nearest that is in it.
//!
//! The octave, length, tempo, style and foreground last from one string to
//! the next, as in CTerm and BASIC: a long tune comes as several strings,
//! with those in the first only.

/// One sound: a square wave at `hz` (0 is silence) for `ms` milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub hz: f32,
    pub ms: u32,
}

/// Longest piece played from one string, so a runaway string can't keep
/// the speaker going for long.
const MAX_TOTAL_MS: u32 = 5 * 60 * 1000;
/// The highest key there is: B in octave 6.
const TOP_KEY: i32 = 83;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Normal,
    Legato,
    Staccato,
}

/// Whether `b` can be in a music string. CTerm's list: at anything else it
/// is taken not to have been music.
pub fn is_music(b: u8) -> bool {
    matches!(b.to_ascii_uppercase(), b'A'..=b'G' | b'L'..=b'P' | b'S' | b'T' | b'0'..=b'9' | b'.' | b'-' | b'+' | b'#' | b'<' | b'>' | b' ')
}

/// What a BBS's music has set so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Player {
    octave: u32,
    length: u32,
    tempo: u32,
    style: Style,
    /// In the foreground (`MF`, the default): what the BBS sends after the
    /// tune waits until it ends.
    pub foreground: bool,
}

impl Default for Player {
    fn default() -> Player {
        Player { octave: 4, length: 4, tempo: 120, style: Style::Normal, foreground: true }
    }
}

impl Player {
    /// The tones of a music string.
    pub fn play(&mut self, s: &[u8]) -> Vec<Tone> {
        let mut p = Parser { s, i: 0 };
        let mut out: Vec<Tone> = Vec::new();
        let mut total = 0u32;
        while let Some(c) = p.next() {
            // The key to sound (nothing for a rest), its length and dots.
            let note = match c.to_ascii_uppercase() {
                n @ b'A'..=b'G' => {
                    let (shift, len, dots) = p.modifiers();
                    Some((Some(self.octave as i32 * 12 + semitone(n) + shift), len, dots))
                }
                b'N' => p.number().map(|n| {
                    let (shift, len, dots) = p.modifiers();
                    // 1 is the lowest C; 0 is a rest.
                    ((n > 0).then_some(n as i32 - 1 + shift), len, dots)
                }),
                b'P' => {
                    let (_, len, dots) = p.modifiers();
                    Some((None, len, dots))
                }
                b'O' => {
                    self.octave = p.number().map_or(self.octave, |n| n.min(6));
                    None
                }
                b'>' => {
                    self.octave = (self.octave + 1).min(6);
                    None
                }
                b'<' => {
                    self.octave = self.octave.saturating_sub(1);
                    None
                }
                b'L' => {
                    self.length = p.number().map_or(self.length, |n| n.clamp(1, 64));
                    None
                }
                b'T' => {
                    self.tempo = p.number().map_or(self.tempo, |n| n.clamp(32, 255));
                    None
                }
                b'M' => {
                    match p.peek().map(|c| c.to_ascii_uppercase()) {
                        Some(b'N') => self.style = Style::Normal,
                        Some(b'L') => self.style = Style::Legato,
                        Some(b'S') => self.style = Style::Staccato,
                        Some(b'F') => self.foreground = true,
                        Some(b'B') => self.foreground = false,
                        // Not a style: an M by itself says nothing.
                        _ => continue,
                    }
                    p.i += 1;
                    None
                }
                _ => None,
            };
            let Some((key, length, dots)) = note else { continue };
            for t in self.tones(key, length.unwrap_or(self.length), dots) {
                total = total.saturating_add(t.ms);
                if total > MAX_TOTAL_MS {
                    return out;
                }
                // Join consecutive rests.
                match out.last_mut() {
                    Some(last) if last.hz == 0.0 && t.hz == 0.0 => last.ms += t.ms,
                    _ => out.push(t),
                }
            }
        }
        out
    }

    /// A note, and the silence after it that its style leaves.
    fn tones(&self, key: Option<i32>, length: u32, dots: u32) -> Vec<Tone> {
        // A whole note is four beats.
        let mut ms = 240_000 / (self.tempo * length.clamp(1, 64));
        let mut extra = ms;
        for _ in 0..dots.min(8) {
            extra /= 2;
            ms += extra;
        }
        let Some(key) = key else { return vec![Tone { hz: 0.0, ms }] };
        let on = match self.style {
            Style::Normal => ms * 7 / 8,
            Style::Legato => ms,
            Style::Staccato => ms * 3 / 4,
        };
        let mut v = vec![Tone { hz: frequency(key.clamp(0, TOP_KEY)), ms: on }];
        if on < ms {
            v.push(Tone { hz: 0.0, ms: ms - on });
        }
        v
    }
}

/// Semitones above C.
fn semitone(note: u8) -> i32 {
    match note {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        _ => 11,
    }
}

/// Frequency of key `n` (octave * 12 + semitone): CTerm's table, where the C
/// that starts octave 0 is 65.4 Hz, so A in octave 2 (key 33) is 440. The
/// BASIC manual says that octave 3 starts at middle C, which would be an
/// octave lower; neither BASIC nor any terminal has played it so.
fn frequency(key: i32) -> f32 {
    440.0 * 2f32.powf((key as f32 - 33.0) / 12.0)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    /// The next byte that isn't a space.
    fn next(&mut self) -> Option<u8> {
        while let Some(c) = self.peek() {
            self.i += 1;
            if !c.is_ascii_whitespace() {
                return Some(c);
            }
        }
        None
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()
    }

    /// What follows a note, in any order: how many semitones sharp or flat,
    /// a length, and dots.
    fn modifiers(&mut self) -> (i32, Option<u32>, u32) {
        let (mut shift, mut length, mut dots) = (0, None, 0);
        loop {
            match self.peek() {
                Some(b'#' | b'+') => shift += 1,
                Some(b'-') => shift -= 1,
                Some(b'.') => dots += 1,
                Some(b'0'..=b'9') => {
                    length = self.number();
                    continue;
                }
                _ => return (shift, length, dots),
            }
            self.i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &[u8]) -> Vec<Tone> {
        Player::default().play(s)
    }

    fn same(got: Vec<Tone>, want: &[(f32, u32)]) {
        let close = |a: f32, b: f32| (a - b).abs() <= b * 0.005;
        assert_eq!(got.len(), want.len(), "{got:?}");
        assert!(got.iter().zip(want).all(|(g, w)| close(g.hz, w.0) && g.ms == w.1), "{got:?} is not {want:?}");
    }

    /// The seven octaves, against the table in CTerm's specification.
    #[test]
    fn octaves_are_the_community_s() {
        for (octave, hz) in [65.406, 130.810, 261.620, 523.250, 1046.5, 2093.0, 4186.0].into_iter().enumerate() {
            same(parse(format!("MLO{octave}C").as_bytes()), &[(hz, 500)]);
        }
        // The octave a tune starts in is 4.
        same(parse(b"MLC"), &[(1046.5, 500)]);
    }

    #[test]
    fn notes_lengths_and_tempo() {
        // At 120 bpm a quarter note is 500 ms; normal style sounds 7/8.
        same(parse(b"O2A"), &[(440.0, 437), (0.0, 63)]);
        same(parse(b"ML O2 A8"), &[(440.0, 250)]);
        same(parse(b"MS T60 O2 A"), &[(440.0, 750), (0.0, 250)]);
        // Dotted: 1.5 times.
        same(parse(b"MLO2A4."), &[(440.0, 750)]);
        // Middle C, sharps and flats, octave changes.
        same(parse(b"MLO2C"), &[(261.6, 500)]);
        same(parse(b"MLO2C#D-"), &[(277.2, 500), (277.2, 500)]);
        same(parse(b"MLO2A>A<<A"), &[(440.0, 500), (880.0, 500), (220.0, 500)]);
        // What follows a note can be in any order, and twice.
        same(parse(b"MLO2C8#C.8C##"), &[(277.2, 250), (261.6, 375), (293.7, 500)]);
    }

    #[test]
    fn rests_numbers_and_junk() {
        same(parse(b"L8P4"), &[(0.0, 500)]);
        // N34 is A in octave 2; N0 is a rest. Rests in a row merge.
        same(parse(b"MLN34N0P8"), &[(440.0, 500), (0.0, 750)]);
        // Lower case works; unknown letters are ignored.
        same(parse(b"ml o2 a xyz"), &[(440.0, 500)]);
        // Out of range is the nearest in it: T255, L64, O6; T32, L1.
        same(parse(b"MLT300L80O9C"), &[(4186.0, 14)]);
        same(parse(b"MLT10L0O2A"), &[(440.0, 7500)]);
        assert!(parse(b"MFMB").is_empty());
    }

    /// A tune in several strings says its tempo, octave and length once.
    #[test]
    fn settings_last_to_the_next_string() {
        let mut p = Player::default();
        same(p.play(b"MLT240O1L8A"), &[(220.0, 125)]);
        same(p.play(b"A>A"), &[(220.0, 125), (440.0, 125)]);
        same(p.play(b"A"), &[(440.0, 125)]);
        assert!(p.foreground);
        p.play(b"MB");
        assert!(!p.foreground);
        assert_ne!(p, Player::default());
    }

    #[test]
    fn long_strings_are_cut_off() {
        let s = format!("T32L1{}", "C".repeat(1000));
        let total: u32 = parse(s.as_bytes()).iter().map(|t| t.ms).sum();
        assert!(total <= MAX_TOTAL_MS);
    }
}
