//! BadTerm's hotkeys: Alt (Cmd on macOS) with a letter, or Enter. Each
//! action is known by the key it has out of the box; the settings can move
//! it to another (see [`set`]), and what the screens say follows.
//!
//! On a Mac the keys that mean the same in every program there (Cmd-C copies,
//! Cmd-H hides, Cmd-M minimizes, Cmd-Q quits, Cmd-W closes) mean that here,
//! and the actions that have those letters elsewhere take Shift with them.

use std::collections::BTreeMap;
use std::sync::RwLock;

use winit::keyboard::{Key as WKey, KeyCode};

use crate::input::{OS, Os, Press};

/// The actions, by their usual key, and what they do.
pub const ALL: [(&str, &str); 25] = [
    ("D", "Dialing directory"),
    ("N", "Call in a new tab"),
    ("T", "Next tab (Shift: back)"),
    ("R", "Call again, or redial now"),
    ("L", "Send login name, password"),
    ("H", "Hang up"),
    ("J", "Run or stop a script"),
    ("X", "Exit BadTerm"),
    ("U", "Upload"),
    ("G", "Download"),
    ("C", "Capture to a file"),
    ("S", "Save scrollback or screen"),
    ("F", "View ANSI art"),
    ("B", "Scrollback"),
    ("V", "Paste"),
    ("O", "Settings"),
    ("P", "Phosphor mode"),
    ("A", "Aspect ratio"),
    ("W", "8- or 9-dot characters"),
    ("Enter", "Full screen"),
    ("I", "iCE colors or blinking"),
    ("E", "CP437 or UTF-8"),
    ("K", "Reveal (Viewdata)"),
    ("M", "Sound and music"),
    ("Z", "Help"),
];

/// The one key of BadTerm's with Ctrl: quick dial, the box for an address to
/// call at once. To a BBS Ctrl-I is Tab, and the Tab key still sends that.
/// (No action of [`ALL`]: those are on Alt, where I is iCE colors.)
pub const QUICK_DIAL: &str = "Ctrl-I";

/// A Mac's own keys: the letters, and what they do there. (H and Q are the
/// menu's, and never get here.)
const OF_A_MAC: [&str; 5] = ["C", "H", "M", "Q", "W"];

/// Whether an action can be given this key: a letter or Enter; on a Mac with
/// Shift too, and not one of its own.
fn can_have(key: &str, os: Os) -> bool {
    let (shift, letter) = key.strip_prefix("Shift-").map_or((false, key), |k| (true, k));
    let known = letter == "Enter" || code(letter).is_some();
    known && if os == Os::Mac { shift || !OF_A_MAC.contains(&letter) } else { !shift }
}

/// The key an action has if nobody moved it.
fn at_first(usual: &str, os: Os) -> String {
    let shift = os == Os::Mac && OF_A_MAC.contains(&usual);
    if shift { format!("Shift-{usual}") } else { usual.to_string() }
}

/// The moved ones: usual key -> key now.
static MOVED: RwLock<BTreeMap<String, String>> = RwLock::new(BTreeMap::new());

/// Take the settings' changes (usual key -> key), as [`resolve`] has them.
pub fn set(moved: &BTreeMap<String, String>) {
    let (valid, refused) = resolve(moved, OS);
    // (Said once, not at every change of the settings.)
    static SAID: RwLock<Vec<String>> = RwLock::new(Vec::new());
    if let Ok(mut said) = SAID.write()
        && *said != refused
    {
        for r in &refused {
            log::warn!("settings.toml, [hotkeys]: {r}");
        }
        *said = refused;
    }
    if let Ok(mut m) = MOVED.write() {
        *m = valid;
    }
}

/// The settings' changes as they can stand, and what was left out of them
/// and why. One that names no action, or no key it can have, is left out.
/// A key two actions were given (by hand: the editor never does that) stays
/// with the first, and the other keeps its own; and an action whose key was
/// given to another takes the one that action leaves, as the editor swaps
/// them. So every action has a key, and no key has two.
fn resolve(moved: &BTreeMap<String, String>, os: Os) -> (BTreeMap<String, String>, Vec<String>) {
    let (mut now, mut refused) = (BTreeMap::new(), Vec::new());
    let key_in = |m: &BTreeMap<String, String>, a: &str| m.get(a).cloned().unwrap_or_else(|| at_first(a, os));
    let mut given: Vec<&str> = Vec::new();
    for (from, to) in moved {
        let Some(&(usual, what)) = ALL.iter().find(|(k, _)| k == from) else { continue };
        if !can_have(to, os) {
            continue;
        }
        let holder = ALL.iter().find(|(k, _)| *k != usual && key_in(&now, k) == *to);
        if let Some(&(other, theirs)) = holder {
            if given.contains(&other) {
                refused.push(format!("{what} is not on {}: that is {theirs}'s", label_of(to)));
                continue;
            }
            let left = key_in(&now, usual);
            put_in(&mut now, other, &left, os);
        }
        put_in(&mut now, usual, to, os);
        given.push(usual);
    }
    (now, refused)
}

