//! SyncTERM's dialing directory, `syncterm.lst`: an INI file with a section
//! for each BBS (`syncterm/bbslist.c` reads and writes it, `xpdev/ini_file.c`
//! has the format). A list goes there and back with nothing changed: what
//! BadTerm has no setting for, or only a near one, is kept as it was in
//! [`Entry::syncterm`] and written again.

use std::collections::HashSet;

use super::{BTreeMap, Entry, Music, Protocol};
use crate::ansi::Encoding;
use crate::{cp437, dates};

/// Kept keys that name files or scripts of the list's owner.
pub(super) const OWN_KEYS: [&str; 5] =
    ["LogFile", "TLSTrustedCertificate", "TLSClientCertificate", "TLSClientKey", "WrenScripts"];

/// Kept keys that are secrets.
pub(super) const SECRET_KEYS: [&str; 1] = ["TLSPSK"];

/// What a key that is not there means to SyncTERM (`read_item`), of those
/// BadTerm only keeps: as good as not there, then.
const DEFAULTS: [(&str, &str); 20] = [
    ("FlowControl", "RTSCTS"),
    ("TransferLogLevel", "Info"),
    ("ProtocolLogLevel", "Error"),
    ("AppendLogFile", "true"),
    ("AddressFamily", "PerDNS"),
    ("HidePopups", "false"),
    ("ForceLCF", "false"),
    ("YellowIsYellow", "false"),
    ("LFExpand", "false"),
    ("TLSTrustWebPKI", "true"),
    ("TLSPSKVersion", "TLS1.3"),
    ("TLSVersionFloor", "Unknown"),
    ("SFTPPublicKey", "false"),
    ("SSHAllowAES128CBC", "false"),
    ("SSHAcceptEarlyData", "false"),
    ("StopBits", "1"),
    ("DataBits", "8"),
    ("Parity", "None"),
    ("SortOrder", "0"),
    ("BeDumb", "false"),
];

/// The fonts, by CTerm's numbers (`conio/allfonts.c`).
const FONTS: [&str; 46] = [
    "Codepage 437 English",
    "Codepage 1251 Cyrillic, (swiss)",
    "Russian koi8-r",
    "ISO-8859-2 Central European",
    "ISO-8859-4 Baltic wide (VGA 9bit mapped)",
    "Codepage 866 (c) Russian",
    "ISO-8859-9 Turkish",
    "haik8 codepage (use only with armscii8 screenmap)",
    "ISO-8859-8 Hebrew",
    "Ukrainian font koi8-u",
    "ISO-8859-15 West European, (thin)",
    "ISO-8859-4 Baltic (VGA 9bit mapped)",
    "Russian koi8-r (b)",
    "ISO-8859-4 Baltic wide",
    "ISO-8859-5 Cyrillic",
    "ARMSCII-8 Character set",
    "ISO-8859-15 West European",
    "Codepage 850 Multilingual Latin I, (thin)",
    "Codepage 850 Multilingual Latin I",
    "Codepage 865 Norwegian, (thin)",
    "Codepage 1251 Cyrillic",
    "ISO-8859-7 Greek",
    "Russian koi8-r (c)",
    "ISO-8859-4 Baltic",
    "ISO-8859-1 West European",
    "Codepage 866 Russian",
    "Codepage 437 English, (thin)",
    "Codepage 866 (b) Russian",
    "Codepage 865 Norwegian",
    "Ukrainian font cp866u",
    "ISO-8859-1 West European, (thin)",
    "Codepage 1131 Belarusian, (swiss)",
    "Commodore 64 (UPPER)",
    "Commodore 64 (Lower)",
    "Commodore 128 (UPPER)",
    "Commodore 128 (Lower)",
    "Atari",
    "P0T NOoDLE (Amiga)",
    "mO'sOul (Amiga)",
    "MicroKnight Plus (Amiga)",
    "Topaz Plus (Amiga)",
    "MicroKnight (Amiga)",
    "Topaz (Amiga)",
    "Prestel",
    "Atari ST",
    "RIPterm",
];

/// What a screen mode is here: a size, or a computer with its own screen.
enum Mode {
    Size(u16, u16),
    Own(Encoding),
    /// Not one BadTerm can show.
    None,
}

