//! The dialing directory: saved BBS entries, stored as TOML (see
//! [`store`]), with import and export in SyncTERM `.lst`, CSV, JSON and
//! TOML formats (see [`lists`]).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::ansi::Encoding;
use crate::files;

pub mod lists;
pub mod store;
mod syncterm;

pub use lists::{Format, Imported, export, import};
pub use store::DirectoryFile;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Telnet,
    /// Telnet over TLS.
    #[serde(rename = "telnets")]
    TelnetS,
    /// Plain TCP with no telnet processing.
    Raw,
    Ssh,
    Rlogin,
    /// A real modem on a serial port, dialing the entry's phone number (its
    /// address) with the modem settings (see [`crate::modem`]).
    Modem,
}

impl Protocol {
    pub const ALL: [Protocol; 6] =
        [Protocol::Telnet, Protocol::TelnetS, Protocol::Raw, Protocol::Ssh, Protocol::Rlogin, Protocol::Modem];

    /// The usual port; 0 for a modem, which has none.
    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Telnet | Protocol::Raw => 23,
            Protocol::TelnetS => 992,
            Protocol::Ssh => 22,
            Protocol::Rlogin => 513,
            Protocol::Modem => 0,
        }
    }

    /// SyncTERM's names for them, too.
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Telnet => "Telnet",
            Protocol::TelnetS => "TelnetS",
            Protocol::Raw => "Raw",
            Protocol::Ssh => "SSH",
            Protocol::Rlogin => "RLogin",
            Protocol::Modem => "Modem",
        }
    }

    /// Whether the connection speaks the telnet protocol.
    pub fn is_telnet(self) -> bool {
        matches!(self, Protocol::Telnet | Protocol::TelnetS)
    }

    fn from_name(s: &str) -> Option<Protocol> {
        match s.trim().to_ascii_lowercase().as_str() {
            "telnet" => Some(Protocol::Telnet),
            "telnets" => Some(Protocol::TelnetS),
            "raw" => Some(Protocol::Raw),
            "ssh" | "sshna" => Some(Protocol::Ssh),
            "rlogin" | "rloginreversed" => Some(Protocol::Rlogin),
            "modem" | "dialup" => Some(Protocol::Modem),
            _ => None,
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What is in a file that this BadTerm has no place for: a newer one's
/// settings, kept to be written back. A value it cannot read of a setting
/// it knows is here too, and stands until the user chooses another.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Extra(pub Table);

impl Eq for Extra {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// What tells this entry from the others, whatever else of it changes:
    /// two BadTerms change one file by it (see [`store`]).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub protocol: Protocol,
    pub encoding: Encoding,
    pub username: String,
    /// Stored in plain text, as in other BBS dialers.
    pub password: String,
    /// The password of some other kind Alt-L sends after those two: the
    /// system password a sysop is asked for.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub system_password: String,
    /// The name SSH itself logs in with, on a BBS where that is the same for
    /// everybody; `username` and `password` are then for the BBS's own
    /// login, after it. Empty: `username` is SSH's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssh_user: String,
    /// RLogin with the user name where the password goes, and the other way
    /// round, as some BBSes have it.
    #[serde(skip_serializing_if = "is_false")]
    pub rlogin_swap: bool,
    /// Telnet's binary mode; off for a BBS that gets it wrong.
    #[serde(skip_serializing_if = "is_true")]
    pub telnet_binary: bool,
    /// Ask for no telnet options until the BBS has asked for one: there may
    /// be a mailer in front of it.
    #[serde(skip_serializing_if = "is_false")]
    pub telnet_wait: bool,
    /// Answer the BBS's login prompts with `username` and `password`.
    #[serde(skip_serializing_if = "is_true")]
    pub auto_login: bool,
    pub term_type: String,
    /// Screen size: one of [`SCREEN_MODES`].
    #[serde(skip_serializing_if = "is_80")]
    pub cols: u16,
    #[serde(skip_serializing_if = "is_25")]
    pub rows: u16,
    /// The font, as a CTerm font ID: 0 for CP437, or an Amiga font for
    /// Amiga BBSes.
    #[serde(skip_serializing_if = "is_zero")]
    pub font: u8,
    /// A font file (see [`crate::fontfile`]) in place of `font`: a name in
    /// the fonts folder, or a path.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub font_file: String,
    /// iCE colors (the blink bit as a bright background) from the start:
    /// None leaves it to the BBS (`CSI ?33h`), as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ice: Option<bool>,
    /// Baud rate emulation: show what the BBS sends at this speed, as over
    /// a modem (0: as fast as it arrives).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub baud: u32,
    /// Phosphor mode for this system; None follows the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crt: Option<CrtMode>,
    /// What the bell (Ctrl-G) does on this system; None follows the global
    /// setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bell: Option<BellMode>,
    /// Which music and sound of this system's plays; None follows the global
    /// setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music: Option<Music>,
    /// Start capturing the session to a file as soon as it connects.
    #[serde(skip_serializing_if = "is_false")]
    pub capture: bool,
    /// The capture file's name, with `{name}`, `{date}` and `{time}` filled
    /// in; relative names are in the captures folder, and a `.txt` name
    /// keeps only the text (see [`crate::session::CaptureKind`]). Empty for
    /// the usual `name-date-time.ans`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub capture_file: String,
    /// SSH private key to log in with, before the password.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key_file: String,
    /// Also offer the SSH agent's keys and the usual `~/.ssh/id_*` files
    /// (two at most: a BBS counts each refused key as a failed login).
    #[serde(skip_serializing_if = "is_false")]
    pub ssh_agent: bool,
    /// Where this BBS's downloads go, and where uploads to it start
    /// looking; empty for the folders in the settings.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub download_dir: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub upload_dir: String,
    /// No status bar under this BBS's screen.
    #[serde(skip_serializing_if = "is_false")]
    pub hide_status: bool,
    /// The group it is listed in (the directory can show one at a time).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// A script (see [`crate::script`]) run once the call is connected.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub script: String,
    /// Its own keyboard macros; an empty one leaves the settings' one.
    #[serde(skip_serializing_if = "no_macros")]
    pub macros: Vec<String>,
    pub comment: String,
    /// The password is kept in the OS keychain rather than in `password`.
    #[serde(skip_serializing_if = "is_false")]
    pub keychain: bool,
    /// And so is the system password.
    #[serde(skip_serializing_if = "is_false")]
    pub system_keychain: bool,
    /// Pinned entries sort ahead of the rest.
    #[serde(skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// Unix timestamps.
    pub added: Option<u64>,
    pub last_connected: Option<u64>,
    pub calls: u32,
    /// What SyncTERM's list says of it that BadTerm has no setting for, or
    /// only a near one, for a list that goes back there.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub syncterm: BTreeMap<String, String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for Entry {
    fn default() -> Self {
        Entry {
            id: String::new(),
            name: String::new(),
            host: String::new(),
            port: 23,
            protocol: Protocol::Telnet,
            encoding: Encoding::Cp437,
            username: String::new(),
            password: String::new(),
            system_password: String::new(),
            ssh_user: String::new(),
            rlogin_swap: false,
            telnet_binary: true,
            telnet_wait: false,
            auto_login: true,
            term_type: "ANSI".into(),
            cols: 80,
            rows: 25,
            font: 0,
            font_file: String::new(),
            ice: None,
            baud: 0,
            crt: None,
            bell: None,
            music: None,
            capture: false,
            capture_file: String::new(),
            key_file: String::new(),
            ssh_agent: false,
            download_dir: String::new(),
            upload_dir: String::new(),
            hide_status: false,
            group: String::new(),
            script: String::new(),
            macros: Vec::new(),
            comment: String::new(),
            keychain: false,
            system_keychain: false,
            pinned: false,
            added: None,
            last_connected: None,
            calls: 0,
            syncterm: BTreeMap::new(),
            extra: Extra::default(),
        }
    }
}

impl Entry {
    /// The screen size, (columns, rows): the entry's, if it is one BadTerm
    /// has, or 80x25.
    pub fn screen_mode(&self) -> (u16, u16) {
        let mode = (self.cols, self.rows);
        if SCREEN_MODES.contains(&mode) { mode } else { SCREEN_MODES[0] }
    }

    /// Parse `telnet://host:port`, `ssh://user:password@host`, `host:port`,
    /// `host port` (as the telnet command has it) or `host` into an entry.
    pub fn from_address(addr: &str) -> Option<Entry> {
        let addr = addr.trim();
        let (protocol, rest, link) = match addr.split_once("://") {
            // A link may go on after the host, with nothing for a terminal.
            Some((scheme, rest)) => (Protocol::from_name(scheme)?, rest.split(['/', '?', '#']).next()?, true),
            None => (Protocol::Telnet, addr.trim_end_matches('/'), false),
        };
        let (login, rest) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (username, password) = login.split_once(':').unwrap_or((login, ""));
        let plain = |s: &str| if link { percent_decoded(s) } else { s.to_string() };
        let spaced = || {
            let mut words = rest.split_whitespace();
            let (host, port) = (words.next()?, words.next()?.parse().ok()?);
            words.next().is_none().then(|| (host.to_string(), Some(port)))
        };
        let (host, port) = if link { None } else { spaced() }.or_else(|| split_host_port(rest))?;
        if port == Some(0) || host.is_empty() || host.contains(|c: char| c.is_whitespace() || "/?#@".contains(c)) {
            return None;
        }
        Some(Entry {
            name: host.clone(),
            host,
            port: port.unwrap_or(protocol.default_port()),
            protocol,
            username: plain(username),
            password: plain(password),
            added: Some(now()),
            ..Entry::default()
        })
    }

    pub fn address(&self) -> String {
        if self.port == self.protocol.default_port() || self.protocol == Protocol::Modem {
            self.host.clone()
        } else if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn same_system(&self, other: &Entry) -> bool {
        self.host.eq_ignore_ascii_case(&other.host) && self.port == other.port && self.protocol == other.protocol
    }

    /// Whether `new`, from a list, is this entry: the same account (or a
    /// list that names none) on the same system, by the same name. A system
    /// can be here twice, under two names or for two accounts.
    fn is_also(&self, new: &Entry) -> bool {
        let unnamed = |e: &Entry| e.name.trim().eq_ignore_ascii_case(&e.host);
        self.same_system(new)
            && (new.username.is_empty() || self.username.eq_ignore_ascii_case(&new.username))
            && (unnamed(self) || unnamed(new) || same_name(&self.name, &new.name))
    }

    /// Identifies the system (protocol, host and port), e.g. for remembering
    /// which default entries were already offered.
    pub fn system_id(&self) -> String {
        format!("{}://{}:{}", self.protocol.name().to_ascii_lowercase(), self.host.to_ascii_lowercase(), self.port)
    }
}

impl Entry {
    /// An entry from a file. What this BadTerm cannot read of it is kept in
    /// `extra`, and the rest is as it should be.
    pub fn from_table(table: Table) -> Entry {
        if let Ok(e) = Value::Table(table.clone()).try_into() {
            return e;
        }
        let good = files::readable::<Entry>(&table);
        let mut e: Entry = Value::Table(good.clone()).try_into().unwrap_or_default();
        e.extra.0.extend(table.into_iter().filter(|(k, v)| good.get(k) != Some(v)));
        e
    }

    /// And as it goes into one.
    pub fn to_table(&self) -> Table {
        // (Nothing in an entry is beyond TOML.)
        Table::try_from(self).unwrap_or_default()
    }

    /// The text a newer BadTerm has for a setting this one cannot read:
    /// `protocol = "websocket"`, say.
    pub fn unread(&self, key: &str) -> Option<String> {
        let value = self.extra.0.get(key)?;
        Some(value.as_str().map_or_else(|| value.to_string(), String::from))
    }

    /// Why this BadTerm cannot make the call the entry asks for: a newer
    /// BadTerm's protocol, say, or a port it cannot read. Made with the
    /// usual one in its place, the call would go somewhere else, or in
    /// another way, than the user chose (and the login with it).
    pub fn cannot_call(&self) -> Option<String> {
        const CALL: [(&str, &str); 4] =
            [("protocol", "protocol"), ("host", "address"), ("port", "port"), ("auto_login", "auto-login")];
        let (key, what) = CALL.iter().find(|(key, _)| self.extra.0.contains_key(*key))?;
        let value = self.unread(key).unwrap_or_default();
        let value: String = value.chars().filter(|c| !c.is_control()).take(24).collect();
        Some(format!(
            "{} has a {what} this BadTerm cannot read ({value}): a newer BadTerm's, or a hand edit of the file. \
             Choose one in its settings (E), or call it from the newer BadTerm.",
            self.name
        ))
    }

    /// Forget what could not be read of the settings that have been chosen
    /// here since they were as in `before`.
    fn drop_chosen(&mut self, before: &Entry) {
        if self.extra.0.is_empty() {
            return;
        }
        let known = |e: &Entry| Entry { extra: Extra::default(), ..e.clone() }.to_table();
        let (was, is) = (known(before), known(self));
        self.extra.0.retain(|k, _| was.get(k) == is.get(k));
    }

    /// This entry, with what was changed from `before` to `after` and the
    /// rest of it as it is: an edit made of the entry as it was when its
    /// form opened, put in after another BadTerm has changed (or called) it
    /// meanwhile.
    pub fn with_changes(&self, before: &Entry, after: &Entry) -> Entry {
        let known = |e: &Entry| Entry { extra: Extra::default(), ..e.clone() }.to_table();
        let mut table = known(self);
        files::put_changes(&mut table, &known(before), &known(after));
        Entry { extra: self.extra.clone(), ..Entry::from_table(table) }
    }

    /// What the entry would be from a list of somebody else's. Where files
    /// go on this computer, what is read from it and what runs on it are not
    /// theirs to say, nor is what this BadTerm cannot judge.
    pub(crate) fn without_own(&self) -> Entry {
        // A font by its name is one the user has put in the fonts folder.
        let by_name = !self.font_file.contains(['/', '\\', ':']) && !self.font_file.starts_with('.');
        let mut syncterm = self.syncterm.clone();
        syncterm.retain(|k, _| !syncterm::OWN_KEYS.contains(&k.as_str()));
        Entry {
            capture: false,
            capture_file: String::new(),
            download_dir: String::new(),
            upload_dir: String::new(),
            script: String::new(),
            key_file: String::new(),
            // Offering the agent's keys and ~/.ssh's tells the board who
            // the user is.
            ssh_agent: false,
            font_file: if by_name { self.font_file.clone() } else { String::new() },
            macros: Vec::new(),
            syncterm,
            extra: Extra::default(),
            ..self.clone()
        }
    }

    /// Take from `list`, the user's own, what [`Entry::without_own`] leaves
    /// out and this entry has nothing for.
    fn take_own(&mut self, list: &Entry) {
        let fill = |to: &mut String, from: &String| {
            if to.is_empty() {
                to.clone_from(from);
            }
        };
        self.capture |= list.capture;
        self.ssh_agent |= list.ssh_agent;
        fill(&mut self.capture_file, &list.capture_file);
        fill(&mut self.download_dir, &list.download_dir);
        fill(&mut self.upload_dir, &list.upload_dir);
        fill(&mut self.script, &list.script);
        fill(&mut self.key_file, &list.key_file);
        fill(&mut self.font_file, &list.font_file);
        if no_macros(&self.macros) {
            self.macros.clone_from(&list.macros);
        }
    }
}

/// Two names of one entry: one may be as SyncTERM's list has the other (the
/// first 30 letters, in the PC's characters, and "Name (2)" for the second
/// of two by one name).
fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase() || syncterm::listed_as(a, b) || syncterm::listed_as(b, a)
}

/// An entry's id from what is in it: the same in every BadTerm that reads
/// the same file from before entries had ids. `nth` tells two alike apart.
fn id_of(e: &Entry, nth: usize) -> String {
    hash(&format!("{}\n{}\n{}\n{nth}", e.name, e.system_id(), e.username))
}

/// An id for an entry added here: no other has it, or will.
fn new_id(e: &Entry) -> String {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nth = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    hash(&format!("{}\n{nanos}\n{}\n{nth}", e.system_id(), std::process::id()))
}

/// FNV-1a, 64 bits: the same in every BadTerm, of every version and build
/// (the web one has no cryptography in it, and needs none here).
fn hash(text: &str) -> String {
    let sum =
        text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    format!("{sum:016x}")
}

fn no_macros(m: &[String]) -> bool {
    m.iter().all(String::is_empty)
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// The baud rates an entry can emulate; 0 is no limit.
pub const BAUD_RATES: [u32; 15] =
    [0, 300, 600, 1200, 2400, 4800, 9600, 14400, 19200, 28800, 33600, 38400, 57600, 76800, 115200];

fn is_80(n: &u16) -> bool {
    *n == 80
}

fn is_25(n: &u16) -> bool {
    *n == 25
}

/// The screen sizes (columns, rows) an entry can ask for. Modes of 43 rows
/// or more use the 8x8 font.
/// The screen modes, as SyncTERM has them: 80x28 is in the VGA's 8x14
/// font, 43 lines and more in 8x8.
pub const SCREEN_MODES: [(u16, u16); 10] =
    [(80, 25), (80, 28), (80, 30), (80, 43), (80, 50), (80, 60), (40, 25), (132, 25), (132, 37), (132, 52)];

/// What the bell (Ctrl-G) does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BellMode {
    /// The system's alert, as loud as it is set there and in its sounds
    /// (Windows and macOS).
    System,
    /// A beep.
    Sound,
    /// The screen flashes.
    Visual,
    Both,
    Off,
}

impl Default for BellMode {
    /// What the system's other programs do, where there is such a thing.
    fn default() -> BellMode {
        if cfg!(any(windows, target_os = "macos")) { BellMode::System } else { BellMode::Sound }
    }
}

impl BellMode {
    /// The ones to choose from on this system.
    pub const ALL: &[BellMode] = if cfg!(any(windows, target_os = "macos")) {
        &[BellMode::System, BellMode::Sound, BellMode::Visual, BellMode::Both, BellMode::Off]
    } else {
        &[BellMode::Sound, BellMode::Visual, BellMode::Both, BellMode::Off]
    };

    pub fn name(self) -> &'static str {
        match self {
            BellMode::System => "The system's",
            BellMode::Sound => "Beep",
            BellMode::Visual => "Flash",
            BellMode::Both => "Beep and flash",
            BellMode::Off => "Off",
        }
    }

    pub fn sound(self) -> bool {
        // (Settings from another system: here, a beep.)
        matches!(self, BellMode::System | BellMode::Sound | BellMode::Both)
    }

    pub fn visual(self) -> bool {
        matches!(self, BellMode::Visual | BellMode::Both)
    }
}

/// Which sound to play (Alt-M): ANSI music, and SyncTERM's audio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Music {
    Off,
    /// Music started by `ESC [ N` or `ESC [ |`.
    #[default]
    On,
    /// Also `ESC [ M` without a parameter, which otherwise deletes a line.
    All,
}

