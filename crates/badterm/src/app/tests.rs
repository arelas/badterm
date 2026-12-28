//! The app without its window: keys and the mouse go in, and a pretend BBS on
//! this computer says what reached it.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};

use winit::dpi::PhysicalPosition;
use winit::keyboard::{Key as WKey, NamedKey};

use super::*;
use crate::clipboard::tests::Fake;
use crate::input::tests::{letter, named, press};
use crate::secrets::tests::Memory;

struct Seat {
    app: App,
    events: Receiver<UserEvent>,
    bbs: TcpStream,
    clipboard: Fake,
    opened: Rc<std::cell::RefCell<Vec<String>>>,
    home: PathBuf,
}

impl Drop for Seat {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn paths(home: &std::path::Path) -> Paths {
    let at = |name: &str| home.join(name);
    Paths {
        directory: at("dialer.toml"),
        settings: at("settings.toml"),
        captures: at("captures"),
        known_hosts: at("known_hosts"),
        downloads: at("downloads"),
        files: at("files"),
        ssh_keys: None,
        themes: at("themes"),
        bezels: at("bezels"),
        bbs_cache: at("cache"),
        scripts: at("scripts"),
        update: at("update"),
        fonts: at("fonts"),
        logs: at("logs"),
    }
}

impl Seat {
    /// In a call to a BBS that has said nothing yet.
    fn new(name: &str) -> Seat {
        Seat::with(name, |_| {})
    }