/// The screen modes as the file has them (`screen_modes_enum`). A size
/// BadTerm hasn't is the nearest it has.
const MODES: [(&str, Mode); 30] = [
    ("Current", Mode::Size(80, 25)),
    ("80x25", Mode::Size(80, 25)),
    ("LCD80x25", Mode::Size(80, 25)),
    ("80x28", Mode::Size(80, 28)),
    ("80x30", Mode::Size(80, 30)),
    ("80x43", Mode::Size(80, 43)),
    ("80x50", Mode::Size(80, 50)),
    ("80x60", Mode::Size(80, 60)),
    ("132x37", Mode::Size(132, 37)),
    ("132x52", Mode::Size(132, 52)),
    ("132x25", Mode::Size(132, 25)),
    ("132x28", Mode::Size(132, 25)),
    ("132x30", Mode::Size(132, 25)),
    ("132x34", Mode::Size(132, 37)),
    ("132x43", Mode::Size(132, 37)),
    ("132x50", Mode::Size(132, 52)),
    ("132x60", Mode::Size(132, 52)),
    ("C64", Mode::Own(Encoding::Petscii)),
    ("C128-40col", Mode::Own(Encoding::Petscii)),
    ("C128-80col", Mode::Own(Encoding::C128)),
    ("Atari", Mode::Own(Encoding::Atascii)),
    ("Atari-XEP80", Mode::None),
    ("Custom", Mode::Size(80, 25)),
    ("EGA80x25", Mode::Size(80, 25)),
    ("VGA80x25", Mode::Size(80, 25)),
    ("Prestel", Mode::Own(Encoding::Viewdata)),
    ("BBCMicro7", Mode::Own(Encoding::Mode7)),
    ("AtariST80x25", Mode::Own(Encoding::Igs)),
    ("AtariST40x25", Mode::Own(Encoding::Igs)),
    ("AtariST80x25Mono", Mode::Own(Encoding::Igs)),
];

/// The screen mode a value names: as the file has it, or as SyncTERM's menu
/// says it ("C128 (80col)", "132x37 (16:9)").
fn mode(value: &str) -> Option<&'static Mode> {
    let plain = |s: &str| s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    let value = match plain(value).as_str() {
        "132x37169" => "132x37".to_string(),
        "132x5254" => "132x52".to_string(),
        "bbcmicromode7" => "bbcmicro7".to_string(),
        other => other.to_string(),
    };
    MODES.iter().find(|(name, _)| plain(name) == value).map(|(_, m)| m)
}

/// Connection types and how BadTerm makes them: the protocol, and whether
/// RLogin's names change places. The rest it has no way to make.
fn connection(value: &str) -> Option<(Protocol, bool)> {
    Some(match value.trim().to_ascii_lowercase().as_str() {
        "telnet" => (Protocol::Telnet, false),
        "telnets" => (Protocol::TelnetS, false),
        "raw" => (Protocol::Raw, false),
        "ssh" | "sshna" => (Protocol::Ssh, false),
        "rlogin" => (Protocol::Rlogin, false),
        "rloginreversed" => (Protocol::Rlogin, true),
        "modem" => (Protocol::Modem, false),
        _ => return None,
    })
}

fn is_true(value: &str) -> bool {
    let word = value.split([';', ' ', '\t']).next().unwrap_or("").to_ascii_lowercase();
    ["true", "yes", "y", "on"].contains(&word.as_str()) || word.parse::<i64>().is_ok_and(|n| n != 0)
}

/// Put one setting of SyncTERM's into an entry. One that BadTerm hasn't
/// leaves it as it is.
fn apply(e: &mut Entry, key: &str, value: &str) {
    match key.to_ascii_lowercase().as_str() {
        "screenmode" => match mode(value) {
            Some(&Mode::Size(cols, rows)) => {
                (e.cols, e.rows) = (cols, rows);
                let own = MODES.iter().any(|(_, m)| matches!(m, Mode::Own(enc) if *enc == e.encoding));
                if own {
                    e.encoding = Encoding::Cp437;
                }
            }
            Some(&Mode::Own(encoding)) => e.encoding = encoding,
            _ => {}
        },
        "rip" => {
            let graphics = matches!(e.encoding, Encoding::Rip | Encoding::Skypix);
            match value.trim().to_ascii_lowercase().as_str() {
                "ripv1" | "ripv3" => e.encoding = Encoding::Rip,
                "skypix" => e.encoding = Encoding::Skypix,
                _ if graphics => e.encoding = Encoding::Cp437,
                _ => {}
            }
        }
        // Those of the C64, Atari and the like come with their screens.
        "font" => {
            let id = FONTS.iter().position(|f| f.eq_ignore_ascii_case(value.trim())).filter(|i| !(32..37).contains(i));
            e.font = id.filter(|&i| i < 43).unwrap_or(0) as u8;
        }
        "bpsrate" => e.baud = value.trim().parse().unwrap_or(0),
        "ansimusic" => {
            e.music = match value.trim() {
                // "ESC [ | only": SyncTERM's own music, and no other. The
                // nearest of BadTerm's is Off (On would add the ESC [ N
                // music the user turned off), and Off goes out as 0 again.
                "0" => Some(Music::Off),
                "2" => Some(Music::All),
                // SyncTERM's usual, and so BadTerm's.
                _ => None,
            }
        }
        "nostatus" => e.hide_status = is_true(value),
        "telnetbrokentextmode" => e.telnet_binary = !is_true(value),
        "telnetdefernegotiate" => e.telnet_wait = is_true(value),
        "terminaltype" if value.trim().is_empty() => e.term_type = Entry::default().term_type,
        "terminaltype" => e.term_type = value.trim().to_string(),
        _ => {}
    }
}