impl Music {
    pub const ALL: [Music; 3] = [Music::Off, Music::On, Music::All];

    pub fn next(self) -> Music {
        match self {
            Music::Off => Music::On,
            Music::On => Music::All,
            Music::All => Music::Off,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Music::Off => "BBS sound and music off",
            Music::On => "BBS sound and music on",
            Music::All => "BBS sound and music on, including ESC[M",
        }
    }
}

/// "Phosphor mode": the look of a CRT, drawn by the front end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CrtMode {
    #[default]
    Off,
    /// A color CRT.
    Color,
    /// A green-phosphor monochrome monitor (P1).
    Green,
    /// An amber monochrome monitor (P3).
    Amber,
}

impl CrtMode {
    pub const ALL: [CrtMode; 4] = [CrtMode::Off, CrtMode::Color, CrtMode::Green, CrtMode::Amber];

    pub fn next(self) -> CrtMode {
        let i = CrtMode::ALL.iter().position(|&m| m == self).unwrap_or(0);
        CrtMode::ALL[(i + 1) % CrtMode::ALL.len()]
    }

    pub fn name(self) -> &'static str {
        match self {
            CrtMode::Off => "Off",
            CrtMode::Color => "Color CRT",
            CrtMode::Green => "Green screen",
            CrtMode::Amber => "Amber screen",
        }
    }
}

