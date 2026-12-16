//! What key reports call a key: its Linux evdev number, for CTerm's, and its
//! number in the kitty keyboard protocol.

use badterm_core::keyreport::KeyReports;
use badterm_core::kitty::{self, Kind, key, modifier};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key as WKey, KeyCode, KeyLocation, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::input::Mods;

/// A key event as the reports need it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    /// Its evdev number, or 0.
    pub code: u16,
    key: u32,
    shifted: u32,
    base: u32,
    mods: u8,
    kind: Kind,
    text: String,
}

impl Told {
    pub fn new(event: &KeyEvent, mods: Mods, reports: &KeyReports) -> Told {
        let (key, shifted, base) =
            identify(&event.logical_key, &event.key_without_modifiers(), event.physical_key, event.location);
        let kind = match event.state {
            ElementState::Released => Kind::Release,
            ElementState::Pressed if event.repeat => Kind::Repeat,
            ElementState::Pressed => Kind::Press,
        };
        Told {
            code: code_of(event.physical_key),
            key,
            shifted,
            base,
            mods: held(mods, key, kind, reports),
            kind,
            text: if kind == Kind::Release { String::new() } else { typed(event.text.as_deref(), mods, key) },
        }
    }

    pub fn event(&self) -> kitty::KeyEvent<'_> {
        kitty::KeyEvent {
            key: self.key,
            shifted: self.shifted,
            base: self.base,
            mods: self.mods,
            kind: self.kind,
            text: &self.text,
        }
    }

    /// Shift, Ctrl and their like, which type nothing.
    pub fn is_modifier(&self) -> bool {
        matches!(self.key, key::CAPS_LOCK..=key::NUM_LOCK | key::LEFT_SHIFT..=57454)
    }
}

/// The text a key types. With Ctrl, Alt or Super held it types none, but for
/// the characters Alt Gr (Ctrl and Alt, to Windows) and the Mac's Option make.
fn typed(text: Option<&str>, mods: Mods, key: u32) -> String {
    let text: String = text.unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    let composed = || text.chars().next().is_some_and(|c| c as u32 != key && !c.is_ascii_alphanumeric());
    let allowed = match (mods.ctrl, mods.alt, mods.logo) {
        (false, false, false) => true,
        (true, true, false) => cfg!(windows) && composed(),
        (false, true, false) => cfg!(target_os = "macos") && composed(),
        _ => false,
    };
    if allowed { text } else { String::new() }
}

/// The modifiers held, a modifier key's own event counted: its bit is set as
/// it goes down, and as it comes up only if its twin is down still.
fn held(mods: Mods, key: u32, kind: Kind, reports: &KeyReports) -> u8 {
    let mut bits = 0;
    for (on, bit) in [
        (mods.shift, modifier::SHIFT),
        (mods.alt, modifier::ALT),
        (mods.ctrl, modifier::CTRL),
        (mods.logo, modifier::SUPER),
    ] {
        bits |= if on { bit } else { 0 };
    }
    let (bit, twin) = match key {
        key::LEFT_SHIFT => (modifier::SHIFT, 54),
        key::RIGHT_SHIFT => (modifier::SHIFT, 42),
        key::LEFT_CONTROL => (modifier::CTRL, 97),
        key::RIGHT_CONTROL => (modifier::CTRL, 29),
        key::LEFT_ALT => (modifier::ALT, 100),
        key::RIGHT_ALT => (modifier::ALT, 56),
        key::LEFT_SUPER => (modifier::SUPER, 126),
        key::RIGHT_SUPER => (modifier::SUPER, 125),
        _ => return bits,
    };
    if kind != Kind::Release || reports.is_down(twin) { bits | bit } else { bits & !bit }
}

/// A key's number in the kitty protocol, what it types with shift held, and
/// the key in its place on a US keyboard where that is another.
fn identify(logical: &WKey, plain: &WKey, physical: PhysicalKey, location: KeyLocation) -> (u32, u32, u32) {
    let code = match physical {
        PhysicalKey::Code(c) => Some(c),
        _ => None,
    };
    if location == KeyLocation::Numpad
        && let Some(k) = keypad(logical, code)
    {
        return (k, 0, 0);
    }
    if let WKey::Named(n) = logical {
        return (named(*n, location), 0, 0);
    }
    let first = |k: &WKey| match k {
        WKey::Character(s) => s.chars().next(),
        _ => None,
    };
    let Some(key) = first(plain).or_else(|| first(logical)) else { return (0, 0, 0) };
    let key = key.to_lowercase().next().unwrap_or(key);
    let shifted = first(logical).filter(|&c| c != key).map_or(0, |c| c as u32);
    let base = code.and_then(us_key).filter(|&c| c != key).map_or(0, |c| c as u32);
    (key as u32, shifted, base)
}

