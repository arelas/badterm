//! Lists of BBSes: reading those of other programs (and BadTerm's own
//! exports), and writing the directory out.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use toml::{Table, Value};

use super::syncterm::{self, LeftOut};
use super::{Directory, Entry, Music, Protocol, now};
use crate::ansi::Encoding;
use crate::files;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Toml,
    Json,
    /// Ours, or a list such as the Telnet BBS Guide's `bbslist.csv`.
    Csv,
    SyncTerm,
    /// MagiTerm's `magiterm.ini`: SyncTERM's layout, but every entry SSH.
    /// Import only.
    MagiTerm,
    /// EtherTerm's `dialdirectory.xml`. Import only.
    EtherTerm,
    /// NetRunner's binary `netrunner.phn`. Import only.
    NetRunner,
    /// Qodem's `fonebook.txt`. Import only.
    Qodem,
}

impl Format {
    pub fn from_path(path: &Path) -> Option<Format> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "toml" => Some(Format::Toml),
            "json" => Some(Format::Json),
            "csv" => Some(Format::Csv),
            "ini" if path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("magiterm")) => Some(Format::MagiTerm),
            "lst" | "ini" => Some(Format::SyncTerm),
            "xml" => Some(Format::EtherTerm),
            "phn" => Some(Format::NetRunner),
            "txt" if path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("fonebook")) => Some(Format::Qodem),
            _ => None,
        }
    }
}

/// What came out of a file. Whose list it is decides how much of it counts:
/// see [`Imported::entries`].
#[derive(Debug, Default)]
pub struct Imported {
    entries: Vec<Entry>,
    /// Entries that are of no use here, by name, with what they are
    /// ("Shell", "Serial").
    pub left_out: LeftOut,
    /// It is BadTerm's own TOML or JSON, which has every setting of an
    /// entry.
    whole: bool,
}

impl Imported {
    /// How many of the entries say where files go on this computer, or what
    /// is read from it or runs on it.
    pub fn with_own(&self) -> usize {
        self.entries.iter().filter(|e| **e != e.without_own()).count()
    }

    /// Those of [`Imported::with_own`] that would come into `dir`: the new
    /// ones, and those already there that have nothing for what they say.
    /// The rest are the same with the user's word or without it.
    pub fn with_own_in(&self, dir: &Directory) -> usize {
        let counts = |e: &Entry| match dir.entries.iter().find(|x| x.is_also(e)) {
            None => true,
            Some(x) => {
                let mut taken = x.clone();
                taken.take_own(e);
                taken != *x
            }
        };
        self.entries.iter().filter(|e| **e != e.without_own() && counts(e)).count()
    }

    /// The names of its entries that are here already, in `dir`, of which
    /// it says other things than the directory does (a comment, a setting;
    /// not calls or passwords): the import keeps them as they are here.
    /// Known of BadTerm's own lists, which have every setting. `own`: as
    /// for [`Imported::entries`].
    pub fn differing_in(&self, dir: &Directory, own: bool) -> Vec<String> {
        if !self.whole {
            return Vec::new();
        }
        let settings = |e: &Entry| Entry {
            id: String::new(),
            calls: 0,
            last_connected: None,
            added: None,
            password: String::new(),
            system_password: String::new(),
            keychain: false,
            system_keychain: false,
            ..if own { e.clone() } else { e.without_own() }
        };
        let differs = |e: &Entry| {
            let here = dir.entries.iter().find(|x| x.is_also(e))?;
            let mut taken = here.clone();
            if own {
                taken.take_own(e);
            }
            (settings(&taken) != settings(e)).then(|| e.name.clone())
        };
        self.entries.iter().filter_map(differs).collect()
    }

    /// The entries. `own`: the list is the user's, who may say all that
    /// [`Imported::with_own`] counts. From anybody else's it is left out: a
    /// capture into one's `.bashrc` would be a program to run.
    pub fn entries(self, own: bool) -> Vec<Entry> {
        if own { self.entries } else { self.entries.iter().map(Entry::without_own).collect() }
    }
}

/// Read entries from a file, choosing the format by extension (falling back
/// to sniffing the content).
pub fn import(path: &Path) -> Result<Imported> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut left_out = LeftOut::new();
    // NetRunner's phone book is binary.
    let netrunner = bytes.starts_with(NETRUNNER_MAGIC) || Format::from_path(path) == Some(Format::NetRunner);
    let (entries, own_format) = if netrunner {
        (from_netrunner(&bytes)?, false)
    } else {
        // SyncTERM lists from Windows may be in a legacy code page.
        let text = String::from_utf8(bytes).unwrap_or_else(|e| legacy_text(e.as_bytes()));
        let text = text.trim_start_matches('\u{feff}');
        if text.trim_start().starts_with("; Encrypted INI File") {
            bail!(
                "this SyncTERM list is encrypted. In SyncTERM, set its encryption to None (Settings, List \
                 Encryption), then import it again"
            );
        }
        let format = Format::from_path(path).or_else(|| sniff(text));
        // (In BadTerm's own, no group means none; icy_term's is another
        // program's list, as a .toml.)
        let mut ours = matches!(format, Some(Format::Toml | Format::Json));
        let entries = match format {
            Some(Format::Toml) => {
                let (entries, icy_term) = from_toml(text, &mut left_out);
                ours &= !icy_term;
                entries
            }
            Some(Format::Json) => from_json(text)?,
            Some(Format::Csv) => from_csv(text)?,
            Some(Format::SyncTerm) => {
                let (entries, others) = syncterm::read(text);
                left_out = others;
                entries
            }
            Some(Format::MagiTerm) => syncterm::read(text)
                .0
                .into_iter()
                .map(|mut e| {
                    if e.protocol == Protocol::Telnet {
                        e.protocol = Protocol::Ssh;
                        if e.port == Protocol::Telnet.default_port() {
                            e.port = Protocol::Ssh.default_port();
                        }
                    }
                    e
                })
                .collect(),
            Some(Format::EtherTerm) => from_etherterm(text)?,
            Some(Format::Qodem) => from_qodem(text),
            // Read above, as bytes.
            Some(Format::NetRunner) => unreachable!("NetRunner phone books are read before decoding"),
            None => bail!("{} is no list that BadTerm knows. It reads {KNOWN}", path.display()),
        };
        (entries, ours)
    };
    let mut entries = finish_import(entries);
    if entries.is_empty() && left_out.is_empty() {
        bail!("no BBSes were found in {}. BadTerm reads {KNOWN}", path.display());
    }
    // A thousand boards from a list are a group of their own.
    let group = path.file_stem().map(|s| s.to_string_lossy().trim().to_string()).unwrap_or_default();
    if !own_format {
        entries.iter_mut().filter(|e| e.group.is_empty()).for_each(|e| e.group.clone_from(&group));
    }
    Ok(Imported { entries, left_out, whole: own_format })
}