/// The entries a new directory starts with, first among them the project's
/// own BBS. More can be added here over time: existing directories pick up
/// new ones once (see [`Directory::offer_defaults`]).
pub fn default_entries() -> Vec<Entry> {
    vec![Entry {
        name: "The Vortex BBS".into(),
        host: "vortexbbs.com".into(),
        port: 23,
        protocol: Protocol::Telnet,
        comment: "Home BBS of the BadTerm project".into(),
        pinned: true,
        ..Entry::default()
    }]
}

/// `%40` as `@`, and so on. Nothing typed for the user by a link can be a
/// control character: no Enter, above all.
fn percent_decoded(s: &str) -> String {
    let (mut out, mut rest) = (Vec::new(), s.as_bytes());
    while let Some((&b, after)) = rest.split_first() {
        let code =
            after.get(..2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match code.filter(|_| b == b'%') {
            Some(c) => {
                out.push(c);
                rest = &after[2..];
            }
            None => {
                out.push(b);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&out).chars().filter(|c| !c.is_control()).collect()
}

fn split_host_port(s: &str) -> Option<(String, Option<u16>)> {
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse().ok()?),
            None => None,
        };
        return Some((host.to_string(), port));
    }
    match s.rsplit_once(':') {
        // A bare IPv6 address has several colons and no port.
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), Some(p.parse().ok()?))),
        _ => Some((s.to_string(), None)),
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// How the dialing directory is listed. Pinned entries always come first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    #[default]
    Name,
    /// Most recently called first.
    LastCalled,
    /// Most called first.
    Calls,
}

