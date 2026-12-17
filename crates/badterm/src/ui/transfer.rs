//! File transfer overlays: the progress window, and the windows that
//! start uploads and downloads.

use std::path::PathBuf;

use badterm_core::screen::Screen;
use badterm_core::transfer::{Direction, Progress, XyProtocol};

use super::files::{FilePicker, PickerAction};
use crate::input::{Key, Mods};

use super::*;

const W: usize = 64;

/// Draw the progress window for an active transfer with `protocol`.
pub fn draw_progress(s: &mut Screen, protocol: &str, p: &Progress) {
    let (x, _, w, h) = place(s, W, 11);
    let y = 7.min(s.rows() - h);
    let title = match p.direction {
        Direction::Download => format!("{protocol} Download"),
        Direction::Upload => format!("{protocol} Upload"),
    };
    let t = theme::current();
    frame(s, x, y, w, h, &title, t.window.fg(), t.window.bg());
    let inner = w - 6;
    let name = if p.file_name.is_empty() { "waiting for the other side..." } else { p.file_name.as_str() };
    text(s, x + 3, y + 2, inner, &truncate(name, inner), t.field_value.fg(), t.field_value.bg());

    let fraction = match p.file_size {
        Some(size) if size > 0 => (p.file_bytes as f64 / size as f64).min(1.0),
        Some(_) => 1.0,
        None => 0.0,
    };
    let bar_w = inner.saturating_sub(6);
    metal::progress(s, x + 3, y + 4, bar_w, fraction, t.window.bg());
    if p.file_size.is_some() {
        label(s, x + 3 + bar_w + 1, y + 4, &format!("{:>3}%", (fraction * 100.0) as u32), t.keys.fg(), t.keys.bg());
    }

    let rate = p.rate();
    let amount = match p.file_size {
        Some(size) => format!("{} of {}", format_bytes(p.file_bytes), format_bytes(size)),
        None => format_bytes(p.file_bytes),
    };
    let mut speed = String::new();
    if rate > 0.0 {
        speed = format!("{}/s", format_bytes(rate as u64));
        if let Some(size) = p.file_size {
            let eta = (size.saturating_sub(p.file_bytes) as f64 / rate) as u64;
            speed.push_str(&format!("   ETA {}:{:02}", eta / 60, eta % 60));
        }
    }
    // On one line where it fits; on a narrow (40-column) screen the speed
    // and the time left get a line of their own.
    let mut row = y + 5;
    if speed.is_empty() || amount.chars().count() + 3 + speed.chars().count() <= inner {
        let line = if speed.is_empty() { amount } else { format!("{amount}   {speed}") };
        text(s, x + 3, row, inner, &line, t.window_text.fg(), t.window_text.bg());
    } else {
        text(s, x + 3, row, inner, &amount, t.window_text.fg(), t.window_text.bg());
        row += 1;
        text(s, x + 3, row, inner, &speed, t.window_text.fg(), t.window_text.bg());
    }

    let mut files = format!("Files done: {}", p.files_done);
    if let Some(at) = p.resumed_at {
        files.push_str(&format!("   resumed at {}", format_bytes(at)));
    }
    if p.files_queued > 0 {
        files.push_str(&format!("   queued: {}", p.files_queued));
    }
    text(s, x + 3, row + 1, inner, &files, t.window_text.fg(), t.window_text.bg());
    let hint = "Esc Cancel";
    key_line(s, x + (w - hint.len()) / 2, y + 8, hint.len(), hint, t.keys, t.window_text);
}

/// The file transfer protocols, as offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proto {
    Zmodem,
    Xy(XyProtocol),
    Kermit,
}

impl Proto {
    pub fn name(self) -> &'static str {
        match self {
            Proto::Zmodem => "ZMODEM",
            Proto::Xy(p) => p.name(),
            Proto::Kermit => "Kermit",
        }
    }

    /// Several files at once, with their names.
    fn batch(self) -> bool {
        match self {
            Proto::Xy(p) => p.batch(),
            Proto::Zmodem | Proto::Kermit => true,
        }
    }
}