    /// The same, its directory entry changed first.
    fn with(name: &str, change: impl FnOnce(&mut Entry)) -> Seat {
        let home = std::env::temp_dir().join(format!("badterm-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("settings.toml"), "check_updates = false\n").unwrap();
        let (tell, events) = channel();
        let mut app = App::new(Proxy::Test(tell), paths(&home), None, None);
        let clipboard = Fake::default();
        let opened = Rc::new(std::cell::RefCell::new(Vec::new()));
        let note = opened.clone();
        app.clip = clipboard.clip();
        app.open_url = Box::new(move |url| {
            note.borrow_mut().push(url.to_string());
            Ok(())
        });
        app.secrets = Rc::new(Memory::default());
        app.dialer = DialerUi::new(home.clone(), app.secrets.clone());
        // Two pixels of the window to one of the picture, under a border.
        app.view_rect = (10, 20, 1280, 832);
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut entry = Entry::from_address(&format!("raw://{}", door.local_addr().unwrap())).unwrap();
        (entry.username, entry.password) = ("caller".into(), "secret".into());
        change(&mut entry);
        app.open_call(entry, None, call::Slot::New);
        let bbs = door.accept().unwrap().0;
        bbs.set_read_timeout(Some(Duration::from_millis(150))).unwrap();
        let mut seat = Seat { app, events, bbs, clipboard, opened, home };
        seat.until(|app| app.in_call());
        seat
    }

    fn until(&mut self, done: impl Fn(&App) -> bool) {
        while !done(&self.app) {
            self.next();
        }
    }

    /// One thing another thread leaves word of.
    fn next(&mut self) {
        match self.events.recv_timeout(Duration::from_secs(10)).expect("nothing more comes of it") {
            UserEvent::Net(id, ev) => self.app.on_net(id, ev),
            // A script that has just ended may still have a word in the queue.
            UserEvent::Script(id) => self.app.poll_script(id),
            UserEvent::Cache(id) => self.app.on_cache(id),
            _ => panic!("only the call was expected to say something"),
        }
    }

    /// The BBS sends this, and it is on the screen.
    fn says(&mut self, text: &str) {
        self.bbs.write_all(text.as_bytes()).unwrap();
        self.bbs.write_all(b"\x1b]2;said\x07").unwrap();
        self.until(|app| app.tabs[app.active].title.ends_with("said"));
        let t = self.app.active;
        self.app.tabs[t].title.clear();
    }

    /// What the BBS has been sent since it was last asked.
    fn heard(&mut self) -> Vec<u8> {
        let mut all = Vec::new();
        let mut buf = [0; 4096];
        while let Ok(n) = self.bbs.read(&mut buf) {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
        }
        all
    }

    fn hold(&mut self, mods: ModifiersState) {
        self.app.modifiers_changed(mods);
    }

    /// A key typed with these held.
    fn key(&mut self, mods: ModifiersState, press: Press) {
        self.hold(mods);
        self.app.on_key(&press);
        self.hold(ModifiersState::empty());
    }

    /// The mouse over the middle of a cell of the screen.
    fn point(&mut self, (x, y): (usize, usize)) {
        self.app.on_mouse_move(10.0 + x as f64 * 16.0 + 8.0, 20.0 + y as f64 * 32.0 + 16.0);
    }

    fn down(&mut self, at: (usize, usize)) {
        self.point(at);
        self.app.on_mouse_button(MouseButton::Left, ElementState::Pressed);
    }

    fn up(&mut self, at: (usize, usize)) {
        self.point(at);
        self.app.on_mouse_button(MouseButton::Left, ElementState::Released);
    }

    fn click(&mut self, button: MouseButton, at: (usize, usize)) {
        self.point(at);
        self.app.on_mouse_button(button, ElementState::Pressed);
        self.app.on_mouse_button(button, ElementState::Released);
    }

    fn copied(&self) -> String {
        self.clipboard.clipboard.borrow().clone()
    }

    fn has_to_paste(&self, text: &str) {
        *self.clipboard.clipboard.borrow_mut() = text.into();
    }

    fn file_coming(&mut self) {
        self.app.tabs[0].session.start_kermit_download().unwrap();
        self.heard();
    }
}

const NONE: ModifiersState = ModifiersState::empty();
/// The modifier of the hotkeys.
const HOT: ModifiersState = if cfg!(target_os = "macos") { ModifiersState::SUPER } else { ModifiersState::ALT };
/// Sound and music (Alt-M; on a Mac Shift-Cmd-M, as Cmd-M is the Mac's).
const HOT_M: ModifiersState =
    if cfg!(target_os = "macos") { ModifiersState::SUPER.union(ModifiersState::SHIFT) } else { ModifiersState::ALT };
/// Copy: Ctrl-Shift-C, as other terminals have it; on a Mac Cmd-C.
fn copy_keys() -> (ModifiersState, Press) {
    if cfg!(target_os = "macos") {
        (ModifiersState::SUPER, ch('c'))
    } else {
        (ModifiersState::CONTROL | ModifiersState::SHIFT, ch('C'))
    }
}

fn ch(c: char) -> Press {
    letter(c, crate::hotkeys::code(&c.to_uppercase().to_string()).unwrap_or(KeyCode::Quote))
}

#[test]
fn what_was_typed_is_what_is_sent() {
    let mut s = Seat::new("typed");
    // A dead key, then Space: the accent. One that does not go with the letter.
    s.key(NONE, press(WKey::Named(NamedKey::Space), " ", KeyCode::Space, Some("'")));
    s.key(NONE, press(WKey::Character("t".into()), "t", KeyCode::KeyT, Some("'t")));
    s.key(NONE, press(WKey::Named(NamedKey::Space), " ", KeyCode::Space, Some(" ")));
    s.key(NONE, named(NamedKey::Enter, KeyCode::Enter));
    assert_eq!(s.heard(), b"''t \r");
    // What an input method makes of several keys.
    s.app.type_text("\u{e9}\u{2019}");
    assert_eq!(s.heard(), b"\x82'");
}

#[test]
fn a_letter_with_alt_is_no_letter() {
    let mut s = Seat::new("alt");
    // Q is no hotkey's.
    s.key(HOT, ch('q'));
    assert_eq!(s.heard(), b"");
    s.key(NONE, ch('q'));
    s.key(ModifiersState::CONTROL, ch('q'));
    assert_eq!(s.heard(), b"q\x11");
}

/// DoorWay mode (`CSI = 255 h`): the keys that type nothing, and letters
/// with Alt that are no hotkey, go as NUL and the PC's scan code, as SyncTERM
/// sends them (on a Mac, Option types and Cmd is BadTerm's).
#[test]
fn doorway_mode_sends_scan_codes() {
    let mut s = Seat::new("doorway");
    s.key(NONE, named(NamedKey::F1, KeyCode::F1));
    s.key(HOT, ch('q'));
    assert_eq!(s.heard(), b"\x1b[11~");
    s.says("\x1b[=255h");
    s.key(NONE, named(NamedKey::F1, KeyCode::F1));
    s.key(NONE, named(NamedKey::ArrowUp, KeyCode::ArrowUp));
    s.key(HOT, ch('q'));
    s.key(NONE, ch('q'));
    let alt_q: &[u8] = if cfg!(target_os = "macos") { b"" } else { b"\x00\x10" };
    assert_eq!(s.heard(), [b"\x00\x3b\x00\x48".as_slice(), alt_q, b"q"].concat());
    s.says("\x1b[=255l");
    s.key(HOT, ch('q'));
    s.key(NONE, named(NamedKey::ArrowUp, KeyCode::ArrowUp));
    assert_eq!(s.heard(), b"\x1b[A");
}

/// README: "The fire moves only while the window has the keyboard". In
/// the background it stands still, however often the window is drawn, and
/// goes on from where it stood.
#[test]
fn the_fire_stands_still_in_the_background() {
    let mut s = Seat::new("fire");
    s.app.dialer_open = true;
    let t0 = Instant::now();
    let at = |app: &mut App, secs: f64| app.fire_time(t0 + Duration::from_secs_f64(secs));
    let start = at(&mut s.app, 0.0);
    assert!((at(&mut s.app, 1.0) - start - 1.0).abs() < 1e-6, "it burns while the window has the keyboard");
    s.app.focused = false;
    let still = at(&mut s.app, 1.25);
    assert_eq!((at(&mut s.app, 2.0), at(&mut s.app, 30.0)), (still, still));
    s.app.focused = true;
    assert_eq!(at(&mut s.app, 31.0), still);
    assert!((at(&mut s.app, 32.0) - still - 1.0).abs() < 1e-6, "and goes on from there");
    // Nor does it burn with only the call on screen.
    s.app.dialer_open = false;
    let now = at(&mut s.app, 33.0);
    assert_eq!(at(&mut s.app, 40.0), now);
}

/// Copy a report: its first line says where the sound goes, or that it has
/// not been opened yet.
#[test]
fn a_report_says_where_the_sound_is() {
    let s = Seat::new("report");
    let report = s.app.report();
    let first = report.lines().next().unwrap();
    assert!(first.ends_with("sound: not opened yet (nothing has played)"), "{first}");
}

/// The status bar on a 40-column screen, or with nine tabs' chips: whole
/// key hints, and a notice whole on a line of its own.
#[test]
fn the_status_bar_ends_at_whole_words() {
    let s = Seat::new("status");
    let tab = &s.app.tabs[0];
    let (line, _) = draw::call_status(tab, None, None, 1, 40);
    assert!(line.chars().count() <= 40, "{line}");
    let hints = line.rsplit('\u{2502}').next().unwrap();
    assert!(hints.ends_with(" Dir") || hints.ends_with(" Hangup") || hints.ends_with(" Upload"), "{line}");
    let (line, _) = draw::call_status(tab, None, None, 1, 80);
    assert!(line.ends_with(" Exit"), "{line}");
    // Hang up is said as it is pressed: on a Mac "Shift-Cmd-H", whole, since
    // Cmd-H there is macOS's own Hide.
    let mac = crate::input::OS == crate::input::Os::Mac;
    assert!(line.contains(if mac { " Shift-Cmd-H Hangup" } else { " H Hangup" }), "{line}");
    // One column too few for all of them: Upload is the one left out.
    let all = line.chars().count();
    let (line, _) = draw::call_status(tab, None, None, 1, all - usize::from(line.contains("Upload")));
    assert!(
        line.contains(" Dir") && line.contains(" Hangup") && line.ends_with(" Exit") && !line.contains("Upload"),
        "{line}"
    );
    let full = "9 calls are open, the most there can be";
    let (line, _) = draw::call_status(tab, Some(full.into()), None, 9, 43);
    assert_eq!(line, format!(" {full}"));
    // A notice has the bar to itself; what the mouse points at is where the
    // keys were.
    let (line, _) = draw::call_status(tab, Some("Copied".into()), None, 1, 80);
    assert_eq!(line, " Copied");
    let (line, _) = draw::call_status(tab, None, Some("https://example.org/".into()), 1, 80);
    assert!(line.contains('\u{2502}') && line.ends_with("\u{2502} https://example.org/"), "{line}");
}

/// During a transfer the bar says how to cancel it, on a 40-column screen
/// too: the words go first, then the BBS's name.
#[test]
fn the_transfer_bar_keeps_esc_on_narrow_screens() {
    let mut s = Seat::with("narrow-transfer", |e| e.name = "Forty columns".into());
    s.file_coming();
    let tab = &s.app.tabs[0];
    let wide = draw::call_status(tab, None, None, 1, 80).0;
    assert_eq!(wide, " Forty columns \u{2502} Kermit transfer in progress \u{2502} Esc cancels");
    for room in [24, 32, 40, 50, 60] {
        let (line, _) = draw::call_status(tab, None, None, 1, room);
        assert!(line.chars().count() <= room && line.contains("Kermit"), "{room}: {line}");
        assert!(line.ends_with(" \u{2502} Esc cancels"), "{room}: {line}");
    }
    assert_eq!(draw::call_status(tab, None, None, 1, 40).0, " Forty columns \u{2502} Kermit \u{2502} Esc cancels");
}

/// A transfer that passed files over says why first, then which (a notice
/// is read a page at a time), and what did go.
#[test]
fn files_passed_over_are_told_why_first() {
    let mut s = Seat::new("skipped");
    let denied = |name: &str| (name.to_string(), "Permission denied".to_string());
    s.app.tabs[0].transfer_direction = Some(Direction::Download);
    let none_saved = Outcome::Skipped { done: vec![], skipped: vec![denied("mid.bin"), denied("small.txt")] };
    let dir = s.app.tabs[0].session.download_dir().display().to_string();
    let said = s.app.describe_outcome(0, &none_saved);
    assert_eq!(said, format!("Permission denied: could not save mid.bin, small.txt in {dir}"));
    s.app.tabs[0].transfer_direction = Some(Direction::Upload);
    let five = Outcome::Skipped {
        done: vec![PathBuf::from("a.txt"), PathBuf::from("c.txt")],
        skipped: ["b", "d", "e", "f", "g"].iter().map(|n| denied(n)).collect(),
    };
    assert_eq!(s.app.describe_outcome(0, &five), "Permission denied: could not send b, d, e and 2 more; 2 uploaded");
}

#[test]
fn a_key_held_as_the_window_came_up_is_not_typed() {
    let mut held = keys::HeldBefore::default();
    let two = letter('2', KeyCode::Digit2);
    let (repeat, up) = (Press { repeat: true, ..two.clone() }, Press { down: false, ..two.clone() });
    // Held as the window came up, and repeating: nothing; up: that is told.
    assert!(!held.is_meant(&two, true));
    assert!(!held.is_meant(&two, false) && !held.is_meant(&repeat, false));
    assert!(held.is_meant(&up, false));
    // Pressed again, it types; so does any other key.
    assert!(held.is_meant(&two, false) && held.is_meant(&repeat, false));
    assert!(held.is_meant(&letter('a', KeyCode::KeyA), false));
    // Up while the window had not the keyboard: forgotten all the same.
    assert!(!held.is_meant(&two, true));
    assert!(held.is_meant(&Press { down: false, ..two.clone() }, true));
    assert!(held.is_meant(&repeat, false));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn alt_and_a_number_on_the_keypad() {
    use KeyCode::*;
    let mut s = Seat::new("number");
    let number = |s: &mut Seat, keys: &[KeyCode]| {
        s.hold(HOT);
        for &k in keys {
            if k == NumLock {
                s.app.on_key(&named(NamedKey::NumLock, k));
                continue;
            }
            let digit = char::from(b'0' + (format!("{k:?}").as_bytes()[6] - b'0'));
            s.app.on_key(&letter(digit, k));
        }
        s.hold(NONE);
        s.heard()
    };
    assert_eq!(number(&mut s, &[Numpad1, Numpad7, Numpad6]), [0xB0]);
    assert_eq!(number(&mut s, &[Numpad0, Numpad2, Numpad3, Numpad3]), [0x82]);
    // Num Lock between the digits is no other key.
    assert_eq!(number(&mut s, &[Numpad1, NumLock, Numpad7, NumLock, Numpad6]), [0xB0]);
    assert_eq!(number(&mut s, &[]), b"");
    s.app.tabs[0].session.term.encoding = Encoding::Utf8;
    assert_eq!(number(&mut s, &[Numpad1, Numpad7, Numpad6]), "\u{2591}".as_bytes());
    // The row over the letters is the macros' still.
    s.app.tabs[0].session.entry.macros = vec!["hi^M".into()];
    s.key(HOT, letter('1', Digit1));
    assert_eq!(s.heard(), b"hi\r");
}

#[test]
fn nothing_is_sent_into_a_file() {
    let mut s = Seat::new("transfer");
    s.has_to_paste("PASTED");
    s.app.tabs[0].session.entry.macros = vec!["MACRO^M".into()];
    s.file_coming();
    s.key(HOT, ch('v'));
    s.key(HOT, letter('1', KeyCode::Digit1));
    s.key(HOT, ch('l'));
    s.click(MouseButton::Right, (5, 5));
    assert_eq!(String::from_utf8_lossy(&s.heard()), "");
    // A macro that was pausing goes on after it.
    s.app.tabs[0].session.cancel_transfer();
    s.app.session_events(0);
    s.heard();
    s.app.tabs[0].macro_steps = vec![crate::macros::Step::Send("later".into())].into();
    s.file_coming();
    s.app.run_macro(0);
    assert!(!s.app.tabs[0].macro_steps.is_empty());
    assert_eq!(String::from_utf8_lossy(&s.heard()), "");
    s.app.tabs[0].session.cancel_transfer();
    s.app.session_events(0);
    s.heard();
    s.app.tabs[0].macro_at = Instant::now();
    s.app.run_macro(0);
    assert_eq!(s.heard(), b"later");
}

#[test]
fn a_paste_goes_where_the_cursor_is() {
    let mut s = Seat::new("paste");
    s.has_to_paste("one\ntwo\n");
    // To the BBS, also from the scrollback, which it returns from.
    s.says(&"line\r\n".repeat(60));
    s.app.tabs[0].scroll = 5;
    s.key(HOT, ch('v'));
    assert_eq!((s.heard(), s.app.scroll()), (b"one\rtwo\r".to_vec(), 0));
    s.key(ModifiersState::SHIFT, named(NamedKey::Insert, KeyCode::Insert));
    assert_eq!(s.heard(), b"one\rtwo\r");
    // Into a question of BadTerm's, and not past it.
    s.has_to_paste("  my.ans \nrest");
    s.key(HOT, ch('s'));
    assert_eq!(s.app.front(), Front::Save);
    s.key(ModifiersState::CONTROL, ch('u'));
    for paste in [(HOT, ch('v')), (ModifiersState::CONTROL, ch('v'))] {
        s.key(paste.0, paste.1);
    }
    s.key(ModifiersState::SHIFT, named(NamedKey::Insert, KeyCode::Insert));
    assert_eq!(s.heard(), b"");
    s.key(NONE, named(NamedKey::Enter, KeyCode::Enter));
    let saved: Vec<_> = std::fs::read_dir(s.home.join("downloads")).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(saved, ["my.ansmy.ansmy.ans"]);
    // Ctrl-V is the BBS's at its own screen.
    s.key(ModifiersState::CONTROL, ch('v'));
    assert_eq!(s.heard(), [0x16]);
}

#[test]
fn a_password_is_pasted_as_it_is() {
    let mut s = Seat::new("secret");
    let mut question = crate::ui::login::tests::sample(false);
    s.app.tabs[0].login = Some(question);
    s.has_to_paste(" pass word \n");
    s.key(HOT, ch('v'));
    assert_eq!(s.app.tabs[0].login.as_ref().unwrap().field.value, " pass word ");
    question = crate::ui::login::tests::sample(false);
    question.echo = true;
    s.app.tabs[0].login = Some(question);
    s.key(HOT, ch('v'));
    assert_eq!(s.app.tabs[0].login.as_ref().unwrap().field.value, "pass word");
    assert_eq!(s.heard(), b"");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_shift_c_and_v_are_not_the_bbss() {
    let mut s = Seat::new("ctrlshift");
    let both = ModifiersState::CONTROL | ModifiersState::SHIFT;
    s.has_to_paste("pasted");
    s.key(both, ch('V'));
    assert_eq!(s.heard(), b"pasted");
    s.key(both, ch('C'));
    assert_eq!(s.heard(), b"", "no Ctrl-C, which stops a listing");
    s.says("\x1b[2JHELLO WORLD");
    s.down((0, 0));
    s.up((4, 0));
    s.has_to_paste("other");
    s.key(both, ch('C'));
    assert_eq!(s.copied(), "HELLO");
}

#[test]
fn the_middle_and_the_right_button_paste() {
    let mut s = Seat::new("buttons");
    s.has_to_paste("usual");
    *s.clipboard.selected.borrow_mut() = "selected".into();
    s.click(MouseButton::Right, (3, 3));
    assert_eq!(s.heard(), b"usual");
    s.click(MouseButton::Middle, (3, 3));
    assert_eq!(s.heard(), b"selected");
    s.app.settings.right_click = RightClick::Nothing;
    s.click(MouseButton::Right, (3, 3));
    assert_eq!(s.heard(), b"");
    // To a BBS that has the mouse they are a press and a release.
    s.says("\x1b[?1000h\x1b[?1006h");
    s.click(MouseButton::Right, (3, 3));
    assert_eq!(s.heard(), b"\x1b[<2;4;4M\x1b[<2;4;4m");
}

#[test]
fn what_is_copied_is_what_was_marked() {
    let mut s = Seat::new("marked");
    s.says("\x1b[2J\x1b[HMARKED TEXT");
    s.down((0, 0));
    s.point((5, 0));
    // The BBS draws over it, and is answered as ever.
    s.says("\x1b[HOTHER STUFF\x1b[6n");
    assert_eq!(s.heard(), b"\x1b[1;12R");
    s.up((10, 0));
    assert_eq!(s.copied(), "MARKED TEXT");
    // Both the clipboard and what the middle button pastes.
    if crate::clipboard::HAS_SELECTED {
        assert_eq!(*s.clipboard.selected.borrow(), "MARKED TEXT");
    }
    assert_eq!((s.app.selection, s.app.drag.is_some()), (None, false));
    // A click alone selects nothing.
    s.has_to_paste("kept");
    s.click(MouseButton::Left, (3, 0));
    assert_eq!((s.copied().as_str(), s.app.selection), ("kept", None));
}

/// 60 numbered lines: the screen shows 37 to 60, the scrollback 1 to 36.
fn sixty_lines(name: &str) -> Seat {
    let mut s = Seat::new(name);
    let text: String = (1..=60).map(|i| format!("line {i:02}\r\n")).collect();
    s.says(&format!("\x1b[2J\x1b[H{text}"));
    s
}

/// "line a" to "line b", and the first letter of the line after, as a drag
/// from the start of one line to the start of another copies them.
fn lines_copied(a: usize, b: usize) -> String {
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    let mut text: Vec<String> = (a..=b).map(|i| format!("line {i:02}")).collect();
    text.push("l".into());
    text.join(nl)
}

/// A drag held above the window scrolls the scrollback down into it and
/// selects on, as in desktop terminals, a line a step; the view stays where
/// it took it, and the copy key copies all of it.
#[test]
fn a_drag_held_past_the_top_scrolls() {
    let mut s = sixty_lines("dragtop");
    s.down((0, 2));
    // Half a row above the window: a line at once, then one a step.
    s.app.on_mouse_move(20.0, 4.0);
    for _ in 0..9 {
        s.app.drag_autoscroll();
    }
    s.app.on_mouse_button(MouseButton::Left, ElementState::Released);
    assert_eq!(s.copied(), lines_copied(27, 38));
    assert_eq!(s.app.scroll(), 10);
    s.has_to_paste("other");
    let (mods, c) = copy_keys();
    s.key(mods, c);
    assert_eq!(s.copied(), lines_copied(27, 38));
    // To the top of the scrollback and no further; back below the text,
    // down to the screen, which is live again when the button is up.
    s.down((0, 24));
    s.app.on_mouse_move(20.0, 4.0);
    for _ in 0..100 {
        s.app.drag_autoscroll();
    }
    assert_eq!(s.app.scroll(), 36);
    s.app.on_mouse_move(20.0, 20.0 + 26.0 * 32.0 + 1.0);
    for _ in 0..100 {
        s.app.drag_autoscroll();
    }
    s.app.on_mouse_button(MouseButton::Left, ElementState::Released);
    assert_eq!(s.app.scroll(), 0);
    // Inside the window it does not scroll.
    s.down((0, 2));
    s.point((0, 1));
    s.app.drag_autoscroll();
    s.up((0, 0));
    assert_eq!((s.app.scroll(), s.copied()), (0, lines_copied(37, 38)));
}

/// The wheel turned during a drag scrolls it on too.
#[test]
fn the_wheel_scrolls_a_drag() {
    let mut s = sixty_lines("dragwheel");
    s.down((0, 23));
    s.point((0, 0));
    s.app.on_wheel(MouseScrollDelta::LineDelta(0.0, 1.0));
    s.app.on_mouse_button(MouseButton::Left, ElementState::Released);
    // Three lines a notch: from line 34, more than the window holds.
    assert_eq!(s.copied(), lines_copied(34, 59));
    assert_eq!(s.app.scroll(), 3);
}

#[test]
fn double_clicks_and_rectangles() {
    let mut s = Seat::new("double");
    s.says("\x1b[2J\x1b[Hone two.three four\r\nabc def.ghijk lmn");
    s.click(MouseButton::Left, (6, 0));
    s.click(MouseButton::Left, (6, 0));
    assert_eq!(s.copied(), "two.three");
    s.click(MouseButton::Left, (6, 0));
    assert_eq!(s.copied(), "one two.three four");
    s.hold(ModifiersState::ALT);
    s.down((4, 0));
    s.up((6, 1));
    // (Windows's clipboard has CR LF between lines.)
    assert_eq!(s.copied(), if cfg!(windows) { "two\r\ndef" } else { "two\ndef" });
    // An address that runs over the end of a row is copied whole.
    s.hold(ModifiersState::empty());
    s.says("\x1b[2J\x1b[1;60Hsee https://example.com/a/very/long/path/to/the/next/row.html ok");
    s.click(MouseButton::Left, (10, 1));
    s.click(MouseButton::Left, (10, 1));
    assert_eq!(s.copied(), "https://example.com/a/very/long/path/to/the/next/row.html");
}

#[test]
fn shift_keeps_the_mouse_and_copies_text() {
    let mut s = Seat::new("shift");
    s.says("\x1b[2J\x1b[H\x1b[1;33mHELLO\x1b[0m");
    // Without the BBS having the mouse, Shift copies with the colors.
    s.hold(ModifiersState::SHIFT);
    s.down((0, 0));
    s.up((4, 0));
    assert!(s.copied().contains("\x1b[0;1;33m"), "{:?}", s.copied());
    // With it, Shift is how text is selected at all.
    s.says("\x1b[?1000h");
    s.down((0, 0));
    s.up((4, 0));
    assert_eq!(s.copied(), "HELLO");
    s.hold(ModifiersState::SHIFT | ModifiersState::CONTROL);
    s.down((0, 0));
    s.up((4, 0));
    assert!(s.copied().contains("HELLO") && s.copied().contains("\x1b["), "{:?}", s.copied());
    assert_eq!(s.heard(), b"");
}

#[test]
fn only_clicks_on_its_screen_are_the_bbss() {
    let mut s = Seat::new("overlay");
    s.says("\x1b[?1000h\x1b[?1006h");
    s.click(MouseButton::Left, (0, 24));
    assert_eq!(s.heard(), b"\x1b[<0;1;25M\x1b[<0;1;25m");
    // The status bar, the border, and BadTerm's own screens.
    s.click(MouseButton::Left, (0, 25));
    s.app.on_mouse_move(3.0, 100.0);
    s.app.on_mouse_button(MouseButton::Left, ElementState::Pressed);
    s.app.on_mouse_button(MouseButton::Left, ElementState::Released);
    for open in
        [|a: &mut App| a.settings_open = true, |a: &mut App| a.help_open = true, |a: &mut App| a.confirm_exit = true]
    {
        open(&mut s.app);
        s.click(MouseButton::Left, (0, 0));
        (s.app.settings_open, s.app.help_open, s.app.confirm_exit) = (false, false, false);
    }
    s.app.tabs[0].download_prompt = Some(DownloadPrompt::new(0));
    s.click(MouseButton::Left, (0, 0));
    s.app.tabs[0].download_prompt = None;
    assert_eq!(s.heard(), b"");
    // One that went down there comes up wherever the mouse is.
    s.down((5, 5));
    s.up((5, 25));
    assert_eq!(s.heard(), b"\x1b[<0;6;6M\x1b[<0;6;25m");
}

#[test]
fn a_rip_area_is_shown_pressed_and_sends_when_let_go_on() {
    let mut s = Seat::with("rip-click", |e| e.encoding = Encoding::Rip);
    // A mouse area over the left half of the graphics, shown inverted while
    // it is held.
    s.says("!|1M0000008V9P1000000left^m\r\n");
    let lit = |s: &Seat| s.app.tabs[s.app.active].session.term.rip().unwrap().pixels()[50 * 640 + 100];
    assert_eq!(lit(&s), 0);
    // Down on it: pressed, and nothing sent yet.
    s.down((10, 5));
    assert_eq!((lit(&s), s.heard()), (15, b"".to_vec()));
    // Up on it: drawn back, and sent.
    s.up((12, 6));
    assert_eq!((lit(&s), s.heard()), (0, b"left\r".to_vec()));
    // Slid off it before letting go: nothing.
    s.down((10, 5));
    s.up((70, 5));
    assert_eq!((lit(&s), s.heard()), (0, b"".to_vec()));
    // Where the pointer is, for the BBS's $X$ and $Y$: about an eighth of
    // the way across and a fifth down.
    s.point((10, 5));
    s.says("!|1\x1b0000$X$ $Y$\r\n");
    let heard = String::from_utf8(s.heard()).unwrap();
    let at: Vec<usize> = heard.split(' ').map(|n| n.parse().unwrap()).collect();
    assert!((60..110).contains(&at[0]) && (40..110).contains(&at[1]), "{heard}");
}

#[test]
fn a_tabs_chip_is_not_the_bbss() {
    let mut s = Seat::new("chips");
    let (id, entry) = (s.app.tabs[0].id, s.app.tabs[0].session.entry.clone());
    s.app.tabs.insert(0, Tab::new(Session::new(entry, 80, 25, session_config(&s.home)), id + 1, None));
    s.app.active = 1;
    s.says("\x1b[?1000h\x1b[?1006h");
    // The first chip, at the start of the status bar.
    s.click(MouseButton::Left, (1, 25));
    assert_eq!((s.app.active, s.heard()), (0, b"".to_vec()));
}

fn session_config(home: &std::path::Path) -> SessionConfig {
    SessionConfig {
        scrollback: 10,
        known_hosts: home.join("known"),
        download_dir: home.join("downloads"),
        ssh_agent: false,
        ssh_key_dir: None,
        modem: Default::default(),
    }
}

/// On a 40-column screen the status bar still says its whole message.
#[test]
fn a_narrow_status_bar_says_it_all() {
    let s = Seat::new("narrow");
    let tab = &s.app.tabs[0];
    let line = |notice: Option<&str>, cols| super::draw::call_status(tab, notice.map(String::from), None, 1, cols).0;
    let said = line(Some("Concealed text shown"), 40);
    assert!(said.ends_with("Concealed text shown") && said.chars().count() <= 40, "{said:?}");
    let help = line(None, 40);
    assert!(help.contains("Help") && help.contains("Hangup") && help.chars().count() <= 40, "{help:?}");
    // At 80 columns, all of it, as before.
    assert!(line(None, 80).contains(&tab.session.entry.name.chars().take(16).collect::<String>()));
    assert!(line(None, 80).contains("Exit"));
}

/// What is being read in the scrollback stays put as the BBS sends more.
#[test]
fn the_scrollback_holds_still_while_more_comes() {
    let mut s = Seat::new("hold");
    let lines: String = (1..=60).map(|i| format!("line {i:03}\r\n")).collect();
    s.says(&lines);
    s.key(ModifiersState::SHIFT, named(NamedKey::PageUp, KeyCode::PageUp));
    let top = |s: &Seat| {
        let tab = &s.app.tabs[0];
        let rows = super::terminal_rows(&tab.session, tab.scroll);
        badterm_core::Screen::row_text(rows[0])
    };
    let before = top(&s);
    assert!(s.app.scroll() > 0 && before.starts_with("line"), "{before:?}");
    let more: String = (61..=68).map(|i| format!("line {i:03}\r\n")).collect();
    s.says(&more);
    assert_eq!(top(&s), before);
    // Back to the live screen, it follows the BBS again.
    s.app.tabs[0].scroll = 0;
    s.says("line 069\r\n");
    assert_eq!(s.app.scroll(), 0);
}

#[test]
fn a_slow_wheel_adds_up() {
    let mut s = Seat::new("wheel");
    s.says(&"line\r\n".repeat(60));
    for _ in 0..8 {
        s.app.on_wheel(MouseScrollDelta::LineDelta(0.0, 0.125));
    }
    assert_eq!(s.app.scroll(), 3);
    // A touchpad, over cells 32 pixels high.
    for _ in 0..10 {
        s.app.on_wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -8.0)));
    }
    assert_eq!(s.app.scroll(), 1);
    // Turned round: what was left over the other way is forgotten.
    s.app.on_wheel(MouseScrollDelta::LineDelta(0.0, 0.34));
    assert_eq!(s.app.scroll(), 2);
    s.app.tabs[0].scroll = 0;
    // To the BBS a report for each notch.
    s.says("\x1b[?1000h\x1b[?1006h");
    s.point((0, 0));
    for _ in 0..8 {
        s.app.on_wheel(MouseScrollDelta::LineDelta(0.0, -0.25));
    }
    assert_eq!(s.heard(), b"\x1b[<65;1;1M\x1b[<65;1;1M");
}

#[test]
fn addresses_open() {
    let mut s = Seat::new("links");
    let key = if cfg!(target_os = "macos") { ModifiersState::SUPER } else { ModifiersState::CONTROL };
    s.says("\x1b[2J\x1b[Hsee https://badterm.com/ now, file:///etc/passwd");
    s.hold(key);
    s.click(MouseButton::Left, (10, 0));
    s.click(MouseButton::Left, (40, 0));
    assert_eq!(*s.opened.borrow(), ["https://badterm.com/"]);
    // Dragged from there it is text being selected.
    s.down((4, 0));
    s.up((8, 0));
    assert_eq!(s.copied(), "https");
    // Also where the BBS has the mouse, which hears of other clicks.
    s.says("\x1b[?1000h\x1b[?1006h");
    s.click(MouseButton::Left, (10, 0));
    let heard = s.heard();
    assert_eq!((s.opened.borrow().len(), heard), (2, b"".to_vec()));
    s.hold(NONE);
    s.click(MouseButton::Left, (10, 0));
    let heard = s.heard();
    assert_eq!((s.opened.borrow().len(), heard), (2, b"\x1b[<0;11;1M\x1b[<0;11;1m".to_vec()));
}

#[test]
fn the_directory_answers_the_mouse() {
    let mut s = Seat::new("dialer");
    s.app.close_tab(0);
    s.app.directory = Directory::default();
    s.app
        .directory
        .merge((0..40).map(|i| Entry::from_address(&format!("raw://127.0.0.1:{}", i + 1)).unwrap()).collect(), true);
    // The idle screen's first key opens it.
    ui::metal::set_art(ui::metal::Art::Alive);
    s.click(MouseButton::Left, (3, 15));
    assert_eq!(s.app.front(), Front::Dialer);
    let mut page = Screen::new(80, 25, 0);
    s.app.dialer.draw(&mut page, &s.app.directory);
    let row = (0..25).find(|&y| Screen::row_text(page.row(y)).contains("127.0.0.1:3 ")).expect("the third entry");
    s.click(MouseButton::Left, (10, row));
    assert!(s.app.tabs.is_empty());
    s.click(MouseButton::Left, (10, row));
    assert_eq!(s.app.tabs.len(), 1);
    assert_eq!(s.app.tabs[0].session.entry.address(), s.app.directory.entries[2].address());
    // The wheel scrolls it, and the right button closes it.
    s.app.dialer_open = true;
    s.app.on_wheel(MouseScrollDelta::LineDelta(0.0, -2.0));
    s.app.dialer.draw(&mut page, &s.app.directory);
    assert!((0..25).all(|y| !Screen::row_text(page.row(y)).contains("127.0.0.1:6 ")));
    s.click(MouseButton::Right, (10, 12));
    assert_eq!(s.app.front(), Front::Terminal);
}

const CTRL: ModifiersState = ModifiersState::CONTROL;

impl Seat {
    /// Quick dial, and this typed into its box, up to Enter.
    fn quick_dial(&mut self, address: &str) {
        self.key(CTRL, ch('i'));
        assert_eq!((self.app.front(), self.app.takes()), (Front::Dialer, Takes::Text), "the box is up");
        self.app.type_text(address);
        self.key(NONE, named(NamedKey::Enter, KeyCode::Enter));
    }

