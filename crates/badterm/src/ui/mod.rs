//! Built-in text-mode user interface, drawn with CP437 glyphs into a
//! [`Screen`] so it renders exactly like BBS content.

pub mod art;
pub mod dialer;
pub mod files;
pub mod help;
pub mod login;
pub mod macro_edit;
pub mod metal;
pub mod save;
pub mod settings;
pub mod splash;
pub mod theme;
pub mod transfer;

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use badterm_core::cp437;

use badterm_core::screen::{Cell, Color, Screen};

use crate::input::{Key, Mods};

/// The modifier for BadTerm's own hotkeys, as shown in help text.
pub const HOTKEY: &str = if cfg!(target_os = "macos") { "Cmd" } else { "Alt" };

/// What a click on one of BadTerm's own screens comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Nothing,
    /// A field or a window of no consequence: the keys go there now.
    Focus,
    /// A row of a list, chosen; a second click opens it, as Enter does.
    Row,
    /// The same as this key.
    Key(Key),
}

/// What has the text cursor, for a paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    Nothing,
    Text,
    /// Text that is taken as it is: a space at the end of a password may be
    /// part of it.
    Secret,
}

/// A part of the screen that is as good as a key: a hint such as "Esc
/// Cancel", a choice in a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    x: usize,
    y: usize,
    w: usize,
    pub key: Key,
}

impl Spot {
    pub fn has(&self, (x, y): (usize, usize)) -> bool {
        y == self.y && (self.x..self.x + self.w).contains(&x)
    }
}

thread_local! {
    /// The spots of what is being drawn (see [`take_spots`]).
    static SPOTS: RefCell<Vec<Spot>> = const { RefCell::new(Vec::new()) };
}

pub fn spot(x: usize, y: usize, w: usize, key: Key) {
    SPOTS.with_borrow_mut(|s| s.push(Spot { x, y, w, key }));
}

/// The spots drawn since the last time this was asked.
pub fn take_spots() -> Vec<Spot> {
    SPOTS.take()
}

/// The key a hint names: "Enter", "Esc", "F2", "Y".
fn named_key(name: &str) -> Option<Key> {
    let mut chars = name.chars();
    Some(match (name, chars.next(), chars.as_str()) {
        ("Enter", ..) => Key::Enter,
        ("Esc", ..) => Key::Escape,
        ("Tab", ..) => Key::Tab,
        ("Space", ..) => Key::Char(' '),
        ("Ins", ..) => Key::Insert,
        ("Del", ..) => Key::Delete,
        ("Bksp", ..) => Key::Backspace,
        (_, Some('F'), n) if !n.is_empty() => Key::F(n.parse().ok()?),
        (_, Some(c), "") if c.is_ascii_uppercase() || c == '/' => Key::Char(c.to_ascii_lowercase()),
        _ => return None,
    })
}

/// Scroll a list of `n` by `lines` (up is positive), `rows` of which show
/// from `top`: what is chosen comes along at the edge.
pub fn scroll_list(top: &mut usize, selected: &mut usize, n: usize, rows: usize, lines: isize) {
    let last = n.saturating_sub(rows);
    *top = top.saturating_add_signed(-lines).min(last);
    *selected = (*selected).clamp(*top, (*top + rows).min(n.max(1)) - 1);
}

/// Draw `text` at (x, y), truncated or space-padded to `width` cells.
pub fn text(s: &mut Screen, x: usize, y: usize, width: usize, text: &str, fg: Color, bg: Color) {
    let mut bytes = cp437::encode(text);
    bytes.resize(width, b' ');
    s.draw_text(x, y, &bytes, fg, bg);
}

/// Draw `text` without padding.
pub fn label(s: &mut Screen, x: usize, y: usize, text: &str, fg: Color, bg: Color) {
    s.draw_text(x, y, &cp437::encode(text), fg, bg);
}

/// Where a window `w` x `h` goes on `s`: in the middle, and no wider or
/// taller than it (a C64's or teletext screen is 40 columns). Its corner
/// and size.
pub fn place(s: &Screen, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let (w, h) = (w.min(s.cols()), h.min(s.rows()));
    ((s.cols() - w) / 2, (s.rows() - h) / 2, w, h)
}

/// [`label`], cut short at column `end`, where its window's edge is.
pub fn label_to(s: &mut Screen, x: usize, y: usize, end: usize, words: &str, fg: Color, bg: Color) {
    if x < end {
        label(s, x, y, &truncate(words, end - x), fg, bg);
    }
}

