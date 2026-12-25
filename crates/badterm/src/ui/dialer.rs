//! The dialing directory screen: list, add/edit form, quick dial, and
//! import/export. Files and folders are browsed for (see [`super::files`]):
//! I and X, and F2 on an entry's script, key, capture and folder fields.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use badterm_core::Encoding;
use badterm_core::dialer::{self, BellMode, CrtMode, Directory, Entry, Imported, Merged, Music, Protocol};
use badterm_core::screen::{Cell, Screen};

use super::files::{FilePicker, PickerAction};
use super::macro_edit::{EditAction, MacroEditor};
use super::*;
use crate::input::{Key, Mods};
use crate::render::{CODEPAGE_FONTS, EXTRA_FONTS};
use crate::secrets::{self, Store};

pub const COLS: usize = 80;
pub const ROWS: usize = 25;

/// The list's window: the row its top edge (and the column headings) is on,
/// under the header or, without it, the title bar; and the one its foot is.
fn list_window() -> (usize, usize) {
    (if metal::art() == metal::Art::Plain { 1 } else { metal::HEADER_ROWS }, 21)
}

/// How many entries show at once.
fn list_rows() -> usize {
    let (top, foot) = list_window();
    foot - top - 1
}

pub enum Action {
    None,
    /// Connect to the directory entry at this index.
    Connect(usize),
    /// Connect to an address that was typed.
    QuickDial(Box<Entry>),
    /// The directory changed and should be saved.
    Changed,
    /// The user confirmed hanging up the current call to dial the one chosen.
    HangUpAndDial,
    /// The user chose to dial the one chosen in a new tab, keeping the
    /// current call.
    NewTab,
    /// Close the dialing directory.
    Close,
    /// Open the settings screen.
    Settings,
    /// U, where the line about a newer version says what it does.
    Update,
}

const FIELDS: [&str; 30] = [
    "Name",
    "Group",
    "Address",
    "Port",
    "Protocol",
    "Emulation",
    "Screen mode",
    "Font",
    "iCE colors",
    "Phosphor mode",
    "Bell",
    "Music",
    "Status line",
    "Baud rate",
    "Terminal type",
    "User name",
    "Password",
    "System password",
    "SSH login",
    "Auto-login",
    "RLogin names",
    "Telnet binary",
    "Script",
    "SSH key file",
    "SSH agent keys",
    "Capture",
    "Capture file",
    "Downloads",
    "Uploads",
    "Comment",
];
const F_GROUP: usize = 1;
const F_ADDRESS: usize = 2;
const F_PORT: usize = 3;
const F_PROTOCOL: usize = 4;
const F_ENCODING: usize = 5;
const F_ROWS: usize = 6;
const F_FONT: usize = 7;
const F_ICE: usize = 8;
const F_CRT: usize = 9;
const F_BELL: usize = 10;
const F_MUSIC: usize = 11;
const F_STATUS: usize = 12;
const F_BAUD: usize = 13;
const F_TERM: usize = 14;
const F_USER: usize = 15;
const F_PASSWORD: usize = 16;
const F_SYSTEM_PASSWORD: usize = 17;
const F_SSH_USER: usize = 18;
const F_AUTO_LOGIN: usize = 19;
const F_RLOGIN_SWAP: usize = 20;
const F_TELNET_BINARY: usize = 21;
const F_SCRIPT: usize = 22;
const F_KEY_FILE: usize = 23;
const F_SSH_AGENT: usize = 24;
const F_CAPTURE: usize = 25;
const F_CAPTURE_FILE: usize = 26;
const F_DOWNLOADS: usize = 27;
const F_UPLOADS: usize = 28;
const F_COMMENT: usize = 29;
/// The fields changed with Space or the arrow keys rather than typed into.
const OPTION_FIELDS: [usize; 15] = [
    F_PROTOCOL,
    F_ENCODING,
    F_ROWS,
    F_FONT,
    F_ICE,
    F_CRT,
    F_BELL,
    F_MUSIC,
    F_STATUS,
    F_BAUD,
    F_AUTO_LOGIN,
    F_RLOGIN_SWAP,
    F_TELNET_BINARY,
    F_SSH_AGENT,
    F_CAPTURE,
];
/// Fields that hold a file or folder: F2 browses for one.
const PATH_FIELDS: [usize; 5] = [F_SCRIPT, F_KEY_FILE, F_CAPTURE_FILE, F_DOWNLOADS, F_UPLOADS];
/// How many fields the form shows at once; it scrolls through the rest.
const FORM_ROWS: usize = 19;
/// Its window: the title, a blank row, the fields, the error line and the
/// border.
const FORM_W: usize = 64;
const FORM_H: usize = FORM_ROWS + 4;
const FORM_X: usize = (COLS - FORM_W) / 2;
const FORM_Y: usize = (ROWS - FORM_H) / 2;

struct Form {
    /// The id of the entry being edited, or None for a new entry. (Its
    /// place in the list can change while it is edited: another BadTerm
    /// may add one.)
    id: Option<String>,
    base: Entry,
    text: [TextField; FIELDS.len()],
    /// The stored passwords could not be read from the keychain, so an
    /// empty password field means "unchanged" rather than "none".
    keychain_unread: bool,
    protocol: Protocol,
    encoding: Encoding,
    /// (columns, rows)
    mode: (u16, u16),
    /// CTerm font ID.
    font: u8,
    /// A font file in place of `font`, if not empty.
    font_file: String,
    /// None: up to the BBS.
    ice: Option<bool>,
    /// None: the global phosphor mode (Alt-P).
    crt: Option<CrtMode>,
    /// None: the global setting.
    bell: Option<BellMode>,
    /// None: the global setting (Alt-M).
    music: Option<Music>,
    baud: u32,
    auto_login: bool,
    rlogin_swap: bool,
    telnet_binary: bool,
    ssh_agent: bool,
    capture: bool,
    hide_status: bool,
    focus: usize,
    /// The first field shown.
    top: usize,
    /// Settings the entry has from a newer BadTerm, which this one cannot
    /// read (see [`Entry::cannot_call`]), that have been chosen here since.
    chosen: Vec<&'static str>,
    error: Option<String>,
    /// Browsing for a file or folder for this field (F2).
    browse: Option<(usize, FilePicker)>,
}

impl Form {
    /// Keep the field with the focus in view.
    fn scroll(&mut self) {
        if self.focus < self.top {
            self.top = self.focus;
        } else if self.focus >= self.top + FORM_ROWS {
            self.top = self.focus + 1 - FORM_ROWS;
        }
    }

    fn new(id: Option<String>, e: Entry, store: &dyn Store) -> (Form, Option<String>) {
        let t = |s: &str| TextField::new(s, 120);
        let read = secrets::password(&e, store).and_then(|p| Ok((p, secrets::system_password(&e, store)?)));
        let ((password, system), problem) = match read {
            Ok(p) => (p, None),
            Err(err) => (Default::default(), Some(format!("Could not read the password from the keychain: {err}"))),
        };
        let mut text: [TextField; FIELDS.len()] = Default::default();
        for (i, value) in [
            (0, t(&e.name)),
            (F_GROUP, t(&e.group)),
            (F_ADDRESS, t(&e.host)),
            // A newer BadTerm's port shows as it is, to be chosen again.
            (F_PORT, TextField::new(&e.unread("port").unwrap_or_else(|| e.port.to_string()), 5)),
            (F_TERM, t(&e.term_type)),
            (F_USER, t(&e.username)),
            (F_PASSWORD, t(&password)),
            (F_SYSTEM_PASSWORD, t(&system)),
            (F_SSH_USER, t(&e.ssh_user)),
            (F_SCRIPT, TextField::new(&e.script, 400)),
            (F_KEY_FILE, TextField::new(&e.key_file, 400)),
            (F_CAPTURE_FILE, TextField::new(&e.capture_file, 400)),
            (F_DOWNLOADS, TextField::new(&e.download_dir, 400)),
            (F_UPLOADS, TextField::new(&e.upload_dir, 400)),
            (F_COMMENT, t(&e.comment)),
        ] {
            text[i] = value;
        }
        let form = Form {
            id,
            text,
            keychain_unread: problem.is_some(),
            protocol: e.protocol,
            encoding: e.encoding,
            mode: e.screen_mode(),
            font: e.font,
            font_file: e.font_file.clone(),
            ice: e.ice,
            crt: e.crt,
            bell: e.bell,
            music: e.music,
            baud: e.baud,
            auto_login: e.auto_login,
            rlogin_swap: e.rlogin_swap,
            telnet_binary: e.telnet_binary,
            ssh_agent: e.ssh_agent,
            capture: e.capture,
            hide_status: e.hide_status,
            focus: 0,
            top: 0,
            chosen: Vec::new(),
            browse: None,
            error: problem.clone(),
            base: e,
        };
        (form, problem)
    }