    /// What the directory's page shows.
    fn page(&mut self) -> String {
        let mut page = Screen::new(80, 25, 0);
        self.app.dialer.draw(&mut page, &self.app.directory);
        (0..25).map(|y| Screen::row_text(page.row(y)) + "\n").collect()
    }
}

/// Another BBS, and its address.
fn another() -> (TcpListener, String) {
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("raw://{}", door.local_addr().unwrap());
    (door, at)
}

/// Ctrl-I on the start screen: an address, Enter, and it is called; the
/// directory is as it was. Esc goes back to the start screen, not to a list.
#[test]
fn quick_dial_calls_what_is_typed() {
    let mut s = Seat::new("quick");
    s.app.close_tab(0);
    s.app.directory = Directory::default();
    s.key(CTRL, ch('i'));
    s.key(NONE, named(NamedKey::Escape, KeyCode::Escape));
    assert_eq!(s.app.front(), Front::Idle);
    // Nothing typed is nothing to call.
    s.quick_dial("");
    assert_eq!(s.app.front(), Front::Idle);
    let (door, at) = another();
    s.quick_dial(&format!("  {at} "));
    door.accept().unwrap();
    s.until(|app| app.in_call());
    assert_eq!((s.app.front(), s.app.tabs.len()), (Front::Terminal, 1));
    assert!(s.app.directory.entries.is_empty());
    // The directory opens on its list, and stays open while it is used.
    s.key(HOT, ch('d'));
    s.key(NONE, named(NamedKey::ArrowDown, KeyCode::ArrowDown));
    assert_eq!(s.app.front(), Front::Dialer);
    assert!(s.app.dialer.is_listing());
}

/// The start screen's own line for it is there to be clicked, with the art
/// and without.
#[test]
fn quick_dial_is_on_the_start_screen() {
    let mut s = Seat::new("quickidle");
    s.app.close_tab(0);
    ui::metal::set_art(ui::metal::Art::Alive);
    s.click(MouseButton::Left, (3, 16));
    assert!(s.page().contains("Quick Dial"));
    s.click(MouseButton::Right, (3, 16));
    assert_eq!(s.app.front(), Front::Idle);
}

/// In a call the box asks for no more than it must: the BBS hears nothing of
/// it, Esc goes back to the call, and Tab is still Tab.
#[test]
fn quick_dial_in_a_call() {
    let mut s = Seat::new("quickcall");
    s.key(CTRL, ch('i'));
    // (Held a moment too long, it is still one box.)
    s.key(CTRL, ch('i'));
    s.key(NONE, named(NamedKey::Escape, KeyCode::Escape));
    assert_eq!(s.app.front(), Front::Terminal);
    s.key(NONE, named(NamedKey::Tab, KeyCode::Tab));
    s.key(CTRL, ch('h'));
    assert_eq!(s.heard(), b"\t\x08");
    // The call that is on is not dropped unasked; no is back to it.
    let (door, at) = another();
    s.quick_dial(&at);
    assert!(s.page().contains("still connected"));
    s.key(NONE, ch('n'));
    assert_eq!((s.app.front(), s.app.tabs.len()), (Front::Terminal, 1));
    s.quick_dial(&at);
    s.key(NONE, ch('t'));
    door.accept().unwrap();
    s.until(|app| app.in_call());
    assert_eq!((s.app.front(), s.app.tabs.len()), (Front::Terminal, 2));
    assert_eq!(s.heard(), b"");
}

/// An address that is none stays in the box, which says so, and is put right
/// there.
#[test]
fn quick_dial_keeps_a_wrong_address() {
    let mut s = Seat::new("quickwrong");
    s.app.close_tab(0);
    let (door, at) = another();
    let wrong = at.replace("raw://", "raw//");
    s.quick_dial(&wrong);
    let page = s.page();
    assert!(page.contains("Not an address to call") && page.matches(&wrong).count() == 2, "{page}");
    s.key(NONE, named(NamedKey::Home, KeyCode::Home));
    (0..3).for_each(|_| s.key(NONE, named(NamedKey::ArrowRight, KeyCode::ArrowRight)));
    s.app.type_text(":");
    assert!(!s.page().contains("Not an address"));
    s.key(NONE, named(NamedKey::Enter, KeyCode::Enter));
    door.accept().unwrap();
    assert_eq!(s.app.tabs.len(), 1);
}

/// A game that asked for the keys themselves has Ctrl held to fire, and I to
/// steer with.
#[test]
fn quick_dial_is_not_in_a_games_way() {
    for (on, off) in [("\x1b[=1h", "\x1b[=1l"), ("\x1b[>1u", "\x1b[<u")] {
        let mut s = Seat::new(if on.ends_with('h') { "quickgame" } else { "quickkitty" });
        s.says(on);
        s.heard();
        s.key(CTRL, ch('i'));
        assert_eq!(s.app.front(), Front::Terminal, "{on:?}");
        assert!(!s.heard().is_empty(), "{on:?}");
        s.says(off);
        s.key(CTRL, ch('i'));
        assert_eq!(s.app.front(), Front::Dialer, "{off:?}");
    }
}

/// Alt-D in the box is the directory; and an entry being written there is
/// neither lost to quick dial, nor typed over by it.
#[test]
fn quick_dial_and_the_directory() {
    let mut s = Seat::new("quickdir");
    s.key(CTRL, ch('i'));
    s.key(HOT, ch('d'));
    assert!(s.app.front() == Front::Dialer && s.app.dialer.is_listing());
    // From the list, Esc is back to the list.
    s.key(CTRL, ch('i'));
    s.key(NONE, named(NamedKey::Escape, KeyCode::Escape));
    assert!(s.app.front() == Front::Dialer && s.app.dialer.is_listing());
    s.key(NONE, ch('a'));
    s.app.type_text("Half a name");
    s.key(CTRL, ch('i'));
    assert!(s.page().contains("Half a name") && !s.page().contains("Quick Dial"));
    // Behind a call it waits, and is there again after.
    s.key(HOT, ch('d'));
    assert_eq!(s.app.front(), Front::Terminal);
    s.key(CTRL, ch('i'));
    assert!(s.page().contains("Quick Dial"));
    s.key(NONE, named(NamedKey::Escape, KeyCode::Escape));
    assert_eq!(s.app.front(), Front::Terminal);
    s.key(HOT, ch('d'));
    assert!(s.page().contains("Half a name"));
}

/// Whose call an address is: none of an entry's names and passwords go with
/// another account's; its login to SSH is not another account's; and a
/// password in the address is the one to try.
#[test]
fn an_address_logs_in_as_who_it_says() {
    let mut s = Seat::new("quickwho");
    s.app.settings.entry_screen = (80, 50);
    let mut e = Entry::from_address("ssh://alice:hers@bbs.example.org").unwrap();
    (e.ssh_user, e.system_password, e.keychain, e.system_keychain) = ("bbs".into(), "sysop's".into(), true, true);
    s.app.directory = Directory::default();
    s.app.directory.merge(vec![e], true);
    s.app.directory.entries[0].password = "hers".into();
    s.app.directory.entries[0].system_password = "sysop's".into();
    let who = |s: &Seat, a: &str| {
        let (e, i) = s.app.entry_for_address(Entry::from_address(a).unwrap());
        (e, i.is_some())
    };
    let (e, known) = who(&s, "ssh://guest@bbs.example.org");
    assert_eq!((e.username.as_str(), known, e.rows), ("guest", false, 25));
    let theirs = [&e.password, &e.system_password, &e.ssh_user, &e.id];
    assert!(theirs.iter().all(|x| x.is_empty()) && !e.keychain && !e.system_keychain, "{e:?}");
    let (e, known) = who(&s, "ssh://bbs@bbs.example.org");
    assert_eq!((e.username.as_str(), e.ssh_user.as_str(), known), ("alice", "bbs", true));
    let (e, known) = who(&s, "ssh://Alice:new@bbs.example.org");
    assert_eq!((e.password.as_str(), e.keychain, known), ("new", false, true));
    let (e, known) = who(&s, "ssh://bbs.example.org");
    assert_eq!((e.password.as_str(), known), ("hers", true));
    // One nobody has is as a new entry would be.
    let (e, known) = who(&s, "ssh://other.example.org");
    assert_eq!((e.rows, known), (50, false));
}

/// Over Settings with Help on top, the box is in front, and what is typed is
/// typed there; over the art, the key only closes Help.
#[test]
fn quick_dial_from_help() {
    let mut s = Seat::new("quickhelp");
    s.key(HOT, ch('o'));
    s.key(HOT, ch('z'));
    s.key(CTRL, ch('i'));
    assert!(s.app.front() == Front::Dialer && s.page().contains("Quick Dial"));
    s.key(NONE, named(NamedKey::Escape, KeyCode::Escape));
    assert_eq!(s.app.front(), Front::Terminal);
    s.key(HOT, ch('f'));
    assert_eq!(s.app.front(), Front::Picker);
    s.key(HOT, ch('z'));
    s.key(CTRL, ch('i'));
    assert_eq!(s.app.front(), Front::Picker);
}

/// An entry half written is there after a call made over it has ended, and
/// after a link's question; Alt-N at that question is the new tab.
#[test]
fn a_call_leaves_the_entry_being_written() {
    let mut s = Seat::new("quickhalf");
    s.app.settings.offer_to_save = true;
    s.key(HOT, ch('d'));
    s.key(NONE, ch('a'));
    s.app.type_text("Half a name");
    let (door, at) = another();
    // A link, and no to it: back to the form it came over.
    s.app.dial_address(Entry::from_address(&at).unwrap());
    assert!(s.page().contains("still connected"));
    s.key(NONE, ch('n'));
    assert!(s.app.front() == Front::Dialer && s.page().contains("Half a name"));
    // From the call, no is back to the call.
    s.key(HOT, ch('d'));
    s.app.dial_address(Entry::from_address(&at).unwrap());
    s.key(NONE, ch('n'));
    assert_eq!(s.app.front(), Front::Terminal);
    s.quick_dial(&at);
    s.key(HOT, ch('n'));
    door.accept().unwrap();
    s.until(|app| app.tabs[1].session.was_connected());
    assert_eq!((s.app.front(), s.app.tabs.len()), (Front::Terminal, 2));
    s.app.hang_up();
    s.key(HOT, ch('d'));
    let page = s.page();
    assert!(page.contains("Half a name"), "{page}");
}

/// On an Atari's BBS Ctrl-I is a character of its own, and Tab another.
#[test]
fn ctrl_i_is_an_ataris() {
    let mut s = Seat::with("quickatari", |e| e.encoding = Encoding::Atascii);
    s.key(CTRL, ch('i'));
    assert_eq!((s.app.front(), s.heard()), (Front::Terminal, b"\x09".to_vec()));
}

/// The BBS starts a file while an address is being typed: the file has the
/// screen, and the directory is itself again after.
#[test]
fn quick_dial_gives_way_to_a_file() {
    let mut s = Seat::new("quickfile");
    s.key(CTRL, ch('i'));
    s.app.type_text("half.an.addr");
    s.file_coming();
    s.app.session_events(0);
    assert_eq!(s.app.front(), Front::Transfer);
    s.key(HOT, ch('d'));
    assert!(s.app.front() == Front::Dialer && s.app.dialer.is_listing());
    s.key(NONE, named(NamedKey::ArrowDown, KeyCode::ArrowDown));
    assert_eq!(s.app.front(), Front::Dialer);
}

/// An address the directory has is that entry's call, settings, login and
/// all; one that names another account is that account's.
#[test]
fn quick_dial_knows_the_directory() {
    let mut s = Seat::new("quickknown");
    s.app.close_tab(0);
    let (_door, at) = another();
    let mut e = Entry::from_address(&at).unwrap();
    (e.name, e.username, e.password, e.ice) = ("Home".into(), "me".into(), "mine".into(), Some(true));
    s.app.directory = Directory::default();
    s.app.directory.merge(vec![e], true);
    s.quick_dial(&at);
    let e = &s.app.tabs[0].session.entry;
    assert_eq!((e.name.as_str(), e.username.as_str(), s.app.tabs[0].index), ("Home", "me", Some(0)));
    s.app.close_tab(0);
    s.quick_dial(&at.replace("raw://", "raw://ME@"));
    assert_eq!(s.app.tabs[0].index, Some(0));
    s.app.close_tab(0);
    s.quick_dial(&at.replace("raw://", "raw://guest@"));
    let e = &s.app.tabs[0].session.entry;
    assert_eq!((e.username.as_str(), e.password.as_str(), s.app.tabs[0].index), ("guest", "", None));
    assert_eq!(e.ice, Some(true), "shown as that BBS is");
}

/// Without a keychain, the SSH login's "remember" says the password goes
/// into the directory file before the first one is remembered, not after.
#[test]
fn remember_says_where_the_password_goes() {
    let mut s = Seat::new("keychain");
    s.app.secrets = Rc::new(Memory { broken: true, ..Memory::default() });
    assert!(!s.app.keychain_works());
    let mut s = Seat::new("keychain-there");
    assert!(s.app.keychain_works());
    // Once it has failed, it is not asked again.
    s.app.secrets = Rc::new(Memory { broken: true, ..Memory::default() });
    s.app.keychain_ok = Some(false);
    assert!(!s.app.keychain_works());
}

/// A damaged directory and settings file are each kept beside it, and the
/// window says where, in full: the names are on the screen, not cut off.
#[test]
fn a_damaged_files_copy_is_named_whole() {
    let home = std::env::temp_dir()
        .join(format!("badterm-app-damaged-{}", std::process::id()))
        .join("a-folder-with-a-name-as-long-as-some-peoples-home-folders-are")
        .join("BadTerm");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("settings.toml"), "check_updates = false\nsplash = false\ncrt = \"amb").unwrap();
    std::fs::write(home.join("dialer.toml"), "version = 1\n\n[[entry]]\nname = \"A\"\nhost = \"a.exa").unwrap();
    let (tell, _events) = channel();
    let mut app = App::new(Proxy::Test(tell), paths(&home), None, None);
    assert!(app.dialer_open);
    let mut page = Screen::new(80, 25, 0);
    app.dialer.draw(&mut page, &app.directory);
    let shown: String = (0..25).map(|y| Screen::row_text(page.row(y)) + "\n").collect();
    for file in ["dialer.toml", "settings.toml"] {
        let kept = std::fs::read_dir(&home)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with(&format!("{file}.bad-")))
            .unwrap_or_else(|| panic!("{file} kept"));
        assert!(shown.contains(&kept), "{kept}: {shown}");
    }
    std::fs::remove_dir_all(home.parent().unwrap().parent().unwrap()).unwrap();
}

