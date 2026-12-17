//! Keyboard handling: translation of winit key events into a small key model,
//! and encoding of keys into the byte sequences BBS software expects.

use badterm_core::{Encoding, cp437};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key as WKey, KeyCode, KeyLocation, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::keycodes::us_key;

/// Whose habits the keyboard has. The rules that differ take it as an
/// argument, so that each can be tested on any system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
    /// Linux and the BSDs.
    Unix,
}

pub const OS: Os = if cfg!(target_os = "macos") {
    Os::Mac
} else if cfg!(windows) {
    Os::Windows
} else {
    Os::Unix
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

/// A key event, with all that winit says of it. (winit's own cannot be made
/// outside winit, and what keys do is tested.)
#[derive(Clone, Debug, PartialEq)]
pub struct Press {
    /// What the key is with the modifiers held, and without them.
    pub logical: WKey,
    pub plain: WKey,
    /// Where it is on the keyboard.
    pub physical: PhysicalKey,
    pub location: KeyLocation,
    /// What it typed, dead keys and all; and the same with Ctrl counted
    /// (Ctrl-A types 0x01).
    pub text: Option<String>,
    pub raw: Option<String>,
    pub down: bool,
    pub repeat: bool,
}

impl From<&KeyEvent> for Press {
    fn from(e: &KeyEvent) -> Press {
        Press {
            logical: e.logical_key.clone(),
            plain: e.key_without_modifiers(),
            physical: e.physical_key,
            location: e.location,
            text: e.text.as_ref().map(ToString::to_string),
            raw: e.text_with_all_modifiers().map(str::to_string),
            down: e.state == ElementState::Pressed,
            repeat: e.repeat,
        }
    }
}

impl Press {
    pub fn code(&self) -> Option<KeyCode> {
        match self.physical {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Cmd on macOS, the Windows key elsewhere.
    pub logo: bool,
}

impl From<ModifiersState> for Mods {
    fn from(m: ModifiersState) -> Self {
        Mods { ctrl: m.control_key(), alt: m.alt_key(), shift: m.shift_key(), logo: m.super_key() }
    }
}

impl Mods {
    /// The modifier used for client hotkeys: Alt, or Cmd on macOS (where
    /// Option types characters: it is how `@`, `[` and `|` are typed on most
    /// Macs). Ctrl and Alt together are no hotkey: to Windows that is Alt Gr,
    /// which types characters too.
    pub fn hotkey(&self) -> bool {
        self.hotkey_on(OS)
    }

    fn hotkey_on(&self, os: Os) -> bool {
        match os {
            Os::Mac => self.logo && !self.ctrl,
            Os::Windows | Os::Unix => self.alt && !self.ctrl,
        }
    }

    /// Only Shift: for a key that typed its text, whatever else is held.
    pub fn typing(&self) -> Mods {
        Mods { shift: self.shift, ..Mods::default() }
    }
}

fn first(key: &WKey) -> Option<char> {
    match key {
        WKey::Character(s) => s.chars().next(),
        _ => None,
    }
}

/// The text a key typed, when it typed any: a dead key and Space type the
/// accent itself, whatever the key is called. With Ctrl, Alt or Cmd held a
/// key types none, but for the characters that Alt Gr (Ctrl and Alt, to
/// Windows) and a Mac's Option make.
pub fn typed(press: &Press, mods: Mods) -> Option<&str> {
    typed_on(press.text.as_deref(), first(&press.plain), mods, OS)
}

fn typed_on(text: Option<&str>, plain: Option<char>, mods: Mods, os: Os) -> Option<&str> {
    let text = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))?;
    let composed = || text.chars().next().is_some_and(|c| Some(c) != plain && !c.is_ascii_alphanumeric());
    let allowed = match (mods.ctrl, mods.alt, mods.logo) {
        (false, false, false) => true,
        (true, true, false) => os == Os::Windows && composed(),
        (false, true, false) => os == Os::Mac && composed(),
        _ => false,
    };
    allowed.then_some(text)
}

/// The key pressed, for what it does rather than what it types (see
/// [`typed`] for that).
pub fn translate(press: &Press, mods: Mods) -> Option<Key> {
    Some(match &press.logical {
        WKey::Named(n) => match n {
            NamedKey::Enter => Key::Enter,
            NamedKey::Escape => Key::Escape,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Tab => Key::Tab,
            NamedKey::Space => Key::Char(' '),
            NamedKey::ArrowUp => Key::Up,
            NamedKey::ArrowDown => Key::Down,
            NamedKey::ArrowLeft => Key::Left,
            NamedKey::ArrowRight => Key::Right,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::Insert => Key::Insert,
            NamedKey::Delete => Key::Delete,
            NamedKey::F1 => Key::F(1),
            NamedKey::F2 => Key::F(2),
            NamedKey::F3 => Key::F(3),
            NamedKey::F4 => Key::F(4),
            NamedKey::F5 => Key::F(5),
            NamedKey::F6 => Key::F(6),
            NamedKey::F7 => Key::F(7),
            NamedKey::F8 => Key::F(8),
            NamedKey::F9 => Key::F(9),
            NamedKey::F10 => Key::F(10),
            NamedKey::F11 => Key::F(11),
            NamedKey::F12 => Key::F(12),
            _ => return None,
        },
        key @ WKey::Character(_) => {
            let c = first(key)?;
            // Ctrl and a letter are the same two keys on a keyboard whose
            // letters are not Latin ones.
            Key::Char(if mods.ctrl && !c.is_ascii() { ctrl_letter(press).unwrap_or(c) } else { c })
        }
        _ => return None,
    })
}

/// The Latin letter of a key pressed with Ctrl: what the system says it types
/// (the one of the user's other layout), or the letter in its place on a US
/// keyboard.
fn ctrl_letter(press: &Press) -> Option<char> {
    match press.raw.as_deref().map(str::as_bytes) {
        Some(&[b @ 1..=26]) => Some((b - 1 + b'a') as char),
        _ => press.code().and_then(us_key),
    }
}

/// Alt and a number on the keypad, for a character no key types: its number
/// in the BBS's code page (176 is a shade, as it was on a PC), or with a 0
/// before it a Unicode one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AltCode {
    number: Option<u32>,
    unicode: bool,
}

