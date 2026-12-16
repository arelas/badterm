//! The kitty keyboard protocol
//! (<https://sw.kovidgoyal.net/kitty/keyboard-protocol/>): a program on the
//! BBS asks for as much as it wants to know of the keys (`CSI > flags u`),
//! and has the keyboard as it was when it's done (`CSI < u`). With nothing
//! asked for, keys are sent as BBSes expect them and this has no part in it.

/// What can be asked for, a bit each.
pub mod flag {
    /// Keys that are easily mistaken for each other get codes of their own.
    pub const DISAMBIGUATE: u8 = 1;
    /// Keys being repeated and coming up are told, not only going down.
    pub const EVENTS: u8 = 2;
    /// The shifted key, and the key in the same place on a US keyboard.
    pub const ALTERNATES: u8 = 4;
    /// Every key as a code, those that type something and modifiers too.
    pub const ALL_KEYS: u8 = 8;
    /// With that, the text the key types.
    pub const TEXT: u8 = 16;
    /// A number for each key event.
    pub const SERIALS: u8 = 32;
    /// All of them.
    pub const KNOWN: u8 = 63;
}

/// Keys that type nothing, by number: the protocol's table, and for those it
/// writes another way (`CSI A`, `CSI 5 ~`) the numbers before it.
pub mod key {
    pub const ESCAPE: u32 = 57344;
    pub const ENTER: u32 = 57345;
    pub const TAB: u32 = 57346;
    pub const BACKSPACE: u32 = 57347;
    pub const INSERT: u32 = 57348;
    pub const DELETE: u32 = 57349;
    pub const LEFT: u32 = 57350;
    pub const RIGHT: u32 = 57351;
    pub const UP: u32 = 57352;
    pub const DOWN: u32 = 57353;
    pub const PAGE_UP: u32 = 57354;
    pub const PAGE_DOWN: u32 = 57355;
    pub const HOME: u32 = 57356;
    pub const END: u32 = 57357;
    pub const CAPS_LOCK: u32 = 57358;
    pub const SCROLL_LOCK: u32 = 57359;
    pub const NUM_LOCK: u32 = 57360;
    pub const PRINT_SCREEN: u32 = 57361;
    pub const PAUSE: u32 = 57362;
    pub const MENU: u32 = 57363;
    /// F1; F2 to F35 follow it.
    pub const F1: u32 = 57364;
    /// The keypad's 0; 1 to 9 follow it.
    pub const KP_0: u32 = 57399;
    pub const KP_DECIMAL: u32 = 57409;
    pub const KP_DIVIDE: u32 = 57410;
    pub const KP_MULTIPLY: u32 = 57411;
    pub const KP_SUBTRACT: u32 = 57412;
    pub const KP_ADD: u32 = 57413;
    pub const KP_ENTER: u32 = 57414;
    pub const KP_EQUAL: u32 = 57415;
    pub const KP_SEPARATOR: u32 = 57416;
    pub const KP_LEFT: u32 = 57417;
    pub const KP_RIGHT: u32 = 57418;
    pub const KP_UP: u32 = 57419;
    pub const KP_DOWN: u32 = 57420;
    pub const KP_PAGE_UP: u32 = 57421;
    pub const KP_PAGE_DOWN: u32 = 57422;
    pub const KP_HOME: u32 = 57423;
    pub const KP_END: u32 = 57424;
    pub const KP_INSERT: u32 = 57425;
    pub const KP_DELETE: u32 = 57426;
    pub const KP_BEGIN: u32 = 57427;
    pub const LEFT_SHIFT: u32 = 57441;
    pub const LEFT_CONTROL: u32 = 57442;
    pub const LEFT_ALT: u32 = 57443;
    pub const LEFT_SUPER: u32 = 57444;
    pub const RIGHT_SHIFT: u32 = 57447;
    pub const RIGHT_CONTROL: u32 = 57448;
    pub const RIGHT_ALT: u32 = 57449;
    pub const RIGHT_SUPER: u32 = 57450;
    pub const ISO_LEVEL3_SHIFT: u32 = 57453;
    pub(super) const FIRST: u32 = ESCAPE;
    pub(super) const LAST: u32 = 57454;
}

/// Modifiers, a bit each.
pub mod modifier {
    pub const SHIFT: u8 = 1;
    pub const ALT: u8 = 2;
    pub const CTRL: u8 = 4;
    pub const SUPER: u8 = 8;
}