/// Upload protocols in the order offered: ZMODEM, then the others.
pub const UPLOAD_PROTOCOLS: [Proto; 7] = [
    Proto::Zmodem,
    Proto::Xy(XyProtocol::Ymodem),
    Proto::Xy(XyProtocol::YmodemG),
    Proto::Xy(XyProtocol::Xmodem1k),
    Proto::Xy(XyProtocol::XmodemCrc),
    Proto::Xy(XyProtocol::Xmodem),
    Proto::Kermit,
];

/// What the upload window decided.
pub enum UploadAction {
    None,
    Cancel,
    /// Send these, with this protocol.
    Send(Proto, Vec<PathBuf>),
}

/// The upload window: a file picker and the protocol. `requested` is set
/// when the BBS asked for a ZMODEM upload (it is waiting with ZRINIT), which
/// fixes the protocol.
pub struct UploadPrompt {
    pub picker: FilePicker,
    pub protocol: usize,
    pub requested: bool,
}

impl UploadPrompt {
    pub fn new(requested: bool, dir: PathBuf, protocol: usize) -> UploadPrompt {
        let protocol = if requested { 0 } else { protocol.min(UPLOAD_PROTOCOLS.len() - 1) };
        UploadPrompt { picker: FilePicker::new(dir, true, &[]), protocol, requested }
    }

    pub fn protocol(&self) -> Proto {
        UPLOAD_PROTOCOLS[self.protocol]
    }

    pub fn handle_key(&mut self, key: Key, mods: Mods) -> UploadAction {
        match key {
            Key::Escape => return UploadAction::Cancel,
            Key::Left | Key::Right if !self.requested => {
                let n = UPLOAD_PROTOCOLS.len();
                self.protocol = if key == Key::Left { (self.protocol + n - 1) % n } else { (self.protocol + 1) % n };
            }
            _ => {
                if let PickerAction::Chosen(paths) = self.picker.handle_key(key, mods) {
                    return UploadAction::Send(self.protocol(), paths);
                }
            }
        }
        UploadAction::None
    }

    /// Draw the window; returns the text cursor, if a path is being typed.
    pub fn draw(&mut self, s: &mut Screen) -> Option<(usize, usize)> {
        let (x, y, w, h) = place(s, 74, 21);
        let end = x + w - 1;
        let title = if self.requested { "The BBS is ready to receive" } else { "Upload" };
        let t = theme::current();
        frame(s, x, y, w, h, title, t.window.fg(), t.window.bg());
        let name_attr = if self.requested { t.field_name } else { t.keys };
        label_to(s, x + 2, y + 1, end, "Protocol:", name_attr.fg(), name_attr.bg());
        let v = format!("\u{25C4} {:<10} \u{25BA}", self.protocol().name());
        label_to(s, x + 12, y + 1, end, &v, t.field_value.fg(), t.field_value.bg());
        if !self.requested {
            spot(x + 12, y + 1, 1, Key::Left);
            spot(x + 13, y + 1, 13, Key::Right);
        }
        let note = match self.protocol() {
            Proto::Zmodem if self.requested => "(the BBS started ZMODEM)",
            Proto::Zmodem => "(drop files on the window, too)",
            p if !p.batch() => "(one file; start the BBS's receive first)",
            _ => "(start the BBS's receive first)",
        };
        let marked = self.picker.marked();
        let mut keys = if marked > 0 {
            format!("Enter send {marked} marked  Space mark  Bksp up  Tab path  Esc cancel")
        } else {
            "Enter send  Space mark  \u{2190}\u{2192} protocol  Bksp up  Tab path  Esc cancel".to_string()
        };
        // On a narrow (40-column) screen the note goes under the protocol,
        // and the keys on two lines.
        let narrow = x + 28 + note.chars().count() > end;
        let mut more_keys = None;
        if narrow {
            label_to(s, x + 2, y + 2, end, note, t.note.fg(), t.note.bg());
            if keys.chars().count() > w - 4 {
                let at = keys.find("  Bksp up").unwrap_or(keys.len());
                more_keys = Some(keys.split_off(at).trim_start().to_string());
            }
        } else {
            label_to(s, x + 28, y + 1, end, note, t.note.fg(), t.note.bg());
        }
        let lines = usize::from(more_keys.is_some());
        let cursor = self.picker.draw(s, x + 2, y + 3, w - 4, h - 6 - lines);
        key_line(s, x + 2, y + h - 2 - lines, w - 4, &keys, t.keys, t.window_text);
        if let Some(more) = more_keys {
            key_line(s, x + 2, y + h - 2, w - 4, &more, t.keys, t.window_text);
        }
        cursor
    }
}