/// What an [`AltCode`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Byte(u8),
    Char(char),
}

impl AltCode {
    /// A key going down with Alt held: true if it is one of the number's,
    /// which then types nothing itself. (By its place, so that it works with
    /// Num Lock off too.)
    pub fn press(&mut self, code: KeyCode) -> bool {
        const PAD: [KeyCode; 10] = [
            KeyCode::Numpad0,
            KeyCode::Numpad1,
            KeyCode::Numpad2,
            KeyCode::Numpad3,
            KeyCode::Numpad4,
            KeyCode::Numpad5,
            KeyCode::Numpad6,
            KeyCode::Numpad7,
            KeyCode::Numpad8,
            KeyCode::Numpad9,
        ];
        let Some(digit) = PAD.iter().position(|&k| k == code) else { return false };
        self.unicode |= self.number.is_none() && digit == 0;
        // (More digits than any character has come to nothing.)
        self.number = Some(self.number.unwrap_or(0).saturating_mul(10).saturating_add(digit as u32));
        true
    }

    /// Alt came up: the character, if a number was typed and there is one.
    pub fn take(&mut self) -> Option<Code> {
        let AltCode { number, unicode } = std::mem::take(self);
        match number? {
            0 => None,
            n if unicode => char::from_u32(n).map(Code::Char),
            n => u8::try_from(n).ok().map(Code::Byte),
        }
    }
}

/// Encode a key for the remote system using ANSI-BBS conventions (or a
/// C64's or Atari's).
pub fn encode(
    key: Key,
    mods: Mods,
    encoding: Encoding,
    codepage: Option<&badterm_core::codepage::CodePage>,
) -> Vec<u8> {
    match encoding {
        Encoding::Petscii | Encoding::C128 => return encode_petscii(key, mods),
        Encoding::Atascii => return encode_atascii(key, mods),
        Encoding::Viewdata => return encode_viewdata(key),
        Encoding::Mode7 => return encode_beeb(key),
        Encoding::Igs => return encode_vt52(key, mods),
        _ => {}
    }
    if let Some(seq) = modified(key, mods) {
        return seq.into_bytes();
    }
    let seq: &[u8] = match key {
        Key::Char(c) => {
            if mods.ctrl {
                return match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => vec![c as u8 - b'a' + 1],
                    '@' | ' ' | '2' => vec![0],
                    '[' | '3' => vec![0x1B],
                    '\\' | '4' => vec![0x1C],
                    ']' | '5' => vec![0x1D],
                    '^' | '6' => vec![0x1E],
                    '_' | '-' | '/' | '7' => vec![0x1F],
                    '?' | '8' => vec![0x7F],
                    _ => vec![],
                };
            }
            let exact = |c: char| match codepage {
                // The BBS's code page, when it shows its screen in one.
                Some(cp) => cp.encode(c),
                None => cp437::to_send(c),
            };
            return match encoding {
                Encoding::Utf8 => c.to_string().into_bytes(),
                // Or the nearest it has.
                _ => exact(c).map(|b| vec![b]).unwrap_or_else(|| {
                    cp437::plain(c).map(|p| p.chars().filter_map(exact).collect()).unwrap_or_default()
                }),
            };
        }
        Key::Enter => b"\r",
        Key::Escape => b"\x1b",
        Key::Backspace => b"\x08",
        Key::Tab if mods.shift => b"\x1b[Z",
        Key::Tab => b"\t",
        Key::Up => b"\x1b[A",
        Key::Down => b"\x1b[B",
        Key::Right => b"\x1b[C",
        Key::Left => b"\x1b[D",
        Key::Home => b"\x1b[H",
        Key::End => b"\x1b[K",
        Key::Insert => b"\x1b[@",
        Key::Delete => b"\x7f",
        Key::PageUp => b"\x1b[V",
        Key::PageDown => b"\x1b[U",
        Key::F(1) => b"\x1bOP",
        Key::F(2) => b"\x1bOQ",
        Key::F(3) => b"\x1bOR",
        Key::F(4) => b"\x1bOS",
        Key::F(5) => b"\x1b[15~",
        Key::F(6) => b"\x1b[17~",
        Key::F(7) => b"\x1b[18~",
        Key::F(8) => b"\x1b[19~",
        Key::F(9) => b"\x1b[20~",
        Key::F(10) => b"\x1b[21~",
        Key::F(11) => b"\x1b[23~",
        Key::F(12) => b"\x1b[24~",
        Key::F(_) => b"",
    };
    seq.to_vec()
}