fn keypad(logical: &WKey, code: Option<KeyCode>) -> Option<u32> {
    if let WKey::Named(n) = logical {
        return Some(match n {
            NamedKey::Enter => key::KP_ENTER,
            NamedKey::ArrowLeft => key::KP_LEFT,
            NamedKey::ArrowRight => key::KP_RIGHT,
            NamedKey::ArrowUp => key::KP_UP,
            NamedKey::ArrowDown => key::KP_DOWN,
            NamedKey::PageUp => key::KP_PAGE_UP,
            NamedKey::PageDown => key::KP_PAGE_DOWN,
            NamedKey::Home => key::KP_HOME,
            NamedKey::End => key::KP_END,
            NamedKey::Insert => key::KP_INSERT,
            NamedKey::Delete => key::KP_DELETE,
            NamedKey::Clear => key::KP_BEGIN,
            _ => return None,
        });
    }
    Some(match code? {
        KeyCode::Numpad0 => key::KP_0,
        KeyCode::Numpad1 => key::KP_0 + 1,
        KeyCode::Numpad2 => key::KP_0 + 2,
        KeyCode::Numpad3 => key::KP_0 + 3,
        KeyCode::Numpad4 => key::KP_0 + 4,
        KeyCode::Numpad5 => key::KP_0 + 5,
        KeyCode::Numpad6 => key::KP_0 + 6,
        KeyCode::Numpad7 => key::KP_0 + 7,
        KeyCode::Numpad8 => key::KP_0 + 8,
        KeyCode::Numpad9 => key::KP_0 + 9,
        KeyCode::NumpadDecimal => key::KP_DECIMAL,
        KeyCode::NumpadDivide => key::KP_DIVIDE,
        KeyCode::NumpadMultiply => key::KP_MULTIPLY,
        KeyCode::NumpadSubtract => key::KP_SUBTRACT,
        KeyCode::NumpadAdd => key::KP_ADD,
        KeyCode::NumpadEqual => key::KP_EQUAL,
        KeyCode::NumpadComma => key::KP_SEPARATOR,
        _ => return None,
    })
}

