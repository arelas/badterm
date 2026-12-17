//! Key reports, so a game can tell a held key from a tapped one. Off until
//! the BBS asks, and off again when it says so. It can ask in two ways:
//!
//! - the kitty keyboard protocol ([`crate::kitty`]), which many terminals
//!   have;
//! - CTerm's, in its development version: after `CSI = 1 h` each key going
//!   down is told as `CSI = Pk K` and each key coming up as `CSI = Pk k`,
//!   with the key's Linux evdev number (103 is the up arrow). A held key is
//!   one report down and one up, however the keyboard repeats it. What a key
//!   types is still sent, repeats and all, unless the BBS asks for that to
//!   stop (`CSI = 2 h`).

use crate::kitty::{self, Encoded, KeyEvent, Kind};

/// The reports the BBS has asked for, and the keys that are down.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyReports {
    /// The front end can tell when a key comes up. Until it says so, the BBS
    /// is told there are no key reports and can't turn them on.
    pub available: bool,
    on: bool,
    quiet: bool,
    /// The keys that are down: each one's evdev number and its kitty one.
    down: Vec<(u16, u32)>,
    /// What has been asked for of the kitty keyboard protocol.
    kitty: kitty::Flags,
    serial: u32,
    /// DoorWay mode (`CSI = 255 h`, BANSI's): the PC's own keys go as NUL
    /// and their scan code, and a NUL from the BBS puts the next byte on the
    /// screen as it is, control or not.
    doorway: bool,
}

impl KeyReports {
    /// Whether the BBS wants to hear of keys going down and coming up.
    pub fn on(&self) -> bool {
        self.on
    }

    /// Whether what the keys type is held back. Only while the reports are
    /// on: a BBS can't leave the user with a keyboard that does nothing.
    pub fn quiet(&self) -> bool {
        self.on && self.quiet
    }

    /// Set or reset a CTerm mode (`CSI = Ps h` and `l`), if it's one of
    /// these. Turned on, what comes back says which keys are down already.
    pub fn set(&mut self, mode: u32, on: bool) -> Option<Vec<u8>> {
        match mode {
            1 => {
                let begins = on && self.available && !self.on;
                self.on = on && self.available;
                Some(if begins { report(&self.down, b'K') } else { Vec::new() })
            }
            2 => {
                self.quiet = on && self.available;
                Some(Vec::new())
            }
            255 => {
                self.doorway = on;
                Some(Vec::new())
            }
            _ => None,
        }
    }

    /// Whether DoorWay mode is on.
    pub fn doorway(&self) -> bool {
        self.doorway
    }

    /// A mode's state, as DECRQM words it: 1 set, 2 reset, 0 not known here.
    pub fn state(&self, mode: u32) -> u8 {
        match mode {
            1 | 2 if !self.available => 0,
            1 => 2 - u8::from(self.on),
            2 => 2 - u8::from(self.quiet),
            255 => 2 - u8::from(self.doorway),
            _ => 0,
        }
    }

    /// Everything off (a reset). The keys that are down stay known.
    pub fn reset(&mut self) {
        (self.on, self.quiet, self.kitty, self.doorway) = (false, false, Default::default(), false);
    }

    /// The kitty protocol's requests: `CSI ? u`, `CSI = flags ; mode u`,
    /// `CSI > flags u` and `CSI < count u`, by that first character. What
    /// comes back is the answer to the first. A front end without key
    /// reports has none, which is how a program finds it isn't there.
    pub fn kitty_request(&mut self, which: u8, params: &[u32]) -> Vec<u8> {
        if !self.available {
            return Vec::new();
        }
        let first = params.first().copied();
        match which {
            b'?' => return format!("\x1b[?{}u", self.kitty.get()).into_bytes(),
            b'=' => self.kitty.set(first.unwrap_or(0), params.get(1).copied().unwrap_or(1)),
            b'>' => self.kitty.push(first.unwrap_or(0)),
            b'<' => self.kitty.pop(first.unwrap_or(1)),
            _ => {}
        }
        Vec::new()
    }