/// F1 to F12 with Shift, Alt or Ctrl, as SyncTERM sends them, and the cursor
/// keys with Ctrl, as xterm does (an editor on a Unix system moves by words).
fn modified(key: Key, mods: Mods) -> Option<String> {
    let m = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.ctrl);
    let end = match key {
        Key::F(n @ 1..=12) if m > 1 => {
            let n = [11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24][n as usize - 1];
            return Some(format!("\x1b[{n};{m}~"));
        }
        _ if !mods.ctrl => return None,
        Key::Up => 'A',
        Key::Down => 'B',
        Key::Right => 'C',
        Key::Left => 'D',
        Key::Home => 'H',
        Key::End => 'F',
        _ => return None,
    };
    Some(format!("\x1b[1;{m}{end}"))
}

/// Keys on a C64: its cursor keys, DEL, INST, HOME, RUN/STOP (Esc) and F1
/// to F8.
fn encode_petscii(key: Key, mods: Mods) -> Vec<u8> {
    let b: u8 = match key {
        Key::Char(c) if mods.ctrl && c.is_ascii_alphabetic() => c.to_ascii_lowercase() as u8 - b'a' + 1,
        Key::Char(c) => return badterm_core::petscii::encode_char(c).map(|b| vec![b]).unwrap_or_default(),
        Key::Enter => 0x0D,
        Key::Backspace | Key::Delete => 0x14,
        Key::Insert => 0x94,
        Key::Up => 0x91,
        Key::Down => 0x11,
        Key::Left => 0x9D,
        Key::Right => 0x1D,
        Key::Home if mods.shift => 0x93,
        Key::Home => 0x13,
        Key::Escape => 0x03,
        Key::F(n @ 1..=8) => [0x85, 0x89, 0x86, 0x8A, 0x87, 0x8B, 0x88, 0x8C][n as usize - 1],
        _ => return Vec::new(),
    };
    vec![b]
}

/// An Atari ST's keys, as its VT-52 screen sends them.
fn encode_vt52(key: Key, mods: Mods) -> Vec<u8> {
    let seq: &[u8] = match key {
        Key::Char(c) if mods.ctrl && c.is_ascii_alphabetic() => return vec![c.to_ascii_lowercase() as u8 - b'a' + 1],
        Key::Char(c) => return badterm_core::cp437::encode(&c.to_string()),
        Key::Enter => b"\r",
        Key::Backspace => b"\x08",
        Key::Delete => b"\x7f",
        Key::Tab => b"\t",
        Key::Escape => b"\x1b",
        Key::Up => b"\x1bA",
        Key::Down => b"\x1bB",
        Key::Right => b"\x1bC",
        Key::Left => b"\x1bD",
        Key::Home => b"\x1bH",
        _ => return Vec::new(),
    };
    seq.to_vec()
}