/// What happened to the key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Press,
    Repeat,
    Release,
}

/// A key event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyEvent<'a> {
    /// The character the key types without shift, or one of [`key`]. 0 for
    /// text that came from no one key.
    pub key: u32,
    /// With shift held: the character it types then (or 0).
    pub shifted: u32,
    /// The character of the key in its place on a US keyboard, if that is
    /// another (or 0).
    pub base: u32,
    /// [`modifier`]s held, this key's own effect included.
    pub mods: u8,
    pub kind: Kind,
    /// What it types, without control characters.
    pub text: &'a str,
}

/// What a key event sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Encoded {
    /// What the key has always sent.
    Usual,
    Bytes(Vec<u8>),
    Nothing,
}

/// What the program has asked for, and what was asked before it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    now: u8,
    before: Vec<u8>,
}

/// How many requests are remembered; the oldest goes when there are more.
const DEPTH: usize = 16;

impl Flags {
    pub fn get(&self) -> u8 {
        self.now
    }

    /// `CSI = flags ; mode u`.
    pub fn set(&mut self, flags: u32, mode: u32) {
        let flags = flags as u8 & flag::KNOWN;
        match mode {
            0 | 1 => self.now = flags,
            2 => self.now |= flags,
            3 => self.now &= !flags,
            _ => {}
        }
    }

    /// `CSI > flags u`.
    pub fn push(&mut self, flags: u32) {
        if self.before.len() == DEPTH {
            self.before.remove(0);
        }
        self.before.push(self.now);
        self.now = flags as u8 & flag::KNOWN;
    }

    /// `CSI < count u`. Past the first, nothing is asked for.
    pub fn pop(&mut self, count: u32) {
        for _ in 0..count.min(DEPTH as u32 + 1) {
            self.now = self.before.pop().unwrap_or(0);
        }
    }
}

/// What to send for a key event, with these flags (some: with none there is
/// no protocol). `serial` is the event's number, for [`flag::SERIALS`].
pub fn encode(flags: u8, ev: &KeyEvent, serial: u32) -> Encoded {
    use flag::*;
    let has = |f: u8| flags & f != 0;
    if flags == 0 {
        return if ev.kind == Kind::Release { Encoded::Nothing } else { Encoded::Usual };
    }
    let is_modifier = matches!(ev.key, key::CAPS_LOCK..=key::NUM_LOCK | key::LEFT_SHIFT..=key::LAST);
    if is_modifier && !has(ALL_KEYS) || ev.key == 0 && ev.text.is_empty() {
        return Encoded::Nothing;
    }
    // Text goes as text, unless every key is asked for.
    if !has(ALL_KEYS) && !ev.text.is_empty() && ev.kind != Kind::Release {
        return Encoded::Usual;
    }
    if ev.kind == Kind::Release && !has(EVENTS) {
        return Encoded::Nothing;
    }
    let mut k = ev.key;
    if !has(DISAMBIGUATE | ALL_KEYS) {
        k = off_the_keypad(k);
    }
    let told = Told {
        shifted: if has(ALTERNATES) && ev.mods & modifier::SHIFT != 0 { ev.shifted } else { 0 },
        base: if has(ALTERNATES) { ev.base } else { 0 },
        mods: ev.mods,
        kind: if has(EVENTS) { ev.kind } else { Kind::Press },
        text: if has(TEXT) { ev.text } else { "" },
        serial: has(SERIALS).then_some(serial),
    };
    let coded = |number, last| Encoded::Bytes(told.write(number, last));
    // As before the protocol, but for what was asked: only the form of codes
    // changes with the other flags.
    let plain = !has(DISAMBIGUATE | EVENTS | ALL_KEYS);
    if !(key::FIRST..=key::LAST).contains(&k) {
        let simple = told.kind == Kind::Press && told.shifted == 0 && told.base == 0 && told.text.is_empty();
        if simple && !has(ALL_KEYS) && (ev.mods == 0 || !has(DISAMBIGUATE)) {
            return Encoded::Usual;
        }
        return coded(k, 'u');
    }
    match k {
        // So that a user left with the protocol on can still type a command.
        key::ENTER | key::TAB | key::BACKSPACE if ev.mods == 0 && !has(ALL_KEYS) => {
            return if ev.kind == Kind::Release { Encoded::Nothing } else { Encoded::Usual };
        }
        key::ENTER | key::TAB | key::BACKSPACE | key::ESCAPE if plain => return Encoded::Usual,
        key::F1..=57367 if plain && ev.mods == 0 => return Encoded::Usual,
        key::ESCAPE if ev.mods == 0 && told.kind == Kind::Press && !has(DISAMBIGUATE | ALL_KEYS) => {
            return Encoded::Usual;
        }
        _ => {}
    }
    match k {
        key::ESCAPE => coded(27, 'u'),
        key::ENTER => coded(13, 'u'),
        key::TAB => coded(9, 'u'),
        key::BACKSPACE => coded(127, 'u'),
        key::INSERT => coded(2, '~'),
        key::DELETE => coded(3, '~'),
        key::PAGE_UP => coded(5, '~'),
        key::PAGE_DOWN => coded(6, '~'),
        key::LEFT => coded(1, 'D'),
        key::RIGHT => coded(1, 'C'),
        key::UP => coded(1, 'A'),
        key::DOWN => coded(1, 'B'),
        key::HOME => coded(1, 'H'),
        key::END => coded(1, 'F'),
        key::KP_BEGIN => coded(1, 'E'),
        key::F1..=57375 => match k - key::F1 + 1 {
            // (`CSI R` would read as where the cursor is.)
            3 => coded(13, '~'),
            n @ 1..=4 => coded(1, [' ', 'P', 'Q', ' ', 'S'][n as usize]),
            n @ 5 => coded(n + 10, '~'),
            n @ 6..=10 => coded(n + 11, '~'),
            n => coded(n + 12, '~'),
        },
        k => coded(k, 'u'),
    }
}