/// How wide the lines in a box on `s` can be, at most `most`.
fn room(s: &Screen, most: usize) -> usize {
    most.min(s.cols().saturating_sub(10)).max(8)
}

/// A centered box with a title and a message, wrapped to fit.
pub fn message_box(s: &mut Screen, title: &str, msg: &str) {
    let lines = fit_lines(wrap(msg, room(s, 60)), s.rows().saturating_sub(4).max(1));
    let w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0).max(title.len() + 4) + 6;
    let (x, y, w, h) = place(s, w, lines.len() + 4);
    let t = theme::current();
    frame(s, x, y, w, h, title, t.window.fg(), t.window.bg());
    for (i, l) in lines.iter().enumerate() {
        label(s, x + 3, y + 2 + i, l, t.window_text.fg(), t.window_text.bg());
    }
}

/// At most `most` of `lines`; the last one kept ends in a mark (\u{00BB})
/// when some are left out.
pub fn fit_lines(mut lines: Vec<String>, most: usize) -> Vec<String> {
    if lines.len() > most {
        lines.truncate(most.max(1));
        if let Some(last) = lines.last_mut() {
            last.push_str(" \u{00BB}");
        }
    }
    lines
}

/// A question in a box: the message (if any), then the choices on a row of
/// their own, each key highlighted, e.g. `Y Exit    N Stay`.
pub fn confirm_box(s: &mut Screen, title: &str, msg: &str, choices: &[(&str, &str)]) {
    let lines = if msg.is_empty() { Vec::new() } else { wrap(msg, room(s, 56)) };
    let gap = "    ";
    let row_len: usize = choices.iter().map(|(k, what)| k.chars().count() + 1 + what.chars().count()).sum::<usize>()
        + gap.len() * choices.len().saturating_sub(1);
    let text_w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0).max(row_len).max(title.len() + 4);
    // The border, a blank row, the message and another blank row (if
    // there is a message), the choices, a blank row and the border.
    let h = if lines.is_empty() { 5 } else { lines.len() + 6 };
    let (x, y, w, _) = place(s, text_w + 8, h);
    let t = theme::current();
    let (fg, bg) = (t.window.fg(), t.window.bg());
    frame(s, x, y, w, h, title, fg, bg);
    for (i, l) in lines.iter().enumerate() {
        let at = x + w.saturating_sub(l.chars().count()) / 2;
        label_to(s, at, y + 2 + i, x + w - 1, l, t.window_text.fg(), bg);
    }
    let row_y = if lines.is_empty() { y + 2 } else { y + 3 + lines.len() };
    let mut cx = x + w.saturating_sub(row_len) / 2;
    for (i, (key, what)) in choices.iter().enumerate() {
        if i > 0 {
            cx += gap.len();
        }
        label_to(s, cx, row_y, x + w - 1, key, t.keys.fg(), bg);
        if let Some(k) = named_key(key) {
            spot(cx, row_y, key.chars().count() + 1 + what.chars().count(), k);
        }
        cx += key.chars().count() + 1;
        label_to(s, cx, row_y, x + w - 1, what, t.field_value.fg(), bg);
        cx += what.chars().count();
    }
}

/// Draw a window with a bare inside and an optional title (see [`metal`]).
pub fn frame(s: &mut Screen, x: usize, y: usize, w: usize, h: usize, title: &str, fg: Color, bg: Color) {
    metal::window(s, x, y, w, h, title, Cell::new(b' ', fg, bg));
}

/// Start a page of BadTerm's own: bare, for its windows to stand on. Without
/// the art, a bar along the top says what it is.
pub fn page(s: &mut Screen, title: &str) {
    let t = theme::current();
    let (cols, rows) = (s.cols(), s.rows());
    s.fill_rect(0, 0, cols, rows, Cell::new(b' ', t.help.fg(), t.help.bg()));
    if metal::art() == metal::Art::Plain {
        let title = format!(" BadTerm {} \u{2502} {title}", env!("CARGO_PKG_VERSION"));
        text(s, 0, 0, cols, &title, t.title_bar.fg(), t.title_bar.bg());
    }
}