/// A BBC Micro's keys: Delete is DEL, and the cursor keys send 0x88 to
/// 0x8B (as with *FX4,1, which BBC terminal programs set).
fn encode_beeb(key: Key) -> Vec<u8> {
    let b = match key {
        Key::Char(c) => return badterm_core::viewdata::beeb_encode_char(c).map(|b| vec![b]).unwrap_or_default(),
        Key::Enter => 0x0D,
        Key::Backspace | Key::Delete => 0x7F,
        Key::Escape => 0x1B,
        Key::Tab => 0x09,
        Key::Left => 0x88,
        Key::Right => 0x89,
        Key::Down => 0x8A,
        Key::Up => 0x8B,
        _ => return Vec::new(),
    };
    vec![b]
}

/// A Prestel keyboard: Enter is its `#` key, which ends what you type;
/// the arrows move the cursor as the screen's controls do.
fn encode_viewdata(key: Key) -> Vec<u8> {
    let b = match key {
        Key::Char(c) => return badterm_core::viewdata::encode_char(c).map(|b| vec![b]).unwrap_or_default(),
        Key::Enter => 0x5F,
        Key::Backspace | Key::Left => 0x08,
        Key::Right => 0x09,
        Key::Down => 0x0A,
        Key::Up => 0x0B,
        _ => return Vec::new(),
    };
    vec![b]
}

