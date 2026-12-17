//! Mouse reports for the BBS, as xterm (and CTerm, after it) sends them
//! once the BBS asks: X10's presses (`CSI ? 9 h`), presses and releases
//! (1000), with drags (1002) or every movement (1003), in the old
//! `CSI M b x y` form or, with 1006, `CSI < b ; x ; y M`/`m` (1016: the
//! same, in pixels).

/// What the mouse did. Buttons are 0 (left), 1 (middle) and 2 (right).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEvent {
    Press(u8),
    Release(u8),
    /// It moved, with this button held (or none).
    Move(Option<u8>),
    /// The wheel: up or down.
    Wheel(bool),
}

/// Keys held with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseMods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

/// What the BBS wants to hear of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tracking {
    #[default]
    Off,
    /// 9: presses, as X10 had them.
    X10,
    /// 1000: presses and releases.
    Normal,
    /// 1002: and movement with a button held.
    Drag,
    /// 1003: and all movement.
    Any,
}

/// How it is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Form {
    #[default]
    Old,
    /// 1006: in digits.
    Sgr,
    /// 1016: in digits, the place in pixels.
    Pixels,
}

/// The reporting the BBS has asked for. It is in one tracking mode and one
/// form at a time, as in xterm and SyncTERM: asking for another replaces the
/// one before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseModes {
    tracking: Tracking,
    form: Form,
}

impl MouseModes {
    /// Whether the BBS wants the mouse at all.
    pub fn tracking(&self) -> bool {
        self.tracking != Tracking::Off
    }

    /// Whether it wants places in pixels.
    pub fn pixels(&self) -> bool {
        self.form == Form::Pixels
    }

    /// Set or reset a DEC private mode, if it's one of these. Resetting one
    /// that is not on changes nothing.
    pub fn set(&mut self, mode: u32, on: bool) -> bool {
        fn put<T: Default + PartialEq>(now: &mut T, which: T, on: bool) {
            if on {
                *now = which;
            } else if *now == which {
                *now = T::default();
            }
        }
        match mode {
            9 => put(&mut self.tracking, Tracking::X10, on),
            1000 => put(&mut self.tracking, Tracking::Normal, on),
            1002 => put(&mut self.tracking, Tracking::Drag, on),
            1003 => put(&mut self.tracking, Tracking::Any, on),
            1006 => put(&mut self.form, Form::Sgr, on),
            1016 => put(&mut self.form, Form::Pixels, on),
            _ => return false,
        }
        true
    }

    /// Whether a mode is set; None for one that isn't the mouse's.
    pub fn state(&self, mode: u32) -> Option<bool> {
        Some(match mode {
            9 => self.tracking == Tracking::X10,
            1000 => self.tracking == Tracking::Normal,
            1002 => self.tracking == Tracking::Drag,
            1003 => self.tracking == Tracking::Any,
            1006 => self.form == Form::Sgr,
            1016 => self.form == Form::Pixels,
            _ => return None,
        })
    }

    /// The modes that are set, for CTerm's mode report.
    pub fn set_modes(&self) -> Vec<u32> {
        [9, 1000, 1002, 1003, 1006, 1016].into_iter().filter(|&m| self.state(m) == Some(true)).collect()
    }