const KNOWN: &str = "SyncTERM's .lst, NetRunner's .phn, icy_term's phonebook.toml, Qodem's fonebook.txt, MagiTerm's \
                     .ini, EtherTerm's .xml, .csv lists, and its own .toml and .json";

/// Text in the PC's characters. (Those below a blank are line ends and such
/// here, not its little pictures.)
fn legacy_text(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| if b < 0x80 { b as char } else { crate::cp437::to_unicode(b) }).collect()
}

/// Write entries to a file in the format implied by its extension.
/// `passwords`: with the passwords in the entries, and then for the user's
/// eyes only. (Those in the keychain are for the caller to put there.)
pub fn export(path: &Path, entries: &[Entry], passwords: bool) -> Result<()> {
    let Some(format) = Format::from_path(path) else {
        bail!("use a .toml, .lst, .csv or .json file name to choose the export format");
    };
    let entries: Vec<Entry> = entries.iter().map(|e| for_export(e, passwords)).collect();
    let bytes = match format {
        Format::Toml => Directory { entries, ..Directory::default() }.to_toml()?.into_bytes(),
        Format::Json => {
            serde_json::to_vec_pretty(&entries.iter().map(|e| files::in_order(e.to_table())).collect::<Vec<_>>())?
        }
        Format::Csv => to_csv(&entries, passwords)?.into_bytes(),
        Format::SyncTerm => syncterm::write(&entries),
        Format::MagiTerm | Format::EtherTerm | Format::NetRunner | Format::Qodem => {
            bail!("that format can be imported, not exported")
        }
    };
    let write = if passwords { files::write_private } else { files::write_shared };
    write(path, &bytes).with_context(|| format!("writing {}", path.display()))
}

/// An entry as it leaves the directory.
fn for_export(e: &Entry, passwords: bool) -> Entry {
    let mut e = Entry { id: String::new(), ..e.clone() };
    if !passwords {
        e.password.clear();
        e.system_password.clear();
        e.syncterm.retain(|k, _| !syncterm::SECRET_KEYS.contains(&k.as_str()));
    }
    e
}

fn sniff(text: &str) -> Option<Format> {
    let t = text.trim_start();
    let has = |header: &str| t.starts_with(header) || t.contains(&format!("\n{header}"));
    if is_qodem(t) {
        Some(Format::Qodem)
    } else if t.starts_with('{') || t.starts_with('[') && t[1..].trim_start().starts_with('{') {
        Some(Format::Json)
    } else if t.starts_with("<?xml") || t.starts_with("<EtherTerm") {
        Some(Format::EtherTerm)
    } else if has("[[entry]]") || has("[[addresses]]") {
        Some(Format::Toml)
    } else if t.starts_with('[') {
        Some(Format::SyncTerm)
    } else if t.lines().next().is_some_and(|l| l.contains(',')) {
        Some(Format::Csv)
    } else {
        None
    }
}

/// BadTerm's own, or icy_term's phone book (true).
fn from_toml(text: &str, left_out: &mut LeftOut) -> (Vec<Entry>, bool) {
    let (mut table, _) = files::read_toml(text);
    match table.remove("addresses") {
        Some(Value::Array(all)) => (all.iter().filter_map(|a| from_icy_term(a.as_table()?, left_out)).collect(), true),
        _ => (Directory::from_table(table).entries, false),
    }
}

/// An address of icy_term's `phonebook.toml` (`src/data/addresses.rs`,
/// `struct Address`).
fn from_icy_term(a: &Table, left_out: &mut LeftOut) -> Option<Entry> {
    let text = |key: &str| a.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let number = |key: &str| a.get(key).and_then(Value::as_integer).unwrap_or(0);
    let date = |key: &str| {
        let t = chrono::DateTime::parse_from_rfc3339(&text(key)).ok()?.timestamp();
        u64::try_from(t).ok().filter(|&t| t != 0)
    };
    let name = text("system_name");
    let kind = text("protocol");
    let (protocol, rlogin_swap) = match kind.to_ascii_lowercase().as_str() {
        "" | "telnet" => (Protocol::Telnet, false),
        "raw" => (Protocol::Raw, false),
        "ssh" => (Protocol::Ssh, false),
        "rlogin" => (Protocol::Rlogin, false),
        "rloginswapped" => (Protocol::Rlogin, true),
        "modem" => (Protocol::Modem, false),
        _ => {
            left_out.push((name, kind));
            return None;
        }
    };
    let address = text("address");
    let mut e = match protocol {
        Protocol::Modem => Entry { host: address, port: 0, ..Entry::default() },
        _ => Entry::from_address(&address)?,
    };
    if protocol != Protocol::Modem && e.port == e.protocol.default_port() {
        e.port = protocol.default_port();
    }
    e.encoding = match text("terminal_type").to_ascii_lowercase().as_str() {
        "utf8ansi" => Encoding::Utf8,
        "avatar" => Encoding::Avatar,
        "rip" => Encoding::Rip,
        "petscii" => Encoding::Petscii,
        "atascii" => Encoding::Atascii,
        "atarist" => Encoding::Igs,
        "skypix" => Encoding::Skypix,
        "viewdata" => Encoding::Viewdata,
        "mode7" => Encoding::Mode7,
        _ => Encoding::Cp437,
    };
    // "Vga(80, 50)", "Unicode(132, 37)".
    let mode = text("screen_mode");
    let size = mode.split_once('(').and_then(|(_, s)| s.trim_end_matches(')').split_once(','));
    if let Some((c, r)) = size.and_then(|(c, r)| Some((c.trim().parse().ok()?, r.trim().parse().ok()?)))
        && super::SCREEN_MODES.contains(&(c, r))
    {
        (e.cols, e.rows) = (c, r);
    }
    e.music = match text("ansi_music").as_str() {
        "Conflicting" | "Both" => Some(Music::All),
        _ => None,
    };
    Some(Entry {
        name,
        protocol,
        rlogin_swap,
        username: text("user_name"),
        password: text("password"),
        key_file: text("ssh_private_key"),
        comment: text("comment"),
        pinned: a.get("is_favored").and_then(Value::as_bool).unwrap_or(false),
        ice: a.get("ice_mode").and_then(Value::as_bool).filter(|&on| on),
        baud: number("baud_emulation").try_into().unwrap_or(0),
        calls: number("number_of_calls").try_into().unwrap_or(0),
        added: date("created"),
        last_connected: date("last_call"),
        ..e
    })
}