/// An entry's settings as SyncTERM has them, in its order.
fn settings(e: &Entry) -> Vec<(&'static str, String)> {
    let yes = |b: bool| if b { "true" } else { "false" }.to_string();
    let screen = match e.encoding {
        Encoding::Petscii => "C64".to_string(),
        Encoding::C128 => "C128-80col".into(),
        Encoding::Atascii => "Atari".into(),
        Encoding::Viewdata => "Prestel".into(),
        Encoding::Mode7 => "BBCMicro7".into(),
        Encoding::Igs => "AtariST80x25".into(),
        _ => {
            let (c, r) = e.screen_mode();
            // (It has no 40x25 of a PC's.)
            if c == 40 { "80x25".into() } else { format!("{c}x{r}") }
        }
    };
    let rip = match e.encoding {
        Encoding::Rip => "RIPv1",
        Encoding::Skypix => "SkyPix",
        _ => "Off",
    };
    let music = match e.music {
        Some(Music::Off) => "0",
        Some(Music::All) => "2",
        _ => "1",
    };
    let usual = Entry::default().term_type;
    // Its editor gives these machines their fonts, as it changes the mode.
    let font = match e.encoding {
        Encoding::Petscii => 33,
        Encoding::C128 => 35,
        Encoding::Atascii => 36,
        Encoding::Viewdata | Encoding::Mode7 => 43,
        Encoding::Igs => 44,
        Encoding::Rip => 45,
        _ => usize::from(e.font),
    };
    vec![
        ("ScreenMode", screen),
        ("NoStatus", yes(e.hide_status)),
        ("BPSRate", e.baud.to_string()),
        ("ANSIMusic", music.into()),
        ("Font", FONTS.get(font).unwrap_or(&FONTS[0]).to_string()),
        ("RIP", rip.into()),
        ("TerminalType", if e.term_type == usual { String::new() } else { e.term_type.clone() }),
        ("TelnetBrokenTextmode", yes(!e.telnet_binary)),
        ("TelnetDeferNegotiate", yes(e.telnet_wait)),
    ]
}

/// Entries a list has and BadTerm cannot call: the name, and what it is.
pub type LeftOut = Vec<(String, String)>;

/// Read a list.
pub(super) fn read(text: &str) -> (Vec<Entry>, LeftOut) {
    let sections = sections(text);
    let common = common_folders(&sections);
    let (mut entries, mut left_out) = (Vec::new(), Vec::new());
    // (What comes before the first section is what a new entry starts as.)
    for (name, keys) in sections.iter().filter_map(|(n, k)| Some((n.as_ref()?, k))) {
        let name = name.trim().to_string();
        match entry(&name, keys, &common) {
            Ok(e) => entries.push(e),
            Err(what) => left_out.push((name, what)),
        }
    }
    (entries, left_out)
}

type Section = (Option<String>, Vec<(String, String)>);

fn sections(text: &str) -> Vec<Section> {
    let mut all: Vec<Section> = vec![(None, Vec::new())];
    for line in text.lines() {
        let line = line.trim_start();
        if line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[') {
            // Up to the last bracket: a name can have its own.
            if let Some(name) = name.trim_end().strip_suffix(']') {
                all.push((Some(name.to_string()), Vec::new()));
            }
            continue;
        }
        if let (Some((key, value)), Some((_, keys))) = (key_value(line), all.last_mut()) {
            keys.push((key, value));
        }
    }
    all
}