fn put_in(moved: &mut BTreeMap<String, String>, usual: &str, to: &str, os: Os) {
    if at_first(usual, os) == to {
        moved.remove(usual);
    } else {
        moved.insert(usual.to_string(), to.to_string());
    }
}

/// The key the action usually on `usual` is on now.
pub fn key(usual: &str) -> String {
    MOVED.read().ok().and_then(|m| m.get(usual).cloned()).unwrap_or_else(|| at_first(usual, OS))
}

/// How to press it: "Alt-D", or on macOS "Cmd-D" and "Shift-Cmd-C".
pub fn label(usual: &str) -> String {
    if usual == QUICK_DIAL {
        return QUICK_DIAL.to_string();
    }
    label_of(&key(usual))
}

fn label_of(key: &str) -> String {
    match key.strip_prefix("Shift-") {
        Some(k) => format!("Shift-{}-{k}", crate::ui::HOTKEY),
        None => format!("{}-{key}", crate::ui::HOTKEY),
    }
}

/// How a list of keys that opens with "Alt:" or "Cmd:" says it, as the
/// status bar's does: the letter alone, "D"; but a key that takes Shift too,
/// as a Mac's Hang up does, is said whole, "Shift-Cmd-H". After "Cmd:" a bare
/// "Shift-H" was read as Cmd-H, which is macOS's own Hide.
pub fn in_list(usual: &str) -> String {
    in_list_of(&key(usual))
}

fn in_list_of(key: &str) -> String {
    if key.starts_with("Shift-") { label_of(key) } else { key.to_string() }
}

/// The action a pressed key is for, by its usual key.
pub fn action(pressed: &str) -> Option<&'static str> {
    ALL.iter().map(|(k, _)| *k).find(|k| key(k) == pressed)
}

/// The key pressed for an action in the settings: a letter, or Enter; on a
/// Mac with Shift, if that was held, or if it has to be.
pub fn chosen(c: char, shift: bool) -> Option<String> {
    let letter = c.to_ascii_uppercase().to_string();
    code(&letter)?;
    [(shift && OS == Os::Mac).then(|| format!("Shift-{letter}")), Some(letter.clone()), Some(format!("Shift-{letter}"))]
        .into_iter()
        .flatten()
        .find(|k| can_have(k, OS))
}

/// Give `usual`'s action the key `to`, in `moved` (the settings); an
/// action that had `to` takes the key this one leaves.
pub fn assign(moved: &mut BTreeMap<String, String>, usual: &str, to: &str) {
    set(moved);
    let old = key(usual);
    if let Some(other) = action(to).filter(|o| *o != usual) {
        put(moved, other, &old);
    }
    put(moved, usual, to);
    set(moved);
}

/// Give `usual`'s action back the key it had at first.
pub fn put_back(moved: &mut BTreeMap<String, String>, usual: &str) {
    assign(moved, usual, &at_first(usual, OS));
}

/// Whether an action is where it was at first.
pub fn is_moved(usual: &str) -> bool {
    key(usual) != at_first(usual, OS)
}

fn put(moved: &mut BTreeMap<String, String>, usual: &str, to: &str) {
    put_in(moved, usual, to, OS);
}

/// The key pressed, for a hotkey: the letter it has on the user's own
/// keyboard, as the screens name it (a German Z, a French A); where the
/// letters are not Latin ones, the one in its place on a US keyboard.
pub fn pressed(press: &Press) -> Option<KeyCode> {
    let WKey::Character(s) = &press.plain else { return press.code() };
    let letter = code(&s.to_uppercase());
    match press.code() {
        // A keypad or a digit row is where it is; so is a letter's key that
        // types none of ours.
        Some(at) if letter.is_none() && (name(at).is_none() || !s.is_ascii()) => Some(at),
        // (A sign where a US keyboard has a letter is no letter.)
        _ => letter,
    }
}