/// An entry with a protocol only a newer BadTerm has is not called as
/// telnet (with its login): the user is told why.
#[test]
fn a_newer_badterms_protocol_is_not_called_as_another() {
    let mut s = Seat::new("newer-protocol");
    s.app.close_tab(0);
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    door.set_nonblocking(true).unwrap();
    let port = door.local_addr().unwrap().port();
    let text = format!(
        "[[entry]]\nname = \"W\"\nhost = \"127.0.0.1\"\nport = {port}\nprotocol = \"websocket\"\nusername = \"me\"\n\
         password = \"hunter2\"\n"
    );
    s.app.directory = Directory::from_table(text.parse().unwrap());
    s.app.dialer_open = true;
    s.app.dialer_action(Action::Connect(0));
    assert!(s.app.tabs.is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert!(door.accept().is_err(), "nothing called it");
    let mut page = Screen::new(80, 25, 0);
    s.app.dialer.draw(&mut page, &s.app.directory);
    let shown: String = (0..25).map(|y| Screen::row_text(page.row(y)) + "\n").collect();
    assert!(shown.contains("newer BadTerm") && shown.contains("websocket"), "{shown}");
}

#[test]
fn the_close_button_asks_in_a_call() {
    let mut s = Seat::new("close");
    s.app.close_window();
    assert_eq!((s.app.front(), s.app.quit), (Front::Exit, false));
    s.key(NONE, ch('n'));
    assert_eq!((s.app.front(), s.app.quit), (Front::Terminal, false));
    s.app.close_window();
    s.key(NONE, ch('y'));
    assert!(s.app.quit);
}

/// A change the directory's file would not take (a full disk, a folder
/// closed to writing) is not lost without a word: exiting asks, and says
/// what it loses; once the folder takes it again it is saved, before the
/// question or at exit. (Unix: a folder closed to writing; not as root.)
#[cfg(unix)]
#[test]
fn a_change_not_saved_is_not_lost_unasked() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Seat::new("unsaved");
    s.app.close_tab(0);
    let home = s.home.clone();
    let open = |mode| std::fs::set_permissions(&home, std::fs::Permissions::from_mode(mode)).unwrap();
    open(0o500);
    if std::fs::write(home.join("probe"), "").is_ok() {
        return open(0o700);
    }
    let in_file =
        |name: &str| Directory::load(&home.join("dialer.toml")).unwrap().entries.iter().any(|e| e.name == name);
    let held = |name: &str| Entry { name: name.into(), ..Entry::from_address("held.example").unwrap() };
    s.app.directory.add(held("Held"));
    s.app.save_directory();
    assert!(s.app.directory_file.unsaved() && !in_file("Held"));
    // The close button asks, and the question says what exiting loses.
    s.app.close_window();
    assert_eq!((s.app.front(), s.app.quit), (Front::Exit, false));
    assert_eq!(s.app.exit_question(), "The dialing directory's changes could not be saved: exiting loses them.");
    s.key(NONE, ch('n'));
    // The folder takes it again: Alt-X saves it first, and then asks only
    // the usual.
    open(0o700);
    s.key(HOT, ch('x'));
    assert_eq!((s.app.front(), s.app.exit_question().as_str()), (Front::Exit, ""));
    assert!(!s.app.directory_file.unsaved() && in_file("Held"));
    assert_eq!(
        s.app.notices.back().map(|(n, ..)| n).or(s.app.notice.as_ref().map(|(n, _)| n)).unwrap(),
        "The dialing directory is saved now."
    );
    s.key(NONE, ch('n'));
    // And as BadTerm exits.
    open(0o500);
    s.app.directory.add(held("Later"));
    s.app.save_directory();
    open(0o700);
    assert!(s.app.directory_file.unsaved() && !in_file("Later"));
    s.app.directory_at_exit();
    assert!(!s.app.directory_file.unsaved() && in_file("Later"));
}