/// `key = value`, to the end of the line but for blanks; or `key : "value"`,
/// which can have blanks at its ends and C's escapes in it.
fn key_value(line: &str) -> Option<(String, String)> {
    let at = line.find(['=', ':'])?;
    let (key, value) = (line[..at].trim_end().to_string(), line[at + 1..].trim_start());
    if line[at..].starts_with('=') {
        return Some((key, value.trim_end().to_string()));
    }
    let value = match value.strip_prefix('"') {
        Some(v) => &v[..v.rfind('"').unwrap_or(v.len())],
        None => value,
    };
    Some((key, unescaped(value)))
}

fn unescaped(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(c) = chars.next() else { break };
        let mut code = |first: Option<char>, radix: u32, most: usize| {
            let mut digits: String = first.into_iter().collect();
            while digits.len() < most && chars.peek().is_some_and(|c| c.is_digit(radix)) {
                digits.extend(chars.next());
            }
            // A byte, so one of the PC's characters.
            let byte = u32::from_str_radix(&digits, radix).unwrap_or(0) as u8;
            if byte < 0x80 { char::from(byte) } else { cp437::to_unicode(byte) }
        };
        out.push(match c {
            'x' => code(None, 16, 2),
            '0'..='9' => code(Some(c), 10, 3),
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'e' => '\x1b',
            'a' => '\x07',
            'b' => '\x08',
            'f' => '\x0c',
            'v' => '\x0b',
            other => other,
        });
    }
    out
}

/// The folders that say nothing: SyncTERM writes one into every entry, the
/// usual one if the user never chose. It is the list's own (before the first
/// section), the system's, or the one that most of the entries have.
fn common_folders(sections: &[Section]) -> Vec<String> {
    let mut common = Vec::new();
    if let Some(home) = std::env::home_dir() {
        common.extend([&home, &home.join("Downloads")].map(|p| tidy_folder(&p.to_string_lossy())));
    }
    for key in ["DownloadPath", "UploadPath"] {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for (name, keys) in sections {
            let Some((_, v)) = keys.iter().find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.trim().is_empty()) else {
                continue;
            };
            match name {
                Some(_) => *counts.entry(tidy_folder(v)).or_default() += 1,
                None => common.push(tidy_folder(v)),
            }
        }
        // (The section before the first is no entry.)
        let most = (sections.len() - 1) / 2;
        common.extend(counts.into_iter().filter(|(_, n)| *n > most.max(1)).map(|(v, _)| v));
    }
    common
}

fn tidy_folder(path: &str) -> String {
    let path = path.trim();
    let short = path.trim_end_matches(['/', '\\']);
    if short.is_empty() { path.to_string() } else { short.to_string() }
}

/// One entry, or what kind of one it is that BadTerm cannot call.
fn entry(name: &str, keys: &[(String, String)], common: &[String]) -> Result<Entry, String> {
    // SyncTERM takes the first of two.
    let get = |key: &str| keys.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str());
    let text = |key: &str| get(key).unwrap_or("").to_string();
    let kind = get("ConnectionType").filter(|v| !v.is_empty());
    let (protocol, rlogin_swap) = match kind {
        Some(kind) => connection(kind).ok_or(kind)?,
        // As lists of other programs have it, and an old SyncTERM's "dumb".
        None if get("BeDumb").is_some_and(is_true) => (Protocol::Raw, false),
        None => (Protocol::Telnet, false),
    };
    if get("ScreenMode").and_then(mode).is_some_and(|m| matches!(m, Mode::None)) {
        return Err(text("ScreenMode"));
    }
    let folder = |key: &str| get(key).map(str::trim).filter(|v| !common.contains(&tidy_folder(v))).unwrap_or("");
    let mut e = Entry {
        name: name.to_string(),
        host: text("Address"),
        port: get("Port").and_then(|v| v.trim().parse().ok()).unwrap_or(0),
        protocol,
        rlogin_swap,
        username: text("UserName"),
        password: text("Password"),
        system_password: text("SystemPassword"),
        comment: text("Comment"),
        added: get("Added").and_then(dates::from_syncterm),
        last_connected: get("LastConnected").and_then(dates::from_syncterm),
        calls: get("TotalCalls").and_then(|v| v.trim().parse().ok()).unwrap_or(0),
        download_dir: folder("DownloadPath").to_string(),
        upload_dir: folder("UploadPath").to_string(),
        ..Entry::default()
    };
    // "SSH (no auth)" has a name for SSH itself; its password is the name
    // the BBS is given, and its system password that one's password.
    if kind.is_some_and(|k| k.trim().eq_ignore_ascii_case("sshna")) {
        e.ssh_user = std::mem::take(&mut e.username);
        e.username = std::mem::take(&mut e.password);
        e.password = std::mem::take(&mut e.system_password);
    }
    if protocol != Protocol::Modem {
        // Addresses may carry the port (host:port), or be a link.
        if let Some(a) = Entry::from_address(&e.host) {
            if e.port == 0 && a.port != a.protocol.default_port() {
                e.port = a.port;
            }
            e.host = a.host;
        }
        if e.port == 0 {
            e.port = protocol.default_port();
        }
    }
    // RIP stands over the screen mode, whichever comes first.
    for (k, v) in keys.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("RIP")) {
        apply(&mut e, k, v);
    }
    if let Some(v) = get("RIP") {
        apply(&mut e, "RIP", v);
    }
    e.syncterm = kept(&e, keys);
    Ok(e)
}