/// Either a bare array or our directory object.
fn from_json(text: &str) -> Result<Vec<Entry>> {
    let all = match serde_json::from_str(text).context("reading the JSON")? {
        serde_json::Value::Object(mut d) => d.remove("entry").unwrap_or_default(),
        all => all,
    };
    let serde_json::Value::Array(all) = all else { bail!("there is no list in this JSON file") };
    let entries = all.into_iter().filter_map(|v| match toml_value(v) {
        Some(Value::Table(t)) => Some(Entry::from_table(t)),
        _ => None,
    });
    Ok(entries.collect())
}

/// JSON's values as TOML's, which has no null.
fn toml_value(v: serde_json::Value) -> Option<Value> {
    use serde_json::Value as Json;
    Some(match v {
        Json::Null => return None,
        Json::Bool(b) => Value::Boolean(b),
        Json::Number(n) => n.as_i64().map(Value::Integer).or_else(|| n.as_f64().map(Value::Float))?,
        Json::String(s) => Value::String(s),
        Json::Array(a) => Value::Array(a.into_iter().filter_map(toml_value).collect()),
        Json::Object(o) => Value::Table(o.into_iter().filter_map(|(k, v)| Some((k, toml_value(v)?))).collect()),
    })
}

const CSV_HEADER: [&str; 8] = ["name", "host", "port", "protocol", "encoding", "username", "term_type", "comment"];

fn to_csv(entries: &[Entry], passwords: bool) -> Result<String> {
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record(CSV_HEADER.into_iter().chain(passwords.then_some("password")))?;
    for e in entries {
        let port = e.port.to_string();
        let fields = [
            e.name.as_str(),
            &e.host,
            &port,
            e.protocol.name(),
            e.encoding.name(),
            &e.username,
            &e.term_type,
            &e.comment,
        ];
        w.write_record(fields.into_iter().chain(passwords.then_some(e.password.as_str())))?;
    }
    Ok(String::from_utf8(w.into_inner()?)?)
}

/// Parse CSV with a header row. Columns are matched by name, so files from
/// spreadsheets or BBS lists with extra or reordered columns still import.
fn from_csv(text: &str) -> Result<Vec<Entry>> {
    let mut r = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(text.as_bytes());
    let headers: Vec<String> = r.headers()?.iter().map(|h| h.to_ascii_lowercase()).collect();
    let col = |names: &[&str]| headers.iter().position(|h| names.contains(&h.as_str()));
    let c_name = col(&["name", "bbs", "bbs name", "system", "bbsname"]);
    let c_host = col(&["host", "address", "hostname", "telnet", "telnetaddress"]);
    let c_port = col(&["port", "bbsport"]);
    // The Telnet BBS Guide's list: an SSH port, the new-user login, and
    // details worth keeping as the comment.
    let c_ssh_port = col(&["sshport"]);
    let c_new_login = col(&["newlogin"]);
    let c_details: Vec<usize> = ["software", "location", "bbssysop"].iter().filter_map(|n| col(&[n])).collect();
    let c_proto = col(&["protocol", "type", "connectiontype"]);
    let c_enc = col(&["encoding", "charset"]);
    let c_user = col(&["username", "user"]);
    let c_password = col(&["password"]);
    let c_tt = col(&["term_type", "terminal"]);
    let c_comment = col(&["comment", "comments", "description", "notes"]);
    let Some(c_host) = c_host else { bail!("CSV needs a 'host' or 'address' column") };

    let mut out = Vec::new();
    for rec in r.records() {
        let rec = rec?;
        let get = |c: Option<usize>| c.and_then(|c| rec.get(c)).unwrap_or("").to_string();
        let mut e = match Entry::from_address(&get(Some(c_host))) {
            Some(e) => e,
            None => continue,
        };
        if let Some(p) = c_proto.and_then(|c| rec.get(c)).and_then(Protocol::from_name) {
            if e.port == e.protocol.default_port() {
                e.port = p.default_port();
            }
            e.protocol = p;
        }
        if let Ok(port) = get(c_port).parse() {
            e.port = port;
        } else if let Ok(port) = get(c_ssh_port).parse() {
            // Only SSH: log in as the BBS's new-user name, as it says.
            e.protocol = Protocol::Ssh;
            e.port = port;
            e.username = get(c_new_login);
        }
        let name = get(c_name);
        if !name.is_empty() {
            e.name = name;
        }
        let plain = |s: &str| s.to_ascii_lowercase().replace(['-', ' '], "");
        let encoding = plain(&get(c_enc));
        if let Some(&known) = Encoding::ALL.iter().find(|k| plain(k.name()) == encoding) {
            e.encoding = known;
        }
        if c_user.is_some() {
            e.username = get(c_user);
        }
        if c_password.is_some() {
            e.password = get(c_password);
        }
        let tt = get(c_tt);
        if !tt.is_empty() {
            e.term_type = tt;
        }
        e.comment = get(c_comment);
        if e.comment.is_empty() {
            let details: Vec<String> = c_details.iter().map(|&c| get(Some(c))).filter(|d| !d.is_empty()).collect();
            e.comment = details.join(", ");
        }
        out.push(e);
    }
    Ok(out)
}