/// However many bells a BBS sends, the screen flashes at most twice a second.
#[test]
fn twenty_bells_a_second_flash_twice() {
    let start = Instant::now();
    let mut last = None;
    let at = |i: u64| start + Duration::from_millis(50 * i);
    assert_eq!((0..20).filter(|&i| call::due(&mut last, at(i), FLASH_GAP)).count(), 2);
    assert!(BELL_GAP < FLASH_GAP);
}

/// The first window is as big to the eye on a Mac or a 4K screen as on any
/// other, and fits a small laptop's.
#[test]
fn the_first_window_fits_the_monitor() {
    let size = |monitor| match first_size((640, 416), monitor) {
        winit::dpi::Size::Logical(s) => (s.width, s.height),
        winit::dpi::Size::Physical(s) => (f64::from(s.width), f64::from(s.height)),
    };
    assert_eq!(size(Some(((1366, 768), 1.0))), (640.0, 416.0));
    assert_eq!(size(Some(((1920, 1080), 1.0))), (1280.0, 832.0));
    // 4K at 200%: four times the picture in pixels.
    assert_eq!(size(Some(((3840, 2160), 2.0))), (1280.0, 832.0));
    // A MacBook's Retina screen: three times.
    assert_eq!(size(Some(((2880, 1800), 2.0))), (960.0, 624.0));
    assert_eq!(size(Some(((800, 480), 1.0))), (640.0, 416.0));
    assert_eq!(size(None), (1280.0, 832.0));
}