/// The keys that are all in an entry's own fields.
const READ: [&str; 13] = [
    "Address",
    "Port",
    "ConnectionType",
    "Added",
    "LastConnected",
    "TotalCalls",
    "UserName",
    "Password",
    "SystemPassword",
    "Comment",
    "DownloadPath",
    "UploadPath",
    "TelnetLogLevel",
];

/// What a list says that `e` alone would not say again.
fn kept(e: &Entry, keys: &[(String, String)]) -> BTreeMap<String, String> {
    let ours = settings(e);
    let mut kept = BTreeMap::new();
    for (k, v) in keys.iter().filter(|(k, v)| !v.trim().is_empty() && !READ.iter().any(|r| r.eq_ignore_ascii_case(k))) {
        let said = match ours.iter().find(|(o, _)| o.eq_ignore_ascii_case(k)) {
            Some((_, o)) => o.eq_ignore_ascii_case(v.trim()),
            None => DEFAULTS.iter().any(|(d, usual)| d.eq_ignore_ascii_case(k) && usual.eq_ignore_ascii_case(v.trim())),
        };
        if !said {
            kept.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    kept
}

/// Write a list, in SyncTERM's own layout and the PC's characters, as it
/// has them.
pub(super) fn write(entries: &[Entry]) -> Vec<u8> {
    let mut out = String::new();
    let mut names = HashSet::new();
    for e in entries {
        // Of two by one name, SyncTERM would show the first only.
        let name = short_name(if e.name.trim().is_empty() { &e.host } else { e.name.trim() });
        let mut unique = name.clone();
        for n in 2.. {
            if names.insert(unique.to_lowercase()) {
                break;
            }
            let no = format!(" ({n})");
            let short: String = name.chars().take(NAME_MAX - no.len()).collect();
            unique = format!("{}{no}", short.trim_end());
        }
        out.push_str(&format!("[{unique}]\n"));
        let (mut user, mut password, mut system) = (&e.username, &e.password, &e.system_password);
        let mut kind = e.protocol.name();
        if e.protocol == Protocol::Rlogin && e.rlogin_swap {
            kind = "RLoginReversed";
        }
        if e.protocol == Protocol::Ssh && !e.ssh_user.is_empty() {
            kind = "SSHNA";
            (user, password, system) = (&e.ssh_user, &e.username, &e.password);
        }
        let mut lines: Vec<(&str, String)> = vec![
            ("Address", e.host.clone()),
            ("Port", e.port.to_string()),
            ("Added", dates::to_syncterm(e.added)),
            ("LastConnected", dates::to_syncterm(e.last_connected)),
            ("TotalCalls", e.calls.to_string()),
            ("UserName", user.clone()),
            ("Password", password.clone()),
            ("SystemPassword", system.clone()),
            ("ConnectionType", kind.to_string()),
            ("Comment", e.comment.clone()),
        ];
        // Without one, SyncTERM uses its own.
        for (key, dir) in [("DownloadPath", &e.download_dir), ("UploadPath", &e.upload_dir)] {
            if !dir.is_empty() {
                lines.push((key, dir.clone()));
            }
        }
        let mut ours = settings(e);
        for (key, value) in &e.syncterm {
            // Unless the user has changed, here, what it was about.
            let mut again = e.clone();
            apply(&mut again, key, value);
            if again != *e {
                continue;
            }
            match ours.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
                Some((_, v)) => v.clone_from(value),
                None => lines.push((key, value.clone())),
            }
        }
        lines.extend(ours);
        for (key, value) in lines {
            out.push_str(&line(key, &value));
        }
        out.push('\n');
    }
    out.chars().map(|c| if c.is_ascii() { c as u8 } else { cp437::from_unicode(c).unwrap_or(b'?') }).collect()
}

/// A setting as SyncTERM writes it (`ini_set_string`).
fn line(key: &str, value: &str) -> String {
    let bare = !value.contains(char::is_control) && !value.starts_with(' ') && !value.ends_with(' ');
    if bare {
        return format!("\t{key:<15}={value}\n");
    }
    let mut escaped = String::new();
    for c in value.chars() {
        match c {
            '\\' | '"' | '\'' => escaped.extend(['\\', c]),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if c.is_control() => escaped.push_str(&format!("\\x{:02X}", u32::from(c) & 0xFF)),
            c => escaped.push(c),
        }
    }
    format!("\t{key:<15}:\"{escaped}\"\n")
}

/// The longest name SyncTERM has room for.
const NAME_MAX: usize = 30;

/// A name as SyncTERM has room for it.
pub(super) fn short_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
    name.trim_end().to_string()
}