fn named(n: NamedKey, location: KeyLocation) -> u32 {
    let right = location == KeyLocation::Right;
    let side = |l: u32, r: u32| if right { r } else { l };
    match n {
        NamedKey::Space => ' ' as u32,
        NamedKey::Escape => key::ESCAPE,
        NamedKey::Enter => key::ENTER,
        NamedKey::Tab => key::TAB,
        NamedKey::Backspace => key::BACKSPACE,
        NamedKey::Insert => key::INSERT,
        NamedKey::Delete => key::DELETE,
        NamedKey::ArrowLeft => key::LEFT,
        NamedKey::ArrowRight => key::RIGHT,
        NamedKey::ArrowUp => key::UP,
        NamedKey::ArrowDown => key::DOWN,
        NamedKey::PageUp => key::PAGE_UP,
        NamedKey::PageDown => key::PAGE_DOWN,
        NamedKey::Home => key::HOME,
        NamedKey::End => key::END,
        NamedKey::CapsLock => key::CAPS_LOCK,
        NamedKey::ScrollLock => key::SCROLL_LOCK,
        NamedKey::NumLock => key::NUM_LOCK,
        NamedKey::PrintScreen => key::PRINT_SCREEN,
        NamedKey::Pause => key::PAUSE,
        NamedKey::ContextMenu => key::MENU,
        NamedKey::Shift => side(key::LEFT_SHIFT, key::RIGHT_SHIFT),
        NamedKey::Control => side(key::LEFT_CONTROL, key::RIGHT_CONTROL),
        NamedKey::Alt => side(key::LEFT_ALT, key::RIGHT_ALT),
        NamedKey::Super => side(key::LEFT_SUPER, key::RIGHT_SUPER),
        NamedKey::AltGraph => key::ISO_LEVEL3_SHIFT,
        NamedKey::MediaPlay => 57428,
        NamedKey::MediaPause => 57429,
        NamedKey::MediaPlayPause => 57430,
        NamedKey::MediaStop => 57432,
        NamedKey::MediaFastForward => 57433,
        NamedKey::MediaRewind => 57434,
        NamedKey::MediaTrackNext => 57435,
        NamedKey::MediaTrackPrevious => 57436,
        NamedKey::MediaRecord => 57437,
        NamedKey::AudioVolumeDown => 57438,
        NamedKey::AudioVolumeUp => 57439,
        NamedKey::AudioVolumeMute => 57440,
        _ => {
            const F: [NamedKey; 35] = [
                NamedKey::F1,
                NamedKey::F2,
                NamedKey::F3,
                NamedKey::F4,
                NamedKey::F5,
                NamedKey::F6,
                NamedKey::F7,
                NamedKey::F8,
                NamedKey::F9,
                NamedKey::F10,
                NamedKey::F11,
                NamedKey::F12,
                NamedKey::F13,
                NamedKey::F14,
                NamedKey::F15,
                NamedKey::F16,
                NamedKey::F17,
                NamedKey::F18,
                NamedKey::F19,
                NamedKey::F20,
                NamedKey::F21,
                NamedKey::F22,
                NamedKey::F23,
                NamedKey::F24,
                NamedKey::F25,
                NamedKey::F26,
                NamedKey::F27,
                NamedKey::F28,
                NamedKey::F29,
                NamedKey::F30,
                NamedKey::F31,
                NamedKey::F32,
                NamedKey::F33,
                NamedKey::F34,
                NamedKey::F35,
            ];
            F.iter().position(|f| *f == n).map_or(0, |i| key::F1 + i as u32)
        }
    }
}