/// A link the BBS made opens with a click, and says where it goes first.
#[test]
fn links_the_bbs_made() {
    let mut s = Seat::new("osc8");
    s.says("\x1b[2J\x1b[H\x1b]8;;https://example.org/door\x1b\\Visit\x1b]8;;\x1b\\ us");
    s.point((2, 0));
    assert!(s.app.hover.as_deref().is_some_and(|h| h.starts_with("https://example.org/door")), "{:?}", s.app.hover);
    s.click(MouseButton::Left, (2, 0));
    s.click(MouseButton::Left, (7, 0));
    assert_eq!(*s.opened.borrow(), ["https://example.org/door"]);
    s.point((7, 0));
    assert_eq!(s.app.hover, None);
    // Where the BBS has the mouse, with Ctrl (Cmd on a Mac).
    s.says("\x1b[?1000h\x1b[?1006h");
    s.click(MouseButton::Left, (2, 0));
    assert_eq!(s.opened.borrow().len(), 1);
    s.hold(if cfg!(target_os = "macos") { ModifiersState::SUPER } else { ModifiersState::CONTROL });
    s.click(MouseButton::Left, (2, 0));
    assert_eq!(s.opened.borrow().len(), 2);
}

/// A window put flush with a screen's edge opens there again; one on a
/// monitor that has gone does not.
#[test]
fn a_window_at_the_edge_keeps_its_place() {
    let screen = ((0, 0), (1920, 1080));
    assert!(title_bar_on((-7, 0), 640, screen));
    assert!(title_bar_on((1300, 1040), 640, screen));
    assert!(!title_bar_on((-1900, 40), 640, screen));
    assert!(!title_bar_on((1850, 40), 640, screen));
    assert!(!title_bar_on((100, 1070), 640, screen));
    assert!(title_bar_on((-1900, 40), 640, ((-1920, 0), (1920, 1080))));
}