impl SortOrder {
    pub fn name(self) -> &'static str {
        match self {
            SortOrder::Name => "Name",
            SortOrder::LastCalled => "Last called",
            SortOrder::Calls => "Calls",
        }
    }

    pub fn next(self) -> SortOrder {
        match self {
            SortOrder::Name => SortOrder::LastCalled,
            SortOrder::LastCalled => SortOrder::Calls,
            SortOrder::Calls => SortOrder::Name,
        }
    }

    fn is_default(&self) -> bool {
        *self == SortOrder::Name
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    /// How the list is shown.
    #[serde(default, skip_serializing_if = "SortOrder::is_default")]
    pub sort: SortOrder,
    /// Default entries already offered to this directory (by
    /// [`Entry::system_id`]), so one the user deleted does not come back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults_offered: Vec<String>,
    /// The file's version (see [`store::VERSION`]), and what else a newer
    /// BadTerm says in it.
    #[serde(flatten)]
    pub extra: Extra,
    #[serde(default, rename = "entry")]
    pub entries: Vec<Entry>,
}

impl Directory {
    /// The groups entries are in, in order, without repeats (ignoring case).
    pub fn groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = Vec::new();
        for e in &self.entries {
            let g = e.group.trim();
            if !g.is_empty() && !groups.iter().any(|h| h.eq_ignore_ascii_case(g)) {
                groups.push(g.to_string());
            }
        }
        groups.sort_by_key(|g| g.to_lowercase());
        groups
    }

    /// Read the directory, for a look at it; [`DirectoryFile`] is for
    /// changing it. Empty if there is no file.
    pub fn load(path: &Path) -> Result<Directory> {
        Ok(store::read(path)?.map(|f| f.directory).unwrap_or_default())
    }

    /// Where the entry with this id is.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id).filter(|_| !id.is_empty())
    }

    /// Add an entry. Its id.
    pub fn add(&mut self, mut e: Entry) -> String {
        e.id = new_id(&e);
        let id = e.id.clone();
        self.entries.push(e);
        id
    }

    /// Pinned entries first, then by name.
    pub fn sort(&mut self) {
        self.entries.sort_by_key(|e| (!e.pinned, e.name.to_lowercase()));
    }

    /// Indices of the entries to list, in `self.sort` order, keeping those
    /// whose name, address or comment contains `filter` (ignoring case).
    pub fn view(&self, filter: &str) -> Vec<usize> {
        self.view_group(filter, None)
    }

    /// [`Directory::view`], of one group's entries.
    pub fn view_group(&self, filter: &str, group: Option<&str>) -> Vec<usize> {
        let filter = filter.trim().to_lowercase();
        let mut v: Vec<usize> = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                group.is_none_or(|g| e.group.trim().eq_ignore_ascii_case(g))
                    && (filter.is_empty()
                        || [&e.name, &e.host, &e.comment, &e.group].iter().any(|f| f.to_lowercase().contains(&filter))
                        || e.address().to_lowercase().contains(&filter))
            })
            .collect();
        let name = |i: &usize| self.entries[*i].name.to_lowercase();
        match self.sort {
            SortOrder::Name => v.sort_by_key(|i| (!self.entries[*i].pinned, name(i))),
            SortOrder::LastCalled => v.sort_by_key(|i| {
                let e = &self.entries[*i];
                (!e.pinned, std::cmp::Reverse(e.last_connected.unwrap_or(0)), name(i))
            }),
            SortOrder::Calls => v.sort_by_key(|i| {
                let e = &self.entries[*i];
                (!e.pinned, std::cmp::Reverse(e.calls), name(i))
            }),
        }
        v
    }

    /// Add any default entries this directory has not been offered before.
    /// Returns true if the directory changed and should be saved.
    pub fn offer_defaults(&mut self) -> bool {
        let mut changed = false;
        for e in default_entries() {
            let id = e.system_id();
            if self.defaults_offered.contains(&id) {
                continue;
            }
            if !self.entries.iter().any(|x| x.same_system(&e)) {
                // (Two BadTerms started at once add the same one.)
                self.entries.push(Entry { id: id_of(&e, 0), added: Some(now()), ..e });
            }
            self.defaults_offered.push(id);
            changed = true;
        }
        if changed {
            self.sort();
        }
        changed
    }

    /// Add the entries of a list that are not here yet. `own`: the list is
    /// the user's, so an entry that is here gets what it says about files
    /// and scripts, where the entry has nothing.
    pub fn merge(&mut self, new: Vec<Entry>, own: bool) -> Merged {
        let mut done = Merged::default();
        // The names, systems and accounts that were here: a new entry by
        // one of those names, or at one of those under another name, may
        // be a board the list has moved, or named anew.
        let name = |e: &Entry| e.name.trim().to_lowercase();
        let names: HashSet<String> = self.entries.iter().map(name).collect();
        let systems: HashSet<String> = self.entries.iter().map(Entry::system_id).collect();
        let accounts: HashSet<(String, String)> =
            self.entries.iter().map(|e| (e.system_id(), e.username.to_lowercase())).collect();
        for e in new {
            let Some(at) = self.entries.iter().position(|x| x.is_also(&e)) else {
                let here = match e.username.is_empty() {
                    true => systems.contains(&e.system_id()),
                    false => accounts.contains(&(e.system_id(), e.username.to_lowercase())),
                };
                if here || names.contains(&name(&e)) {
                    done.beside.push(e.name.clone());
                }
                done.added.push(self.add(e));
                continue;
            };
            done.present.push(e.name.clone());
            let before = self.entries[at].clone();
            if own {
                self.entries[at].take_own(&e);
            }
            if self.entries[at] != before {
                done.changed.push(before);
            }
        }
        self.sort();
        done
    }

    /// Take back an import: what it added goes, and what it changed is as it
    /// was. The entries that went.
    pub fn unmerge(&mut self, done: &Merged) -> Vec<Entry> {
        let added: HashSet<&String> = done.added.iter().collect();
        let (gone, stay) = std::mem::take(&mut self.entries).into_iter().partition(|e| added.contains(&e.id));
        self.entries = stay;
        for before in &done.changed {
            if let Some(at) = self.position(&before.id) {
                self.entries[at] = before.clone();
            }
        }
        self.sort();
        gone
    }
}