pub fn name(code: KeyCode) -> Option<&'static str> {
    Some(match code {
        KeyCode::Enter | KeyCode::NumpadEnter => "Enter",
        KeyCode::KeyA => "A",
        KeyCode::KeyB => "B",
        KeyCode::KeyC => "C",
        KeyCode::KeyD => "D",
        KeyCode::KeyE => "E",
        KeyCode::KeyF => "F",
        KeyCode::KeyG => "G",
        KeyCode::KeyH => "H",
        KeyCode::KeyI => "I",
        KeyCode::KeyJ => "J",
        KeyCode::KeyK => "K",
        KeyCode::KeyL => "L",
        KeyCode::KeyM => "M",
        KeyCode::KeyN => "N",
        KeyCode::KeyO => "O",
        KeyCode::KeyP => "P",
        KeyCode::KeyQ => "Q",
        KeyCode::KeyR => "R",
        KeyCode::KeyS => "S",
        KeyCode::KeyT => "T",
        KeyCode::KeyU => "U",
        KeyCode::KeyV => "V",
        KeyCode::KeyW => "W",
        KeyCode::KeyX => "X",
        KeyCode::KeyY => "Y",
        KeyCode::KeyZ => "Z",
        _ => return None,
    })
}

pub fn code(name: &str) -> Option<KeyCode> {
    Some(match name {
        "Enter" => KeyCode::Enter,
        "A" => KeyCode::KeyA,
        "B" => KeyCode::KeyB,
        "C" => KeyCode::KeyC,
        "D" => KeyCode::KeyD,
        "E" => KeyCode::KeyE,
        "F" => KeyCode::KeyF,
        "G" => KeyCode::KeyG,
        "H" => KeyCode::KeyH,
        "I" => KeyCode::KeyI,
        "J" => KeyCode::KeyJ,
        "K" => KeyCode::KeyK,
        "L" => KeyCode::KeyL,
        "M" => KeyCode::KeyM,
        "N" => KeyCode::KeyN,
        "O" => KeyCode::KeyO,
        "P" => KeyCode::KeyP,
        "Q" => KeyCode::KeyQ,
        "R" => KeyCode::KeyR,
        "S" => KeyCode::KeyS,
        "T" => KeyCode::KeyT,
        "U" => KeyCode::KeyU,
        "V" => KeyCode::KeyV,
        "W" => KeyCode::KeyW,
        "X" => KeyCode::KeyX,
        "Y" => KeyCode::KeyY,
        "Z" => KeyCode::KeyZ,
        _ => return None,
    })
}

/// What a pressed hotkey does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkey {
    /// An action, as the key it usually has; or a key that is no letter (the
    /// macros' digits).
    Key(KeyCode),
    /// A Mac's own: copy, minimize, close the window.
    Copy,
    Minimize,
    Close,
}

/// A pressed key as a hotkey; None for a letter no action has now.
pub fn translate(pressed: KeyCode, shift: bool) -> Option<Hotkey> {
    translate_on(pressed, shift, OS)
}