/// The bar answers the key just pressed: a notice about something over
/// ("choose a BBS", the directory closed again) leaves the bar, and the same
/// one twice is shown once, not twice in turn.
#[test]
fn stale_and_repeated_notices_leave_the_bar() {
    let mut s = Seat::new("stale");
    let bar = |app: &mut App| {
        app.draw_status();
        Screen::row_text(app.status.row(0)).trim_end().to_string()
    };
    for _ in 0..4 {
        s.key(HOT, ch('n'));
        assert!(s.app.dialer_open && bar(&mut s.app).contains("Choose a BBS to call in a new tab"));
        s.key(NONE, named(NamedKey::Escape, KeyCode::Escape));
        assert!(!s.app.dialer_open);
    }
    assert!(!bar(&mut s.app).contains("Choose a BBS"), "{}", bar(&mut s.app));
    assert!(s.app.notices.is_empty(), "{:?}", s.app.notices);
    // The same twice: once, for longer; another after it still waits its turn.
    s.app.notify("Copied");
    s.app.notify("Copied");
    s.app.notify("Pasted");
    s.app.notify("Pasted");
    assert_eq!((bar(&mut s.app).as_str(), s.app.notices.len()), (" Copied", 1));
}

/// Two notices at once (a new SSH host key, and the old encryption its
/// board has) both show, each for long enough to read; one longer than the
/// bar shows a bar at a time, so a fingerprint is seen whole.
/// With no call on, a notice is read whole too: a settings file that could
/// not be saved is named, the folder and all.
#[test]
fn a_notice_without_a_call_is_seen_whole() {
    let mut s = Seat::new("idle-notice");
    s.app.close_tab(0);
    let bar = |app: &mut App| {
        app.draw_status();
        Screen::row_text(app.status.row(0)).trim_end().to_string()
    };
    assert!(bar(&mut s.app).starts_with(" Not connected \u{2502} "));
    let said = "Could not save the settings: writing /home/somebody/.config/badterm/settings.toml: Permission \
                denied (os error 13)";
    s.app.notify(said);
    let mut later = Instant::now();
    let mut seen = vec![bar(&mut s.app)];
    while !s.app.notices.is_empty() {
        later += NOTICE_READ;
        s.app.next_notice(later);
        seen.push(bar(&mut s.app));
    }
    let read: Vec<&str> = seen.iter().map(|line| line.trim()).collect();
    assert_eq!(read.join(" "), said, "{seen:#?}");
}

#[test]
fn notices_take_turns_and_are_seen_whole() {
    let mut s = Seat::new("notices");
    let bar = |app: &mut App| {
        app.draw_status();
        Screen::row_text(app.status.row(0)).trim_end().to_string()
    };
    let fingerprint = "SHA256:XBnz3pHUtBYCbx0eK4aOiURMn1VXP7rv4tUGaDZTvpo";
    s.app.notify(format!("Trusted new SSH host key for bbs.example.org: {fingerprint}"));
    s.app.notify("Old encryption with bbs.example.org (diffie-hellman-group-exchange-sha1): it has nothing newer");
    assert_eq!(bar(&mut s.app), " Trusted new SSH host key for bbs.example.org:");
    // Not yet: the first is still being read.
    s.app.next_notice(Instant::now() + Duration::from_millis(500));
    assert_eq!(bar(&mut s.app), " Trusted new SSH host key for bbs.example.org:");
    let mut later = Instant::now();
    let mut seen = vec![bar(&mut s.app)];
    for _ in 0..3 {
        later += NOTICE_READ;
        s.app.next_notice(later);
        seen.push(bar(&mut s.app));
    }
    assert_eq!(
        seen,
        [
            " Trusted new SSH host key for bbs.example.org:".to_string(),
            format!(" {fingerprint}"),
            " Old encryption with bbs.example.org (diffie-hellman-group-exchange-sha1): it".into(),
            " has nothing newer".into(),
        ]
    );
    assert!(ui::wrap("one two", 78) == ["one two"] && ui::wrap("", 10) == [""]);
    assert_eq!(ui::wrap("abcdefghij klm", 4), ["abcd", "efgh", "ij", "klm"]);
}

/// A BBS that plays its goodbye tune in the foreground and hangs up at once:
/// the tune is heard whole and the text after it shown before the call is
/// over (here, before the directory offers to keep the BBS), as in SyncTERM.
#[test]
fn a_goodbye_tune_plays_before_the_call_ends() {
    let mut s = Seat::new("goodbye");
    s.bbs.write_all(b"Logging off\r\n\x1b[|MF T255 L32 CDE\x0eBYE").unwrap();
    s.bbs.shutdown(std::net::Shutdown::Both).unwrap();
    s.until(|app| app.tabs[0].session.state == State::Closed);
    let said = |app: &App| Screen::row_text(app.tabs[0].session.term.screen.row(1)).trim_end().to_string();
    // Hung up, and the tune still playing: the call goes on to its end.
    assert!(s.app.tabs[0].ending && !s.app.dialer_open);
    assert_eq!(said(&s.app), "");
    let start = Instant::now();
    while !s.app.dialer_open {
        assert!(start.elapsed() < Duration::from_secs(5), "the call never ended");
        std::thread::sleep(Duration::from_millis(10));
        s.app.tabs[0].session.tick();
        s.app.session_events(0);
    }
    // Over once the tune was: its text shown, and the BBS worth keeping.
    assert!(start.elapsed() >= Duration::from_millis(50), "{:?}", start.elapsed());
    assert_eq!(said(&s.app), "BYE");
    assert!(!s.app.tabs[0].ending);
}