/// What came of an import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// The ids of the entries that are new.
    pub added: Vec<String>,
    /// The names of those that were here already.
    pub present: Vec<String>,
    /// Those of them that got something from the list, as they were before.
    pub changed: Vec<Entry>,
    /// The names of the new ones beside a board that was here by that name,
    /// or at that address under another.
    pub beside: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(in crate::dialer) fn sample() -> Vec<Entry> {
        vec![
            Entry {
                name: "Alpha BBS".into(),
                host: "alpha.example.org".into(),
                comment: "Has, commas".into(),
                ..Entry::default()
            },
            Entry {
                name: "Beta".into(),
                host: "beta.example.org".into(),
                port: 2323,
                crt: Some(CrtMode::Amber),
                ..Entry::default()
            },
        ]
    }

    /// Ids made from an entry are the same wherever they are made: these
    /// are in files already.
    #[test]
    fn ids_are_the_same_everywhere() {
        assert_eq!(hash(""), "cbf29ce484222325");
        assert_eq!(hash("a"), "af63dc4c8601ec8c");
        let e = Entry { name: "A".into(), host: "a.example".into(), ..Entry::default() };
        assert_eq!(id_of(&e, 0), hash("A\ntelnet://a.example:23\n\n0"));
    }

    #[test]
    fn parse_addresses() {
        let e = Entry::from_address("telnet://bbs.example.com:2323").unwrap();
        assert_eq!((e.host.as_str(), e.port), ("bbs.example.com", 2323));
        let e = Entry::from_address("bbs.example.com").unwrap();
        assert_eq!(e.port, 23);
        let e = Entry::from_address("[::1]:23").unwrap();
        assert_eq!(e.host, "::1");
        let e = Entry::from_address("ssh://bbs.example.com").unwrap();
        assert_eq!((e.protocol, e.port), (Protocol::Ssh, 22));
        let e = Entry::from_address("ssh://guest@bbs.example.com:2222").unwrap();
        assert_eq!((e.username.as_str(), e.host.as_str(), e.port), ("guest", "bbs.example.com", 2222));
        assert!(Entry::from_address("host:notaport").is_none());
    }

    /// The entries of `d`, as the file would bring them back.
    fn reread(d: &Directory) -> Directory {
        Directory::from_table(d.to_toml().unwrap().parse().unwrap())
    }

    #[test]
    fn defaults_are_offered_once() {
        let mut d = Directory { entries: sample(), ..Directory::default() };
        assert!(d.offer_defaults());
        // Pinned, so first despite the name.
        assert_eq!(d.entries[0].host, "vortexbbs.com");
        assert_eq!(d.entries.len(), 3);
        assert!(!d.offer_defaults());

        // Deleting it sticks, including across a save and load.
        d.entries.remove(0);
        let mut d = reread(&d);
        assert!(!d.offer_defaults());
        assert_eq!(d.entries.len(), 2);
    }

    #[test]
    fn new_fields_are_optional_in_toml() {
        let d: Directory = toml::from_str("[[entry]]\nname = \"A\"\nhost = \"a.example\"\n").unwrap();
        assert!(!d.entries[0].pinned && !d.entries[0].keychain && d.entries[0].key_file.is_empty());
        let t = d.to_toml().unwrap();
        assert!(!t.contains("pinned") && !t.contains("keychain") && !t.contains("key_file"), "{t}");
        assert!(d.entries[0].crt.is_none() && !t.contains("crt"), "{t}");
    }

    #[test]
    fn crt_mode_in_toml() {
        let d: Directory = toml::from_str("[[entry]]\nhost = \"a.example\"\ncrt = \"green\"\n").unwrap();
        assert_eq!(d.entries[0].crt, Some(CrtMode::Green));
        assert_eq!(CrtMode::Amber.next(), CrtMode::Off);
    }

    #[test]
    fn view_sorts_and_filters() {
        let mut d = Directory { entries: sample(), ..Directory::default() };
        d.entries[0].calls = 1;
        d.entries[1].calls = 5;
        d.entries[0].last_connected = Some(200);
        d.entries[1].last_connected = Some(100);
        assert_eq!(d.view(""), [0, 1]);
        d.sort = SortOrder::Calls;
        assert_eq!(d.view(""), [1, 0]);
        d.sort = SortOrder::LastCalled;
        assert_eq!(d.view(""), [0, 1]);
        // Pinned entries stay on top whatever the order.
        d.entries[1].pinned = true;
        assert_eq!(d.view(""), [1, 0]);

        assert_eq!(d.view("ALPHA"), [0]);
        // Groups.
        d.entries[0].group = "Retro".into();
        d.entries[1].group = "retro ".into();
        assert_eq!(d.groups(), ["Retro"]);
        d.entries[1].group = "Art".into();
        assert_eq!(d.groups(), ["Art", "Retro"]);
        assert_eq!(d.view_group("", Some("retro")), [0]);
        assert_eq!(d.view_group("", Some("Art")), [1]);
        assert_eq!(d.view("art"), [1]);
        assert_eq!(d.view("commas"), [0]);
        assert_eq!(d.view(":2323"), [1]);
        assert!(d.view("nothing like it").is_empty());

        let t = d.to_toml().unwrap();
        assert!(t.contains("sort = \"last_called\""), "{t}");
        assert_eq!(reread(&d).sort, SortOrder::LastCalled);
    }

    #[test]
    fn addresses_with_logins_paths_and_blanks() {
        let login = |a: &str| Entry::from_address(a).map(|e| (e.username, e.password, e.host, e.port));
        let s = String::from;
        let bob = Some((s("bob"), s("secret"), s("bbs.example"), 2323));
        // RFC 4248: telnet://<user>:<password>@<host>:<port>/
        assert_eq!(login("telnet://bob:secret@bbs.example:2323"), bob);
        assert_eq!(login("telnet://bob:secret@bbs.example:2323/"), bob);
        assert_eq!(login("bob:secret@bbs.example:2323"), bob);
        assert_eq!(
            login("ssh://john%20doe:p%40ss%3Aw@[::1]:2222/x"),
            Some((s("john doe"), s("p@ss:w"), s("::1"), 2222))
        );
        // What a link would have typed is never an Enter.
        assert_eq!(login("telnet://a%0D%0Ab@h"), Some((s("ab"), s(""), s("h"), 23)));
        // Typed, a per cent sign is one.
        assert_eq!(login("a%20b@h"), Some((s("a%20b"), s(""), s("h"), 23)));
        // Paths and the like after the host are nothing to a terminal.
        for a in ["telnet://h:24/door", "telnet://h:24/?x=1", "telnet://h:24?x", "telnet://h:24#top", "h 24", " h  24 "]
        {
            assert_eq!(login(a), Some((s(""), s(""), s("h"), 24)), "{a}");
        }
        for a in [
            "telnet://h:0",
            "h:0",
            "h 0",
            "h 24 25",
            "a b",
            "telnet://a b",
            "h/door",
            "telnet://",
            "bob@",
            "file:///etc",
        ] {
            assert_eq!(login(a), None, "{a}");
        }
    }

    #[test]
    fn toml_round_trip() {
        let mut d = Directory { defaults_offered: vec!["telnet://x:23".into()], ..Directory::default() };
        d.merge(sample(), false);
        d.entries[0].syncterm.insert("ForceLCF".into(), "true".into());
        assert_eq!(reread(&d).entries, d.entries);
        assert_eq!(reread(&d).defaults_offered, d.defaults_offered);
        let t = d.to_toml().unwrap();
        assert!(t.starts_with("version = 1\n"), "{t}");
        // The name comes first, for whoever reads the file.
        assert!(t.find("name = ").unwrap() < t.find("calls = ").unwrap(), "{t}");
    }

    #[test]
    fn one_board_twice_is_two_entries() {
        let mut d = Directory { entries: sample(), ..Directory::default() };
        assert_eq!(d.merge(sample(), false).added.len(), 0);
        assert_eq!(d.entries.len(), 2);
        let on = |name: &str, user: &str| Entry {
            name: name.into(),
            username: user.into(),
            host: "bbs.example.org".into(),
            ..Entry::default()
        };
        let mut d = Directory::default();
        let two = vec![on("Me", "ryan"), on("Sysop", "sysop")];
        assert_eq!(d.merge(two.clone(), false).added.len(), 2);
        // An export of them, read again.
        let again = d.merge(two, false);
        assert_eq!((again.added.len(), again.present), (0, vec!["Me".to_string(), "Sysop".to_string()]));
        // A list that names no account has the board, not a third one.
        assert_eq!(d.merge(vec![on("Me", "")], false).added.len(), 0);
        assert_eq!(d.merge(vec![on("bbs.example.org", "")], false).added.len(), 0);
        // Two boards at one address, by their names.
        assert_eq!(d.merge(vec![on("The Other BBS", "")], false).added.len(), 1);
        // A name SyncTERM had no room for.
        let long = "The Longest Name Of Any BBS Anywhere In The World";
        assert_eq!(d.merge(vec![on(long, "")], false).added.len(), 1);
        assert_eq!(d.merge(vec![on(&long[..30], "")], false).added.len(), 0);
    }

    #[test]
    fn an_import_can_be_taken_back() {
        let mut d = Directory::default();
        d.merge(sample(), false);
        let before = d.clone();
        let mut list = sample();
        list[1].script = "login.rhai".into();
        list.push(Entry { name: "New".into(), host: "new.example".into(), ..Entry::default() });
        let done = d.merge(list, true);
        assert_eq!((done.added.len(), done.changed.len()), (1, 1));
        assert_eq!(d.entries.iter().find(|e| e.name == "Beta").unwrap().script, "login.rhai");
        let gone = d.unmerge(&done);
        assert_eq!(gone.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["New"]);
        assert_eq!(d, before);
    }

    /// An edit lands on the entry as it is by then, setting by setting.
    #[test]
    fn an_edit_keeps_what_changed_meanwhile() {
        let opened = Entry { name: "A".into(), host: "a.example".into(), added: Some(5), ..Entry::default() };
        let edited = Entry { username: "fromA".into(), ..opened.clone() };
        let now = Entry {
            comment: "B-comment".into(),
            calls: 1,
            last_connected: Some(9),
            pinned: true,
            extra: Extra([("proxy".to_string(), Value::from("socks5://p"))].into_iter().collect()),
            ..opened.clone()
        };
        let got = now.with_changes(&opened, &edited);
        assert_eq!(got, Entry { username: "fromA".into(), ..now.clone() });
        // Nothing changed is the entry as it is.
        assert_eq!(now.with_changes(&opened, &opened), now);
        // A setting changed in both is the edit's.
        let edited = Entry { comment: "A-comment".into(), ..opened.clone() };
        assert_eq!(now.with_changes(&opened, &edited).comment, "A-comment");
    }

    /// What a newer BadTerm writes: a protocol, a setting and a whole table
    /// this one does not know.
    #[test]
    fn a_newer_files_entries_stay_as_they_are() {
        let text = "version = 3\nflavour = \"new\"\nsort = \"by_mood\"\n\n[[entry]]\nname = \"A\"\nhost = \"a.example\"\n\
                    proxy = \"socks5://x\"\nbell = \"gong\"\ncalls = 7\n\n[[entry]]\nname = \"W\"\nhost = \"w.example\"\n\
                    protocol = \"websocket\"\nencoding = \"holograms\"\nport = 99999\n\n[entry.tls]\npsk = \"k\"\n";
        let t: Table = text.parse().unwrap();
        let mut d = Directory::from_table(t.clone());
        assert_eq!(d.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["A", "W"]);
        assert_eq!((d.entries[0].calls, d.entries[0].bell), (7, None));
        assert_eq!(d.entries[1].unread("protocol").as_deref(), Some("websocket"));
        // Not called as something else.
        assert_eq!(d.entries[0].cannot_call(), None);
        let why = d.entries[1].cannot_call().unwrap();
        assert!(why.contains("protocol") && why.contains("websocket"), "{why}");
        let back: Table = d.to_toml().unwrap().parse().unwrap();
        for key in ["version", "flavour", "sort"] {
            assert_eq!(back[key], t[key], "{key}");
        }
        for (i, e) in t["entry"].as_array().unwrap().iter().enumerate() {
            for (k, v) in e.as_table().unwrap() {
                assert_eq!(&back["entry"][i][k], v, "{k}");
            }
        }
        // Until something else is chosen for one here.
        let before = d.entries[1].clone();
        d.entries[1].encoding = Encoding::Utf8;
        d.entries[1].drop_chosen(&before);
        let t = d.entries[1].to_table();
        assert_eq!((t["encoding"].as_str(), t["protocol"].as_str()), (Some("utf8"), Some("websocket")));
    }
}