    /// What has been asked for of the kitty protocol (0: nothing).
    pub fn kitty(&self) -> u8 {
        self.kitty.get()
    }

    fn kitty_code(&mut self, ev: &KeyEvent) -> Encoded {
        self.serial = self.serial % (i32::MAX as u32) + 1;
        kitty::encode(self.kitty.get(), ev, self.serial)
    }

    /// Where a key is among those that are down. One without an evdev number
    /// (0) is known by its kitty one.
    fn find(&self, code: u16, key: u32) -> Option<usize> {
        self.down.iter().position(|k| k.0 == code && (code != 0 || k.1 == key))
    }

    /// A key went down, or is being repeated: what to send for it. `code` is
    /// its evdev number, or 0. With [`Encoded::Usual`], what the key types goes out
    /// after the bytes beside it.
    pub fn press(&mut self, code: u16, ev: &KeyEvent) -> (Vec<u8>, Encoded) {
        let held = self.find(code, ev.key).is_some();
        if !held {
            self.down.push((code, ev.key));
        }
        let told = if self.on && !held { report(&[(code, 0)], b'K') } else { Vec::new() };
        match self.kitty_code(ev) {
            Encoded::Usual if self.quiet() => (told, Encoded::Nothing),
            encoded => (told, encoded),
        }
    }

    /// A key came up: what to send. Nothing for one this call never had.
    pub fn release(&mut self, code: u16, ev: &KeyEvent) -> Vec<u8> {
        let Some(i) = self.find(code, ev.key) else { return Vec::new() };
        self.down.remove(i);
        let mut out = if self.on { report(&[(code, 0)], b'k') } else { Vec::new() };
        if let Encoded::Bytes(b) = self.kitty_code(&KeyEvent { kind: Kind::Release, text: "", ..*ev }) {
            out.extend(b);
        }
        out
    }

    /// The window lost the keyboard, so no key coming up will be seen: they
    /// are all up now.
    pub fn release_all(&mut self) -> Vec<u8> {
        let down = std::mem::take(&mut self.down);
        let mut out = if self.on { report(&down, b'k') } else { Vec::new() };
        for (_, key) in down {
            if let Encoded::Bytes(b) = self.kitty_code(&KeyEvent { key, kind: Kind::Release, ..Default::default() }) {
                out.extend(b);
            }
        }
        out
    }

    /// Whether a key is down, by its evdev number.
    pub fn is_down(&self, code: u16) -> bool {
        self.down.iter().any(|k| k.0 == code)
    }
}