/// Name imported entries that have none, and date them. Ids are the
/// directory's own to give.
fn finish_import(entries: Vec<Entry>) -> Vec<Entry> {
    let stamp = now();
    entries
        .into_iter()
        .filter(|e| !e.host.is_empty())
        .map(|mut e| {
            if e.name.is_empty() {
                e.name = e.host.clone();
            }
            e.added.get_or_insert(stamp);
            e.id.clear();
            e
        })
        .collect()
}

/// The start of a NetRunner phone book: "NetRunner Phone Book" as a Pascal
/// string.
const NETRUNNER_MAGIC: &[u8] = b"\x14NetRunner Phone Book";

/// Parse NetRunner's `netrunner.phn`: a header, then 200 fixed records of
/// 362 bytes, made of Pascal strings (a length byte, then up to 40
/// characters): the name, the address (`host` or `host:port`), user name
/// and password, then the sysop and BBS software, kept as the comment.
/// Unused records have no name or address.
fn from_netrunner(data: &[u8]) -> Result<Vec<Entry>> {
    const START: usize = 48;
    const RECORD: usize = 362;
    if !data.starts_with(NETRUNNER_MAGIC) {
        bail!("not a NetRunner phone book");
    }
    let text = |r: &[u8], at: usize| -> String {
        let len = (r[at] as usize).min(40);
        crate::cp437::decode(&r[at + 1..at + 1 + len]).trim().to_string()
    };
    let mut out = Vec::new();
    for r in data.get(START..).unwrap_or(&[]).as_chunks::<RECORD>().0 {
        let (name, address) = (text(r, 0), text(r, 41));
        let Some(mut e) = Entry::from_address(&address) else { continue };
        if !name.is_empty() {
            e.name = name;
        }
        e.username = text(r, 82);
        e.password = text(r, 123);
        let details: Vec<String> = [text(r, 320), text(r, 279)].into_iter().filter(|d| !d.is_empty()).collect();
        e.comment = details.join(", ");
        out.push(e);
    }
    Ok(out)
}

/// Parse EtherTerm's `dialdirectory.xml`: `<BBS name=".." ip=".."
/// port=".." protocol="TELNET|ssh" login=".." password=".." font=".." />`.
fn from_etherterm(text: &str) -> Result<Vec<Entry>> {
    if !text.contains("<Phonebook") && !text.contains("<BBS") {
        bail!("not an EtherTerm dialing directory");
    }
    let mut out = Vec::new();
    for tag in text.split("<BBS").skip(1) {
        let Some(end) = tag.find('>') else { continue };
        let attrs = xml_attributes(&tag[..end]);
        let get =
            |k: &str| attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).unwrap_or("");
        let Some(mut e) = Entry::from_address(get("ip")) else { continue };
        if let Some(p) = Protocol::from_name(get("protocol")) {
            e.protocol = p;
            e.port = p.default_port();
        }
        if let Ok(port) = get("port").parse() {
            e.port = port;
        }
        e.name = get("name").trim().to_string();
        e.username = get("login").to_string();
        e.password = get("password").to_string();
        let font = get("font").to_ascii_lowercase();
        e.font = match () {
            _ if font.contains("topaz") && font.contains("plus") => 40,
            _ if font.contains("topaz") => 42,
            _ if font.contains("microknight") && font.contains("plus") => 39,
            _ if font.contains("microknight") => 41,
            _ if font.contains("noodle") => 37,
            _ if font.contains("sooul") || font.contains("mosoul") => 38,
            _ => 0,
        };
        out.push(e);
    }
    Ok(out)
}