    /// The report for an event at a cell (0-based) and pixel (0-based,
    /// on the terminal's own pixel grid), if one is due.
    pub fn report(
        &self,
        event: MouseEvent,
        cell: (usize, usize),
        pixel: (usize, usize),
        mods: MouseMods,
    ) -> Option<Vec<u8>> {
        let (x10, digits) = (self.tracking == Tracking::X10, self.form != Form::Old);
        let (code, release) = match (event, self.tracking) {
            (_, Tracking::Off) => return None,
            (MouseEvent::Press(b), _) => (b.min(2) as u32, false),
            (MouseEvent::Release(_) | MouseEvent::Wheel(_), Tracking::X10) => return None,
            (MouseEvent::Release(b), _) => (if digits { b.min(2) as u32 } else { 3 }, true),
            (MouseEvent::Move(Some(b)), Tracking::Drag | Tracking::Any) => (32 + b.min(2) as u32, false),
            (MouseEvent::Move(None), Tracking::Any) => (35, false),
            (MouseEvent::Move(_), _) => return None,
            (MouseEvent::Wheel(up), _) => (if up { 64 } else { 65 }, false),
        };
        // X10's reports carry no keys.
        let keys =
            if x10 { 0 } else { ((mods.shift as u32) * 4) | ((mods.alt as u32) * 8) | ((mods.ctrl as u32) * 16) };
        let b = code | keys;
        if digits {
            let (x, y) = if self.pixels() { pixel } else { cell };
            let end = if release { 'm' } else { 'M' };
            return Some(format!("\x1b[<{b};{};{}{end}", x + 1, y + 1).into_bytes());
        }
        // The old form: a byte each, so positions past 222 can't be sent.
        let (x, y) = (cell.0 + 33, cell.1 + 33);
        (x <= 255 && y <= 255).then(|| vec![0x1B, b'[', b'M', (32 + b) as u8, x as u8, y as u8])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes(list: &[u32]) -> MouseModes {
        let mut m = MouseModes::default();
        for &n in list {
            m.set(n, true);
        }
        m
    }

    #[test]
    fn reports() {
        let none = MouseMods::default();
        let at = (4, 2);
        let px = (37, 21);
        // Nothing asked for, nothing sent.
        assert_eq!(MouseModes::default().report(MouseEvent::Press(0), at, px, none), None);
        // X10: presses only, the old form.
        let x10 = modes(&[9]);
        assert_eq!(x10.report(MouseEvent::Press(0), at, px, none).unwrap(), b"\x1b[M \x25\x23");
        assert_eq!(x10.report(MouseEvent::Release(0), at, px, none), None);
        // 1000: releases are button 3; keys add 4, 8, 16.
        let normal = modes(&[1000]);
        assert_eq!(normal.report(MouseEvent::Release(0), at, px, none).unwrap(), b"\x1b[M#\x25\x23");
        let ctrl = MouseMods { ctrl: true, ..none };
        assert_eq!(normal.report(MouseEvent::Press(2), at, px, ctrl).unwrap(), b"\x1b[M\x32\x25\x23");
        assert_eq!(normal.report(MouseEvent::Move(Some(0)), at, px, none), None);
        // 1002 reports drags, 1003 any movement; SGR is one-based text.
        let drag = modes(&[1002, 1006]);
        assert_eq!(drag.report(MouseEvent::Move(Some(0)), at, px, none).unwrap(), b"\x1b[<32;5;3M");
        assert_eq!(drag.report(MouseEvent::Move(None), at, px, none), None);
        let any = modes(&[1003, 1006]);
        assert_eq!(any.report(MouseEvent::Move(None), at, px, none).unwrap(), b"\x1b[<35;5;3M");
        assert_eq!(any.report(MouseEvent::Release(2), at, px, none).unwrap(), b"\x1b[<2;5;3m");
        assert_eq!(any.report(MouseEvent::Wheel(false), at, px, none).unwrap(), b"\x1b[<65;5;3M");
        // 1016: pixels.
        let pixels = modes(&[1000, 1016]);
        assert_eq!(pixels.report(MouseEvent::Press(0), at, px, none).unwrap(), b"\x1b[<0;38;22M");
        // The old form can't send columns past 222.
        assert_eq!(normal.report(MouseEvent::Press(0), (230, 0), px, none), None);
    }

    /// One asked for replaces the one before it.
    #[test]
    fn one_mode_and_one_form_at_a_time() {
        let none = MouseMods::default();
        let mut m = modes(&[1003, 1000]);
        assert_eq!(m.report(MouseEvent::Move(None), (4, 2), (37, 21), none), None);
        assert!(m.report(MouseEvent::Press(0), (4, 2), (37, 21), none).is_some());
        // A reset is of the one it names.
        m.set(1003, false);
        assert!(m.tracking());
        m.set(1000, false);
        assert!(!m.tracking());
        let cells = modes(&[1000, 1016, 1006]);
        assert_eq!(cells.report(MouseEvent::Press(0), (4, 2), (37, 21), none).unwrap(), b"\x1b[<0;5;3M");
        assert_eq!(cells.set_modes(), [1000, 1006]);
        assert_eq!((cells.state(1016), cells.state(1004)), (Some(false), None));
    }
}