/// Each key: its evdev number (linux/input-event-codes.h), and the
/// character it types on a US keyboard.
const KEYS: &[(KeyCode, u16, char)] = &[
    (KeyCode::Escape, 1, '\0'),
    (KeyCode::Digit1, 2, '1'),
    (KeyCode::Digit2, 3, '2'),
    (KeyCode::Digit3, 4, '3'),
    (KeyCode::Digit4, 5, '4'),
    (KeyCode::Digit5, 6, '5'),
    (KeyCode::Digit6, 7, '6'),
    (KeyCode::Digit7, 8, '7'),
    (KeyCode::Digit8, 9, '8'),
    (KeyCode::Digit9, 10, '9'),
    (KeyCode::Digit0, 11, '0'),
    (KeyCode::Minus, 12, '-'),
    (KeyCode::Equal, 13, '='),
    (KeyCode::Backspace, 14, '\0'),
    (KeyCode::Tab, 15, '\0'),
    (KeyCode::KeyQ, 16, 'q'),
    (KeyCode::KeyW, 17, 'w'),
    (KeyCode::KeyE, 18, 'e'),
    (KeyCode::KeyR, 19, 'r'),
    (KeyCode::KeyT, 20, 't'),
    (KeyCode::KeyY, 21, 'y'),
    (KeyCode::KeyU, 22, 'u'),
    (KeyCode::KeyI, 23, 'i'),
    (KeyCode::KeyO, 24, 'o'),
    (KeyCode::KeyP, 25, 'p'),
    (KeyCode::BracketLeft, 26, '['),
    (KeyCode::BracketRight, 27, ']'),
    (KeyCode::Enter, 28, '\0'),
    (KeyCode::ControlLeft, 29, '\0'),
    (KeyCode::KeyA, 30, 'a'),
    (KeyCode::KeyS, 31, 's'),
    (KeyCode::KeyD, 32, 'd'),
    (KeyCode::KeyF, 33, 'f'),
    (KeyCode::KeyG, 34, 'g'),
    (KeyCode::KeyH, 35, 'h'),
    (KeyCode::KeyJ, 36, 'j'),
    (KeyCode::KeyK, 37, 'k'),
    (KeyCode::KeyL, 38, 'l'),
    (KeyCode::Semicolon, 39, ';'),
    (KeyCode::Quote, 40, '\''),
    (KeyCode::Backquote, 41, '`'),
    (KeyCode::ShiftLeft, 42, '\0'),
    (KeyCode::Backslash, 43, '\\'),
    (KeyCode::KeyZ, 44, 'z'),
    (KeyCode::KeyX, 45, 'x'),
    (KeyCode::KeyC, 46, 'c'),
    (KeyCode::KeyV, 47, 'v'),
    (KeyCode::KeyB, 48, 'b'),
    (KeyCode::KeyN, 49, 'n'),
    (KeyCode::KeyM, 50, 'm'),
    (KeyCode::Comma, 51, ','),
    (KeyCode::Period, 52, '.'),
    (KeyCode::Slash, 53, '/'),
    (KeyCode::ShiftRight, 54, '\0'),
    (KeyCode::NumpadMultiply, 55, '\0'),
    (KeyCode::AltLeft, 56, '\0'),
    (KeyCode::Space, 57, ' '),
    (KeyCode::CapsLock, 58, '\0'),
    (KeyCode::F1, 59, '\0'),
    (KeyCode::F2, 60, '\0'),
    (KeyCode::F3, 61, '\0'),
    (KeyCode::F4, 62, '\0'),
    (KeyCode::F5, 63, '\0'),
    (KeyCode::F6, 64, '\0'),
    (KeyCode::F7, 65, '\0'),
    (KeyCode::F8, 66, '\0'),
    (KeyCode::F9, 67, '\0'),
    (KeyCode::F10, 68, '\0'),
    (KeyCode::NumLock, 69, '\0'),
    (KeyCode::ScrollLock, 70, '\0'),
    (KeyCode::Numpad7, 71, '\0'),
    (KeyCode::Numpad8, 72, '\0'),
    (KeyCode::Numpad9, 73, '\0'),
    (KeyCode::NumpadSubtract, 74, '\0'),
    (KeyCode::Numpad4, 75, '\0'),
    (KeyCode::Numpad5, 76, '\0'),
    (KeyCode::Numpad6, 77, '\0'),
    (KeyCode::NumpadAdd, 78, '\0'),
    (KeyCode::Numpad1, 79, '\0'),
    (KeyCode::Numpad2, 80, '\0'),
    (KeyCode::Numpad3, 81, '\0'),
    (KeyCode::Numpad0, 82, '\0'),
    (KeyCode::NumpadDecimal, 83, '\0'),
    (KeyCode::IntlBackslash, 86, '\0'),
    (KeyCode::F11, 87, '\0'),
    (KeyCode::F12, 88, '\0'),
    (KeyCode::NumpadEnter, 96, '\0'),
    (KeyCode::ControlRight, 97, '\0'),
    (KeyCode::NumpadDivide, 98, '\0'),
    (KeyCode::PrintScreen, 99, '\0'),
    (KeyCode::AltRight, 100, '\0'),
    (KeyCode::Home, 102, '\0'),
    (KeyCode::ArrowUp, 103, '\0'),
    (KeyCode::PageUp, 104, '\0'),
    (KeyCode::ArrowLeft, 105, '\0'),
    (KeyCode::ArrowRight, 106, '\0'),
    (KeyCode::End, 107, '\0'),
    (KeyCode::ArrowDown, 108, '\0'),
    (KeyCode::PageDown, 109, '\0'),
    (KeyCode::Insert, 110, '\0'),
    (KeyCode::Delete, 111, '\0'),
    (KeyCode::NumpadEqual, 117, '\0'),
    (KeyCode::Pause, 119, '\0'),
    (KeyCode::NumpadComma, 121, '\0'),
    (KeyCode::SuperLeft, 125, '\0'),
    (KeyCode::SuperRight, 126, '\0'),
    (KeyCode::ContextMenu, 127, '\0'),
];

fn code_of(physical: PhysicalKey) -> u16 {
    let PhysicalKey::Code(code) = physical else { return 0 };
    KEYS.iter().find(|k| k.0 == code).map_or(0, |k| k.1)
}