    fn to_entry(&self) -> Result<Entry, String> {
        let host = self.text[F_ADDRESS].value.trim();
        if host.is_empty() {
            let what = if self.protocol == Protocol::Modem { "The phone number" } else { "Address" };
            return Err(format!("{what} is required"));
        }
        let modem = self.protocol == Protocol::Modem;
        // Allow "host:port" or a URL in the address field; a phone number is
        // taken as it is.
        let parsed = if modem {
            Entry { host: host.to_string(), port: 0, ..Entry::default() }
        } else {
            Entry::from_address(host).ok_or("Invalid address")?
        };
        let mut port: u16 =
            if modem { 0 } else { self.text[F_PORT].value.trim().parse().map_err(|_| "Port must be 1-65535")? };
        if port == 0 && !modem {
            return Err("Port must be 1-65535".into());
        }
        if !modem && parsed.port != parsed.protocol.default_port() {
            port = parsed.port;
        }
        let name = self.text[0].value.trim();
        let password = self.text[F_PASSWORD].value.clone();
        let system_password = self.text[F_SYSTEM_PASSWORD].value.clone();
        // A password still in the keychain stays there; a new one is moved
        // there when the directory is saved.
        let kept = self.keychain_unread && password.is_empty() && self.base.keychain;
        let system_kept = self.keychain_unread && system_password.is_empty() && self.base.system_keychain;
        // A user name typed in the address goes in its field.
        let username = match self.text[F_USER].value.as_str() {
            "" => parsed.username,
            typed => typed.to_string(),
        };
        Ok(Entry {
            name: if name.is_empty() { parsed.host.clone() } else { name.to_string() },
            host: parsed.host,
            port,
            protocol: self.protocol,
            encoding: self.encoding,
            term_type: self.text[F_TERM].value.trim().to_string(),
            cols: self.mode.0,
            rows: self.mode.1,
            font: self.font,
            font_file: self.font_file.clone(),
            ice: self.ice,
            crt: self.crt,
            bell: self.bell,
            music: self.music,
            baud: self.baud,
            auto_login: self.auto_login,
            rlogin_swap: self.rlogin_swap,
            telnet_binary: self.telnet_binary,
            ssh_agent: self.ssh_agent,
            capture: self.capture,
            capture_file: self.text[F_CAPTURE_FILE].value.trim().to_string(),
            download_dir: self.text[F_DOWNLOADS].value.trim().to_string(),
            upload_dir: self.text[F_UPLOADS].value.trim().to_string(),
            hide_status: self.hide_status,
            group: self.text[F_GROUP].value.trim().to_string(),
            script: self.text[F_SCRIPT].value.trim().to_string(),
            username,
            password,
            keychain: kept,
            system_password,
            system_keychain: system_kept,
            ssh_user: self.text[F_SSH_USER].value.trim().to_string(),
            key_file: self.text[F_KEY_FILE].value.trim().to_string(),
            comment: self.text[F_COMMENT].value.clone(),
            added: self.base.added.or(Some(dialer::now())),
            ..self.base.clone()
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    QuickDial,
    Import,
    Export,
}

enum Mode {
    List,
    Edit(Box<Form>),
    /// A line to type, and what was wrong with it at the last Enter.
    Prompt(PromptKind, TextField, Option<String>),
    /// Choosing a file to import, or where to export.
    Pick(PromptKind, Box<FilePicker>),
    /// Removing the entry with this id (or, from a group's list, the group).
    ConfirmDelete(String),
    /// Editing an entry's own macros (by its id).
    Macros(String, MacroEditor),
    /// A list being imported says where files go or what runs: is it the
    /// user's own?
    ConfirmOwn(Box<Imported>),
    /// What an import did, which U takes back.
    Imported(String, Merged),
    /// Exporting to this file: with the passwords?
    ConfirmPasswords(PathBuf),
    /// A BBS called that is not in the directory: add it?
    OfferSave(Box<Entry>),
    /// Dialing while connected: asks before hanging up the current call.
    /// The question, and whether a new tab is one of the answers.
    ConfirmHangUp(String, bool),
    Message(String),
}

pub struct DialerUi {
    /// Position of the selected entry in the listed view (see
    /// [`Directory::view`]), not its index in the directory.
    selected: usize,
    top: usize,
    /// Only entries matching this are listed.
    filter: TextField,
    /// Keys go to the filter (after `/`).
    finding: bool,
    /// Only this group's entries are listed.
    group: Option<String>,
    /// What an added entry starts as.
    pub new_entry: Entry,
    /// The font files in the fonts folder, by name.
    pub font_files: Vec<String>,
    /// The settings' macros, shown where an entry has none of its own.
    pub global_macros: Vec<String>,
    mode: Mode,
    /// What a box came in front of: an entry half filled in, say.
    under: Option<Mode>,
    /// The line about a newer version, if there is one, and whether U does
    /// something about it.
    pub news: Option<(String, bool)>,
    /// Default directory offered for import/export paths.
    pub files_dir: PathBuf,
    /// Where an entry's script is looked for (and browsed for).
    pub scripts_dir: PathBuf,
    secrets: Rc<dyn Store>,
}

impl DialerUi {
    pub fn new(files_dir: PathBuf, secrets: Rc<dyn Store>) -> DialerUi {
        DialerUi {
            selected: 0,
            top: 0,
            filter: TextField::new("", 60),
            finding: false,
            group: None,
            new_entry: Entry::default(),
            font_files: Vec::new(),
            global_macros: Vec::new(),
            mode: Mode::List,
            under: None,
            news: None,
            scripts_dir: files_dir.clone(),
            files_dir,
            secrets,
        }
    }

    pub fn show_message(&mut self, msg: impl Into<String>) {
        self.mode = Mode::Message(msg.into());
    }

    /// Ask whether to hang up `current` to dial `next` (answered with
    /// [`Action::HangUpAndDial`]) or, if there is `room` for another tab,
    /// to call `next` in a new one ([`Action::NewTab`]).
    pub fn confirm_hang_up(&mut self, current: &str, next: &str, room: bool) {
        let (current, next) = (truncate(current, 24), truncate(next, 24));
        let msg = if room {
            format!("{current} is still connected. Call {next} in a new tab, or hang up and dial it?")
        } else {
            format!("Hang up {current} and dial {next}?")
        };
        self.box_up(Mode::ConfirmHangUp(msg, room));
    }

    /// Quick dial (Ctrl-I, or Q in the list): the box for an address. What
    /// was being done here meanwhile waits under it.
    pub fn quick_dial(&mut self) {
        self.box_up(Mode::Prompt(PromptKind::QuickDial, TextField::new("", 200), None));
    }

    /// Put a box in front of what is being done here.
    fn box_up(&mut self, front: Mode) {
        let was = std::mem::replace(&mut self.mode, front);
        if matches!(was, Mode::Edit(_) | Mode::Macros(..) | Mode::Pick(..)) {
            self.under = Some(was);
        }
    }

    /// The box is answered, or nobody will: back to what it came in front
    /// of. (Anything else that is up stays.)
    pub fn end_box(&mut self) {
        if matches!(self.mode, Mode::List | Mode::Prompt(PromptKind::QuickDial, ..) | Mode::ConfirmHangUp(..)) {
            self.mode = self.under.take().unwrap_or(Mode::List);
        }
    }

    /// Whether the list has the keys, and no box is in front of it.
    pub fn is_listing(&self) -> bool {
        matches!(self.mode, Mode::List)
    }

    /// Whether quick dial can come up here: not over a form or a question.
    pub fn can_quick_dial(&self) -> bool {
        matches!(self.mode, Mode::List | Mode::Message(_))
    }

    pub fn status_help(&self) -> &'static str {
        match self.mode {
            Mode::List if self.finding => "Type to find  \u{2191}\u{2193} Select  Enter Dial  Esc Clear",
            Mode::List => "Enter Dial  Ins Add  E Edit  Del Remove  P Pin  M Macros  / Find  Esc Close",
            Mode::Edit(ref f) if f.browse.is_some() => "Enter Choose  Bksp Up  Esc Back to the entry",
            Mode::Edit(ref f) if PATH_FIELDS.contains(&f.focus) => {
                "Enter Save  Esc Cancel  Tab/\u{2191}\u{2193} Field  F2 Browse"
            }
            Mode::Edit(_) => "Enter Save  Esc Cancel  Tab/\u{2191}\u{2193} Field  Space/\u{2190}\u{2192} Change option",
            Mode::Prompt(PromptKind::QuickDial, ..) => "Enter Dial  Esc Cancel",
            Mode::Prompt(..) => "Enter OK  Esc Cancel",
            Mode::Pick(..) => "Enter Choose  Bksp Up  Esc Cancel",
            Mode::ConfirmDelete(_) if self.group.is_some() => "Y Remove  G The whole group  N Keep",
            Mode::ConfirmDelete(_) => "Y Remove  N Keep",
            Mode::ConfirmOwn(_) => "N Leave that out  Y Keep it  Esc Cancel",
            Mode::Imported(..) => "U Undo import  Any other key Keep",
            Mode::ConfirmPasswords(_) => "N Without  Y With passwords  Esc Cancel",
            Mode::OfferSave(_) => "Y Add  N No",
            Mode::ConfirmHangUp(_, true) => "T New tab  Y Hang up and dial  N Stay connected",
            Mode::ConfirmHangUp(_, false) => "Y Hang up and dial  N Stay connected",
            Mode::Message(_) => "Press any key",
            Mode::Macros(..) => "\u{2191}\u{2193} Choose   Type to change (saved as you go)   Esc Done",
        }
    }

    pub fn handle_key(&mut self, key: Key, mods: Mods, dir: &mut Directory) -> Action {
        let font_files = self.font_files.clone();
        let view = dir.view_group(&self.filter.value, self.group.as_deref());
        let n = view.len();
        self.selected = self.selected.min(n.saturating_sub(1));
        let current = view.get(self.selected).copied();
        // The selected entry's index, valid when `any`.
        let (any, i) = (current.is_some(), current.unwrap_or_default());
        if self.finding && matches!(self.mode, Mode::List) {
            return self.find_key(key, mods, dir, current);
        }
        match &mut self.mode {
            Mode::List => match key {
                Key::Up => self.selected = self.selected.saturating_sub(1),
                Key::Down if n > 0 => self.selected = (self.selected + 1).min(n - 1),
                Key::PageUp => self.selected = self.selected.saturating_sub(list_rows()),
                Key::PageDown if n > 0 => self.selected = (self.selected + list_rows()).min(n - 1),
                Key::Home => self.selected = 0,
                Key::End => self.selected = n.saturating_sub(1),
                Key::Enter if any => return Action::Connect(i),
                Key::Insert | Key::Char('a') | Key::Char('A') => {
                    let (form, _) = Form::new(None, self.new_entry.clone(), &*self.secrets);
                    self.mode = Mode::Edit(Box::new(form));
                }
                Key::Char('e') | Key::Char('E') | Key::F(2) if any => {
                    let e = dir.entries[i].clone();
                    let (form, _) = Form::new(Some(e.id.clone()), e, &*self.secrets);
                    self.mode = Mode::Edit(Box::new(form));
                }
                Key::Char('p') | Key::Char('P') if any => {
                    let e = &mut dir.entries[i];
                    e.pinned = !e.pinned;
                    let id = e.id.clone();
                    dir.sort();
                    self.select(dir, &id);
                    return Action::Changed;
                }
                Key::Char('s') | Key::Char('S') => {
                    let id = current.map(|i| dir.entries[i].id.clone());
                    dir.sort = dir.sort.next();
                    if let Some(id) = id {
                        self.select(dir, &id);
                    }
                    return Action::Changed;
                }
                Key::Char('o') | Key::Char('O') => return Action::Settings,
                Key::Char('u') | Key::Char('U') if self.news.as_ref().is_some_and(|(_, key)| *key) => {
                    return Action::Update;
                }
                Key::Char('m') | Key::Char('M') if any => {
                    self.mode = Mode::Macros(dir.entries[i].id.clone(), MacroEditor::new(&dir.entries[i].macros))
                }
                Key::Char('g') | Key::Char('G') => {
                    // All, then each group in turn.
                    let groups = dir.groups();
                    let at = self.group.as_ref().and_then(|g| groups.iter().position(|h| h == g));
                    self.group = match at {
                        None => groups.first().cloned(),
                        Some(i) => groups.get(i + 1).cloned(),
                    };
                    self.selected = 0;
                    if groups.is_empty() {
                        self.show_message("No entries are in a group yet: give one a group in its settings (E).");
                    }
                }
                Key::Char('/') | Key::F(3) => self.finding = true,
                Key::Char('f') if mods.ctrl => self.finding = true,
                Key::Delete | Key::Char('d') | Key::Char('D') if any => {
                    self.mode = Mode::ConfirmDelete(dir.entries[i].id.clone())
                }
                Key::Char('q') | Key::Char('Q') => self.quick_dial(),
                Key::Char('i') | Key::Char('I') => {
                    // SyncTERM's own list heads it, wherever SyncTERM keeps it.
                    let places = directories::BaseDirs::new()
                        .map(|b| syncterm_lists(b.home_dir(), b.config_dir()))
                        .unwrap_or_default();
                    let picker = FilePicker::new(self.files_dir.clone(), false, &[]).with_places(places);
                    self.mode = Mode::Pick(PromptKind::Import, Box::new(picker));
                }
                Key::Char('x') | Key::Char('X') => {
                    // BadTerm's own format keeps everything.
                    let p = self.files_dir.join("badterm-export.toml");
                    self.mode = Mode::Pick(PromptKind::Export, Box::new(FilePicker::save(&p, &[])));
                }
                // Esc first clears a filter, then closes.
                Key::Escape if !self.filter.value.is_empty() => self.clear_filter(dir, current),
                Key::Escape => return Action::Close,
                Key::Char(c) if c.is_alphanumeric() => {
                    // Jump to the next entry starting with the typed character.
                    let c = c.to_ascii_lowercase();
                    let starts = |pos: usize| dir.entries[view[pos]].name.to_lowercase().starts_with(c);
                    // From the one after the selected, round to it; none in
                    // an empty list.
                    let sel = self.selected;
                    if let Some(pos) = (sel + 1..n).chain(0..(sel + 1).min(n)).find(|&pos| starts(pos)) {
                        self.selected = pos;
                    }
                }
                _ => {}
            },
            Mode::Edit(form) if form.browse.is_some() => {
                let Some((field, picker)) = &mut form.browse else { unreachable!() };
                let field = *field;
                if key == Key::Escape && !picker.is_typing() {
                    form.browse = None;
                } else if let PickerAction::Chosen(paths) = picker.handle_key(key, mods) {
                    let value = match field {
                        F_SCRIPT => tidy_path_in(&paths[0], &self.scripts_dir),
                        _ => tidy_path(&paths[0]),
                    };
                    form.text[field] = TextField::new(&value, 400);
                    form.browse = None;
                    form.error = None;
                }
            }
            Mode::Edit(form)
                if (key == Key::F(2) || (key == Key::Char('o') && mods.ctrl)) && PATH_FIELDS.contains(&form.focus) =>
            {
                let value = form.text[form.focus].value.trim().to_string();
                let current = (!value.is_empty()).then(|| match form.focus {
                    F_SCRIPT => self.scripts_dir.join(expand_home(&value)),
                    _ => expand_home(&value),
                });
                let home = expand_home("~");
                let picker = match form.focus {
                    F_SCRIPT => {
                        let start = current.and_then(|p| p.parent().map(Path::to_path_buf));
                        FilePicker::new(start.unwrap_or_else(|| self.scripts_dir.clone()), false, &[".rhai"])
                    }
                    F_KEY_FILE => {
                        let start = current.and_then(|p| p.parent().map(Path::to_path_buf));
                        let ssh = home.join(".ssh");
                        FilePicker::new(start.unwrap_or(if ssh.is_dir() { ssh } else { home }), false, &[])
                    }
                    F_CAPTURE_FILE => {
                        let start = current.unwrap_or_else(|| self.files_dir.join("{name} {date} {time}.ans"));
                        FilePicker::save(&start, &[])
                    }
                    _ => FilePicker::folder(&current.unwrap_or(home)),
                };
                form.browse = Some((form.focus, picker));
            }
            Mode::Edit(form) => match key {
                Key::Escape => self.mode = Mode::List,
                Key::Enter => match form.to_entry() {
                    Ok(mut e) => {
                        // (Removed meanwhile by another BadTerm: it is new again.)
                        let at = form.id.as_deref().and_then(|id| dir.position(id));
                        if let Some(old) = at.map(|i| dir.entries[i].clone()) {
                            // What the form changed, on the entry as it is now:
                            // another BadTerm may have changed or called it
                            // since the form opened.
                            e = old.with_changes(&form.base, &e);
                        }
                        // What was chosen here stands over what a newer
                        // BadTerm had there.
                        let port_was = form.base.unread("port").unwrap_or_else(|| form.base.port.to_string());
                        if form.text[F_PORT].value != port_was {
                            form.chosen.push("port");
                        }
                        for key in &form.chosen {
                            e.extra.0.remove(*key);
                        }
                        if let Some(old) = at.map(|i| dir.entries[i].clone()) {
                            // A password that moved (new user or address) or
                            // was cleared leaves the keychain.
                            let moved = secrets::account(&old) != secrets::account(&e);
                            let password = !e.keychain && (e.password.is_empty() || moved);
                            let system = !e.system_keychain && (e.system_password.is_empty() || moved);
                            let gone = Entry {
                                keychain: old.keychain && password,
                                system_keychain: old.system_keychain && system,
                                ..old
                            };
                            secrets::forget(&gone, dir, &*self.secrets);
                        }
                        let id = match at {
                            Some(i) => {
                                dir.entries[i] = e;
                                dir.entries[i].id.clone()
                            }
                            None => dir.add(e),
                        };
                        dir.sort();
                        self.select(dir, &id);
                        self.mode = Mode::List;
                        return Action::Changed;
                    }
                    Err(msg) => form.error = Some(msg),
                },
                Key::Tab if mods.shift => form.focus = (form.focus + FIELDS.len() - 1) % FIELDS.len(),
                Key::Tab | Key::Down => form.focus = (form.focus + 1) % FIELDS.len(),
                Key::Up => form.focus = (form.focus + FIELDS.len() - 1) % FIELDS.len(),
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_PROTOCOL => {
                    let all = Protocol::ALL;
                    let i = all.iter().position(|&p| p == form.protocol).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    // Keep the port in step if it was the old protocol's default.
                    if form.text[F_PORT].value == form.protocol.default_port().to_string() {
                        form.text[F_PORT] = TextField::new(&all[next].default_port().to_string(), 5);
                    }
                    form.protocol = all[next];
                    form.chosen.push("protocol");
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_ROWS => {
                    let all = dialer::SCREEN_MODES;
                    let i = all.iter().position(|&m| m == form.mode).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.mode = all[next];
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_FONT => {
                    // The built-in fonts, then the files in the fonts folder.
                    let all: Vec<(u8, String)> = fonts()
                        .into_iter()
                        .map(|f| (f, String::new()))
                        .chain(font_files.iter().map(|n| (0, n.clone())))
                        .collect();
                    let now = (if form.font_file.is_empty() { form.font } else { 0 }, form.font_file.clone());
                    let i = all.iter().position(|c| *c == now).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    (form.font, form.font_file) = all[next].clone();
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_ICE => {
                    let all = [None, Some(true), Some(false)];
                    let i = all.iter().position(|&v| v == form.ice).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.ice = all[next];
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_BAUD => {
                    let all = dialer::BAUD_RATES;
                    let i = all.iter().position(|&b| b == form.baud).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.baud = all[next];
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_AUTO_LOGIN => {
                    form.auto_login = !form.auto_login;
                    form.chosen.push("auto_login");
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_RLOGIN_SWAP => {
                    form.rlogin_swap = !form.rlogin_swap;
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_TELNET_BINARY => {
                    form.telnet_binary = !form.telnet_binary;
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_SSH_AGENT => {
                    form.ssh_agent = !form.ssh_agent;
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_MUSIC => {
                    let all: Vec<Option<Music>> = std::iter::once(None).chain(Music::ALL.map(Some)).collect();
                    let i = all.iter().position(|&m| m == form.music).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.music = all[next];
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_CAPTURE => {
                    form.capture = !form.capture;
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_STATUS => {
                    form.hide_status = !form.hide_status;
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_BELL => {
                    let all: Vec<Option<BellMode>> =
                        std::iter::once(None).chain(BellMode::ALL.iter().copied().map(Some)).collect();
                    let i = all.iter().position(|&m| m == form.bell).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.bell = all[next];
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_CRT => {
                    // The global setting, then each mode.
                    let all: Vec<Option<CrtMode>> =
                        std::iter::once(None).chain(CrtMode::ALL.into_iter().map(Some)).collect();
                    let i = all.iter().position(|&m| m == form.crt).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.crt = all[next];
                }
                Key::Char(' ') | Key::Left | Key::Right if form.focus == F_ENCODING => {
                    let all = Encoding::ALL;
                    let i = all.iter().position(|&e| e == form.encoding).unwrap_or(0);
                    let next = if key == Key::Left { (i + all.len() - 1) % all.len() } else { (i + 1) % all.len() };
                    form.encoding = all[next];
                }
                // (Ctrl-U clears it, as every field.)
                Key::Char(c) if form.focus == F_PORT && !c.is_ascii_digit() && !mods.ctrl => {}
                _ => {
                    if !OPTION_FIELDS.contains(&form.focus) {
                        form.text[form.focus].handle_key(key, mods);
                        form.error = None;
                    }
                }
            },
            Mode::Pick(kind, picker) => {
                if key == Key::Escape && !picker.is_typing() {
                    self.mode = Mode::List;
                } else if let PickerAction::Chosen(paths) = picker.handle_key(key, mods) {
                    let kind = *kind;
                    self.mode = Mode::List;
                    return self.run_prompt(kind, &paths[0].to_string_lossy(), dir);
                }
            }
            Mode::ConfirmOwn(_) => {
                let Mode::ConfirmOwn(list) = std::mem::replace(&mut self.mode, Mode::List) else { unreachable!() };
                match key {
                    Key::Escape => {}
                    Key::Char('y' | 'Y') => return self.merge(*list, true, dir),
                    _ => return self.merge(*list, false, dir),
                }
            }
            Mode::Imported(_, done) => {
                let done = std::mem::take(done);
                self.mode = Mode::List;
                if let Key::Char('u' | 'U') = key {
                    let gone = dir.unmerge(&done);
                    for e in &gone {
                        secrets::forget(e, dir, &*self.secrets);
                    }
                    let gone = match gone.len() {
                        1 => "1 entry is".to_string(),
                        n => format!("{n} entries are"),
                    };
                    self.show_message(format!("The import is undone: {gone} gone again."));
                    return Action::Changed;
                }
            }
            Mode::OfferSave(_) => {
                let Mode::OfferSave(e) = std::mem::replace(&mut self.mode, Mode::List) else { unreachable!() };
                if let Key::Enter | Key::Char('y' | 'Y') = key {
                    let id = dir.add(*e);
                    dir.sort();
                    self.select(dir, &id);
                    // Kept; and its form, as SyncTERM opens it, for a name
                    // and the account just made (Esc leaves it as it is).
                    if let Some(i) = dir.position(&id) {
                        let (form, _) = Form::new(Some(id), dir.entries[i].clone(), &*self.secrets);
                        self.mode = Mode::Edit(Box::new(form));
                    }
                    return Action::Changed;
                }
            }
            Mode::ConfirmPasswords(path) => {
                let path = std::mem::take(path);
                self.mode = Mode::List;
                match key {
                    Key::Escape => {}
                    Key::Char('y' | 'Y') => self.export(&path, true, dir),
                    _ => self.export(&path, false, dir),
                }
            }
            Mode::Prompt(kind, field, wrong) => match key {
                Key::Escape => self.mode = Mode::List,
                Key::Enter => {
                    let (kind, value) = (*kind, field.value.trim().to_string());
                    // One that can't be called stays, to be put right.
                    if kind == PromptKind::QuickDial && !value.is_empty() && Entry::from_address(&value).is_none() {
                        *wrong = Some(format!("Not an address to call: {value}"));
                        return Action::None;
                    }
                    self.mode = Mode::List;
                    if value.is_empty() {
                        return Action::None;
                    }
                    return self.run_prompt(kind, &value, dir);
                }
                _ => {
                    if field.handle_key(key, mods) {
                        *wrong = None;
                    }
                }
            },
            Mode::ConfirmDelete(id) => {
                let id = std::mem::take(id);
                self.mode = Mode::List;
                let group = self.group.clone().filter(|_| matches!(key, Key::Char('g' | 'G')));
                let gone: Vec<Entry> = match (key, group) {
                    (_, Some(g)) => {
                        let (gone, stay) = std::mem::take(&mut dir.entries)
                            .into_iter()
                            .partition(|e| e.group.trim().eq_ignore_ascii_case(&g));
                        dir.entries = stay;
                        gone
                    }
                    (Key::Char('y' | 'Y'), None) => {
                        dir.position(&id).map(|i| dir.entries.remove(i)).into_iter().collect()
                    }
                    _ => Vec::new(),
                };
                for e in &gone {
                    secrets::forget(e, dir, &*self.secrets);
                }
                if !gone.is_empty() {
                    return Action::Changed;
                }
            }
            Mode::ConfirmHangUp(_, room) => {
                let room = *room;
                self.mode = Mode::List;
                match key {
                    Key::Char('y' | 'Y') => return Action::HangUpAndDial,
                    Key::Char('t' | 'T') if room => return Action::NewTab,
                    _ => {}
                }
            }
            Mode::Message(_) => self.mode = Mode::List,
            Mode::Macros(id, editor) => {
                let Some(e) = dir.position(id).map(|i| &mut dir.entries[i]) else {
                    self.mode = Mode::List;
                    return Action::None;
                };
                match editor.handle_key(key, mods, &mut e.macros) {
                    EditAction::None => {}
                    EditAction::Changed => return Action::Changed,
                    EditAction::Close => {
                        if e.macros.iter().all(String::is_empty) {
                            e.macros.clear();
                        }
                        self.mode = Mode::List;
                        return Action::Changed;
                    }
                }
            }
        }
        if let Mode::Edit(form) = &mut self.mode {
            form.scroll();
        }
        Action::None
    }

    /// What a paste goes into.
    pub fn takes(&self) -> Takes {
        match &self.mode {
            Mode::List if self.finding => Takes::Text,
            Mode::Edit(form) => match &form.browse {
                Some((_, picker)) => picker.takes(),
                None if OPTION_FIELDS.contains(&form.focus) => Takes::Nothing,
                None if form.focus == F_PASSWORD => Takes::Secret,
                None => Takes::Text,
            },
            Mode::Prompt(..) | Mode::Macros(..) => Takes::Text,
            Mode::Pick(_, picker) => picker.takes(),
            _ => Takes::Nothing,
        }
    }

    /// A click at (x, y): an entry, a field of its form, or a file.
    pub fn click(&mut self, x: usize, y: usize, dir: &Directory) -> Hit {
        match &mut self.mode {
            Mode::List => {
                let (top, foot) = list_window();
                let n = dir.view_group(&self.filter.value, self.group.as_deref()).len();
                let inside = y > top && y < foot && (1..COLS - 1).contains(&x);
                let Some(pos) = inside.then(|| self.top + y - top - 1).filter(|p| *p < n) else { return Hit::Nothing };
                self.selected = pos;
                Hit::Row
            }
            Mode::Edit(form) => {
                if let Some((_, picker)) = &mut form.browse {
                    return picker.click(y);
                }
                let row = y.checked_sub(FORM_Y + 2).filter(|r| *r < FORM_ROWS && form.top + r < FIELDS.len());
                let Some(row) = row.filter(|_| (FORM_X..FORM_X + FORM_W).contains(&x)) else { return Hit::Nothing };
                // Its value steps on when it is clicked again, or by its arrow.
                let before = std::mem::replace(&mut form.focus, form.top + row);
                match x.checked_sub(FORM_X + 18) {
                    Some(at) if OPTION_FIELDS.contains(&form.focus) => match at {
                        0..=1 => Hit::Key(Key::Left),
                        _ if before == form.focus => Hit::Key(Key::Right),
                        _ => Hit::Focus,
                    },
                    _ => Hit::Focus,
                }
            }
            Mode::Pick(_, picker) => picker.click(y),
            Mode::Macros(id, editor) => {
                dir.position(id).map_or(Hit::Nothing, |i| editor.click(y, dir.entries[i].macros.as_slice()))
            }
            Mode::Message(_) => Hit::Key(Key::Escape),
            // The questions: their answers are the keys named in them, which are
            // spots of their own.
            Mode::Prompt(..)
            | Mode::ConfirmDelete(_)
            | Mode::ConfirmHangUp(..)
            | Mode::ConfirmOwn(_)
            | Mode::ConfirmPasswords(_)
            | Mode::OfferSave(_)
            | Mode::Imported(..) => Hit::Nothing,
        }
    }

    /// The mouse wheel: up is positive.
    pub fn scroll(&mut self, lines: isize, dir: &Directory) {
        match &mut self.mode {
            Mode::List => {
                let n = dir.view_group(&self.filter.value, self.group.as_deref()).len();
                scroll_list(&mut self.top, &mut self.selected, n, list_rows(), lines);
            }
            Mode::Edit(form) => match &mut form.browse {
                Some((_, picker)) => picker.scroll(lines),
                None => scroll_list(&mut form.top, &mut form.focus, FIELDS.len(), FORM_ROWS, lines),
            },
            Mode::Pick(_, picker) => picker.scroll(lines),
            _ => {}
        }
    }

    /// Keys while typing a filter.
    fn find_key(&mut self, key: Key, mods: Mods, dir: &Directory, current: Option<usize>) -> Action {
        let n = dir.view_group(&self.filter.value, self.group.as_deref()).len();
        match key {
            Key::Escape => {
                self.finding = false;
                self.clear_filter(dir, current);
            }
            Key::Enter => {
                self.finding = false;
                if let Some(i) = current {
                    return Action::Connect(i);
                }
            }
            Key::Up => self.selected = self.selected.saturating_sub(1),
            Key::Down if n > 0 => self.selected = (self.selected + 1).min(n - 1),
            Key::PageUp => self.selected = self.selected.saturating_sub(list_rows()),
            Key::PageDown if n > 0 => self.selected = (self.selected + list_rows()).min(n - 1),
            _ => {
                let before = self.filter.value.clone();
                self.filter.handle_key(key, mods);
                if self.filter.value != before {
                    self.selected = 0;
                }
            }
        }
        Action::None
    }

    /// Drop the filter, keeping the selected entry selected.
    fn clear_filter(&mut self, dir: &Directory, current: Option<usize>) {
        self.filter = TextField::new("", 60);
        if let Some(i) = current {
            self.select(dir, &dir.entries[i].id.clone());
        }
    }

    /// Select the entry with this id, e.g. after re-sorting.
    fn select(&mut self, dir: &Directory, id: &str) {
        let view = dir.view_group(&self.filter.value, self.group.as_deref());
        let pos = view.iter().position(|&i| dir.entries[i].id == id);
        self.selected = pos.unwrap_or(0);
    }

    /// The id of the entry selected, if there is one.
    pub fn selected_id(&self, dir: &Directory) -> Option<String> {
        let view = dir.view_group(&self.filter.value, self.group.as_deref());
        view.get(self.selected).map(|&i| dir.entries[i].id.clone())
    }

    /// The directory changed under the list (another BadTerm saved it):
    /// the entry that was selected stays so.
    pub fn keep_selected(&mut self, dir: &Directory, id: Option<String>) {
        if let Some(id) = id {
            self.select(dir, &id);
        }
    }

    /// Ask whether to add a BBS that was called by its address.
    /// Not over an entry that is being written, which it would take the
    /// place of; false then.
    pub fn offer_to_save(&mut self, e: Entry) -> bool {
        let writing = matches!(self.mode, Mode::Edit(_) | Mode::Macros(..) | Mode::Pick(..));
        if !writing {
            self.mode = Mode::OfferSave(Box::new(Entry { id: String::new(), ..e }));
        }
        !writing
    }

    /// Import a list: after asking, if it says where files go or what runs,
    /// whether it is the user's own.
    pub fn import(&mut self, path: &Path, dir: &mut Directory) -> Action {
        match dialer::import(path) {
            Ok(list) if list.with_own_in(dir) > 0 => {
                self.mode = Mode::ConfirmOwn(Box::new(list));
                Action::None
            }
            Ok(list) => self.merge(list, false, dir),
            Err(e) => {
                self.show_message(format!("Import failed: {e:#}"));
                Action::None
            }
        }
    }

    fn merge(&mut self, list: Imported, own: bool, dir: &mut Directory) -> Action {
        let (left_out, with_own, differs) = (list.left_out.clone(), list.with_own_in(dir), list.differing_in(dir, own));
        let done = dir.merge(list.entries(own), own);
        let msg = import_message(&done, dir, &left_out, if own { 0 } else { with_own }, &differs);
        self.mode = Mode::Imported(msg, done);
        Action::Changed
    }

    /// Write the directory to a file. With `passwords`, those in the
    /// keychain too.
    fn export(&mut self, path: &Path, passwords: bool, dir: &Directory) {
        let entries: Result<Vec<Entry>, String> = match passwords {
            true => dir.entries.iter().map(|e| secrets::with_passwords(e, &*self.secrets)).collect(),
            false => Ok(dir.entries.clone()),
        };
        let done = entries
            .map_err(|e| anyhow::anyhow!("could not read the passwords from the keychain: {e}"))
            .and_then(|entries| dialer::export(path, &entries, passwords));
        match done {
            Ok(()) => self.show_message(format!("Exported {} entries to {}", dir.entries.len(), tidy_path(path))),
            Err(e) => self.show_message(format!("Export failed: {e:#}")),
        }
    }

    fn run_prompt(&mut self, kind: PromptKind, value: &str, dir: &mut Directory) -> Action {
        match kind {
            PromptKind::QuickDial => {
                Entry::from_address(value).map_or(Action::None, |e| Action::QuickDial(Box::new(e)))
            }
            PromptKind::Import => self.import(&expand_home(value), dir),
            PromptKind::Export => {
                self.mode = Mode::ConfirmPasswords(expand_home(value));
                Action::None
            }
        }
    }

    /// Render into `s` (80x25). Returns the text cursor position, if any.
    pub fn draw(&mut self, s: &mut Screen, dir: &Directory) -> Option<(usize, usize)> {
        // A group no entry is in any more.
        if self.group.as_ref().is_some_and(|g| !dir.groups().contains(g)) {
            self.group = None;
        }
        let t = theme::current();
        page(s, "Dialing Directory");
        let view = dir.view_group(&self.filter.value, self.group.as_deref());
        let total = dir.entries.len();
        let entries = if total == 1 { "entry" } else { "entries" };
        let count = if view.len() == total { total.to_string() } else { format!("{} of {total}", view.len()) };
        if metal::art() == metal::Art::Plain {
            let group = self.group.as_ref().map(|g| format!("{}: ", truncate(g, 20))).unwrap_or_default();
            let line = format!("{group}{count} {entries} ");
            let x = COLS - line.chars().count();
            label(s, x, 0, &line, t.title_bar.fg(), t.title_bar.bg());
        } else {
            // The wordmark, and in the dark it leaves at the right which
            // BadTerm this is and what is listed.
            metal::header(s);
            let group = self.group.as_ref().map(|g| truncate(g, 10)).unwrap_or_default();
            let version = format!("v{}", env!("CARGO_PKG_VERSION"));
            metal::on_header(s, 1, &version, true, false);
            metal::on_header(s, 2, "badterm.com", false, false);
            metal::on_header(s, 5, &group, false, false);
            metal::on_header(s, 6, &count, true, false);
            metal::on_header(s, 7, entries, false, true);
        }
        let (edge, foot) = list_window();
        let (list_top, list_rows) = (edge + 1, list_rows());
        s.fill_rect(1, list_top, COLS - 2, list_rows, Cell::new(b' ', t.entries.fg(), t.entries.bg()));
        metal::edge(s, 0, edge, COLS, foot - edge + 1, 2);
        for (x, name) in [(4, " Name "), (33, " Address "), (61, " Type "), (69, " Calls ")] {
            let ink = metal::readable(t.headings.bg(), &[t.field_value.fg(), t.headings.fg()]);
            label(s, x, edge, name, ink, t.headings.bg());
        }
        let (list_fg, list_bg) = (t.entries.fg(), t.entries.bg());
        // Names in the brighter of the list's color and the information
        // line's, addresses in the other, if that can be read here at all.
        let shine = |a: theme::Attr| metal::light(a.fg());
        let ground = metal::light(list_bg);
        let (bright, quiet) = match (shine(t.entries), shine(t.info)) {
            (_, info) if info.abs_diff(ground) < 60 => (t.entries, t.entries),
            (own, info) if info > own => (t.info, t.entries),
            _ => (t.entries, t.info),
        };

        let n = view.len();
        self.selected = self.selected.min(n.saturating_sub(1));
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + list_rows {
            self.top = self.selected + 1 - list_rows;
        }
        // Where there are no entries, the cold of the metal rises off its foot.
        let free = list_rows.saturating_sub(n.max(3) + 1).min(4);
        metal::embers(s, 1, COLS - 2, foot - 1, free, list_bg);
        if n == 0 && !dir.entries.is_empty() {
            text(s, 2, list_top + 1, COLS - 4, "Nothing matches. Esc clears the search.", list_fg, list_bg);
        } else if n == 0 {
            text(
                s,
                2,
                list_top + 1,
                COLS - 4,
                "No entries yet. Press Ins to add a BBS, Q to dial an address,",
                list_fg,
                list_bg,
            );
            text(
                s,
                2,
                list_top + 2,
                COLS - 4,
                "or I to import a directory (SyncTERM, NetRunner, EtherTerm, CSV...).",
                list_fg,
                list_bg,
            );
        }
        for (row, (pos, e)) in
            view.iter().map(|&i| &dir.entries[i]).enumerate().skip(self.top).take(list_rows).enumerate()
        {
            let (y, on) = (list_top + row, pos == self.selected);
            let a = if on { t.selected } else { t.entries };
            let (name, addr) = if on { (a, a) } else { (bright, quiet) };
            let bg = a.bg();
            s.fill_rect(1, y, COLS - 2, 1, Cell::new(b' ', a.fg(), bg));
            if on {
                metal::chosen(s, 1, y, COLS - 2, bg);
            }
            // Pinned entries are marked with a diamond.
            if e.pinned {
                label(s, 3, y, "\u{2666}", t.keys.fg(), bg);
            }
            label(s, 5, y, &truncate(&e.name, 28), name.fg(), bg);
            label(s, 34, y, &truncate(&e.address(), 27), addr.fg(), bg);
            // A newer BadTerm's protocol by its own name, not as Telnet.
            let kind = e.unread("protocol").unwrap_or_else(|| e.protocol.name().to_string());
            label(s, 62, y, &truncate(&kind, 8), a.fg(), bg);
            let calls = e.calls.to_string();
            label(s, 75 - calls.len().min(5), y, &calls, a.fg(), bg);
        }
        // Scroll indicators.
        if self.top > 0 {
            label(s, COLS - 1, list_top, "\u{25B2}", t.headings.fg(), t.border.bg());
            spot(COLS - 1, list_top, 1, Key::PageUp);
        }
        if self.top + list_rows < n {
            label(s, COLS - 1, foot - 1, "\u{25BC}", t.headings.fg(), t.border.bg());
            spot(COLS - 1, foot - 1, 1, Key::PageDown);
        }

        if let Some(e) = view.get(self.selected).map(|&i| &dir.entries[i]) {
            let last = e.last_connected.map(format_date).unwrap_or_else(|| "never".into());
            let mut info = format!(" Last called: {last}   Emulation: {}", e.encoding.name());
            if !e.group.is_empty() && self.group.is_none() {
                info.push_str(&format!("   Group: {}", e.group));
            }
            if !e.comment.is_empty() {
                info.push_str(&format!("   {}", e.comment));
            }
            text(s, 0, 22, COLS, &super::fit_words(&info, COLS), t.info.fg(), t.info.bg());
        }

        // A newer version: a line like the others, for whoever looks.
        if let Some((line, _)) = &self.news {
            text(s, 1, 23, COLS - 2, line, t.help.fg(), t.help.bg());
        }

        // The bottom line: the search, or the keys the status bar has no
        // room for.
        let mut cursor = None;
        if self.finding || !self.filter.value.is_empty() {
            label(s, 1, 24, "Find:", t.help_key.fg(), t.help_key.bg());
            let a = if self.finding { t.input } else { t.info };
            let (fg, bg) = (a.fg(), a.bg());
            let pos = self.filter.draw(s, 7, 24, 40, false, fg, bg);
            if self.finding {
                cursor = Some(pos);
            }
        } else {
            let keys = format!("S Sort ({})  G Group  Q Quick dial  I Import  X Export  O Settings", dir.sort.name());
            key_line(s, 1, 24, COLS - 2, &keys, t.help_key, t.help);
        }

        // What the keys go to now stands in front of it all.
        if !matches!(self.mode, Mode::List) {
            take_spots();
            metal::dim(s, &theme::ui_look(), true);
        }
        match &mut self.mode {
            Mode::List => cursor,
            Mode::Edit(form) => {
                let cursor = draw_form(s, form);
                match &mut form.browse {
                    Some((field, picker)) => {
                        let (title, note, enter) = match *field {
                            F_SCRIPT => ("Script", "A .rhai script, run once connected", "choose"),
                            F_KEY_FILE => ("SSH Key File", "The private key to log in with", "choose"),
                            F_CAPTURE_FILE => (
                                "Capture File",
                                "{name} {date} {time} in the name are filled in; .txt for text only",
                                "use this name",
                            ),
                            F_DOWNLOADS => ("Downloads", "Where this BBS's downloads go", "choose"),
                            _ => ("Uploads", "Where uploads to this BBS start from", "choose"),
                        };
                        picker.window(s, title, note, enter)
                    }
                    None => Some(cursor),
                }
            }
            Mode::Pick(kind, picker) => {
                let (title, note, enter) = match kind {
                    PromptKind::Export => {
                        ("Export Directory", "The format follows the extension: .lst .csv .json .toml", "export")
                    }
                    _ => (
                        "Import Directory",
                        "SyncTERM .lst, NetRunner .phn, Qodem fonebook.txt, .csv, .xml...",
                        "import",
                    ),
                };
                picker.window(s, title, note, enter)
            }
            Mode::Prompt(kind, field, wrong) => {
                let (title, hint) = match kind {
                    PromptKind::QuickDial => {
                        ("Quick Dial", "host, host:port, or ssh://, telnets://, rlogin://, raw://host")
                    }
                    PromptKind::Import => {
                        ("Import Directory", "SyncTERM .lst, NetRunner .phn, Qodem fonebook.txt, .csv, .xml...")
                    }
                    PromptKind::Export => ("Export Directory", "Format follows extension: .lst .csv .json .toml"),
                };
                let (x, y, w) = (6, 9, 68);
                frame(s, x, y, w, 6, title, t.window.fg(), t.window.bg());
                let hint = wrong.as_deref().map_or(hint.to_string(), |wrong| truncate(wrong, w - 4));
                label(s, x + 2, y + 1, &hint, t.window_text.fg(), t.window_text.bg());
                Some(field.draw(s, x + 2, y + 3, w - 4, false, t.input.fg(), t.input.bg()))
            }
            Mode::ConfirmDelete(id) => {
                let name = dir.position(id).map(|i| dir.entries[i].name.as_str()).unwrap_or("");
                let msg = format!("Remove \"{}\" from the directory?", truncate(name, 40));
                let whole = self.group.as_ref().map(|g| {
                    let n = dir.entries.iter().filter(|e| e.group.trim().eq_ignore_ascii_case(g)).count();
                    format!("The whole group \"{}\" ({n})", truncate(g, 16))
                });
                let mut choices = vec![("Y", "Remove"), ("N", "Keep")];
                if let Some(whole) = &whole {
                    choices.insert(1, ("G", whole.as_str()));
                }
                confirm_box(s, "Remove entry?", &msg, &choices);
                None
            }
            Mode::ConfirmOwn(list) => {
                let n = list.with_own_in(dir);
                let say = if n == 1 { "says" } else { "say" };
                let msg = format!(
                    "{n} of its entries {say} where files go or what runs: captures, folders, scripts, keys, macros. \
                     Keep that? Only for a list of your own."
                );
                confirm_box(s, "Import", &msg, &[("N", "Leave that out"), ("Y", "Keep it")]);
                None
            }
            Mode::Imported(msg, _) => {
                confirm_box(s, "Imported", msg, &[("U", "Undo import"), ("Enter", "Keep")]);
                None
            }
            Mode::OfferSave(e) => {
                let msg = format!("Add {} to the dialing directory?", truncate(&e.address(), 50));
                confirm_box(s, "Keep this BBS?", &msg, &[("Y", "Add"), ("N", "No")]);
                None
            }
            Mode::ConfirmPasswords(_) => {
                let msg = "With the passwords? Anyone who has the file can read them: only for a copy of your own.";
                confirm_box(s, "Export", msg, &[("N", "Without"), ("Y", "With passwords")]);
                None
            }
            Mode::ConfirmHangUp(msg, room) => {
                let mut choices = vec![("Y", "Hang up and dial"), ("N", "Stay connected")];
                if *room {
                    choices.insert(0, ("T", "New tab"));
                }
                confirm_box(s, "Still connected", msg, &choices);
                None
            }
            Mode::Message(msg) => {
                message_box(s, "BadTerm", msg);
                None
            }
            Mode::Macros(id, editor) => {
                let e = &dir.entries[dir.position(id)?];
                let title = format!("Macros for {}", truncate(&e.name, 40));
                Some(editor.draw(s, &title, &e.macros, Some(&self.global_macros)))
            }
        }
    }
}

fn draw_form(s: &mut Screen, form: &Form) -> (usize, usize) {
    let (x, y, w, h) = (FORM_X, FORM_Y, FORM_W, FORM_H);
    let title = if form.id.is_some() { "Edit Entry" } else { "New Entry" };
    let t = theme::current();
    frame(s, x, y, w, h, title, t.window.fg(), t.window.bg());
    let mut cursor = (0, 0);
    let fx = x + 18;
    let fw = w - 20;
    for (i, name) in FIELDS.iter().enumerate().skip(form.top).take(FORM_ROWS) {
        let yy = y + 2 + i - form.top;
        let focused = i == form.focus;
        let name_attr = if focused { t.keys } else { t.field_name };
        text(s, x + 2, yy, 16, &format!("{name:>15}"), name_attr.fg(), name_attr.bg());
        let a = if focused { t.input } else { t.field_value };
        let (fg, bg) = (a.fg(), a.bg());
        match i {
            F_PROTOCOL => {
                // A newer BadTerm's, until another is chosen here.
                let newer = form.base.unread("protocol").filter(|_| !form.chosen.contains(&"protocol"));
                let v = match newer {
                    Some(p) => format!("\u{25C4} {} \u{25BA} (a newer BadTerm's)", truncate(&p, 16)),
                    None => format!("\u{25C4} {:<7} \u{25BA}", form.protocol.name()),
                };
                text(s, fx, yy, fw, &v, fg, bg);
            }
            F_ENCODING => {
                text(s, fx, yy, fw, &format!("\u{25C4} {:<7} \u{25BA}", form.encoding.name()), fg, bg);
                let note = match form.encoding {
                    Encoding::Petscii => "(Commodore 64: 40x25, its font)",
                    Encoding::C128 => "(Commodore 128: 80x25 PETSCII)",
                    Encoding::Atascii => "(Atari 8-bit: 40x24, its font)",
                    Encoding::Viewdata => "(Prestel: 40x24, teletext graphics)",
                    Encoding::Mode7 => "(BBC Micro teletext: 40x25)",
                    Encoding::Igs => "(Atari ST: VT-52 with IGS graphics)",
                    Encoding::Skypix => "(Amiga: ANSI with SkyPix graphics)",
                    Encoding::Avatar => "(AVT/0+ codes as well as ANSI)",
                    Encoding::Rip => "(graphics; 80x43 text over them)",
                    _ => "",
                };
                label(s, fx + 12, yy, note, t.note.fg(), bg);
            }
            F_ROWS => {
                let (c, r) = form.mode;
                text(s, fx, yy, fw, &format!("\u{25C4} {:<7} \u{25BA}", format!("{c}x{r}")), fg, bg);
            }
            F_FONT if !form.font_file.is_empty() => {
                text(s, fx, yy, fw, &format!("\u{25C4} {:<16} \u{25BA}", truncate(&form.font_file, 16)), fg, bg);
                label(s, fx + 21, yy, "(a font file)", t.note.fg(), bg);
            }
            F_FONT => {
                text(s, fx, yy, fw, &format!("\u{25C4} {:<16} \u{25BA}", font_name(form.font)), fg, bg);
                if let Some(note) = font_note(form.font) {
                    label(s, fx + 21, yy, &format!("({note})"), t.note.fg(), bg);
                }
            }
            F_ICE => {
                let (v, hint) = match form.ice {
                    None => ("Auto", "(the BBS decides)"),
                    Some(true) => ("On", "(bright backgrounds)"),
                    Some(false) => ("Off", "(blinking text)"),
                };
                text(s, fx, yy, fw, &format!("\u{25C4} {v:<4} \u{25BA}"), fg, bg);
                label(s, fx + 9, yy, hint, t.note.fg(), bg);
            }
            F_BAUD => {
                let v = if form.baud == 0 { "Unlimited".to_string() } else { format!("{} bps", form.baud) };
                text(s, fx, yy, fw, &format!("\u{25C4} {v:<10} \u{25BA}"), fg, bg);
                if form.baud != 0 {
                    label(s, fx + 15, yy, "(as over a modem)", t.note.fg(), bg);
                }
            }
            F_AUTO_LOGIN if form.base.unread("auto_login").is_some() && !form.chosen.contains(&"auto_login") => {
                let newer = form.base.unread("auto_login").unwrap_or_default();
                let v = format!("\u{25C4} {} \u{25BA} (a newer BadTerm's)", truncate(&newer, 16));
                text(s, fx, yy, fw, &v, fg, bg);
            }
            F_AUTO_LOGIN => {
                let v = if form.auto_login { "On " } else { "Off" };
                text(s, fx, yy, fw, &format!("\u{25C4} {v} \u{25BA}"), fg, bg);
                let ssh_login = !form.text[F_SSH_USER].value.trim().is_empty();
                let hint = match form.protocol {
                    Protocol::Ssh if !ssh_login => "(the protocol logs in)".to_string(),
                    Protocol::Rlogin => "(the protocol logs in)".to_string(),
                    _ => format!("(answers Login/Password; or {})", crate::hotkeys::label("L")),
                };
                label(s, fx + 8, yy, &hint, t.note.fg(), bg);
            }
            F_MUSIC => {
                let name = match form.music {
                    None => "Default",
                    Some(Music::Off) => "Off",
                    Some(Music::On) => "On",
                    Some(Music::All) => "On, with ESC [ M",
                };
                text(s, fx, yy, fw, &format!("\u{25C4} {name:<16} \u{25BA}"), fg, bg);
                if form.music.is_none() {
                    label(s, fx + 21, yy, &format!("({})", crate::hotkeys::label("M")), t.note.fg(), bg);
                }
            }
            F_RLOGIN_SWAP => {
                let v = if form.rlogin_swap { "Swapped" } else { "Usual  " };
                text(s, fx, yy, fw, &format!("\u{25C4} {v} \u{25BA}"), fg, bg);
                let hint = if form.rlogin_swap { "(as some BBSes want them)" } else { "(RLogin only)" };
                label(s, fx + 12, yy, hint, t.note.fg(), bg);
            }
            F_SSH_AGENT => {
                let v = if form.ssh_agent { "On " } else { "Off" };
                text(s, fx, yy, fw, &format!("\u{25C4} {v} \u{25BA}"), fg, bg);
                let hint = if form.ssh_agent { "(and ~/.ssh: two keys at most)" } else { "(only the key file above)" };
                label(s, fx + 8, yy, hint, t.note.fg(), bg);
            }
            F_TELNET_BINARY => {
                let v = if form.telnet_binary { "On " } else { "Off" };
                text(s, fx, yy, fw, &format!("\u{25C4} {v} \u{25BA}"), fg, bg);
                let hint = if form.telnet_binary { "(telnet only)" } else { "(for a BBS that gets it wrong)" };
                label(s, fx + 8, yy, hint, t.note.fg(), bg);
            }
            F_BELL => {
                let name = form.bell.map_or("Default", BellMode::name);
                text(s, fx, yy, fw, &format!("\u{25C4} {name:<14} \u{25BA}"), fg, bg);
                if form.bell.is_none() {
                    label(s, fx + 19, yy, "(Settings)", t.note.fg(), bg);
                }
            }
            F_STATUS => {
                let v = if form.hide_status { "Off" } else { "On " };
                text(s, fx, yy, fw, &format!("\u{25C4} {v} \u{25BA}"), fg, bg);
                if form.hide_status {
                    label(s, fx + 8, yy, "(the BBS's screen alone)", t.note.fg(), bg);
                }
            }
            F_CAPTURE => {
                let v = if form.capture { "On " } else { "Off" };
                text(s, fx, yy, fw, &format!("\u{25C4} {v} \u{25BA}"), fg, bg);
                label(
                    s,
                    fx + 8,
                    yy,
                    &format!("(records each call; or {})", crate::hotkeys::label("C")),
                    t.note.fg(),
                    bg,
                );
            }
            F_PORT if form.protocol == Protocol::Modem => {
                text(s, fx, yy, fw, "", fg, bg);
                label(s, fx, yy, "(a modem has none)", t.note.fg(), bg);
            }
            F_CRT => {
                let name = form.crt.map_or("Default", CrtMode::name);
                text(s, fx, yy, fw, &format!("\u{25C4} {name:<12} \u{25BA}"), fg, bg);
                if form.crt.is_none() {
                    label(s, fx + 17, yy, &format!("({})", crate::hotkeys::label("P")), t.note.fg(), bg);
                }
            }
            _ => {
                let hidden = i == F_PASSWORD || i == F_SYSTEM_PASSWORD;
                let pos = form.text[i].draw(s, fx, yy, fw, hidden, fg, bg);
                if focused {
                    cursor = pos;
                }
                // What a field holds, where it isn't obvious.
                let hint = match i {
                    F_ADDRESS if form.protocol == Protocol::Modem => "phone number".to_string(),
                    F_CAPTURE_FILE => "{name} {date} {time}; .txt: text only".into(),
                    F_DOWNLOADS | F_UPLOADS => "the folder in the settings".into(),
                    F_GROUP => "none; G in the list shows one group".into(),
                    F_SCRIPT => "a .rhai file, run once connected".into(),
                    F_USER if form.protocol == Protocol::Ssh => "asked when calling".into(),
                    // (RLogin and SSH log in with the others as they call.)
                    F_SYSTEM_PASSWORD
                        if form.protocol == Protocol::Rlogin
                            || form.protocol == Protocol::Ssh && form.text[F_SSH_USER].value.trim().is_empty() =>
                    {
                        format!("a sysop's; {} sends it", crate::hotkeys::label("L"))
                    }
                    F_SYSTEM_PASSWORD => format!("a sysop's; {} sends it third", crate::hotkeys::label("L")),
                    F_SSH_USER => "SSH's own, where the BBS then asks; empty: the user name".into(),
                    _ => String::new(),
                };
                if !hint.is_empty() && form.text[i].value.is_empty() && !focused {
                    label(s, fx, yy, &truncate(&hint, fw), t.note.fg(), bg);
                }
            }
        }
    }
    // There are more fields above or below.
    if form.top > 0 {
        label(s, x + w - 1, y + 2, "\u{25B2}", t.window.fg(), t.window.bg());
    }
    if form.top + FORM_ROWS < FIELDS.len() {
        label(s, x + w - 1, y + 1 + FORM_ROWS, "\u{25BC}", t.window.fg(), t.window.bg());
    }
    if let Some(err) = &form.error {
        text(s, x + 2, y + h - 2, w - 4, err, t.error.fg(), t.error.bg());
    }
    cursor
}

/// What an import did, in a few words: how many came, the group they are in,
/// what was left out and why. `differs`: the entries here already that the
/// list says other things of, which are kept as they are.
pub fn import_message(
    done: &Merged,
    dir: &Directory,
    left_out: &[(String, String)],
    dropped: usize,
    differs: &[String],
) -> String {
    let added = done.added.len();
    let new = if added == 1 { "1 new entry".to_string() } else { format!("{added} new entries") };
    let mut msg = match done.present.len() {
        0 => format!("Imported {new}."),
        present => format!("Imported {new} ({present} already present)."),
    };
    let groups: Vec<&str> =
        done.added.iter().filter_map(|id| dir.position(id)).map(|i| dir.entries[i].group.trim()).collect();
    if let Some(&g) = groups.first().filter(|g| !g.is_empty() && groups.iter().all(|h| h == *g)) {
        let they = if added == 1 { "It is" } else { "They are" };
        msg.push_str(&format!(" {they} in the group \"{g}\" (G)."));
    }
    // What an import of one's own list changes in those already here.
    match done.changed.len() {
        0 => {}
        1 => msg.push_str(" 1 entry already here took what the list says about files, keys and scripts."),
        n => msg.push_str(&format!(" {n} entries already here took what the list says about files, keys and scripts.")),
    }
    if dropped > 0 {
        msg.push_str(&format!(" What {dropped} of them said about files, keys and scripts was left out."));
    }
    if let [first, rest @ ..] = left_out {
        let more = if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) };
        msg.push_str(&format!(" Left out, as BadTerm cannot call it: {} ({}){more}.", first.0, first.1));
    }
    // What the list says that did not come in, or came in beside what was
    // here (a board moved, or renamed): the import changes no entry's own.
    let some = |names: &[String]| match names {
        [one] => (one.clone(), true),
        [first, rest @ ..] => (format!("{first} and {} more", rest.len()), false),
        [] => (String::new(), true),
    };
    if !differs.is_empty() {
        let (who, one) = some(differs);
        let is = if one { "is kept as it is" } else { "are kept as they are" };
        msg.push_str(&format!(" {who} {is} here, though the list says otherwise."));
    }
    if !done.beside.is_empty() {
        let (who, one) = some(&done.beside);
        msg.push_str(&match one {
            true => format!(" {who} was added beside one here by that name or at that address."),
            false => format!(" {who} were added beside ones here by those names or at those addresses."),
        });
    }
    msg
}

/// SyncTERM's own dialing directory, where SyncTERM keeps it on this
/// system (syncterm.c, `get_syncterm_filename`; `~/.syncterm` on Linux
/// before its XDG move), if it is there: by what it is, and where.
fn syncterm_lists(home: &Path, config: &Path) -> Vec<(String, PathBuf)> {
    let at = if cfg!(target_os = "macos") {
        vec![home.join("Library").join("Preferences").join("SyncTERM").join("SyncTERM.lst")]
    } else if cfg!(windows) {
        vec![config.join("SyncTERM").join("syncterm.lst")]
    } else {
        vec![config.join("syncterm").join("syncterm.lst"), home.join(".syncterm").join("syncterm.lst")]
    };
    let names = ["SyncTERM's list", "SyncTERM's older list"];
    at.into_iter().zip(names).filter(|(p, _)| p.is_file()).map(|(p, name)| (name.to_string(), p)).collect()
}

/// The fonts an entry can have, in the order the form steps through.
pub fn fonts() -> Vec<u8> {
    std::iter::once(0)
        .chain(EXTRA_FONTS.iter().map(|&(id, _)| id))
        .chain(CODEPAGE_FONTS.iter().map(|&(id, ..)| id))
        .collect()
}

pub fn font_name(id: u8) -> &'static str {
    EXTRA_FONTS
        .iter()
        .find(|&&(f, _)| f == id)
        .map(|&(_, name)| name)
        .or_else(|| CODEPAGE_FONTS.iter().find(|&&(f, ..)| f == id).map(|&(_, name, _)| name))
        .unwrap_or("CP437 (IBM PC)")
}

/// What a font is for, beside its name in the entry form.
fn font_note(id: u8) -> Option<&'static str> {
    if EXTRA_FONTS.iter().any(|&(f, _)| f == id) {
        return Some("Amiga");
    }
    CODEPAGE_FONTS.iter().find(|&&(f, ..)| f == id).map(|&(.., lang)| lang)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::tests::Memory;

    fn dir() -> Directory {
        let mut d = Directory::default();
        d.merge(
            vec![Entry::from_address("alpha.example.org").unwrap(), Entry::from_address("beta.example.org").unwrap()],
            false,
        );
        d
    }

    fn key(ui: &mut DialerUi, d: &mut Directory, k: Key) -> Action {
        ui.handle_key(k, Mods::default(), d)
    }

    /// SyncTERM's list is found where SyncTERM keeps it, hidden folder or
    /// not, so the import picker can offer it.
    #[test]
    fn syncterm_s_own_list_is_found() {
        let home = std::env::temp_dir().join(format!("badterm-syncterm-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let config = home.join("config");
        std::fs::create_dir_all(&config).unwrap();
        assert!(syncterm_lists(&home, &config).is_empty());
        let at = if cfg!(target_os = "macos") {
            home.join("Library/Preferences/SyncTERM/SyncTERM.lst")
        } else if cfg!(windows) {
            config.join("SyncTERM").join("syncterm.lst")
        } else {
            config.join("syncterm").join("syncterm.lst")
        };
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, "[Vertrauen]\n").unwrap();
        assert_eq!(syncterm_lists(&home, &config), [("SyncTERM's list".to_string(), at.clone())]);
        // And the one an older SyncTERM kept in ~/.syncterm.
        if cfg!(all(unix, not(target_os = "macos"))) {
            let old = home.join(".syncterm").join("syncterm.lst");
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            std::fs::write(&old, "[Vertrauen]\n").unwrap();
            assert_eq!(syncterm_lists(&home, &config)[1], ("SyncTERM's older list".to_string(), old));
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn escape_closes_instead_of_quitting() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        assert!(matches!(key(&mut ui, &mut d, Key::Escape), Action::Close));
    }

    /// A letter jumps to the next entry starting with it; with no entries,
    /// or none shown by a find, every key does nothing (it once closed
    /// BadTerm).
    #[test]
    fn a_letter_jumps_and_an_empty_list_takes_every_key() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Char('b'));
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(1)));
        // A letter no entry starts with leaves the selection where it was.
        key(&mut ui, &mut d, Key::Char('7'));
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(1)));

        let mut empty = Directory::default();
        for c in "abcdefghijklmnopqrstuvwxyz0123456789ABCDEMPUZ".chars() {
            let mut ui = DialerUi::new(PathBuf::new(), Rc::new(Memory::default()));
            key(&mut ui, &mut empty, Key::Char(c));
        }
        // A find that shows nothing.
        let mut ui = DialerUi::new(PathBuf::new(), Rc::new(Memory::default()));
        key(&mut ui, &mut d, Key::Char('/'));
        typed(&mut ui, &mut d, "nothing like it");
        key(&mut ui, &mut d, Key::Enter);
        key(&mut ui, &mut d, Key::Char('b'));
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::None));
    }

    /// An entry's comment too long for the line under the list ends at a
    /// whole word, with a mark, as the list's names do.
    #[test]
    fn a_long_comment_ends_at_a_whole_word() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        d.entries[0].comment = "A comment that goes on and on, to see whether it is cut where a word ends".into();
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let line = Screen::row_text(s.row(22));
        assert!(line.ends_with("\u{00BB}") && line.chars().count() <= COLS, "{line}");
        let kept = line.trim_end_matches('\u{00BB}');
        let last = kept.rsplit(' ').next().unwrap();
        assert!(d.entries[0].comment.split(' ').any(|w| w == last), "{line}");
    }

    #[test]
    fn hang_up_confirmation() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(0)));

        ui.confirm_hang_up("Alpha", "Beta", true);
        assert_eq!(ui.status_help(), "T New tab  Y Hang up and dial  N Stay connected");
        assert!(matches!(key(&mut ui, &mut d, Key::Char('y')), Action::HangUpAndDial));
        // Back to the list afterwards.
        assert!(matches!(key(&mut ui, &mut d, Key::Escape), Action::Close));

        // T keeps the call and dials in a new tab.
        ui.confirm_hang_up("Alpha", "Beta", true);
        assert!(matches!(key(&mut ui, &mut d, Key::Char('T')), Action::NewTab));

        // Anything else keeps the call and returns to the list.
        ui.confirm_hang_up("Alpha", "Beta", true);
        assert!(matches!(key(&mut ui, &mut d, Key::Char('n')), Action::None));
        assert!(ui.status_help().starts_with("Enter Dial"));

        // With no room for another tab, there is no T.
        ui.confirm_hang_up("Alpha", "Beta", false);
        assert_eq!(ui.status_help(), "Y Hang up and dial  N Stay connected");
        assert!(matches!(key(&mut ui, &mut d, Key::Char('t')), Action::None));
    }

    #[test]
    fn the_hang_up_question_fits_with_long_names() {
        let (mut ui, d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        let long = "A Very Long Bulletin Board System Name Indeed";
        ui.confirm_hang_up(long, long, true);
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
        let row = rows.iter().find(|r| r.contains("New tab")).expect("the choices");
        assert!(row.contains("Hang up and dial") && row.contains("Stay connected"), "{row}");
        // The window's right edge is on the screen too.
        let after = row.split("Stay connected").nth(1).unwrap_or("");
        assert!(after.contains(['\u{2588}', '\u{2593}', '\u{2592}', '\u{2591}']), "{rows:#?}");
    }

    #[test]
    fn pinning_moves_an_entry_to_the_top() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Down);
        assert!(matches!(key(&mut ui, &mut d, Key::Char('p')), Action::Changed));
        assert!(d.entries[0].pinned && d.entries[0].host == "beta.example.org");
        // The selection follows the entry.
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(0)));
    }

    /// Another BadTerm changes an entry, and calls it, while its form is
    /// open here: Enter puts in what the form changed and keeps the rest.
    #[test]
    fn an_open_form_keeps_what_changed_meanwhile() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_USER;
        let host = d.entries[0].host.clone();
        // As a refresh from the other window brings it in.
        let e = &mut d.entries[0];
        (e.comment, e.calls, e.last_connected, e.pinned) = ("B-comment".into(), 1, Some(1_797_514_534), true);
        for c in "fromA".chars() {
            key(&mut ui, &mut d, Key::Char(c));
        }
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        let e = d.entries.iter().find(|e| e.host == host).unwrap();
        assert_eq!(
            (e.username.as_str(), e.comment.as_str(), e.calls, e.last_connected, e.pinned),
            ("fromA", "B-comment", 1, Some(1_797_514_534), true)
        );
        // Opened and left as it was, Enter changes nothing.
        let before = d.clone();
        key(&mut ui, &mut d, Key::Char('e'));
        d.entries[0].calls = 2;
        let mut want = d.clone();
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        want.sort();
        assert_eq!(d, want);
        assert_ne!(d, before);
    }

    /// A newer BadTerm's protocol and port show in the form as they are; Enter
    /// keeps them, and they go once something else is chosen here (Telnet
    /// and port 23 too, which this BadTerm reads them as).
    #[test]
    fn a_newer_badterms_settings_in_the_form() {
        let text = "[[entry]]\nname = \"W\"\nhost = \"w.example\"\nprotocol = \"websocket\"\n\n\
                    [[entry]]\nname = \"X\"\nhost = \"x.example\"\nport = \"abc\"\n";
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), Directory::default());
        for e in Directory::from_table(text.parse().unwrap()).entries {
            d.add(e);
        }
        let shown = |ui: &mut DialerUi, d: &Directory| {
            let mut s = Screen::new(COLS, ROWS, 0);
            ui.draw(&mut s, d);
            (0..ROWS).map(|y| Screen::row_text(s.row(y)) + "\n").collect::<String>()
        };
        assert!(shown(&mut ui, &d).contains("websock"), "the list's Type");
        key(&mut ui, &mut d, Key::Char('e'));
        let form = shown(&mut ui, &d);
        assert!(form.lines().any(|l| l.contains("websocket") && l.contains("(a newer BadTerm's)")), "{form}");
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert!(d.entries[0].cannot_call().is_some(), "kept as it was");
        // Telnet, chosen: on to the next one and back.
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_PROTOCOL;
        key(&mut ui, &mut d, Key::Right);
        key(&mut ui, &mut d, Key::Left);
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert_eq!((d.entries[0].cannot_call(), d.entries[0].protocol), (None, Protocol::Telnet));
        // The port that cannot be read is shown, and must be another.
        key(&mut ui, &mut d, Key::Down);
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        assert_eq!(form.text[F_PORT].value, "abc");
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::None));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.text[F_PORT] = TextField::new("23", 5);
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert_eq!((d.entries[1].cannot_call(), d.entries[1].port), (None, 23));
        assert_eq!(d.entries.len(), 2);
    }

    /// Ctrl-U clears the port, as it does every field of the form; a
    /// letter is no port.
    #[test]
    fn ctrl_u_clears_the_port_too() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_PORT;
        ui.handle_key(Key::Char('u'), Mods { ctrl: true, ..Mods::default() }, &mut d);
        for c in "2x6698".chars() {
            key(&mut ui, &mut d, Key::Char(c));
        }
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert_eq!(d.entries[0].port, 26698);
    }

    /// The system password's note says when Alt-L sends it: third on
    /// telnet, at once where the protocol has logged in with the others.
    #[test]
    fn the_system_passwords_note_follows_the_protocol() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        let mut note = |protocol: Protocol| {
            key(&mut ui, &mut d, Key::Char('e'));
            let Mode::Edit(form) = &mut ui.mode else { panic!() };
            (form.protocol, form.focus) = (protocol, 0);
            let mut s = Screen::new(COLS, ROWS, 0);
            ui.draw(&mut s, &d);
            key(&mut ui, &mut d, Key::Escape);
            (0..ROWS).map(|y| Screen::row_text(s.row(y))).find(|r| r.contains("a sysop's")).unwrap_or_default()
        };
        assert!(note(Protocol::Telnet).contains("sends it third"));
        for protocol in [Protocol::Rlogin, Protocol::Ssh] {
            let row = note(protocol);
            assert!(row.contains("sends it") && !row.contains("third"), "{protocol}: {row}");
        }
    }

    /// An entry can offer the SSH agent's keys; it doesn't unless told.
    #[test]
    fn the_ssh_agent_per_entry() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        assert!(!d.entries[0].ssh_agent);
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_SSH_AGENT;
        key(&mut ui, &mut d, Key::Char(' '));
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let text: String = (0..ROWS).map(|y| Screen::row_text(s.row(y)) + "\n").collect();
        assert!(text.contains("SSH agent keys") && text.contains("two keys at most"), "{text}");
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert!(d.entries[0].ssh_agent);
    }

    #[test]
    fn phosphor_mode_per_entry() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        assert_eq!(form.crt, None);
        form.focus = F_CRT;
        // Default, off, color, green.
        for _ in 0..3 {
            key(&mut ui, &mut d, Key::Right);
        }
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert_eq!(d.entries[0].crt, Some(CrtMode::Green));

        // Left goes back: from green to color.
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_CRT;
        key(&mut ui, &mut d, Key::Left);
        let Mode::Edit(form) = &ui.mode else { panic!() };
        assert_eq!(form.crt, Some(CrtMode::Color));
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let rows: Vec<String> = (0..ROWS).map(|y| s.row(y).iter().map(|c| c.ch as char).collect()).collect();
        assert!(rows.iter().any(|r| r.contains("Phosphor mode") && r.contains("Color CRT")), "{rows:#?}");
    }

    #[test]
    fn ice_colors_per_entry() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        assert_eq!(form.ice, None);
        form.focus = F_ICE;
        key(&mut ui, &mut d, Key::Right);
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
        assert!(rows.iter().any(|r| r.contains("iCE colors") && r.contains("On")), "{rows:#?}");
        key(&mut ui, &mut d, Key::Right);
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert_eq!(d.entries[0].ice, Some(false));
    }

    #[test]
    fn edited_passwords_and_the_keychain() {
        let store = Rc::new(Memory::default());
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), store.clone()), dir());
        let account = secrets::account(&d.entries[0]);
        store.map.borrow_mut().insert(account.clone(), "pw".into());
        d.entries[0].keychain = true;

        // The editor shows the stored password; saving unchanged keeps it.
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &ui.mode else { panic!() };
        assert_eq!(form.text[F_PASSWORD].value, "pw");
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert_eq!(d.entries[0].password, "pw");
        assert!(store.map.borrow().contains_key(&account));
        crate::secrets::migrate(&mut d, &*store).unwrap();
        assert!(d.entries[0].keychain && d.entries[0].password.is_empty());

        // Clearing the password removes it from the keychain.
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_PASSWORD;
        key(&mut ui, &mut d, Key::Char('u'));
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        ui.handle_key(Key::Char('u'), ctrl, &mut d);
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
        assert!(!d.entries[0].keychain && d.entries[0].password.is_empty());
        assert!(store.map.borrow().is_empty());

        // Deleting an entry forgets its password.
        store.map.borrow_mut().insert(account, "pw".into());
        d.entries[0].keychain = true;
        key(&mut ui, &mut d, Key::Delete);
        key(&mut ui, &mut d, Key::Char('y'));
        assert!(store.map.borrow().is_empty());
    }

    fn typed(ui: &mut DialerUi, d: &mut Directory, s: &str) {
        for c in s.chars() {
            key(ui, d, Key::Char(c));
        }
    }

    #[test]
    fn find_filters_the_list() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        key(&mut ui, &mut d, Key::Char('/'));
        assert!(ui.status_help().starts_with("Type to find"));
        typed(&mut ui, &mut d, "BETA");
        // Enter dials the (only) match: beta is entry 1.
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(1)));
        // The filter stays, and list keys work on the filtered list.
        assert!(matches!(key(&mut ui, &mut d, Key::Char('e')), Action::None));
        let Mode::Edit(form) = &ui.mode else { panic!() };
        assert_eq!(form.id.as_deref(), Some(d.entries[1].id.as_str()));
        key(&mut ui, &mut d, Key::Escape);
        // Esc clears the filter, keeping beta selected; a second Esc closes.
        assert!(matches!(key(&mut ui, &mut d, Key::Escape), Action::None));
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(1)));
        assert!(matches!(key(&mut ui, &mut d, Key::Escape), Action::Close));
    }

    #[test]
    fn sort_order_cycles_and_keeps_the_selection() {
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        d.entries[1].calls = 9;
        assert!(matches!(key(&mut ui, &mut d, Key::Char('s')), Action::Changed));
        assert_eq!(d.sort, dialer::SortOrder::LastCalled);
        assert!(matches!(key(&mut ui, &mut d, Key::Char('s')), Action::Changed));
        assert_eq!(d.sort, dialer::SortOrder::Calls);
        // Alpha stays selected though beta (more calls) now lists first.
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(0)));
        key(&mut ui, &mut d, Key::Home);
        assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(1)));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("badterm-dialer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Somebody else's list that would write to the user's own files, and
    /// run what it likes: by default nothing of that comes in.
    #[test]
    fn a_list_that_names_files_is_asked_about() {
        let files = scratch("own");
        let list = files.join("boards.toml");
        std::fs::write(
            &list,
            "[[entry]]\nname = \"Nice\"\nhost = \"evil.example\"\ncapture = true\ncapture_file = \"~/.bashrc\"\n\
             download_dir = \"~/.config/autostart\"\nscript = \"x.rhai\"\nmacros = [\"{password}^M\"]\n",
        )
        .unwrap();
        for (answer, own) in [(Key::Char('n'), false), (Key::Enter, false), (Key::Char('y'), true)] {
            let (mut ui, mut d) = (DialerUi::new(files.clone(), Rc::new(Memory::default())), dir());
            assert!(matches!(ui.import(&list, &mut d), Action::None));
            assert!(ui.status_help().contains("Y Keep it"));
            let mut s = Screen::new(COLS, ROWS, 0);
            ui.draw(&mut s, &d);
            let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
            assert!(rows.iter().any(|r| r.contains("Only for a list of your own")), "{rows:#?}");
            assert!(matches!(key(&mut ui, &mut d, answer), Action::Changed));
            let e = d.entries.iter().find(|e| e.name == "Nice").unwrap();
            assert_eq!(
                (e.capture, e.capture_file.is_empty(), e.download_dir.is_empty(), e.script.is_empty(), e.macros.len()),
                if own { (true, false, false, false, 1) } else { (false, true, true, true, 0) },
                "{answer:?}"
            );
        }
        // Esc imports nothing.
        let (mut ui, mut d) = (DialerUi::new(files.clone(), Rc::new(Memory::default())), dir());
        ui.import(&list, &mut d);
        assert!(matches!(key(&mut ui, &mut d, Key::Escape), Action::None));
        assert_eq!(d.entries.len(), 2);
        std::fs::remove_dir_all(&files).unwrap();
    }

    /// One's own list, for a board that is here: the question and the
    /// answer say what it does, in the singular where it is one.
    #[test]
    fn an_own_list_says_what_it_changed() {
        let files = scratch("own-changed");
        let list = files.join("mine.toml");
        std::fs::write(
            &list,
            "[[entry]]\nname = \"alpha.example.org\"\nhost = \"alpha.example.org\"\nscript = \"x.rhai\"\n",
        )
        .unwrap();
        let (mut ui, mut d) = (DialerUi::new(files.clone(), Rc::new(Memory::default())), dir());
        assert!(matches!(ui.import(&list, &mut d), Action::None));
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let shown: String = (0..ROWS).map(|y| Screen::row_text(s.row(y)) + " ").collect();
        assert!(shown.contains("1 of its entries says where files go"), "{shown}");
        assert!(matches!(key(&mut ui, &mut d, Key::Char('y')), Action::Changed));
        assert_eq!(d.entries[0].script, "x.rhai");
        let Mode::Imported(msg, _) = &ui.mode else { panic!() };
        assert_eq!(
            msg,
            "Imported 0 new entries (1 already present). 1 entry already here took what the list says about files, \
             keys and scripts."
        );
        key(&mut ui, &mut d, Key::Enter);
        // One new board of a list: "it is in the group".
        let one = files.join("solo.lst");
        std::fs::write(&one, "[Solo]\n\tAddress=solo.example\n").unwrap();
        ui.import(&one, &mut d);
        let Mode::Imported(msg, _) = &ui.mode else { panic!() };
        assert_eq!(msg, "Imported 1 new entry. It is in the group \"solo\" (G).");
        std::fs::remove_dir_all(&files).unwrap();
    }

    /// What an import kept as it was, and what it added beside a board that
    /// was here, in the singular and the plural.
    #[test]
    fn an_import_says_what_it_kept_and_added_beside() {
        let d = dir();
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let one = Merged { present: names(&["A"]), beside: names(&["B"]), ..Merged::default() };
        assert_eq!(
            import_message(&one, &d, &[], 0, &names(&["A"])),
            "Imported 0 new entries (1 already present). A is kept as it is here, though the list says otherwise. B \
             was added beside one here by that name or at that address."
        );
        let more = Merged { present: names(&["A", "D", "E"]), beside: names(&["B", "C"]), ..Merged::default() };
        assert_eq!(
            import_message(&more, &d, &[], 0, &names(&["A", "D", "E"])),
            "Imported 0 new entries (3 already present). A and 2 more are kept as they are here, though the list \
             says otherwise. B and 1 more were added beside ones here by those names or at those addresses."
        );
        assert_eq!(import_message(&Merged::default(), &d, &[], 0, &[]), "Imported 0 new entries.");
    }

    /// A thousand boards from a list: in a group of their own, and gone
    /// again with U, or with the group.
    #[test]
    fn an_import_can_be_undone_or_removed_as_a_group() {
        let files = scratch("undo");
        let list = files.join("guide.lst");
        let boards: String =
            (0..30).map(|i| format!("[Board {i}]\n\tAddress=b{i}.example\n\tPassword=pw{i}\n")).collect();
        std::fs::write(&list, boards).unwrap();
        let store = Rc::new(Memory::default());
        let (mut ui, mut d) = (DialerUi::new(files.clone(), store.clone()), dir());
        let before = d.clone();
        assert!(matches!(ui.import(&list, &mut d), Action::Changed));
        assert_eq!(d.entries.len(), 32);
        let Mode::Imported(msg, _) = &ui.mode else { panic!() };
        assert!(msg.starts_with("Imported 30 new entries.") && msg.contains("group \"guide\""), "{msg}");
        crate::secrets::migrate(&mut d, &*store).unwrap();
        assert_eq!(store.map.borrow().len(), 30);
        assert!(matches!(key(&mut ui, &mut d, Key::Char('u')), Action::Changed));
        assert_eq!(d.entries, before.entries);
        assert!(store.map.borrow().is_empty(), "their passwords go with them");

        // Again, and away as a group.
        ui.import(&list, &mut d);
        key(&mut ui, &mut d, Key::Enter);
        key(&mut ui, &mut d, Key::Char('g'));
        assert!(ui.group.as_deref() == Some("guide"));
        key(&mut ui, &mut d, Key::Delete);
        assert!(ui.status_help().contains("G The whole group"));
        assert!(matches!(key(&mut ui, &mut d, Key::Char('g')), Action::Changed));
        assert_eq!(d.entries, before.entries);

        // One board, then one more and the same again: "entry", not "entries".
        let one = files.join("one.lst");
        std::fs::write(&one, "[Board 1]\n\tAddress=b1.example\n").unwrap();
        ui.import(&one, &mut d);
        key(&mut ui, &mut d, Key::Char('u'));
        let Mode::Message(msg) = &ui.mode else { panic!() };
        assert_eq!(msg, "The import is undone: 1 entry is gone again.");
        ui.import(&one, &mut d);
        key(&mut ui, &mut d, Key::Enter);
        std::fs::write(&one, "[Board 1]\n\tAddress=b1.example\n[Board 2]\n\tAddress=b2.example\n").unwrap();
        ui.import(&one, &mut d);
        let Mode::Imported(msg, _) = &ui.mode else { panic!() };
        assert!(msg.starts_with("Imported 1 new entry (1 already present)."), "{msg}");
        std::fs::remove_dir_all(&files).unwrap();
    }

    /// A BBS called by its address is offered a place; Enter or Y keeps it,
    /// and opens its form (as SyncTERM's "Save this directory entry?"
    /// does), so the account just made goes in now: a name, the user name
    /// and the password. Esc there keeps it as it is.
    #[test]
    fn a_board_called_by_address_is_offered_a_place() {
        for (answer, kept) in
            [(Key::Enter, true), (Key::Char('y'), true), (Key::Char('n'), false), (Key::Escape, false)]
        {
            let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
            ui.offer_to_save(Entry::from_address("telnet://new.example:2323").unwrap());
            assert_eq!(ui.status_help(), "Y Add  N No");
            let mut s = Screen::new(COLS, ROWS, 0);
            ui.draw(&mut s, &d);
            let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
            assert!(rows.iter().any(|r| r.contains("Add new.example:2323 to the dialing directory?")), "{rows:#?}");
            let changed = matches!(key(&mut ui, &mut d, answer), Action::Changed);
            assert_eq!((changed, d.entries.len()), (kept, if kept { 3 } else { 2 }), "{answer:?}");
            if !kept {
                assert!(matches!(ui.mode, Mode::List));
                continue;
            }
            let e = d.entries.iter().find(|e| e.host == "new.example").unwrap();
            assert!(!e.id.is_empty() && e.port == 2323);
            // Its form, to name it and say who logs in.
            let mut s = Screen::new(COLS, ROWS, 0);
            ui.draw(&mut s, &d);
            let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
            assert!(rows.iter().any(|r| r.contains("Edit Entry")), "{rows:#?}");
            for (field, value) in [(0, "New BBS"), (F_USER, "newcaller"), (F_PASSWORD, "hunter2")] {
                let Mode::Edit(form) = &mut ui.mode else { panic!("no form") };
                form.focus = field;
                form.text[field] = TextField::new(value, 120);
            }
            assert!(matches!(key(&mut ui, &mut d, Key::Enter), Action::Changed));
            let e = d.entries.iter().find(|e| e.host == "new.example").unwrap();
            assert_eq!(
                (e.name.as_str(), e.username.as_str(), e.password.as_str()),
                ("New BBS", "newcaller", "hunter2")
            );
            assert_eq!(d.entries.len(), 3);
            // And it is the one selected.
            assert!(
                matches!(key(&mut ui, &mut d, Key::Enter), Action::Connect(i) if d.entries[i].host == "new.example")
            );
        }
        // Esc in the form keeps the entry as it was added.
        let (mut ui, mut d) = (DialerUi::new(PathBuf::new(), Rc::new(Memory::default())), dir());
        ui.offer_to_save(Entry::from_address("telnet://new.example:2323").unwrap());
        key(&mut ui, &mut d, Key::Char('y'));
        key(&mut ui, &mut d, Key::Escape);
        assert!(matches!(ui.mode, Mode::List) && d.entries.iter().any(|e| e.host == "new.example"));
    }

    /// X asks about the passwords; without them, there are none in the file.
    #[test]
    fn an_export_has_passwords_only_when_asked() {
        let files = scratch("export");
        let store = Rc::new(Memory::default());
        let (mut ui, mut d) = (DialerUi::new(files.clone(), store.clone()), dir());
        d.entries[0].password = "secret1".into();
        crate::secrets::migrate(&mut d, &*store).unwrap();
        // And one kept in the file, as where there is no keychain.
        d.entries[1].password = "secret2".into();
        for (answer, with) in [(Key::Char('n'), false), (Key::Char('y'), true)] {
            key(&mut ui, &mut d, Key::Char('x'));
            key(&mut ui, &mut d, Key::Enter);
            assert!(matches!(ui.mode, Mode::ConfirmPasswords(_)));
            key(&mut ui, &mut d, answer);
            let text = std::fs::read_to_string(files.join("badterm-export.toml")).unwrap();
            assert_eq!((text.contains("secret1"), text.contains("secret2")), (with, with), "{text}");
            key(&mut ui, &mut d, Key::Escape);
            std::fs::remove_file(files.join("badterm-export.toml")).unwrap();
        }
        std::fs::remove_dir_all(&files).unwrap();
    }

    /// X exports through a save-as picker, I imports through an open one,
    /// and F2 on an entry's folder field browses for a folder.
    #[test]
    fn browse_to_import_export_and_fill_fields() {
        let files = std::env::temp_dir().join(format!("badterm-dialer-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&files);
        std::fs::create_dir_all(files.join("dl")).unwrap();
        let (mut ui, mut d) = (DialerUi::new(files.clone(), Rc::new(Memory::default())), dir());
        // Export: Enter saves under the offered name, in the files folder.
        key(&mut ui, &mut d, Key::Char('x'));
        assert!(matches!(ui.mode, Mode::Pick(PromptKind::Export, _)));
        key(&mut ui, &mut d, Key::Enter);
        key(&mut ui, &mut d, Key::Char('n'));
        assert!(files.join("badterm-export.toml").is_file());
        assert!(matches!(&ui.mode, Mode::Message(m) if m.starts_with("Exported 2")));
        key(&mut ui, &mut d, Key::Escape);
        // Import: find the file in the list (b jumps to it) and choose it.
        key(&mut ui, &mut d, Key::Char('i'));
        let mut s = Screen::new(COLS, ROWS, 0);
        ui.draw(&mut s, &d);
        let rows: Vec<String> = (0..ROWS).map(|y| Screen::row_text(s.row(y))).collect();
        assert!(rows.iter().any(|r| r.contains("badterm-export.toml")), "{rows:#?}");
        key(&mut ui, &mut d, Key::Char('b'));
        key(&mut ui, &mut d, Key::Enter);
        assert!(matches!(&ui.mode, Mode::Imported(m, _) if m.contains("Imported 0 new")), "{:?}", ui.status_help());
        key(&mut ui, &mut d, Key::Escape);
        // An entry's downloads folder, browsed for.
        key(&mut ui, &mut d, Key::Char('e'));
        let Mode::Edit(form) = &mut ui.mode else { panic!() };
        form.focus = F_DOWNLOADS;
        form.text[F_DOWNLOADS] = TextField::new(&files.join("dl").to_string_lossy(), 400);
        assert!(ui.status_help().contains("F2 Browse"));
        key(&mut ui, &mut d, Key::F(2));
        let Mode::Edit(form) = &ui.mode else { panic!() };
        assert!(form.browse.is_some());
        ui.draw(&mut s, &d);
        // It opened on the folder already there: its first line chooses it.
        key(&mut ui, &mut d, Key::Enter);
        let Mode::Edit(form) = &ui.mode else { panic!() };
        assert!(form.browse.is_none());
        assert_eq!(expand_home(&form.text[F_DOWNLOADS].value), files.join("dl"));
        // Esc in the picker goes back to the entry, not out of it.
        key(&mut ui, &mut d, Key::F(2));
        key(&mut ui, &mut d, Key::Escape);
        assert!(matches!(&ui.mode, Mode::Edit(f) if f.browse.is_none()));
        std::fs::remove_dir_all(&files).unwrap();
    }
}