/// Keys and what they do, in one line: "Enter Dial  Ins Add" has the keys in
/// `key`'s colors and the words after them in `words`'s. Two spaces or more
/// part one from the next; a part that starts with a small letter or a
/// bracket, or with "Press", "Type" or "Any", is only words.
pub fn key_line(s: &mut Screen, x: usize, y: usize, width: usize, line: &str, key: theme::Attr, words: theme::Attr) {
    text(s, x, y, width, &truncate(line, width), words.fg(), words.bg());
    for (at, name, part) in hints(line).into_iter().filter(|(at, name, _)| at + name.chars().count() <= width) {
        label(s, x + at, y, name, key.fg(), words.bg());
        if let Some(k) = named_key(name) {
            spot(x + at, y, part.min(width - at), k);
        }
    }
}

/// The keys in a line of hints, as spots.
pub fn spots_in(x: usize, y: usize, line: &str) {
    for (at, name, part) in hints(line) {
        if let Some(k) = named_key(name) {
            spot(x + at, y, part, k);
        }
    }
}

/// The keys a line of hints names: where each is, and how long it is with
/// the words after it.
fn hints(line: &str) -> Vec<(usize, &str, usize)> {
    let (mut at, mut found) = (0, Vec::new());
    for part in line.split("  ") {
        let lead = part.len() - part.trim_start().len();
        let first = part.trim_start().split(' ').next().unwrap_or("");
        let only_words = first.starts_with(|c: char| c.is_lowercase() || c == '(')
            || ["Press", "Type", "Any", "Same"].contains(&first);
        if !first.is_empty() && !only_words {
            found.push((at + lead, first, part.trim().chars().count()));
        }
        at += part.chars().count() + 2;
    }
    found
}

/// A single-line text input.
#[derive(Clone, Debug, Default)]
pub struct TextField {
    pub value: String,
    /// Cursor position in characters.
    pub cursor: usize,
    pub max_len: usize,
}

impl TextField {
    pub fn new(value: &str, max_len: usize) -> TextField {
        TextField { value: value.to_string(), cursor: value.chars().count(), max_len }
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.value.char_indices().nth(char_idx).map(|(i, _)| i).unwrap_or(self.value.len())
    }

    /// Returns true if the key was consumed.
    pub fn handle_key(&mut self, key: Key, mods: Mods) -> bool {
        let len = self.value.chars().count();
        match key {
            Key::Char(c) if !mods.ctrl && !c.is_control() => {
                if len < self.max_len {
                    let i = self.byte_index(self.cursor);
                    self.value.insert(i, c);
                    self.cursor += 1;
                }
            }
            // Ctrl+U clears, as in many line editors.
            Key::Char('u') if mods.ctrl => {
                self.value.clear();
                self.cursor = 0;
            }
            Key::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                let i = self.byte_index(self.cursor);
                self.value.remove(i);
            }
            Key::Delete if self.cursor < len => {
                let i = self.byte_index(self.cursor);
                self.value.remove(i);
            }
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(len),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = len,
            Key::Backspace | Key::Delete => {}
            _ => return false,
        }
        true
    }

    /// Draw the field in a `width`-cell box, scrolling horizontally to keep
    /// the cursor visible. Returns the screen position of the cursor.
    pub fn draw(
        &self,
        s: &mut Screen,
        x: usize,
        y: usize,
        width: usize,
        secret: bool,
        fg: Color,
        bg: Color,
    ) -> (usize, usize) {
        let start = (self.cursor + 1).saturating_sub(width);
        let shown: String = if secret {
            "*".repeat(self.value.chars().count().saturating_sub(start).min(width))
        } else {
            self.value.chars().skip(start).take(width).collect()
        };
        text(s, x, y, width, &shown, fg, bg);
        (x + self.cursor - start, y)
    }
}

/// Word-wrap `s` into lines of at most `width` characters. A word longer
/// than a line (a file's path) goes on over the next ones, broken after a
/// `/` or `\\` where it can be, so that none of it is cut off.
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        if !cur.is_empty() && cur.chars().count() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut cur));
        }
        // A word longer than a line (a key's fingerprint, a path) goes on
        // over the next lines, broken after a `/` or `\` where it can be,
        // rather than being cut.
        while word.len() > width {
            let at = ((width / 2).max(1)..=width).rev().find(|&i| matches!(word[i - 1], '/' | '\\')).unwrap_or(width);
            lines.push(word.drain(..at).collect());
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.extend(word);
    }
    lines.push(cur);
    lines
}