/// Download protocols that may need starting (ZMODEM starts by itself, and
/// Kermit does when the BBS's starts after this side).
pub const DOWNLOAD_PROTOCOLS: [Proto; 6] = [
    Proto::Xy(XyProtocol::Ymodem),
    Proto::Xy(XyProtocol::YmodemG),
    Proto::Xy(XyProtocol::Xmodem1k),
    Proto::Xy(XyProtocol::XmodemCrc),
    Proto::Xy(XyProtocol::Xmodem),
    Proto::Kermit,
];

pub enum DownloadAction {
    None,
    Cancel,
    /// Receive with this protocol; the name is for XMODEM.
    Receive(Proto, Option<String>),
}

/// The size of its window.
const DOWNLOAD_W: usize = 60;
const DOWNLOAD_H: usize = 14;

/// The window that starts an XMODEM or YMODEM download.
pub struct DownloadPrompt {
    pub protocol: usize,
    /// What an XMODEM file is saved as.
    pub name: TextField,
}

impl DownloadPrompt {
    pub fn new(protocol: usize) -> DownloadPrompt {
        DownloadPrompt { protocol: protocol.min(DOWNLOAD_PROTOCOLS.len() - 1), name: TextField::new("", 200) }
    }

    fn proto(&self) -> Proto {
        DOWNLOAD_PROTOCOLS[self.protocol]
    }

    pub fn handle_key(&mut self, key: Key, mods: Mods) -> DownloadAction {
        let n = DOWNLOAD_PROTOCOLS.len();
        match key {
            Key::Escape => return DownloadAction::Cancel,
            Key::Up => self.protocol = (self.protocol + n - 1) % n,
            Key::Down | Key::Tab => self.protocol = (self.protocol + 1) % n,
            Key::Enter => {
                let name = self.name.value.trim().to_string();
                if !self.proto().batch() && name.is_empty() {
                    return DownloadAction::None;
                }
                let name = (!self.proto().batch()).then_some(name);
                return DownloadAction::Receive(self.proto(), name);
            }
            _ if !self.proto().batch() => {
                self.name.handle_key(key, mods);
            }
            _ => {}
        }
        DownloadAction::None
    }

    pub fn takes(&self) -> Takes {
        if self.proto().batch() { Takes::Nothing } else { Takes::Text }
    }

    /// Where the window is on a screen of this size.
    fn place(cols: usize, rows: usize) -> (usize, usize) {
        (cols.saturating_sub(DOWNLOAD_W) / 2, rows.saturating_sub(DOWNLOAD_H) / 2)
    }

    /// A click on row `y` of a screen this size: the protocol on it.
    pub fn click(&mut self, y: usize, cols: usize, rows: usize) -> Hit {
        let first = DownloadPrompt::place(cols, rows).1 + 3;
        let Some(i) = y.checked_sub(first).filter(|i| *i < DOWNLOAD_PROTOCOLS.len()) else { return Hit::Nothing };
        self.protocol = i;
        Hit::Row
    }

