//! The help screen (Alt-Z, as in Telix): every key on one page, grouped by
//! what it is for. Any key closes it.

use badterm_core::screen::Screen;

use super::*;

pub const COLS: usize = 80;
pub const ROWS: usize = 25;

/// A group of keys under a heading. In keys, `@` stands for the hotkey
/// modifier (Alt, or Cmd on macOS).
struct Group {
    heading: &'static str,
    keys: &'static [(&'static str, &'static str)],
}

const LEFT: [Group; 2] = [
    Group {
        heading: "Calling",
        keys: &[
            ("@-D", "Dialing directory"),
            ("Ctrl-I", "Quick dial: any address"),
            ("@-N", "Call in a new tab"),
            ("@-T", "Next tab (Shift: back)"),
            ("@-R", "Call again, or redial now"),
            ("@-L", "Send login (name, password)"),
            ("@-1..0", "Send a keyboard macro"),
            ("@-J", "Run or stop a script"),
            ("@-H", "Hang up"),
        ],
    },
    Group {
        heading: "Files, scrollback, clipboard",
        keys: &[
            ("@-U", "Upload: Z/Y/XMODEM, Kermit"),
            ("@-G", "Download: Y/XMODEM, Kermit"),
            ("", "(ZMODEM, Kermit: automatic)"),
            ("@-C", "Capture session to a file"),
            ("@-S", "Save scrollback or screen"),
            ("@-B", "Scrollback (or Shift-PgUp)"),
            ("Drag", "Copy (Shift: as ANSI)"),
            ("@-V", "Paste (or Shift-Ins)"),
        ],
    },
];

const RIGHT: [Group; 2] = [
    Group {
        heading: "Settings and display",
        keys: &[
            ("@-O", "Settings and colors"),
            ("@-P", "Phosphor mode (CRT look)"),
            ("@-A", "Aspect ratio"),
            ("@-W", "8- or 9-dot characters"),
            ("@-Enter", "Full screen"),
            ("@-I", "iCE colors or blinking"),
            ("@-E", "CP437 or UTF-8"),
            ("@-K", "Reveal (Viewdata)"),
            ("@-M", "Sound and music"),
            ("@-F", "View ANSI art"),
        ],
    },
    Group {
        heading: "In the dialing directory",
        keys: &[
            ("Enter", "Call"),
            ("Ins/E/Del", "Add / edit / remove"),
            ("P / M", "Pin / its own macros"),
            ("/ or F3", "Find"),
            ("S / G", "Sort / one group"),
            ("I / X", "Import / export"),
            ("O", "Settings"),
        ],
    },
];

/// What the status bar says under the page: as its own last line, the
/// hotkeys work from it.
pub const STATUS: &str = " Help \u{2502} The hotkeys work here; any other key returns";

/// The key column's width; descriptions follow it, or a longer key (a Mac's
/// "Shift-Cmd-C").
const KEY_W: usize = 10;

pub fn draw(s: &mut Screen) {
    let t = theme::current();
    page(s, "Help");
    frame(s, 0, 1, COLS, ROWS - 2, "Keys", t.window.fg(), t.window.bg());
    column(s, 2, &LEFT);
    column(s, 41, &RIGHT);

    // (Exit is here, the columns being full; Settings is the first on the
    // right.)
    let footer = format!("{} Exit BadTerm   Any other key returns", crate::hotkeys::label("X"));
    key_line(s, 1, 24, COLS - 2, &footer, t.help_key, t.help);
}

/// A key as it is now: `@-D` is the directory's hotkey, wherever it was
/// moved to.
fn key_label(key: &str) -> String {
    let is_action = |k: &str| crate::hotkeys::ALL.iter().any(|(usual, _)| *usual == k);
    match key.strip_prefix("@-") {
        Some(k) if is_action(k) => crate::hotkeys::label(k),
        _ => key.replace('@', HOTKEY),
    }
}

/// Draw groups down from the top of the frame, a blank line between them.
fn column(s: &mut Screen, x: usize, groups: &[Group]) {
    let t = theme::current();
    let mut y = 3;
    for g in groups {
        label(s, x, y, g.heading, t.window_title.fg(), t.window_title.bg());
        y += 1;
        for (key, what) in g.keys {
            let key = key_label(key);
            label(s, x + 1, y, &key, t.keys.fg(), t.keys.bg());
            label(s, x + 1 + KEY_W.max(key.chars().count() + 1), y, what, t.window.fg(), t.window.bg());
            y += 1;
        }
        y += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_on_one_screen() {
        let mut s = Screen::new(COLS, ROWS, 0);
        draw(&mut s);
        let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
        assert!(rows.iter().any(|r| r.contains(&format!("{HOTKEY}-O")) && r.contains("Settings")), "{rows:#?}");
        // Every key named with what it is pressed with: a new tab and the
        // next (and, with Shift, the one before) are two hotkeys, not a
        // hotkey and a plain T, which would type a "t" to the BBS.
        let row = |key: &str, what: &str| rows.iter().any(|r| r.contains(&format!("{key} ")) && r.contains(what));
        let (n, t) = (crate::hotkeys::label("N"), crate::hotkeys::label("T"));
        assert!(row(&n, "Call in a new tab") && row(&t, "Next tab (Shift: back)"), "{rows:#?}");
        assert!(!rows.iter().any(|r| r.contains(" / T ")), "{rows:#?}");
        // The page and the status bar under it say the same: the hotkeys
        // work here, any other key returns.
        assert!(rows[24].contains("Any other key returns") && STATUS.contains("any other key returns"), "{rows:#?}");
        assert!(rows[24].contains(&crate::hotkeys::label("X")) && rows[24].contains("Exit"), "{rows:#?}");
        for (x, groups) in [(2, &LEFT[..]), (41, &RIGHT[..])] {
            // Inside the frame (rows 1 to 23, columns 0 to 79), and not
            // into the next column.
            let lines: usize = groups.iter().map(|g| g.keys.len() + 2).sum::<usize>() - 1;
            assert!(3 + lines <= 23, "{lines} lines");
            for g in groups {
                for (key, what) in g.keys {
                    // As long as a key is: on a Mac, Shift-Cmd and a letter
                    // that is the Mac's own.
                    let mac_own = ["C", "H", "M", "Q", "W"].iter().any(|l| key.strip_prefix("@-") == Some(l));
                    let longest = key.replace('@', if mac_own { "Shift-Cmd" } else { "Cmd" }).len();
                    let at = KEY_W.max(longest + 1);
                    assert!(x + 1 + at + what.len() <= if x == 2 { 40 } else { 78 }, "{key} {what}");
                }
            }
        }
    }
}