/// `s` in `n` columns: whole, or after its last whole word that fits with
/// `»` to say there is more (never a word cut in two).
pub fn fit_words(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let room: String = s.chars().take(n.saturating_sub(1)).collect();
    // The last word in the room is whole if a space follows it.
    let whole = s.chars().nth(room.chars().count()).is_some_and(char::is_whitespace);
    let kept = match room.rfind(' ') {
        _ if whole => &room[..],
        Some(i) if !room[..i].trim().is_empty() => &room[..i],
        _ => &room[..],
    };
    format!("{}\u{00BB}", kept.trim_end_matches([' ', '\u{2502}', ':', ',']))
}

/// Key hints after `lead` ("Alt:"), as many whole ones ("D Dir") as fit in
/// `n` columns, `sep` between them; with room for none, nothing.
pub fn fit_hints(lead: &str, hints: &[(String, &str)], sep: &str, n: usize) -> String {
    let mut line = lead.to_string();
    for (i, (key, what)) in hints.iter().enumerate() {
        let next = format!("{}{key} {what}", if i == 0 { " " } else { sep });
        if line.chars().count() + next.chars().count() > n {
            break;
        }
        line.push_str(&next);
    }
    if line == lead { String::new() } else { line }
}

/// Shorten `s` to `n` characters, marking the cut with `»`.
pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n - 1).collect();
        t.push('\u{00BB}');
        t
    }
}

/// Expand a leading `~/` to the home directory.
pub fn expand_home(p: &str) -> PathBuf {
    if let Some(home) = directories::BaseDirs::new() {
        if p == "~" {
            return home.home_dir().to_path_buf();
        }
        // ~\ too on Windows, whose own separator it is.
        let rest = p.strip_prefix("~/").or_else(|| if cfg!(windows) { p.strip_prefix("~\\") } else { None });
        if let Some(rest) = rest {
            return home.home_dir().join(rest);
        }
    }
    PathBuf::from(p)
}

/// A path as someone would type it: `~/...` under the home folder (on
/// Windows, where no one types that, the whole path).
pub fn tidy_path(p: &Path) -> String {
    if !cfg!(windows)
        && let Some(home) = directories::BaseDirs::new()
        && let Ok(rest) = p.strip_prefix(home.home_dir())
        && !rest.as_os_str().is_empty()
    {
        return format!("~/{}", rest.display());
    }
    p.display().to_string()
}

/// [`tidy_path`], or just the part after `base`, for a path inside it.
pub fn tidy_path_in(p: &Path, base: &Path) -> String {
    match p.strip_prefix(base) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.display().to_string(),
        _ => tidy_path(p),
    }
}