/// What a code says besides the key.
struct Told<'a> {
    shifted: u32,
    base: u32,
    mods: u8,
    kind: Kind,
    text: &'a str,
    serial: Option<u32>,
}

impl Told<'_> {
    /// `CSI number:shifted:base ; mods:kind ; text ; serial last`, as far as
    /// there is something to say.
    fn write(&self, number: u32, last: char) -> Vec<u8> {
        let alternates = self.shifted != 0 || self.base != 0;
        let second = self.mods != 0 || self.kind != Kind::Press;
        let text = !self.text.is_empty();
        let mut s = String::from("\x1b[");
        if number != 1 || alternates || second || text || self.serial.is_some() {
            s += &number.to_string();
        }
        if alternates {
            s.push(':');
            if self.shifted != 0 {
                s += &self.shifted.to_string();
            }
            if self.base != 0 {
                s += &format!(":{}", self.base);
            }
        }
        if second || text || self.serial.is_some() {
            s.push(';');
            if second || self.serial.is_some() {
                s += &(self.mods as u32 + 1).to_string();
            }
            match self.kind {
                Kind::Press => {}
                Kind::Repeat => s += ":2",
                Kind::Release => s += ":3",
            }
        }
        if text || self.serial.is_some() {
            s.push(';');
            let codes: Vec<String> = self.text.chars().take(32).map(|c| (c as u32).to_string()).collect();
            s += &codes.join(":");
        }
        if let Some(n) = self.serial {
            s += &format!(";{n}");
        }
        s.push(last);
        s.into_bytes()
    }
}

/// A keypad key as the key it doubles.
fn off_the_keypad(k: u32) -> u32 {
    let c = |c: char| c as u32;
    match k {
        key::KP_0..=57408 => c('0') + k - key::KP_0,
        key::KP_DECIMAL => c('.'),
        key::KP_DIVIDE => c('/'),
        key::KP_MULTIPLY => c('*'),
        key::KP_SUBTRACT => c('-'),
        key::KP_ADD => c('+'),
        key::KP_ENTER => key::ENTER,
        key::KP_EQUAL => c('='),
        key::KP_SEPARATOR => c(','),
        key::KP_LEFT => key::LEFT,
        key::KP_RIGHT => key::RIGHT,
        key::KP_UP => key::UP,
        key::KP_DOWN => key::DOWN,
        key::KP_PAGE_UP => key::PAGE_UP,
        key::KP_PAGE_DOWN => key::PAGE_DOWN,
        key::KP_HOME => key::HOME,
        key::KP_END => key::END,
        key::KP_INSERT => key::INSERT,
        key::KP_DELETE => key::DELETE,
        _ => k,
    }
}