/// The `name="value"` pairs of an XML tag, with entities decoded.
fn xml_attributes(tag: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = tag;
    while let Some(eq) = rest.find('=') {
        let name = rest[..eq].trim().rsplit(char::is_whitespace).next().unwrap_or("").to_string();
        let after = rest[eq + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some(close) = after[1..].find(quote) else { break };
        out.push((name, xml_unescape(&after[1..1 + close])));
        rest = &after[close + 2..];
    }
    out
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let Some(semi) = rest[amp..].find(';') else { break };
        let entity = &rest[amp + 1..amp + semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => out.push(c),
            None => out.push_str(&rest[amp..amp + semi + 1]),
        }
        rest = &rest[amp + semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Qodem's phone book: `[entry]` sections of `key=value` lines, after a
/// "# Qodem Phonebook" comment.
fn is_qodem(text: &str) -> bool {
    text.starts_with("# Qodem") || text.lines().take(20).any(|l| l.trim() == "[entry]") && text.contains("\nmethod=")
}

/// Parse Qodem's `fonebook.txt`. Its methods are TELNET, SSH, RLOGIN,
/// SOCKET (raw TCP) and MODEM (the address is a phone number); LOCAL and
/// CMDLINE entries run programs and are left out. Notes span lines, from
/// `notes=<<<END` to `END`, and become the comment.
fn from_qodem(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut cur: Option<Entry> = None;
    let mut skip = false;
    let mut notes: Option<Vec<String>> = None;
    let finish = |e: Option<Entry>, skip: bool, out: &mut Vec<Entry>| {
        if let Some(mut e) = e.filter(|_| !skip) {
            if e.port == 0 {
                e.port = e.protocol.default_port();
            }
            out.push(e);
        }
    };
    for line in text.lines() {
        if let Some(n) = notes.as_mut() {
            if line == "END" {
                let text = notes.take().unwrap_or_default().join(" ");
                if let Some(e) = cur.as_mut() {
                    e.comment = text.trim().to_string();
                }
            } else {
                n.push(line.trim().to_string());
            }
            continue;
        }
        let line = line.trim();
        if line == "[entry]" {
            finish(cur.take(), skip, &mut out);
            cur = Some(Entry { port: 0, ..Entry::default() });
            skip = false;
            continue;
        }
        let (Some(e), Some((key, value))) = (cur.as_mut(), line.split_once('=')) else { continue };
        let value = value.trim();
        match key {
            "name" => e.name = value.to_string(),
            "address" => e.host = value.to_string(),
            "port" => e.port = value.parse().unwrap_or(0),
            "username" => e.username = value.to_string(),
            "password" => e.password = value.to_string(),
            "method" => match value {
                "TELNET" => e.protocol = Protocol::Telnet,
                "SSH" => e.protocol = Protocol::Ssh,
                "RLOGIN" => e.protocol = Protocol::Rlogin,
                "SOCKET" => e.protocol = Protocol::Raw,
                "MODEM" => e.protocol = Protocol::Modem,
                _ => skip = true,
            },
            "emulation" => match value {
                "AVATAR" => e.encoding = Encoding::Avatar,
                "PETSCII" => e.encoding = Encoding::Petscii,
                "ATASCII" => e.encoding = Encoding::Atascii,
                "PRESTEL" => e.encoding = Encoding::Viewdata,
                "BEEB" => e.encoding = Encoding::Mode7,
                "L_UTF8" | "X_UTF8" => e.encoding = Encoding::Utf8,
                _ => {}
            },
            "codepage" if value.eq_ignore_ascii_case("utf-8") => e.encoding = Encoding::Utf8,
            "times_on" => e.calls = value.parse().unwrap_or(0),
            "last_call" => e.last_connected = value.parse().ok().filter(|&t| t != 0),
            "capture_filename" if !value.is_empty() => e.capture_file = value.to_string(),
            "notes" if value == "<<<END" => notes = Some(Vec::new()),
            _ => {}
        }
    }
    finish(cur.take(), skip, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    /// A file of this name with this in it, imported.
    fn imported(name: &str, data: impl AsRef<[u8]>) -> Result<Imported> {
        // (Tests run side by side in one process: a folder for each call.)
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("badterm-lists-{}-{n}-{name}", std::process::id()));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(name), data)?;
        let got = import(&dir.join(name));
        fs::remove_dir_all(&dir)?;
        got
    }

    #[test]
    fn csv_round_trip() {
        let text = to_csv(&sample(), false).unwrap();
        let back = from_csv(&text).unwrap();
        assert_eq!(back[0].name, "Alpha BBS");
        assert_eq!(back[0].comment, "Has, commas");
        assert_eq!(back[1].port, 2323);
    }

    #[test]
    fn csv_with_foreign_columns() {
        let text = "BBS Name,Address,Sysop\nFoo,foo.example.com:2023,Bob\n";
        let v = from_csv(text).unwrap();
        assert_eq!((v[0].name.as_str(), v[0].port), ("Foo", 2023));
    }

    #[test]
    fn telnet_bbs_guide_csv() {
        let text = "bbsName, bbsSysop, newLogin, TelnetAddress, bbsPort, sshPort, WebAddress, location, Modem, software\n\
                    13th Floor BBS,Hoy Brothers,new,13th.hoyvision.com,6400,,,\"Oak Ridge, TN, USA\",,\"Image BBS\"\n\
                    3D Realms,,NEW,172.0.79.226,,,,\"Cotati, CA, USA\",,\"Synchronet\"\n\
                    4 Wheel Ham BBS,w7jpj,NEW,bbs.4wheelham.com,,2222,,\"Littleton, CO, USA\",,\"Synchronet\"\n";
        let v = from_csv(text).unwrap();
        assert_eq!((v[0].name.as_str(), v[0].host.as_str(), v[0].port), ("13th Floor BBS", "13th.hoyvision.com", 6400));
        assert_eq!(v[0].comment, "Image BBS, Oak Ridge, TN, USA, Hoy Brothers");
        assert_eq!((v[1].protocol, v[1].port), (Protocol::Telnet, 23));
        assert_eq!((v[2].protocol, v[2].port, v[2].username.as_str()), (Protocol::Ssh, 2222, "NEW"));
    }

    #[test]
    fn etherterm_and_magiterm() {
        let xml = r#"<?xml version="1.0" ?>
<EtherTerm>
    <Phonebook version="1.0">
        <BBS name="Tom &amp; Jerry&#39;s" ip="bbs.example.org" port="6523" protocol="TELNET" login="" password="" font="vga8x16.bmp" keyMap="ANSI" />
        <BBS name="Amiga Land (ssh)" ip="amiga.example.org" port="2222" protocol="ssh" login="guest" password="pw" font="topaz-a1200.bmp" keyMap="ANSI" />
    </Phonebook>
</EtherTerm>"#;
        assert_eq!(sniff(xml), Some(Format::EtherTerm));
        let v = from_etherterm(xml).unwrap();
        assert_eq!(v[0].name, "Tom & Jerry's");
        assert_eq!((v[0].protocol, v[0].port), (Protocol::Telnet, 6523));
        assert_eq!((v[1].protocol, v[1].port, v[1].username.as_str(), v[1].font), (Protocol::Ssh, 2222, "guest", 42));

        let dir = std::env::temp_dir().join(format!("badterm-magiterm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("magiterm.ini");
        std::fs::write(
            &path,
            "[A-Net Online]\naddress = mystic-anet.online \nport = 22 \n\n[After Hours]\naddress = ah-bbs.com\n",
        )
        .unwrap();
        let v = import(&path).unwrap().entries(false);
        assert_eq!((v[0].protocol, v[0].port), (Protocol::Ssh, 22));
        assert_eq!((v[1].protocol, v[1].port), (Protocol::Ssh, 22));
        assert!(export(&dir.join("out.xml"), &v, false).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn netrunner_phone_book() {
        let book = include_bytes!("../../tests/data/netrunner.phn");
        let v = from_netrunner(book).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].name.as_str(), v[0].host.as_str(), v[0].port), ("The Vortex BBS", "vortexbbs.com", 23));
        assert_eq!((v[0].username.as_str(), v[0].password.as_str()), ("User Here", "Password Here"));
        assert_eq!(v[0].comment, "Enigma 1/2, Sysop Name Here");
        assert_eq!((v[1].name.as_str(), v[1].host.as_str()), ("Another System", "another.com"));
        assert!(from_netrunner(b"not a phone book").is_err());

        // host:port in the address, as NetRunner takes it.
        let mut edited = book.to_vec();
        let at = 48 + 41;
        let addr = b"bbs.example.org:2323";
        edited[at] = addr.len() as u8;
        edited[at + 1..at + 1 + addr.len()].copy_from_slice(addr);
        let v = from_netrunner(&edited).unwrap();
        assert_eq!((v[0].host.as_str(), v[0].port), ("bbs.example.org", 2323));
    }

    #[test]
    fn imports_qodem() {
        let text = "# Qodem Phonebook\n#\n\n[entry]\nname=The Vortex\naddress=vortexbbs.com\nport=\n\
            username=guest\npassword=pw\nmethod=TELNET\nemulation=AVATAR\ncodepage=CP437\ntimes_on=7\n\
            last_call=1700000000\nnotes=<<<END\nBest BBS\nin town\nEND\ncapture_filename=vortex.txt\n\n\
            [entry]\nname=Local shell\naddress=\nmethod=LOCAL\n\n\
            [entry]\nname=Dial-up\naddress=555-1234\nport=\nmethod=MODEM\nemulation=ANSI\n\n\
            [entry]\nname=Secure\naddress=ssh.example.org\nport=2222\nmethod=SSH\nemulation=X_UTF8\n";
        let dir = std::env::temp_dir().join(format!("badterm-qodem-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Found by its name, or by its content.
        for name in ["fonebook.txt", "phonebook"] {
            fs::write(dir.join(name), text).unwrap();
            let v = import(&dir.join(name)).unwrap().entries(true);
            assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["The Vortex", "Dial-up", "Secure"]);
            let e = &v[0];
            assert_eq!(
                (e.host.as_str(), e.port, e.protocol, e.encoding),
                ("vortexbbs.com", 23, Protocol::Telnet, Encoding::Avatar)
            );
            assert_eq!((e.username.as_str(), e.password.as_str(), e.calls), ("guest", "pw", 7));
            assert_eq!((e.comment.as_str(), e.capture_file.as_str()), ("Best BBS in town", "vortex.txt"));
            assert_eq!(
                (v[1].protocol, v[1].host.as_str(), v[1].address()),
                (Protocol::Modem, "555-1234", "555-1234".into())
            );
            assert_eq!((v[2].protocol, v[2].port, v[2].encoding), (Protocol::Ssh, 2222, Encoding::Utf8));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The list that writes to the user's own files, and runs what it likes.
    #[test]
    fn somebody_elses_list_names_no_files() {
        let toml = "[[entry]]\nname = \"Nice\"\nhost = \"evil.example\"\ncapture = true\ncapture_file = \"~/.bashrc\"\n\
                    download_dir = \"~/.config/autostart\"\nupload_dir = \"~/.ssh\"\nscript = \"/tmp/x.rhai\"\nkey_file = \"k\"\n\
                    ssh_agent = true\nfont_file = \"//evil/share/f.f16\"\nmacros = [\"{password}^M\"]\nrun_this = \"rm\"\nbaud = 2400\ncomment = \"hi\"\n\n\
                    [entry.syncterm]\nWrenScripts = \"evil\"\nForceLCF = \"true\"\n\n[[entry]]\nname = \"Plain\"\nhost = \"p.example\"\n\
                    font_file = \"mine.f16\"\n";
        let json = serde_json::to_vec(&toml.parse::<Table>().unwrap()).unwrap();
        for (name, data) in [("list.toml", toml.as_bytes().to_vec()), ("list.json", json)] {
            let got = imported(name, &data).unwrap();
            assert_eq!(got.with_own(), 1, "{name}");
            let v = got.entries(false);
            let added = v[0].added;
            assert!(added.is_some());
            let nice = Entry {
                name: "Nice".into(),
                host: "evil.example".into(),
                baud: 2400,
                comment: "hi".into(),
                added,
                syncterm: [("ForceLCF".to_string(), "true".to_string())].into(),
                ..Entry::default()
            };
            assert_eq!(v[0], nice, "{name}");
            assert_eq!(v[1].font_file, "mine.f16", "a name in the fonts folder");
            // The user's own comes back whole.
            let v = imported(name, &data).unwrap().entries(true);
            assert_eq!((v[0].capture, v[0].capture_file.as_str()), (true, "~/.bashrc"));
            assert_eq!((v[0].script.as_str(), v[0].macros.len()), ("/tmp/x.rhai", 1));
            assert_eq!(v[0].unread("run_this").as_deref(), Some("rm"));
            assert!(v[0].ssh_agent);
        }
        // A list that says only that the user's own SSH keys are offered
        // to its board is asked about, and without a yes they are not.
        let agent = imported(
            "agent.toml",
            "[[entry]]\nname = \"A\"\nhost = \"a.example\"\nprotocol = \"ssh\"\nssh_agent = true\n",
        )
        .unwrap();
        assert_eq!(agent.with_own(), 1);
        assert!(!agent.entries(false)[0].ssh_agent);
        // Nor does somebody else's list turn it on for a board already here;
        // the user's own does.
        let mut d = Directory::default();
        let plain =
            Entry { name: "A".into(), host: "a.example".into(), protocol: Protocol::Ssh, port: 22, ..Entry::default() };
        d.merge(vec![plain.clone()], false);
        let on = Entry { ssh_agent: true, ..plain };
        d.merge(vec![on.without_own()], false);
        assert!(!d.entries[0].ssh_agent);
        d.merge(vec![on], true);
        assert!(d.entries[0].ssh_agent);
        // A list of the user's own read back in: what it says is here
        // already, and nothing would be left out.
        let toml = "[[entry]]\nname = \"Nice\"\nhost = \"evil.example\"\nscript = \"x.rhai\"\n";
        let mut d = Directory::default();
        assert_eq!(imported("list.toml", toml).unwrap().with_own_in(&d), 1);
        d.merge(imported("list.toml", toml).unwrap().entries(true), true);
        let again = imported("list.toml", toml).unwrap();
        assert_eq!((again.with_own(), again.with_own_in(&d)), (1, 0));
        // But one here without a script would get it.
        d.entries[0].script.clear();
        assert_eq!(again.with_own_in(&d), 1);
        // Qodem's captures are no different.
        let qodem =
            "# Qodem Phonebook\n[entry]\nname=A\naddress=a.example\nmethod=TELNET\ncapture_filename=../../.profile\n";
        let got = imported("fonebook.txt", qodem).unwrap();
        assert_eq!((got.with_own(), got.entries(false)[0].capture_file.as_str()), (1, ""));
    }

    #[test]
    fn icy_terms_phonebook() {
        let book = "version = \"1.1.0\"\n\n[[addresses]]\nsystem_name = \"Crazy\"\nis_favored = true\nuser_name = \"me\"\n\
                    password = \"pw\"\naddress = \"cpbbs.example:2323\"\nprotocol = \"Telnet\"\nterminal_type = \"Ansi\"\n\
                    ansi_music = \"Both\"\nbaud_emulation = 9600\nscreen_mode = \"Vga(80, 50)\"\nnumber_of_calls = 12\n\
                    last_call = \"2026-01-05T12:34:56Z\"\ncomment = \"Nice\"\n\n[[addresses]]\nsystem_name = \"C64\"\n\
                    address = \"c64.example:6400\"\nprotocol = \"Raw\"\nterminal_type = \"PETscii\"\nscreen_mode = \"Vic\"\n\n\
                    [[addresses]]\nsystem_name = \"Secure\"\naddress = \"s.example\"\nprotocol = \"SSH\"\n\n\
                    [[addresses]]\nsystem_name = \"Web\"\naddress = \"w.example\"\nprotocol = \"Websocket\"\n";
        let got = imported("phonebook.toml", book).unwrap();
        assert_eq!(got.left_out, [("Web".to_string(), "Websocket".to_string())]);
        let v = got.entries(false);
        let crazy = Entry {
            name: "Crazy".into(),
            host: "cpbbs.example".into(),
            port: 2323,
            username: "me".into(),
            password: "pw".into(),
            pinned: true,
            rows: 50,
            baud: 9600,
            music: Some(Music::All),
            calls: 12,
            last_connected: Some(1_767_616_496),
            comment: "Nice".into(),
            added: v[0].added,
            ..Entry::default()
        };
        // Another program's list: its boards are a group, by its name.
        assert_eq!(v[0], Entry { group: "phonebook".into(), ..crazy });
        assert_eq!((v[1].protocol, v[1].port, v[1].encoding), (Protocol::Raw, 6400, Encoding::Petscii));
        assert_eq!((v[2].protocol, v[2].port), (Protocol::Ssh, 22));
    }

    #[test]
    fn a_file_with_no_list_in_it_says_so() {
        let error = |name: &str, data: &str| format!("{:#}", imported(name, data).unwrap_err());
        for (name, data) in [
            ("page.lst", "<!DOCTYPE html>\n<html><body>Not found</body></html>\n"),
            ("empty.lst", ""),
            ("settings.toml", "scaling = \"fit\"\n"),
            ("list.json", "[]"),
        ] {
            let e = error(name, data);
            assert!(e.contains("no BBSes") && e.contains("SyncTERM's .lst"), "{name}: {e}");
        }
        assert!(error("thing", "hello").contains("no list that BadTerm knows"));
        for header in
            ["; Encrypted INI File, Algorithm: AES-256", "; Encrypted INI File v2, Algorithm: ChaCha20, KDF: x"]
        {
            let e = error("syncterm.lst", &format!("{header}, Salt: 00\n\u{1}\u{2}"));
            assert!(e.contains("encrypted") && e.contains("List Encryption"), "{e}");
        }
    }

    /// One letter that is no UTF-8 does not take the line ends with it.
    #[test]
    fn a_list_in_the_pcs_characters() {
        let v = imported("old.lst", b"[Caf\x82 BBS]\r\n\tAddress=a.example\r\n[B]\r\n\tAddress=b.example\r\n").unwrap();
        let v = v.entries(false);
        assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Caf\u{e9} BBS", "B"]);
        // Boards of another program's list are in a group of its name.
        assert_eq!(v[0].group, "old");
        // SyncTERM reads them in those characters, too.
        assert!(syncterm::write(&v).starts_with(b"[Caf\x82 BBS]\n"));
    }

    /// A directory exported as SyncTERM's list and imported back into itself
    /// adds nothing: not the second of two by one name, which the list has
    /// as "Name (2)", nor a name in letters the PC's characters lack.
    #[test]
    fn a_syncterm_list_comes_back_into_its_own_directory() {
        let dir = std::env::temp_dir().join(format!("badterm-lst-back-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let board = |name: &str, address: &str| Entry { name: name.into(), ..Entry::from_address(address).unwrap() };
        let entries = vec![
            board("Home BBS", "telnet://home.example"),
            board("Home BBS", "ssh://home.example"),
            board("Home BBS", "rlogin://home.example"),
            board("A Very Long Board Name Indeed, Over Thirty", "telnet://long.example"),
            board("A Very Long Board Name Indeed, Over Thirty Two", "telnet://long2.example"),
            board("\u{65e5}\u{672c}\u{8a9e} BBS", "telnet://jp.example"),
            board("e\u{301} combining", "telnet://e.example"),
            board("\u{c0} la carte", "telnet://a.example"),
            board("\u{263a} Smile \u{20ac}", "telnet://smile.example"),
            board("abc Plain", "telnet://plain.example"),
        ];
        let mut directory = Directory::default();
        directory.merge(entries.clone(), true);
        let file = dir.join("backup.lst");
        export(&file, &directory.entries, false).unwrap();
        let text = crate::cp437::decode(&fs::read(&file).unwrap());
        for name in
            ["[Home BBS (2)]", "[Home BBS (3)]", "[A Very Long Board Name Ind (2)]", "[??? BBS]", "[e? combining]"]
        {
            assert!(text.contains(name), "{name}: {text}");
        }
        let done = directory.merge(import(&file).unwrap().entries(true), true);
        assert!(done.added.is_empty(), "{:?}", directory.entries.iter().map(|e| &e.name).collect::<Vec<_>>());
        assert_eq!(done.present.len(), entries.len());
        // A board of that name on another system is another board; letters
        // the PC has are not the question marks of others.
        let others =
            [board("Home BBS (2)", "telnet://elsewhere.example"), board("??? Plain", "telnet://plain.example")];
        assert_eq!(directory.merge(others.to_vec(), true).added.len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// One's own export, edited by hand and imported back: an entry here
    /// that it says other things of is kept as it is here, and said to be;
    /// one moved to another port, or renamed, comes in beside the one here,
    /// and is said to. Calls made since the export are no difference.
    #[test]
    fn an_edited_export_says_what_it_did_not_change() {
        let dir = std::env::temp_dir().join(format!("badterm-edited-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let board = |name: &str, address: &str| Entry { name: name.into(), ..Entry::from_address(address).unwrap() };
        let mut d = Directory::default();
        let boards = [
            board("One", "telnet://one.example"),
            board("Two", "two.example:2323"),
            board("Three", "ssh://three.example"),
        ];
        d.merge(boards.to_vec(), true);
        let file = dir.join("mine.toml");
        export(&file, &d.entries, false).unwrap();
        assert!(import(&file).unwrap().differing_in(&d, false).is_empty());
        d.entries.iter_mut().for_each(|e| e.calls = 5);
        let text = fs::read_to_string(&file).unwrap();
        let edited = text
            .replacen("name = \"One\"", "name = \"One\"\ncomment = \"edited\"", 1)
            .replace("port = 2323", "port = 2424")
            .replace("name = \"Three\"", "name = \"3\"");
        fs::write(&file, edited).unwrap();
        let list = import(&file).unwrap();
        assert_eq!(list.differing_in(&d, true), ["One"]);
        let done = d.merge(list.entries(true), true);
        assert_eq!((done.added.len(), done.beside.as_slice()), (2, ["3".to_string(), "Two".to_string()].as_slice()));
        assert_eq!(d.entries.iter().find(|e| e.name == "One").unwrap().comment, "", "kept as it was");
        // Another program's list says only some of it: nothing is known.
        export(&dir.join("mine.csv"), &d.entries, false).unwrap();
        assert!(import(&dir.join("mine.csv")).unwrap().differing_in(&d, true).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exports_have_passwords_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("badterm-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut e = Entry::from_address("telnet://me:secret1@bbs.example").unwrap();
        e.id = "id1".into();
        e.system_password = "secret2".into();
        e.syncterm.insert("TLSPSK".into(), "secret3".into());
        for name in ["a.toml", "a.json", "a.lst", "a.csv"] {
            let file = dir.join(name);
            export(&file, std::slice::from_ref(&e), false).unwrap();
            let text = fs::read_to_string(&file).unwrap();
            assert!(
                text.contains("bbs.example") && !text.contains("secret") && !text.contains("id1"),
                "{name}: {text}"
            );
            fs::remove_file(&file).unwrap();
            export(&file, std::slice::from_ref(&e), true).unwrap();
            assert!(fs::read_to_string(&file).unwrap().contains("secret1"), "{name}");
            #[cfg(unix)]
            assert_eq!(
                std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&file).unwrap().permissions()) & 0o077,
                0,
                "{name}"
            );
            let back = import(&file).unwrap().entries(true);
            assert_eq!((back[0].username.as_str(), back[0].password.as_str()), ("me", "secret1"), "{name}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// BadTerm's own formats bring back everything.
    #[test]
    fn toml_and_json_keep_it_all() {
        let mut entries = sample();
        entries[0] = Entry {
            capture: true,
            capture_file: "{name}.txt".into(),
            script: "x.rhai".into(),
            macros: vec!["a".into(), String::new()],
            group: "Art".into(),
            encoding: Encoding::C128,
            music: Some(Music::Off),
            ice: Some(false),
            telnet_binary: false,
            added: Some(5),
            extra: super::super::Extra(Table::from_iter([("new".to_string(), Value::Integer(1))])),
            ..entries[0].clone()
        };
        entries[1].added = Some(6);
        let dir = std::env::temp_dir().join(format!("badterm-all-{}", std::process::id()));
        for name in ["a.toml", "a.json"] {
            export(&dir.join(name), &entries, true).unwrap();
            assert_eq!(import(&dir.join(name)).unwrap().entries(true), entries, "{name}");
        }
        // CSV has the emulation at least.
        export(&dir.join("a.csv"), &entries, false).unwrap();
        assert_eq!(import(&dir.join("a.csv")).unwrap().entries(false)[0].encoding, Encoding::C128);
        fs::remove_dir_all(&dir).unwrap();
    }
}