fn us_key(code: KeyCode) -> Option<char> {
    KEYS.iter().find(|k| k.0 == code).map(|k| k.2).filter(|&c| c != '\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(s: &str) -> WKey {
        WKey::Character(s.into())
    }
    fn at(code: KeyCode) -> PhysicalKey {
        PhysicalKey::Code(code)
    }

    #[test]
    fn keys_are_named_by_what_they_type_without_shift() {
        let std = KeyLocation::Standard;
        assert_eq!(identify(&ch("a"), &ch("a"), at(KeyCode::KeyA), std), (97, 0, 0));
        assert_eq!(identify(&ch("A"), &ch("a"), at(KeyCode::KeyA), std), (97, 65, 0));
        assert_eq!(identify(&ch("!"), &ch("1"), at(KeyCode::Digit1), std), (49, 33, 0));
        // A French keyboard's A is where Q is on a US one; a Russian one's С where C is.
        assert_eq!(identify(&ch("a"), &ch("a"), at(KeyCode::KeyQ), std), (97, 0, 'q' as u32));
        assert_eq!(identify(&ch("с"), &ch("с"), at(KeyCode::KeyC), std), ('с' as u32, 0, 'c' as u32));
        let named = |n| WKey::Named(n);
        assert_eq!(identify(&named(NamedKey::Space), &ch(" "), at(KeyCode::Space), std), (32, 0, 0));
        assert_eq!(
            identify(&named(NamedKey::ArrowUp), &named(NamedKey::ArrowUp), at(KeyCode::ArrowUp), std).0,
            key::UP
        );
        assert_eq!(identify(&named(NamedKey::F12), &named(NamedKey::F12), at(KeyCode::F12), std).0, key::F1 + 11);
        let shift = named(NamedKey::Shift);
        assert_eq!(identify(&shift, &shift, at(KeyCode::ShiftRight), KeyLocation::Right).0, key::RIGHT_SHIFT);
        // The keypad's keys are their own.
        let pad = KeyLocation::Numpad;
        assert_eq!(identify(&ch("4"), &ch("4"), at(KeyCode::Numpad4), pad).0, key::KP_0 + 4);
        let left = named(NamedKey::ArrowLeft);
        assert_eq!(identify(&left, &left, at(KeyCode::Numpad4), pad).0, key::KP_LEFT);
        assert_eq!(identify(&ch("-"), &ch("-"), at(KeyCode::NumpadSubtract), pad).0, key::KP_SUBTRACT);
    }

    #[test]
    fn every_key_has_one_evdev_number() {
        assert_eq!(code_of(at(KeyCode::ArrowUp)), 103);
        assert_eq!(code_of(at(KeyCode::ArrowLeft)), 105);
        assert_eq!(code_of(at(KeyCode::ArrowRight)), 106);
        assert_eq!(code_of(at(KeyCode::ArrowDown)), 108);
        assert_eq!(code_of(at(KeyCode::Space)), 57);
        assert_eq!(code_of(at(KeyCode::Fn)), 0);
        let mut codes: Vec<u16> = KEYS.iter().map(|k| k.1).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), KEYS.len());
    }

    #[test]
    fn a_modifiers_own_event_counts_it() {
        let mut reports = KeyReports::default();
        let none = Mods::default();
        let shift = Mods { shift: true, ..none };
        // Going down, before the window system has said so; coming up, after.
        assert_eq!(held(none, key::LEFT_SHIFT, Kind::Press, &reports), modifier::SHIFT);
        assert_eq!(held(shift, key::LEFT_SHIFT, Kind::Release, &reports), 0);
        // With the other shift down still, shift is held.
        reports.press(54, &kitty::KeyEvent { key: key::RIGHT_SHIFT, ..Default::default() });
        assert_eq!(held(shift, key::LEFT_SHIFT, Kind::Release, &reports), modifier::SHIFT);
        assert_eq!(held(shift, key::UP, Kind::Press, &reports), modifier::SHIFT);
    }

    #[test]
    fn a_key_with_ctrl_types_nothing() {
        let none = Mods::default();
        assert_eq!(typed(Some("a"), none, 97), "a");
        assert_eq!(typed(Some("a"), Mods { ctrl: true, ..none }, 97), "");
        assert_eq!(typed(Some("a"), Mods { alt: true, ..none }, 97), "");
        assert_eq!(typed(Some("\r"), none, key::ENTER), "");
        assert_eq!(typed(None, none, key::UP), "");
    }
}