#[cfg(test)]
mod tests {
    use super::{modifier::*, *};

    fn sent(flags: u8, ev: KeyEvent) -> String {
        match encode(flags, &ev, 4711) {
            Encoded::Usual => "usual".into(),
            Encoded::Nothing => String::new(),
            Encoded::Bytes(b) => String::from_utf8(b).unwrap().replace('\x1b', "ESC "),
        }
    }
    fn ch(c: char) -> KeyEvent<'static> {
        KeyEvent { key: c as u32, ..Default::default() }
    }
    fn fk(key: u32) -> KeyEvent<'static> {
        KeyEvent { key, ..Default::default() }
    }
    fn up(ev: KeyEvent) -> KeyEvent {
        KeyEvent { kind: Kind::Release, text: "", ..ev }
    }
    fn again(ev: KeyEvent) -> KeyEvent {
        KeyEvent { kind: Kind::Repeat, ..ev }
    }
    fn with(mods: u8, ev: KeyEvent) -> KeyEvent {
        KeyEvent { mods, ..ev }
    }

    /// What kitty itself sends for the same keys (its own tests, 2026).
    #[test]
    fn keys_are_coded_as_kitty_codes_them() {
        let a = KeyEvent { text: "a", ..ch('a') };
        // Nothing asked for: none of this happens.
        assert_eq!(sent(0, fk(key::UP)), "usual");
        assert_eq!(sent(0, up(fk(key::UP))), "");
        // Disambiguate.
        assert_eq!(sent(1, a), "usual");
        assert_eq!(sent(1, with(CTRL, ch('a'))), "ESC [97;5u");
        assert_eq!(sent(1, with(ALT, ch('['))), "ESC [91;3u");
        assert_eq!(sent(1, with(CTRL | SHIFT, ch('a'))), "ESC [97;6u");
        assert_eq!(sent(1, fk(key::ESCAPE)), "ESC [27u");
        assert_eq!(sent(1, fk(key::ENTER)), "usual");
        assert_eq!(sent(1, with(CTRL, fk(key::ENTER))), "ESC [13;5u");
        assert_eq!(sent(1, fk(key::UP)), "ESC [A");
        assert_eq!(sent(1, up(fk(key::UP))), "");
        assert_eq!(sent(1, with(SHIFT, fk(key::PAGE_UP))), "ESC [5;2~");
        assert_eq!(sent(1, fk(key::KP_0 + 5)), "ESC [57404u");
        assert_eq!(sent(1, fk(key::LEFT_SHIFT)), "");
        // Events.
        assert_eq!(sent(2, a), "usual");
        assert_eq!(sent(2, again(a)), "usual");
        assert_eq!(sent(2, again(ch('a'))), "ESC [97;1:2u");
        assert_eq!(sent(2, up(a)), "ESC [97;1:3u");
        assert_eq!(sent(2, with(SHIFT, up(a))), "ESC [97;2:3u");
        assert_eq!(sent(2, fk(key::LEFT)), "ESC [D");
        assert_eq!(sent(2, again(fk(key::LEFT))), "ESC [1;1:2D");
        assert_eq!(sent(2, up(fk(key::LEFT))), "ESC [1;1:3D");
        assert_eq!(sent(2, up(fk(key::KP_LEFT))), "ESC [1;1:3D");
        for k in [key::ENTER, key::TAB, key::BACKSPACE] {
            assert_eq!((sent(3, fk(k)), sent(3, up(fk(k)))), ("usual".into(), String::new()));
        }
        // Alternate keys.
        assert_eq!(sent(4, KeyEvent { shifted: 65, ..ch('a') }), "usual");
        assert_eq!(sent(4, with(SHIFT, KeyEvent { shifted: 65, ..ch('a') })), "ESC [97:65;2u");
        assert_eq!(sent(4, KeyEvent { base: 65, ..ch('a') }), "ESC [97::65u");
        assert_eq!(sent(4, with(SHIFT, KeyEvent { shifted: 65, base: 98, ..ch('a') })), "ESC [97:65:98;2u");
        // Every key.
        assert_eq!(sent(8, a), "ESC [97u");
        assert_eq!(sent(8, again(a)), "ESC [97u");
        assert_eq!(sent(8, with(CTRL, ch('a'))), "ESC [97;5u");
        assert_eq!(sent(8, fk(key::UP)), "ESC [A");
        assert_eq!(sent(8, fk(key::LEFT_SHIFT)), "ESC [57441u");
        assert_eq!(sent(8, fk(key::ENTER)), "ESC [13u");
        assert_eq!(sent(8, fk(key::TAB)), "ESC [9u");
        assert_eq!(sent(8, fk(key::BACKSPACE)), "ESC [127u");
        assert_eq!(sent(10, up(fk(key::ENTER))), "ESC [13;1:3u");
        assert_eq!(sent(10, again(a)), "ESC [97;1:2u");
        // With their text.
        assert_eq!(sent(24, a), "ESC [97;;97u");
        assert_eq!(sent(24, with(SHIFT, KeyEvent { text: "A", ..ch('a') })), "ESC [97;2;65u");
        assert_eq!(sent(24, with(SHIFT, KeyEvent { text: "AB", ..ch('a') })), "ESC [97;2;65:66u");
        assert_eq!(sent(24, KeyEvent { text: "å", ..Default::default() }), "ESC [0;;229u");
        // Serials.
        assert_eq!(sent(33, a), "usual");
        assert_eq!(sent(33, with(CTRL, ch('a'))), "ESC [97;5;;4711u");
        assert_eq!(sent(33, up(with(CTRL, ch('a')))), "");
        assert_eq!(sent(35, up(with(CTRL, ch('a')))), "ESC [97;5:3;;4711u");
        assert_eq!(sent(33, fk(key::ESCAPE)), "ESC [27;1;;4711u");
        assert_eq!(sent(33, fk(key::UP)), "ESC [1;1;;4711A");
        assert_eq!(sent(33, with(SHIFT, fk(key::PAGE_UP))), "ESC [5;2;;4711~");
        assert_eq!(sent(33, fk(key::F1)), "ESC [1;1;;4711P");
        assert_eq!(sent(33, fk(key::ENTER)), "usual");
        assert_eq!(sent(41, a), "ESC [97;1;;4711u");
        assert_eq!(sent(57, a), "ESC [97;1;97;4711u");
        assert_eq!(sent(61, with(SHIFT, KeyEvent { shifted: 65, text: "A", ..ch('a') })), "ESC [97:65;2;65;4711u");
        assert_eq!(sent(41, fk(key::ENTER)), "ESC [13;1;;4711u");
        assert_eq!(sent(32, fk(key::UP)), "ESC [1;1;;4711A");
        assert_eq!(sent(32, with(CTRL, ch('a'))), "usual");
        assert_eq!(sent(32, fk(key::F1)), "usual");
    }

    #[test]
    fn function_keys_have_the_protocols_numbers() {
        let codes: Vec<String> = (0..13).map(|n| sent(1, fk(key::F1 + n))).collect();
        assert_eq!(
            codes,
            "P Q 13~ S 15~ 17~ 18~ 19~ 20~ 21~ 23~ 24~ 57376u"
                .split(' ')
                .map(|c| format!("ESC [{c}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(sent(1, with(CTRL, fk(key::F1))), "ESC [1;5P");
        assert_eq!(sent(1, with(CTRL, fk(key::F1 + 2))), "ESC [13;5~");
        assert_eq!([sent(1, fk(key::HOME)), sent(1, fk(key::END))], ["ESC [H", "ESC [F"]);
        assert_eq!([sent(1, fk(key::INSERT)), sent(1, fk(key::DELETE))], ["ESC [2~", "ESC [3~"]);
    }

    #[test]
    fn a_program_gives_the_keyboard_back_as_it_was() {
        let mut f = Flags::default();
        f.push(1);
        f.push(11);
        assert_eq!(f.get(), 11);
        f.pop(1);
        assert_eq!(f.get(), 1);
        f.set(8, 2);
        assert_eq!(f.get(), 9);
        f.set(1, 3);
        assert_eq!(f.get(), 8);
        f.set(2, 1);
        assert_eq!(f.get(), 2);
        f.pop(1);
        assert_eq!(f.get(), 0);
        f.pop(5);
        assert_eq!(f.get(), 0);
        // Only what is known is ever claimed, and the memory has an end.
        f.set(255, 1);
        assert_eq!(f.get(), flag::KNOWN);
        for n in 0..100 {
            f.push(n % 4);
        }
        assert!(f.before.len() == DEPTH);
        f.pop(u32::MAX);
        assert_eq!(f, Flags::default());
    }
}