fn report(keys: &[(u16, u32)], last: u8) -> Vec<u8> {
    let list: Vec<String> = keys.iter().filter(|k| k.0 != 0).map(|k| k.0.to_string()).collect();
    if list.is_empty() {
        return Vec::new();
    }
    format!("\x1b[={}{}", list.join(";"), last as char).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitty::key;

    fn able() -> KeyReports {
        KeyReports { available: true, ..Default::default() }
    }
    /// The evdev numbers of a few keys, and their events.
    fn event(code: u16) -> KeyEvent<'static> {
        let (key, text) = match code {
            103 => (key::UP, ""),
            105 => (key::LEFT, ""),
            28 => (key::ENTER, ""),
            30 => ('a' as u32, "a"),
            _ => (' ' as u32, " "),
        };
        KeyEvent { key, text, ..Default::default() }
    }
    impl KeyReports {
        fn p(&mut self, code: u16) -> (Vec<u8>, Encoded) {
            self.press(code, &event(code))
        }
        fn r(&mut self, code: u16) -> Vec<u8> {
            self.release(code, &event(code))
        }
    }

    #[test]
    fn a_held_key_is_one_report_down_and_one_up() {
        let mut k = able();
        assert_eq!(k.set(1, true), Some(vec![]));
        assert_eq!(k.p(103), (b"\x1b[=103K".to_vec(), Encoded::Usual));
        for _ in 0..30 {
            assert_eq!(k.p(103), (vec![], Encoded::Usual), "a repeat is no press, but still types");
        }
        assert_eq!(k.p(57).0, b"\x1b[=57K");
        assert_eq!(k.r(103), b"\x1b[=103k");
        assert!(k.r(103).is_empty());
        assert_eq!(k.r(57), b"\x1b[=57k");
    }

    #[test]
    fn nothing_is_reported_until_asked_and_after_it_is_turned_off() {
        let mut k = able();
        assert_eq!(k.p(103), (vec![], Encoded::Usual));
        assert!(k.r(103).is_empty());
        k.set(1, true);
        assert!(!k.p(103).0.is_empty());
        k.set(1, false);
        assert!(!k.on() && k.r(103).is_empty());
    }

    #[test]
    fn turned_on_it_tells_what_is_down_already() {
        let mut k = able();
        k.p(28);
        k.p(105);
        assert_eq!(k.set(1, true), Some(b"\x1b[=28;105K".to_vec()));
        assert_eq!(k.set(1, true), Some(vec![]), "asked twice, told once");
        assert_eq!(k.r(28), b"\x1b[=28k");
    }

    #[test]
    fn losing_the_keyboard_lets_every_key_up() {
        let mut k = able();
        k.set(1, true);
        k.p(105);
        k.p(57);
        assert_eq!(k.release_all(), b"\x1b[=105;57k");
        assert!(k.release_all().is_empty() && k.r(105).is_empty());
        assert_eq!(k.p(105).0, b"\x1b[=105K", "and it can go down again");
        // And in kitty's words.
        let mut k = able();
        k.kitty_request(b'>', &[11]);
        k.p(105);
        k.p(30);
        assert_eq!(k.release_all(), b"\x1b[1;1:3D\x1b[97;1:3u");
        assert!(k.release_all().is_empty());
    }

    #[test]
    fn typing_is_only_held_back_while_the_reports_are_on() {
        let mut k = able();
        k.set(2, true);
        assert!(!k.quiet());
        k.set(1, true);
        assert_eq!(k.p(30), (b"\x1b[=30K".to_vec(), Encoded::Nothing));
        k.set(1, false);
        assert!(!k.quiet());
        k.set(1, true);
        k.kitty_request(b'>', &[1]);
        k.reset();
        assert!(!k.on() && !k.quiet() && k.state(1) == 2 && k.state(2) == 2 && k.kitty() == 0);
    }

    #[test]
    fn a_game_asks_in_kittys_words() {
        let mut k = able();
        assert_eq!(k.kitty_request(b'?', &[]), b"\x1b[?0u");
        k.kitty_request(b'>', &[11]);
        assert_eq!(k.kitty_request(b'?', &[]), b"\x1b[?11u");
        assert_eq!(k.p(105), (vec![], Encoded::Bytes(b"\x1b[D".to_vec())));
        let held = KeyEvent { kind: Kind::Repeat, ..event(105) };
        assert_eq!(k.press(105, &held), (vec![], Encoded::Bytes(b"\x1b[1;1:2D".to_vec())));
        assert_eq!(k.r(105), b"\x1b[1;1:3D");
        k.kitty_request(b'<', &[]);
        assert_eq!(k.kitty_request(b'?', &[]), b"\x1b[?0u");
        assert_eq!(k.p(105), (vec![], Encoded::Usual), "and the keys are as they were");
    }

    #[test]
    fn a_front_end_that_cannot_see_a_key_come_up_says_so() {
        let mut k = KeyReports::default();
        k.set(1, true);
        k.set(2, true);
        assert!(k.kitty_request(b'?', &[]).is_empty() && k.kitty_request(b'>', &[31]).is_empty());
        assert!(!k.on() && !k.quiet() && k.kitty() == 0);
        assert_eq!(k.p(103), (vec![], Encoded::Usual));
        assert_eq!((k.state(1), k.state(2)), (0, 0));
        assert_eq!(k.set(4, true), None);
    }
}