/// A Unix timestamp as YYYY-MM-DD, the day it was where the user is.
pub fn format_date(ts: u64) -> String {
    badterm_core::dates::date(ts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path longer than the box goes on over the lines after, whole.
    #[test]
    fn a_long_path_is_wrapped_not_cut() {
        let path = "/home/somebody/.config/badterm/a-folder-with-a-long-name/dialer.toml.bad-2026-12-17-080820";
        let msg = format!("The file as it was is kept as {path}.");
        let lines = wrap(&msg, 40);
        assert!(lines.iter().all(|l| l.chars().count() <= 40), "{lines:#?}");
        assert_eq!(lines.concat().replace(' ', ""), msg.replace(' ', ""));
        assert!(lines.iter().any(|l| l.contains("dialer.toml.bad-2026-12-17-080820")), "{lines:#?}");
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    }

    /// A tidied path reads back as the same path, on every system.
    #[test]
    fn tidy_paths_expand_back() {
        let home = expand_home("~");
        assert_ne!(home, PathBuf::from("~"), "a bare ~ is the home folder");
        let p = home.join("Downloads").join("BadTerm");
        let tidy = tidy_path(&p);
        assert_eq!(expand_home(&tidy), p, "{tidy}");
        if !cfg!(windows) {
            assert_eq!(tidy, "~/Downloads/BadTerm");
        }
        assert_eq!(tidy_path_in(&home.join("s").join("login.rhai"), &home.join("s")), "login.rhai");
    }

    /// A line too long for its room ends at a whole word, and says so.
    #[test]
    fn whole_words_and_whole_keys() {
        assert_eq!(fit_words("short", 10), "short");
        assert_eq!(fit_words("Alt-K reveals concealed text on Viewdata", 24), "Alt-K reveals concealed\u{00BB}");
        assert_eq!(fit_words("A comment that goes on and on", 21), "A comment that goes\u{00BB}");
        assert_eq!(fit_words("one two", 4), "one\u{00BB}");
        assert_eq!(fit_words("unbroken", 5), "unbr\u{00BB}");
        let keys = [("D".to_string(), "Dir"), ("H".to_string(), "Hangup"), ("Z".to_string(), "Help")];
        assert_eq!(fit_hints("Alt:", &keys, " ", 18), "Alt: D Dir");
        assert_eq!(fit_hints("Alt:", &keys, " ", 19), "Alt: D Dir H Hangup");
        assert_eq!(fit_hints("Alt:", &keys, "  ", 28), "Alt: D Dir  H Hangup  Z Help");
        assert_eq!(fit_hints("Alt:", &keys, "  ", 27), "Alt: D Dir  H Hangup");
        assert_eq!(fit_hints("Alt:", &keys, " ", 8), "");
    }

    #[test]
    fn key_lines_color_the_keys() {
        let t = theme::current();
        let mut s = Screen::new(80, 1, 0);
        let line = "Enter Dial  \u{2191}\u{2193} Choose a part   Any other key returns  (one file)  Esc Close";
        key_line(&mut s, 1, 0, 78, line, t.help_key, t.help);
        // (The arrows are control characters, which the text of a row leaves out.)
        assert_eq!(Screen::row_text(s.row(0)).trim(), line.replace(['\u{2191}', '\u{2193}'], " "));
        let keys: String =
            s.row(0).iter().map(|c| if c.fg == t.help_key.fg() && c.ch != b' ' { '^' } else { ' ' }).collect();
        let words: Vec<usize> =
            keys.char_indices().filter(|(i, c)| *c == '^' && !keys[..*i].ends_with('^')).map(|(i, _)| i).collect();
        let at = |w: &str| 1 + line.chars().position(|c| w.starts_with(c)).unwrap_or(0);
        assert_eq!(words, [1, at("\u{2191}"), 1 + line.chars().count() - "Esc Close".len()], "{keys}");
        // One that is cut off is cut as text, not in the middle of a color.
        key_line(&mut s, 0, 0, 14, line, t.help_key, t.help);
    }

    /// Every key a line of hints or a question names can be clicked.
    #[test]
    fn hints_are_spots() {
        let t = theme::current();
        let mut s = Screen::new(80, 25, 0);
        take_spots();
        key_line(&mut s, 1, 24, 78, "Enter Dial  Ins Add  \u{2191}\u{2193} Select  Esc Close", t.keys, t.help);
        let keys = take_spots();
        assert_eq!(keys.iter().map(|k| k.key).collect::<Vec<_>>(), [Key::Enter, Key::Insert, Key::Escape]);
        assert!(keys[0].has((1, 24)) && keys[0].has((10, 24)) && !keys[0].has((11, 24)) && !keys[0].has((1, 23)));
        confirm_box(&mut s, "Exit BadTerm?", "", &[("Y", "Exit"), ("N", "Stay")]);
        let y = (0..25).find(|&y| Screen::row_text(s.row(y)).contains("Exit    N Stay")).expect("the choices");
        let x = s.row(y).iter().position(|c| c.ch == b'N').unwrap();
        let no = take_spots().into_iter().find(|k| k.has((x + 2, y))).expect("the answer");
        assert_eq!(no.key, Key::Char('n'));
    }

    #[test]
    fn scrolling_takes_what_is_chosen_along() {
        let (mut top, mut on) = (0, 1);
        scroll_list(&mut top, &mut on, 30, 10, -3);
        assert_eq!((top, on), (3, 3));
        scroll_list(&mut top, &mut on, 30, 10, -100);
        assert_eq!((top, on), (20, 20));
        on = 29;
        scroll_list(&mut top, &mut on, 30, 10, 100);
        assert_eq!((top, on), (0, 9));
        // A short list stays, and an empty one is no trouble.
        (top, on) = (0, 2);
        scroll_list(&mut top, &mut on, 3, 10, -3);
        assert_eq!((top, on), (0, 2));
        (top, on) = (0, 0);
        scroll_list(&mut top, &mut on, 0, 10, -3);
        assert_eq!((top, on), (0, 0));
    }

    /// A word longer than a box's line (a TLS certificate's fingerprint)
    /// goes on over the next line, whole, rather than being cut.
    #[test]
    fn a_long_word_in_a_box_is_not_cut() {
        let fingerprint = format!("sha256:{}", "ce98f7a66b0f0c3d".repeat(4));
        let msg =
            format!("The TLS certificate of 127.0.0.1 has CHANGED (now {fingerprint}). Someone may be listening.");
        let mut s = Screen::new(80, 25, 0);
        confirm_box(&mut s, "Key changed", &msg, &[("A", "Accept the new key"), ("Esc", "Close")]);
        let text: String = (0..25).map(|y| Screen::row_text(s.row(y))).collect::<Vec<_>>().join("\n");
        assert!(!text.contains('\u{bb}'), "{text}");
        let lines = wrap(&msg, 56);
        assert!(lines.iter().all(|l| l.chars().count() <= 56), "{lines:?}");
        assert_eq!(lines.concat().replace(' ', ""), msg.replace(' ', ""));
        assert!(lines.iter().any(|l| text.contains(l.as_str())), "{text}");
    }

    /// Every window BadTerm puts over a BBS is on the screen and whole, on
    /// the 40 columns of a C64, an Atari or a teletext board too.
    #[test]
    fn windows_fit_forty_columns() {
        use badterm_core::transfer::{Direction, Progress};
        let progress = Progress {
            direction: Direction::Download,
            file_name: "A-VERY-LONG-FILE-NAME-OF-THE-KIND-BBSES-HAVE.ZIP".into(),
            file_bytes: 1 << 20,
            file_size: Some(3 << 20),
            files_done: 1,
            files_queued: 0,
            file_started: std::time::Instant::now(),
            resumed_at: None,
        };
        let dir = std::env::temp_dir();
        type Draw<'a> = Box<dyn Fn(&mut Screen) + 'a>;
        let windows: Vec<(&str, Draw)> = vec![
            ("progress", Box::new(|s| transfer::draw_progress(s, "XMODEM", &progress))),
            (
                "upload",
                Box::new(|s| {
                    let _ = transfer::UploadPrompt::new(false, dir.clone(), 0).draw(s);
                }),
            ),
            (
                "download",
                Box::new(|s| {
                    let _ = transfer::DownloadPrompt::new(4).draw(s);
                }),
            ),
            (
                "login",
                Box::new(|s| {
                    let _ = login::tests::sample(true).draw(s);
                }),
            ),
            (
                "picker",
                Box::new(|s| {
                    let _ = files::FilePicker::new(dir.clone(), false, &[]).window(s, "Pick", "a note", "go");
                }),
            ),
            ("message", Box::new(|s| message_box(s, "BadTerm", &"A message that is far too long. ".repeat(6)))),
            (
                "question",
                Box::new(|s| {
                    confirm_box(
                        s,
                        "Still connected",
                        "Hang up?",
                        &[("T", "New tab"), ("Y", "Hang up and dial"), ("N", "Stay")],
                    )
                }),
            ),
        ];
        for (cols, rows) in [(40, 25), (40, 24), (80, 25)] {
            for (name, draw) in &windows {
                let mut s = Screen::new(cols, rows, 0);
                draw(&mut s);
                let text: Vec<String> = (0..rows).map(|y| Screen::row_text(s.row(y))).collect();
                let inked = text.iter().map(|r| r.chars().filter(|c| c.is_alphanumeric()).count()).sum::<usize>();
                assert!(inked > 10, "{name} at {cols}x{rows} is not on the screen: {text:#?}");
                if cols == 40 {
                    // Its right edge is metal, not words that ran over it.
                    let edge = (0..rows).filter(|&y| s.row(y)[cols - 1].ch.is_ascii_alphanumeric()).count();
                    assert_eq!(edge, 0, "{name} runs off its window: {text:#?}");
                }
            }
        }
    }

    /// The day of a call is the caller's: a call at noon is on that day
    /// wherever the clock is set.
    #[test]
    fn dates() {
        // (SyncTERM's dates are the local clock's.)
        let at = |s| badterm_core::dates::from_syncterm(s).unwrap();
        assert_eq!(format_date(at("Oct 29 2026 12:00:00")), "2026-10-29");
        assert_eq!(format_date(at("Feb 29 2000 23:30:00")), "2000-02-29");
        assert_eq!(format_date(at("Dec 17 2026 20:15:30")), "2026-12-17");
    }

    #[test]
    fn text_field_editing() {
        let m = Mods::default();
        let mut f = TextField::new("hllo", 10);
        f.handle_key(Key::Home, m);
        f.handle_key(Key::Right, m);
        f.handle_key(Key::Char('e'), m);
        assert_eq!(f.value, "hello");
        f.handle_key(Key::End, m);
        f.handle_key(Key::Backspace, m);
        assert_eq!(f.value, "hell");
    }
}