/// What the BBS asked of its cache is answered as soon as it is found, with
/// nothing more coming from the BBS to wake the window; and what it said last
/// before it hung up is still done, and kept.
#[test]
fn the_cache_answers_by_itself() {
    let mut s = Seat::new("cache");
    s.says("\x1b_SyncTERM:C;S;a;YQ==\x1b\\\x1b_SyncTERM:C;L\x1b\\\x1b[5n");
    let mut heard = s.heard();
    while !heard.ends_with(b"\x1b[0n") {
        s.next();
        heard.extend(s.heard());
    }
    assert_eq!(heard, b"\x1b_SyncTERM:C;L\na\t0cc175b9c0f1b6a831c399e269772661\n\x1b\\\x1b[0n");
    // A picture that fills the screen, from the cache.
    let last = b"\x1b_SyncTERM:C;S;b;UDYgMSAxIDI1NSD/AAA=\x1b\\\x1b_SyncTERM:C;DrawPPM;ZX=640;ZY=400;b\x1b\\bye";
    s.bbs.write_all(last).unwrap();
    s.bbs.shutdown(std::net::Shutdown::Both).unwrap();
    s.until(|app| app.dialer_open);
    let screen = &s.app.tabs[0].session.term.screen;
    assert_eq!((screen.pixel_at(100, 100), Screen::row_text(screen.row(0)).trim_end()), (0xFF0000, "bye"));
    let kept = s.app.paths.bbs_cache.join(call::cache_folder(&s.app.tabs[0].session.entry));
    s.app.tabs.clear();
    badterm_core::syncterm::finish(Duration::from_secs(10));
    assert!(kept.join("b").is_file());
}

/// A switch pressed again and again (Alt-M round its three settings) says at
/// once what it is now, as 1.0 did: what an earlier press said is not true
/// any more, on the bar or waiting its turn. Other notices keep their turns.
#[test]
fn a_switch_says_at_once_where_it_is() {
    let mut s = Seat::new("switch");
    let bar = |app: &mut App| {
        app.draw_status();
        Screen::row_text(app.status.row(0)).trim_end().to_string()
    };
    for _ in 0..3 {
        s.key(HOT_M, ch('m'));
    }
    assert_eq!(s.app.settings.music, Music::On);
    assert_eq!(bar(&mut s.app), " BBS sound and music on");
    // Nothing older takes its turn after it.
    s.app.next_notice(Instant::now() + NOTICE_READ);
    assert_eq!(bar(&mut s.app), " BBS sound and music on");
    assert!(s.app.notices.is_empty());
    // A notice of another kind waits for its turn, and keeps it.
    s.app.notify("The BBS stopped waiting for the upload");
    s.key(HOT_M, ch('m'));
    assert_eq!(bar(&mut s.app), " BBS sound and music on, including ESC[M");
    s.app.next_notice(Instant::now() + NOTICE_READ);
    assert_eq!(bar(&mut s.app), " The BBS stopped waiting for the upload");
}

/// A script run with Alt-J at a question already asked answers it: its
/// first wait sees what is left of the cursor, as the login check does.
#[test]
fn a_script_run_at_the_prompt_answers_it() {
    let mut s = Seat::new("script-at-prompt");
    s.says("Welcome to Evening BBS\r\n\r\nLogin: ");
    s.heard();
    let script = s.home.join("scripts").join("login.rhai");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "if wait(\"Login:\", 2) { send(user() + \"\\r\"); } else { send(\"missed\"); }").unwrap();
    s.app.run_script(0, &script);
    let until = Instant::now() + Duration::from_secs(10);
    while s.app.tabs[0].script.is_some() && Instant::now() < until {
        if let Ok(UserEvent::Script(id)) = s.events.recv_timeout(Duration::from_millis(100)) {
            s.app.poll_script(id);
        }
    }
    assert_eq!(String::from_utf8_lossy(&s.heard()), "caller\r");
    // Only the question waiting: one answered already is not seen again.
    s.says("caller\r\nPassword: ");
    std::fs::write(&script, "if wait(\"Login:\", 1) { send(\"again\"); } else { send(\"no\"); }").unwrap();
    s.app.run_script(0, &script);
    let until = Instant::now() + Duration::from_secs(10);
    while s.app.tabs[0].script.is_some() && Instant::now() < until {
        if let Ok(UserEvent::Script(id)) = s.events.recv_timeout(Duration::from_millis(100)) {
            s.app.poll_script(id);
        }
    }
    assert_eq!(String::from_utf8_lossy(&s.heard()), "no");
}

/// A call's notice still on the bar once another call is on screen says
/// which call it is about, as one raised off screen does.
#[test]
fn a_notice_names_its_call_once_another_is_shown() {
    let mut s = Seat::with("notice-tab", |e| e.name = "Evening BBS".into());
    let (id, entry) = (s.app.tabs[0].id, s.app.tabs[0].session.entry.clone());
    let other = Entry { name: "Night BBS".into(), ..entry };
    let mut night = Session::new(other, 80, 25, session_config(&s.home));
    night.state = State::Connected;
    s.app.tabs.push(Tab::new(night, id + 1, None));
    let bar = |app: &mut App| {
        app.draw_status();
        Screen::row_text(app.status.row(0)).trim_end().to_string()
    };
    s.app.notify_from(0, "Capturing to Evening_BBS-2026-12-17-123056.ans");
    assert!(
        bar(&mut s.app).ends_with("\u{2502} Capturing to Evening_BBS-2026-12-17-123056.ans"),
        "{}",
        bar(&mut s.app)
    );
    s.app.show_tab(1);
    assert!(
        bar(&mut s.app).ends_with("\u{2502} Evening BBS (tab 1): Capturing to Evening_BBS-2026-12-17-123056.ans"),
        "{}",
        bar(&mut s.app)
    );
    // Back on its own call, as it was.
    s.app.show_tab(0);
    assert!(
        bar(&mut s.app).ends_with("\u{2502} Capturing to Evening_BBS-2026-12-17-123056.ans"),
        "{}",
        bar(&mut s.app)
    );
    // One still waiting its turn, too.
    s.app.notify_from(0, "Downloaded EVENING.ANS");
    s.app.show_tab(1);
    s.app.next_notice(Instant::now() + NOTICE_READ);
    assert!(bar(&mut s.app).ends_with("\u{2502} Evening BBS (tab 1): Downloaded EVENING.ANS"), "{}", bar(&mut s.app));
}

/// One install at a time, and none thrown away: a check's answer (as at
/// the start, or a day later), the directory closed and opened again, or U
/// pressed again leave the one on its way as it is. And its line in the
/// directory counts the seconds, drawn from where it is at each time.
#[test]
fn an_install_on_its_way_is_left_to_go_on() {
    let mut s = Seat::new("one-install");
    let line = |app: &mut App| {
        app.redraw();
        app.dialer.news.clone().map(|(text, _)| text).unwrap_or_default()
    };
    s.app.dialer_open = true;
    s.app.install = Some(updater::Install::Program(s.home.join("bin").join("badterm")));
    let since = Instant::now() - Duration::from_secs(20);
    let installing = updater::State::Installing { what: "copying it", since };
    for state in [updater::State::Getting(40), installing.clone()] {
        s.app.update = Some(("9.9.9".into(), state.clone()));
        s.app.update_found("9.9.10".into(), None);
        s.app.dialer_action(dialer_ui::Action::Close);
        s.app.dialer_open = true;
        s.app.update_key();
        assert_eq!(s.app.update, Some(("9.9.9".to_string(), state)));
        assert!(s.app.install.is_some());
    }
    // (Its time taken afresh: a slow seat must not make it 21 s.)
    let ago = |what| updater::State::Installing { what, since: Instant::now() - Duration::from_secs(20) };
    s.app.update_heard(ago("copying it"));
    assert_eq!(line(&mut s.app), "Installing BadTerm 9.9.9: copying it, 20 s");
    // Where it is at next, when it says.
    s.app.update_heard(ago("putting it in place"));
    assert_eq!(line(&mut s.app), "Installing BadTerm 9.9.9: putting it in place, 20 s");
    s.app.update_heard(updater::State::Failed("codesign did not finish in 2 minutes".into()));
    assert_eq!(line(&mut s.app), "BadTerm was not updated (codesign did not finish in 2 minutes): U tries again");
    // Failed, it waits for the user: a newer one found takes its place.
    s.app.update_found("9.9.10".into(), None);
    assert_eq!(s.app.update, Some(("9.9.10".to_string(), updater::State::Available)));
    let started = s.events.try_iter().any(|e| matches!(e, UserEvent::Update(_) | UserEvent::UpdateAvailable(..)));
    assert!(!started, "no update was started");
}