    pub fn draw(&self, s: &mut Screen) -> Option<(usize, usize)> {
        let (x, y, w, h) = place(s, DOWNLOAD_W, DOWNLOAD_H);
        let end = x + w - 1;
        let t = theme::current();
        frame(s, x, y, w, h, "Download", t.window.fg(), t.window.bg());
        // A narrow (40-column) screen has the same, in fewer words.
        let narrow = w < DOWNLOAD_W;
        let first =
            if narrow { "Start the BBS's send, then choose:" } else { "Start the BBS's send first, then choose:" };
        label_to(s, x + 2, y + 1, end, first, t.window_text.fg(), t.window_text.bg());
        for (i, p) in DOWNLOAD_PROTOCOLS.iter().enumerate() {
            let a = if i == self.protocol { t.selected } else { t.field_value };
            let (what, short) = match p {
                Proto::Xy(XyProtocol::Ymodem) => ("names and sizes, several files", "several files, names"),
                Proto::Xy(XyProtocol::YmodemG) => ("YMODEM without waiting: fastest", "no waiting: fastest"),
                Proto::Xy(XyProtocol::Xmodem1k) => ("1K blocks, one file", "1K blocks, one file"),
                Proto::Xy(XyProtocol::XmodemCrc) => ("128-byte blocks, one file", "128 bytes, one file"),
                Proto::Xy(XyProtocol::Xmodem) => ("the original, one file", "the original"),
                Proto::Kermit | Proto::Zmodem => ("several files; also starts by itself", "starts by itself too"),
            };
            let what = if narrow { short } else { what };
            text(s, x + 3, y + 3 + i, w - 6, &format!(" {:<11} {what}", p.name()), a.fg(), a.bg());
        }
        let mut cursor = None;
        if self.proto().batch() {
            label_to(s, x + 2, y + 10, end, "Files keep the names the BBS sends.", t.note.fg(), t.note.bg());
        } else {
            label(s, x + 2, y + 10, "Save as:", t.field_name.fg(), t.field_name.bg());
            cursor = Some(self.name.draw(s, x + 11, y + 10, w - 13, false, t.input.fg(), t.input.bg()));
        }
        let keys = if narrow {
            "\u{2191}\u{2193} protocol  Enter start  Esc cancel"
        } else {
            "\u{2191}\u{2193} protocol   Enter start   Esc cancel"
        };
        key_line(s, x + 2, y + 12, w - 4, keys, t.keys, t.window_text);
        cursor
    }
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(s: &Screen) -> Vec<String> {
        (0..s.rows()).map(|y| Screen::row_text(s.row(y)).trim_end().to_string()).collect()
    }

    /// The transfer windows on a 40-column screen (the C64's, the Atari's)
    /// keep their figures and their keys, as at 80.
    #[test]
    fn forty_columns_lose_nothing() {
        let p = Progress {
            direction: Direction::Download,
            file_name: "GAME.D64".into(),
            file_bytes: 5 * 1024,
            file_size: Some(60 * 1024),
            files_done: 0,
            files_queued: 0,
            file_started: std::time::Instant::now() - std::time::Duration::from_secs(3),
            resumed_at: None,
        };
        for cols in [40, 80] {
            let mut s = Screen::new(cols, 25, 0);
            draw_progress(&mut s, "YMODEM", &p);
            let all = rows(&s).join("\n");
            assert!(all.contains("5.0 KiB of 60.0 KiB") && all.contains("ETA 0:3"), "{cols}:\n{all}");
            assert!(all.contains("Files done: 0") && all.contains("Esc Cancel"), "{cols}:\n{all}");

            let mut s = Screen::new(cols, 25, 0);
            DownloadPrompt::new(0).draw(&mut s);
            let all = rows(&s).join("\n");
            assert!(all.contains("then choose:") && all.contains("Esc cancel"), "{cols}:\n{all}");
            assert!(!all.contains('\u{bb}'), "cut short at {cols}:\n{all}");

            let dir = std::env::temp_dir().join(format!("badterm-ui-forty-{cols}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let mut s = Screen::new(cols, 25, 0);
            UploadPrompt::new(false, dir.clone(), 1).draw(&mut s);
            let all = rows(&s).join("\n");
            assert!(all.contains("(start the BBS's receive first)"), "{cols}:\n{all}");
            assert!(all.contains("protocol") && all.contains("Bksp up  Tab path  Esc cancel"), "{cols}:\n{all}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn bytes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
    }
}