fn translate_on(pressed: KeyCode, shift: bool, os: Os) -> Option<Hotkey> {
    let Some(letter) = name(pressed) else {
        // Cmd-, is every Mac program's settings.
        let settings = os == Os::Mac && pressed == KeyCode::Comma;
        return Some(Hotkey::Key(if settings { KeyCode::KeyO } else { pressed }));
    };
    let of = |k: &str| action(k).and_then(code).map(Hotkey::Key);
    if os != Os::Mac {
        return of(letter);
    }
    match (shift, letter) {
        (false, "C") => Some(Hotkey::Copy),
        (false, "M") => Some(Hotkey::Minimize),
        (false, "W") => Some(Hotkey::Close),
        (false, "H" | "Q") => None,
        // Shift by itself changes nothing (it turns the next tab round).
        (true, _) => of(&format!("Shift-{letter}")).or_else(|| of(letter)),
        (false, _) => of(letter),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::input::tests::{letter, press};

    /// Held by a test that moves the keys, which are the program's own
    /// (the tests run side by side).
    pub static MOVING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn descriptions_fit_the_editor() {
        // Two columns in the settings' hotkeys window.
        let half = ALL.len().div_ceil(2);
        for (i, (_, what)) in ALL.iter().enumerate() {
            assert!(what.len() <= if i < half { 25 } else { 23 }, "{what}");
        }
    }

    /// The status bar's list on a Mac: every key that needs Shift says all of
    /// what to press, and the others stay a letter after the "Cmd:".
    #[test]
    fn a_list_says_a_shifted_key_whole() {
        let cmd = crate::ui::HOTKEY;
        for (usual, _) in ALL {
            let mac = in_list_of(&at_first(usual, Os::Mac));
            let shifted = OF_A_MAC.contains(&usual);
            assert_eq!(mac, if shifted { format!("Shift-{cmd}-{usual}") } else { usual.to_string() });
            assert_eq!(in_list_of(&at_first(usual, Os::Unix)), usual);
        }
    }

    #[test]
    fn moving_keys_swaps_and_translates() {
        let _moving = MOVING.lock().unwrap_or_else(|e| e.into_inner());
        let mut moved = BTreeMap::new();
        let does = |code| translate(code, false);
        // Directory to Y: a free key.
        assign(&mut moved, "D", "Y");
        assert_eq!(key("D"), "Y");
        assert_eq!(does(KeyCode::KeyY), Some(Hotkey::Key(KeyCode::KeyD)));
        assert_eq!(does(KeyCode::KeyD), None);
        assert_eq!(does(KeyCode::Digit1), Some(Hotkey::Key(KeyCode::Digit1)));
        // Help to Y: the directory takes Help's Z.
        assign(&mut moved, "Z", "Y");
        assert_eq!((key("Z"), key("D")), ("Y".to_string(), "Z".to_string()));
        assert!(is_moved("Z") && !is_moved("O"));
        // Back where they were: nothing is stored.
        put_back(&mut moved, "Z");
        put_back(&mut moved, "D");
        assert!(moved.is_empty(), "{moved:?}");
        assert_eq!(does(KeyCode::KeyD), Some(Hotkey::Key(KeyCode::KeyD)));
        set(&BTreeMap::new());
    }

    /// A settings file written by hand: two actions on one key, an action on
    /// another's, keys that are no hotkeys. Each action still has a key of
    /// its own (the editor's swaps, never two on one), and what the editor
    /// writes stands as it is.
    #[test]
    fn hand_written_hotkeys_never_share_a_key() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
        };
        let keys = |m: &BTreeMap<String, String>| {
            let mut all: Vec<String> =
                ALL.iter().map(|(k, _)| m.get(*k).cloned().unwrap_or_else(|| at_first(k, Os::Unix))).collect();
            all.sort();
            all.dedup();
            all.len()
        };
        // The directory and a new tab both on Y: the directory has it, the
        // new tab keeps N, and the log says so.
        let (now, refused) = resolve(&map(&[("D", "Y"), ("N", "Y")]), Os::Unix);
        assert_eq!(now, map(&[("D", "Y")]));
        assert_eq!(refused.len(), 1);
        assert!(refused[0].starts_with("Call in a new tab is not on ") && refused[0].contains("-Y"), "{refused:?}");
        // The directory on N alone: the new tab takes D.
        let (now, refused) = resolve(&map(&[("D", "N")]), Os::Unix);
        assert_eq!((now, refused.len()), (map(&[("D", "N"), ("N", "D")]), 0));
        // Not hotkeys at all: left out, quietly, as before.
        assert_eq!(resolve(&map(&[("Z", "Ctrl-Q"), ("O", "Shift-P"), ("?", "Y")]), Os::Unix).0, map(&[]));
        // Every action moved at once, round the letters, as the editor
        // writes it: as it is.
        let usual: Vec<&str> = ALL.iter().map(|(k, _)| *k).collect();
        let round: Vec<(&str, &str)> = (0..usual.len()).map(|i| (usual[i], usual[(i + 1) % usual.len()])).collect();
        let (now, refused) = resolve(&map(&round), Os::Unix);
        assert_eq!((&now, refused.len()), (&map(&round), 0));
        for m in [map(&[("D", "Y"), ("N", "Y"), ("T", "Y"), ("Z", "D")]), map(&[("A", "B"), ("B", "B"), ("C", "A")])] {
            assert_eq!(keys(&resolve(&m, Os::Unix).0), ALL.len(), "{m:?}");
        }
    }

    /// The letter on the user's own keyboard, not the place it has on a US one.
    #[test]
    fn a_hotkey_is_its_letter() {
        let plain = |s: &str, code| press(WKey::Character(s.into()), s, code, None);
        // German: Z and Y change places. French: A is where Q is.
        assert_eq!(pressed(&plain("y", KeyCode::KeyZ)), Some(KeyCode::KeyY));
        assert_eq!(pressed(&plain("z", KeyCode::KeyY)), Some(KeyCode::KeyZ));
        assert_eq!(pressed(&plain("a", KeyCode::KeyQ)), Some(KeyCode::KeyA));
        // French: M is where the semicolon is; what is on US M types a comma.
        assert_eq!(pressed(&plain("m", KeyCode::Semicolon)), Some(KeyCode::KeyM));
        assert_eq!(pressed(&plain(",", KeyCode::KeyM)), None);
        // Russian: the place is all there is to go by.
        assert_eq!(pressed(&letter('\u{44f}', KeyCode::KeyZ)), Some(KeyCode::KeyZ));
        // The digits type other signs on a French keyboard; macros stay put.
        assert_eq!(pressed(&plain("&", KeyCode::Digit1)), Some(KeyCode::Digit1));
        let enter = crate::input::tests::named(winit::keyboard::NamedKey::Enter, KeyCode::Enter);
        assert_eq!(pressed(&enter), Some(KeyCode::Enter));
    }

    /// What a Mac's own letters mean there is what they mean here; nothing
    /// of BadTerm's is on them, and everything still has a key.
    #[test]
    fn a_macs_keys_are_its_own() {
        for (usual, what) in ALL {
            let key = at_first(usual, Os::Mac);
            assert!(!OF_A_MAC.contains(&key.as_str()), "{what} is on Cmd-{key}");
            assert!(can_have(&key, Os::Mac) && can_have(usual, Os::Unix), "{key}");
            assert_eq!(at_first(usual, Os::Windows), usual);
        }
        let on = |code, shift| translate_on(code, shift, Os::Mac);
        assert_eq!(on(KeyCode::KeyC, false), Some(Hotkey::Copy));
        assert_eq!(on(KeyCode::KeyM, false), Some(Hotkey::Minimize));
        assert_eq!(on(KeyCode::KeyW, false), Some(Hotkey::Close));
        assert_eq!((on(KeyCode::KeyH, false), on(KeyCode::KeyQ, false)), (None, None));
        assert_eq!(on(KeyCode::Comma, false), Some(Hotkey::Key(KeyCode::KeyO)));
        assert_eq!(on(KeyCode::KeyV, false), Some(Hotkey::Key(KeyCode::KeyV)));
        // (What an action's key is comes from the system BadTerm was built
        // for, so a Mac build has Capture on Shift-C whatever `os` says.)
        if OS != Os::Mac {
            assert_eq!(translate_on(KeyCode::KeyC, false, Os::Unix), Some(Hotkey::Key(KeyCode::KeyC)));
        }
        assert_eq!(translate_on(KeyCode::Comma, false, Os::Unix), Some(Hotkey::Key(KeyCode::Comma)));
        assert!(!can_have("H", Os::Mac) && can_have("Shift-H", Os::Mac) && !can_have("Shift-H", Os::Unix));
        assert!(label_of("Shift-C").starts_with("Shift-") && label_of("Shift-C").ends_with("-C"));
    }

    /// The README is all a person moving from SyncTERM has: it names each
    /// of SyncTERM's keys in a call (keys_default.wren) that does something
    /// else here, and the key here for that job where there is one.
    #[test]
    fn the_readme_tells_a_syncterm_user_which_keys_differ() {
        let readme = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
        let Ok(readme) = std::fs::read_to_string(readme) else { return };
        let words = readme.split("**Coming from SyncTERM**").nth(1).expect("no word for SyncTERM's users");
        let words = words.split("\n\n").next().unwrap_or_default();
        // SyncTERM's keys, by what they do in our words (or theirs, for a
        // job with no key here).
        let syncterm = [
            ("X", "Exit BadTerm"),
            ("H", "Hang up"),
            ("B", "Scrollback"),
            ("C", "Capture to a file"),
            ("M", "Sound and music"),
            ("D", "Download"),
            ("U", "Upload"),
            ("L", "Send login name, password"),
            ("F", "a font"),
            ("O", "mouse reporting"),
            ("Z", "the online menu"),
        ];
        for (key, job) in syncterm {
            let here = ALL.iter().find(|(k, _)| *k == key).map(|(_, what)| *what);
            let named = |k: &str| words.contains(&format!("`Alt-{k}`"));
            if here != Some(job) {
                assert!(named(key), "SyncTERM's Alt-{key} ({job}) is {here:?} here, and the README does not say");
                if let Some((ours, _)) = ALL.iter().find(|(_, what)| *what == job) {
                    assert!(
                        named(ours),
                        "SyncTERM's Alt-{key} ({job}) is Alt-{ours} here, and the README does not say"
                    );
                }
            }
        }
    }

    /// The README goes into every package, where a link into the source
    /// leads nowhere; the login script it names is not in a package, so it
    /// is linked where it can be read.
    #[test]
    fn the_readme_links_the_login_script_where_it_can_be_read() {
        let readme = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
        let Ok(readme) = std::fs::read_to_string(readme) else { return };
        assert!(!readme.contains("](extras/scripts/"), "a link into the source");
        assert!(
            readme.contains("](https://git.badcluster.dev/arelas/badterm/src/branch/main/extras/scripts/login.rhai)")
        );
    }
}