/// A name as it comes back from a list [`write`] wrote, to compare: cut to
/// SyncTERM's room, in the PC's characters (a letter they lack is a `?`),
/// in small letters.
fn as_listed(name: &str) -> String {
    let back = |c: char| match c {
        c if c.is_ascii() => c,
        c => match cp437::from_unicode(c) {
            // (A list is read with the ones below a blank as line ends and
            // such, not as their little pictures.)
            Some(b) if b < 0x80 => char::from(b),
            Some(b) => cp437::to_unicode(b),
            None => '?',
        },
    };
    let name: String = short_name(name).chars().map(back).filter(|c| !c.is_control()).collect();
    name.trim().to_lowercase()
}

/// Whether `listed`, a name read from a list, is how [`write`] writes
/// `name`: cut short, in the PC's characters, and, as the second of two by
/// one name, as `Name (2)`.
pub(super) fn listed_as(name: &str, listed: &str) -> bool {
    if as_listed(name) == as_listed(listed) {
        return true;
    }
    let numbered = listed.trim_end().strip_suffix(')').and_then(|s| s.rsplit_once(" ("));
    let Some((stem, n)) = numbered.filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) else {
        return false;
    };
    let room = NAME_MAX.saturating_sub(n.len() + 3);
    as_listed(&short_name(name).chars().take(room).collect::<String>()) == as_listed(stem)
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    fn from_syncterm(text: &str) -> Vec<Entry> {
        read(text).0
    }

    fn to_syncterm(entries: &[Entry]) -> String {
        String::from_utf8(write(entries)).unwrap()
    }

    #[test]
    fn syncterm_round_trip() {
        let text = to_syncterm(&sample());
        let back = from_syncterm(&text);
        assert_eq!(back.len(), 2);
        assert_eq!(back[1].port, 2323);
        assert_eq!(back[0].comment, "Has, commas");
    }

    #[test]
    fn syncterm_real_world() {
        let text = "[Some BBS]\n\tAddress=bbs.example.net:2300\n\tConnectionType=Telnet\n\tScreenMode=80x25\n\
                    [Secure]\nAddress=s.example.net\nConnectionType=SSH\nPort=2222\n";
        let v = from_syncterm(text);
        assert_eq!((v[0].host.as_str(), v[0].port), ("bbs.example.net", 2300));
        assert_eq!((v[1].protocol, v[1].port), (Protocol::Ssh, 2222));
        // Screen modes, and systems with their own screens.
        let text = "[A]\nAddress=a\nScreenMode=80x50\n[B]\nAddress=b\nScreenMode=C128 (80col)\n\
                    [C]\nAddress=c\nScreenMode=C64\n[D]\nAddress=d\nScreenMode=132x37 (16:9)\n";
        let v = from_syncterm(text);
        assert_eq!((v[0].cols, v[0].rows), (80, 50));
        assert_eq!((v[1].encoding, v[2].encoding), (Encoding::C128, Encoding::Petscii));
        assert_eq!((v[3].cols, v[3].rows), (132, 37));
    }

    /// Written by SyncTERM's own code (`update_bbs_ini`, `ini_file.c`): an
    /// entry for every screen mode, connection type, RIP version and rate,
    /// some fonts, the three kinds of music, and one with everything.
    const LIST: &[u8] = include_bytes!("../../tests/data/syncterm.lst");

    fn list() -> String {
        // (As `import` reads it.)
        LIST.iter().map(|&b| if b < 0x80 { b as char } else { cp437::to_unicode(b) }).collect()
    }

    #[test]
    fn everything_syncterm_says_is_heard() {
        let (entries, left_out) = read(&list());
        let names: Vec<(&str, &str)> = left_out.iter().map(|(n, w)| (n.as_str(), w.as_str())).collect();
        let no = ["Serial", "NoRTS", "Shell", "MBBSGhost", "MQTT"].map(|t| (format!("Type {t}"), t));
        let mut want = vec![("Screen Atari-XEP80", "Atari-XEP80")];
        want.extend(no.iter().map(|(n, w)| (n.as_str(), *w)));
        assert_eq!(names, want);
        let named = |name: &str| entries.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name}"));

        for (mode, encoding, size) in [
            ("Current", Encoding::Cp437, (80, 25)),
            ("LCD80x25", Encoding::Cp437, (80, 25)),
            ("80x50", Encoding::Cp437, (80, 50)),
            ("132x37", Encoding::Cp437, (132, 37)),
            ("132x43", Encoding::Cp437, (132, 37)),
            ("132x50", Encoding::Cp437, (132, 52)),
            ("C64", Encoding::Petscii, (80, 25)),
            ("C128-40col", Encoding::Petscii, (80, 25)),
            ("C128-80col", Encoding::C128, (80, 25)),
            ("Atari", Encoding::Atascii, (80, 25)),
            ("Prestel", Encoding::Viewdata, (80, 25)),
            ("BBCMicro7", Encoding::Mode7, (80, 25)),
            ("AtariST40x25", Encoding::Igs, (80, 25)),
            ("AtariST80x25", Encoding::Igs, (80, 25)),
            ("AtariST80x25Mono", Encoding::Igs, (80, 25)),
        ] {
            let e = named(&format!("Screen {mode}"));
            assert_eq!((e.encoding, (e.cols, e.rows)), (encoding, size), "{mode}");
        }
        for (version, encoding) in [("RIPv1", Encoding::Rip), ("RIPv3", Encoding::Rip), ("SkyPix", Encoding::Skypix)] {
            let e = named(&format!("RIP {version}"));
            assert_eq!((e.encoding, e.rows), (encoding, 43), "{version}");
        }
        for rate in [0, 300, 4800, 76800, 115200] {
            assert_eq!(named(&format!("Rate {rate}")).baud, rate);
            assert!(super::super::BAUD_RATES.contains(&rate));
        }
        assert_eq!([1, 2, 3, 4].map(|i| named(&format!("Font {i}")).font), [25, 40, 0, 0]);
        let music = [0, 1, 2].map(|i| named(&format!("Music {i}")).music);
        assert_eq!(music, [Some(Music::Off), None, Some(Music::All)]);

        let login = |name: &str| {
            let e = named(name);
            [&e.ssh_user, &e.username, &e.password, &e.system_password].map(String::as_str)
        };
        for (kind, protocol, port) in [
            ("RLogin", Protocol::Rlogin, 513),
            ("RLoginReversed", Protocol::Rlogin, 513),
            ("Telnet", Protocol::Telnet, 23),
            ("SSH", Protocol::Ssh, 22),
            ("SSHNA", Protocol::Ssh, 22),
            ("Modem", Protocol::Modem, 0),
            ("TelnetS", Protocol::TelnetS, 992),
        ] {
            let e = named(&format!("Type {kind}"));
            assert_eq!((e.protocol, e.port, e.rlogin_swap), (protocol, port, kind == "RLoginReversed"), "{kind}");
            let want = if kind == "SSHNA" { ["me", "pw", "sys", ""] } else { ["", "me", "pw", "sys"] };
            assert_eq!(login(&e.name), want, "{kind}");
        }
        assert_eq!(named("Type Modem").host, "555 1234");

        let e = named("[RIP] Every one: odd; | it");
        assert_eq!((e.username.as_str(), e.password.as_str()), ("J\u{f6}rg M\u{fc}ller", " a \"b\" \\c\t "));
        assert_eq!(e.system_password, "it's: = ;");
        assert_eq!(e.comment, "Caf\u{e9}; with = and : in it\nand a second line");
        assert_eq!((e.download_dir.as_str(), e.upload_dir.as_str()), ("/x/dl", "/x/ul"));
        assert!(e.hide_status && !e.telnet_binary && e.telnet_wait);
        assert_eq!((e.calls, e.last_connected), (66, None));
        assert_eq!(e.added, dates::from_syncterm("Mar 12 2026 08:34:56"));
        assert_eq!(e.syncterm["TLSPSK"], " deadbeef ");
        // The folder that is in every entry is nobody's choice; nor is a
        // log of SyncTERM's a capture.
        let e = named("Type Telnet");
        assert_eq!((e.download_dir.as_str(), e.upload_dir.as_str()), ("", ""));
        assert!(entries.iter().all(|e| !e.capture));
    }

    /// Out again, every key of every entry says what it said.
    #[test]
    fn a_list_goes_there_and_back() {
        let first = list();
        let (entries, left_out) = read(&first);
        let gone: HashSet<&String> = left_out.iter().map(|(n, _)| n).collect();
        let second: String =
            write(&entries).iter().map(|&b| if b < 0x80 { b as char } else { cp437::to_unicode(b) }).collect();
        let (old, new) = (sections(&first), sections(&second));
        let mut checked = 0;
        for (name, keys) in old.iter().filter_map(|(n, k)| Some((n.as_ref()?, k))).filter(|(n, _)| !gone.contains(n)) {
            let (_, now) =
                new.iter().find(|(n, _)| n.as_ref() == Some(name)).unwrap_or_else(|| panic!("{name} is gone"));
            for (key, value) in keys {
                let usual = DEFAULTS.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v);
                let now = now.iter().find(|(k, _)| k == key).map_or(usual, |(_, v)| v);
                // (The usual folder is SyncTERM's to fill in.)
                if value != "/home/caller/Downloads" {
                    assert_eq!(now, value, "[{name}] {key}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 2500, "{checked}");
        assert_eq!(read(&second).0, entries);
    }

    /// What is changed here goes out changed, and takes along what SyncTERM
    /// said about the same thing.
    #[test]
    fn changes_made_here_stand() {
        let text = "[A]\n\tAddress=a.example\n\tScreenMode=132x43\n\tFont=My Own Font\n\tANSIMusic=0\n\tForceLCF=true\n\
                    \tTerminalType=ANSI\n";
        let mut e = from_syncterm(text).remove(0);
        let out = to_syncterm(std::slice::from_ref(&e));
        for line in
            ["ScreenMode     =132x43", "Font           =My Own Font", "ANSIMusic      =0", "ForceLCF       =true"]
        {
            assert!(out.contains(line), "{line}: {out}");
        }
        (e.cols, e.rows, e.font, e.music) = (80, 50, 25, Some(Music::All));
        let out = to_syncterm(&[e]);
        for line in [
            "ScreenMode     =80x50",
            "Font           =Codepage 866 Russian",
            "ANSIMusic      =2",
            "ForceLCF       =true",
        ] {
            assert!(out.contains(line), "{line}: {out}");
        }
    }

    /// Each of BadTerm's music settings goes to SyncTERM's list and comes
    /// back as it went: a board the user silenced stays silent.
    #[test]
    fn music_there_and_back() {
        for music in [None, Some(Music::Off), Some(Music::On), Some(Music::All)] {
            let e = Entry { name: "A".into(), host: "a.example".into(), music, ..Entry::default() };
            let back = from_syncterm(&to_syncterm(&[e])).remove(0);
            assert_eq!(back.music, music.filter(|&m| m != Music::On), "{music:?}");
            assert!(back.syncterm.is_empty(), "{music:?}: {:?}", back.syncterm);
        }
    }

    #[test]
    fn a_petscii_board_at_2400() {
        let e = Entry {
            name: "Commodore".into(),
            host: "c64.example".into(),
            encoding: Encoding::Petscii,
            baud: 2400,
            hide_status: true,
            added: Some(1_750_000_000),
            ..Entry::default()
        };
        let text = to_syncterm(std::slice::from_ref(&e));
        assert!(
            text.contains("ScreenMode     =C64\n") && text.contains("Font           =Commodore 64 (Lower)\n"),
            "{text}"
        );
        assert!(text.contains("LastConnected  =Never\n") && !text.contains("1750000000"), "{text}");
        assert_eq!(from_syncterm(&text), [e]);
    }

    #[test]
    fn names_are_one_each_and_fit() {
        let on = |name: &str| Entry { name: name.into(), host: "h".into(), ..Entry::default() };
        let long = "The Longest Name Of Any BBS Anywhere";
        let text = to_syncterm(&[on("Twice"), on("twice"), on(long), on(long), on("")]);
        let names: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix('[')?.strip_suffix(']')).collect();
        assert_eq!(
            names,
            ["Twice", "twice (2)", "The Longest Name Of Any BBS An", "The Longest Name Of Any BB (2)", "h"]
        );
        assert!(names.iter().all(|n| n.len() <= NAME_MAX));
    }
}