/// Keys on an Atari: RETURN is EOL, and its cursor and editing keys.
fn encode_atascii(key: Key, mods: Mods) -> Vec<u8> {
    let b: u8 = match key {
        Key::Char(c) if mods.ctrl && c.is_ascii_alphabetic() => c.to_ascii_lowercase() as u8 - b'a' + 1,
        Key::Char(c) => return badterm_core::atascii::encode_char(c).map(|b| vec![b]).unwrap_or_default(),
        Key::Enter => 0x9B,
        Key::Backspace => 0x7E,
        Key::Delete => 0xFE,
        Key::Insert => 0xFF,
        Key::Up => 0x1C,
        Key::Down => 0x1D,
        Key::Left => 0x1E,
        Key::Right => 0x1F,
        Key::Tab => 0x7F,
        Key::Escape => 0x1B,
        Key::Home if mods.shift => 0x7D,
        _ => return Vec::new(),
    };
    vec![b]
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A key going down: what it is with the modifiers held, what without,
    /// where it is, and what it typed.
    pub fn press(logical: WKey, plain: &str, code: KeyCode, text: Option<&str>) -> Press {
        Press {
            logical,
            plain: WKey::Character(plain.into()),
            physical: PhysicalKey::Code(code),
            location: KeyLocation::Standard,
            text: text.map(str::to_string),
            raw: text.map(str::to_string),
            down: true,
            repeat: false,
        }
    }

    /// A key that types `c`.
    pub fn letter(c: char, code: KeyCode) -> Press {
        let s = c.to_string();
        press(WKey::Character(s.as_str().into()), &s.to_lowercase(), code, Some(&s))
    }

    pub fn named(n: NamedKey, code: KeyCode) -> Press {
        Press { plain: WKey::Named(n), text: None, raw: None, ..press(WKey::Named(n), "", code, None) }
    }

    const NONE: Mods = Mods { ctrl: false, alt: false, shift: false, logo: false };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const SHIFT: Mods = Mods { shift: true, ..NONE };
    const CMD: Mods = Mods { logo: true, ..NONE };
    const ALT_GR: Mods = Mods { ctrl: true, alt: true, ..NONE };

    #[test]
    fn option_types_and_cmd_is_the_hotkey_on_a_mac() {
        assert!(!ALT.hotkey_on(Os::Mac) && CMD.hotkey_on(Os::Mac));
        for os in [Os::Windows, Os::Unix] {
            assert!(ALT.hotkey_on(os) && !CMD.hotkey_on(os));
            // Alt Gr, as Windows has it.
            assert!(!ALT_GR.hotkey_on(os));
        }
        assert_eq!(ALT.hotkey(), !cfg!(target_os = "macos"));
        // A German Mac's @ is Option-L, a British one's # is Option-3.
        assert_eq!(typed_on(Some("@"), Some('l'), ALT, Os::Mac), Some("@"));
        assert_eq!(typed_on(Some("#"), Some('3'), ALT, Os::Mac), Some("#"));
        assert_eq!(typed_on(Some("l"), Some('l'), ALT, Os::Unix), None);
        assert_eq!(typed_on(Some("l"), Some('l'), CMD, Os::Mac), None);
    }

    #[test]
    fn what_a_key_types_is_what_it_typed() {
        // A dead key and Space: the key is Space and the text the accent.
        let dead = press(WKey::Named(NamedKey::Space), " ", KeyCode::Space, Some("'"));
        assert_eq!(typed(&dead, NONE), Some("'"));
        // A dead key and a letter it does not go with, on Windows.
        assert_eq!(typed(&press(WKey::Character("t".into()), "t", KeyCode::KeyT, Some("'t")), NONE), Some("'t"));
        assert_eq!(typed(&letter('A', KeyCode::KeyA), SHIFT), Some("A"));
        // Keys that do something, and keys with Ctrl, type nothing.
        assert_eq!(typed(&press(WKey::Named(NamedKey::Enter), "", KeyCode::Enter, Some("\r")), NONE), None);
        assert_eq!(typed(&letter('a', KeyCode::KeyA), CTRL), None);
        assert_eq!(typed(&named(NamedKey::ArrowUp, KeyCode::ArrowUp), NONE), None);
        // Ctrl and Alt on Windows: the euro sign, but not a plain letter.
        assert_eq!(typed_on(Some("\u{20AC}"), Some('e'), ALT_GR, Os::Windows), Some("\u{20AC}"));
        assert_eq!(typed_on(Some("e"), Some('e'), ALT_GR, Os::Windows), None);
        assert_eq!(typed_on(Some("e"), Some('e'), ALT_GR, Os::Unix), None);
    }

    #[test]
    fn ctrl_letters_on_every_layout() {
        let bytes = |p: &Press| encode(translate(p, CTRL).unwrap(), CTRL, Encoding::Cp437, None);
        assert_eq!(bytes(&letter('c', KeyCode::KeyC)), [3]);
        // A Russian one: the system says what Ctrl makes of it...
        let es = Press { raw: Some("\x03".into()), ..letter('\u{441}', KeyCode::KeyC) };
        assert_eq!(bytes(&es), [3]);
        // ...or does not.
        assert_eq!(bytes(&Press { raw: None, ..es.clone() }), [3]);
        assert_eq!(bytes(&Press { raw: Some("\u{441}".into()), ..es }), [3]);
        // As xterm has them.
        assert_eq!(bytes(&letter('/', KeyCode::Slash)), [0x1F]);
        assert_eq!(bytes(&letter('?', KeyCode::Slash)), [0x7F]);
    }

    #[test]
    fn characters_by_number() {
        use KeyCode::*;
        let code = |keys: &[KeyCode]| {
            let mut a = AltCode::default();
            assert!(keys.iter().all(|&k| a.press(k)), "{keys:?}");
            let c = a.take();
            assert_eq!(a, AltCode::default(), "and it starts again");
            c
        };
        assert_eq!(code(&[Numpad1, Numpad7, Numpad6]), Some(Code::Byte(0xB0)));
        assert_eq!(code(&[Numpad0, Numpad2, Numpad3, Numpad3]), Some(Code::Char('\u{e9}')));
        assert_eq!(code(&[Numpad2, Numpad5, Numpad6]), None);
        assert_eq!(code(&[Numpad0]), None);
        assert_eq!(code(&[Numpad9; 12]), None);
        // The row over the letters has the macros.
        assert!(!AltCode::default().press(Digit1));
        assert_eq!(AltCode::default().take(), None);
    }

    /// cterm.adoc, "Sequences sent by SyncTERM".
    #[test]
    fn function_keys_with_shift_alt_and_ctrl() {
        let sent = |key, mods| String::from_utf8(encode(key, mods, Encoding::Cp437, None)).unwrap();
        for (i, n) in [11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24].into_iter().enumerate() {
            let f = Key::F(i as u8 + 1);
            assert_eq!(sent(f, SHIFT), format!("\x1b[{n};2~"));
            assert_eq!(sent(f, ALT), format!("\x1b[{n};3~"));
            assert_eq!(sent(f, CTRL), format!("\x1b[{n};5~"));
        }
        assert_eq!((sent(Key::F(1), NONE), sent(Key::F(5), NONE)), ("\x1bOP".into(), "\x1b[15~".into()));
        assert_eq!((sent(Key::Left, CTRL), sent(Key::Left, NONE)), ("\x1b[1;5D".into(), "\x1b[D".into()));
        assert_eq!(sent(Key::Left, SHIFT), "\x1b[D");
        assert_eq!(sent(Key::Tab, SHIFT), "\x1b[Z");
    }

    #[test]
    fn a_character_the_bbs_has_not_is_the_nearest_it_has() {
        let sent = |c| encode(Key::Char(c), NONE, Encoding::Cp437, None);
        assert_eq!(sent('\u{e9}'), [0x82]);
        assert_eq!(sent('\u{2019}'), b"'");
        assert_eq!(sent('\u{4e00}'), b"");
        assert_eq!(encode(Key::Char('\u{2019}'), NONE, Encoding::Utf8, None), "\u{2019}".as_bytes());
    }
}
