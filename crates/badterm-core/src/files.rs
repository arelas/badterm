//! BadTerm's own files: written whole or not at all, closed to the other
//! users of the computer, and read for as much as can be read. A settings
//! file that a power cut has shortened, or one from a newer BadTerm, costs
//! what cannot be read in it and no more.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use toml::{Table, Value};

/// How long to wait for another BadTerm to have done with a file.
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// A write's temporary file this old was left by one that was cut off, lock
/// or no lock: a write takes moments.
const LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);

/// Whether Windows takes `name` for a device rather than a file: CON, NUL,
/// COM1 (or COM¹) and the rest, in any case, whatever its ending, and with
/// spaces before the dot too.
pub(crate) fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    let numbered = |of: &str| {
        stem.strip_prefix(of).is_some_and(|n| {
            let mut n = n.chars();
            matches!(n.next(), Some('0'..='9' | '¹' | '²' | '³')) && n.next().is_none()
        })
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT")
}

/// Write a file of the user's own (passwords, settings, pins): the whole of
/// it or, should anything go wrong, nothing. Only its owner can read it,
/// and folders made for it are only theirs as well.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write(path, bytes, true)
}

/// Write a file to share, as whole; who can read it is up to the system, or
/// to whoever changed that since.
pub fn write_shared(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write(path, bytes, false)
}

fn write(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    // A link (to a folder of dotfiles, say) stays one: the file it is to is
    // the one replaced.
    let path = &follow(path);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if private { make_private_dir(dir)? } else { fs::create_dir_all(dir)? }
    }
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_string_lossy();
    let no = COUNT.fetch_add(1, Ordering::Relaxed);
    let part = path.with_file_name(format!(".{name}.{}-{no}.tmp", std::process::id()));
    let _ = fs::remove_file(&part);
    let written = (|| {
        let mut file = create(&part, private)?;
        if !private && let Ok(old) = fs::metadata(path) {
            file.set_permissions(old.permissions())?;
        }
        file.write_all(bytes)?;
        // On the disk before it takes the old one's place, or a power cut
        // could leave an empty file there.
        file.sync_all()?;
        drop(file);
        replace(&part, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// Rename `from` over `to`. On Windows a virus scanner may be looking at
/// either for a moment.
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = if cfg!(windows) { 10 } else { 0 };
    loop {
        match fs::rename(from, to) {
            Err(e) if tries > 0 && e.kind() == io::ErrorKind::PermissionDenied => {
                tries -= 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

fn create(path: &Path, private: bool) -> io::Result<File> {
    let mut how = OpenOptions::new();
    how.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        how.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    how.open(path)
}

/// The file a link leads to, there or not; or the path itself.
fn follow(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    // (Links in a circle lead nowhere.)
    for _ in 0..40 {
        match fs::read_link(&at) {
            Ok(to) => at = at.parent().map_or(to.clone(), |dir| dir.join(&to)),
            Err(_) => return at,
        }
    }
    path.to_path_buf()
}

/// Make a folder, and those it is in, for its owner only. One that is
/// there already stays as it is.
pub fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut how = fs::DirBuilder::new();
    how.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut how, 0o700);
    how.create(dir)
}

/// Close a file that is there already to everybody but its owner. (Windows
/// keeps the user's folders to the user by itself.)
pub fn make_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o077 != 0);
        if open && let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            log::warn!("closing {} to other users: {e}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Held while one BadTerm reads a file, changes it and writes it, so that
/// another doing the same waits its turn.
pub struct Lock {
    _held: Option<File>,
}

impl Lock {
    /// Whether it is this BadTerm's turn indeed: not where there are no
    /// locks, or one was held too long.
    pub fn held(&self) -> bool {
        self._held.is_some()
    }
}

/// Clear away what writes of `path` (and of its `.bak`) left when they were
/// cut off (a crash, a power cut, a program killed): their temporary files,
/// `.dialer.toml.<pid>-<n>.tmp`, which nothing else removes. Those of a
/// write going on now are left: the file's turn (see [`lock`]) is taken
/// first, and where it cannot be had, only an old one goes.
pub fn clear_leftovers(path: &Path) {
    let path = &follow(path);
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mine = format!("{}-", std::process::id());
    let leftover = |file: &str| {
        let Some(part) = file.strip_prefix(&format!(".{name}.")).and_then(|f| f.strip_suffix(".tmp")) else {
            return false;
        };
        let part = part.strip_prefix("bak.").unwrap_or(part);
        let numbered = part
            .split_once('-')
            .is_some_and(|(pid, no)| [pid, no].iter().all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())));
        numbered && !part.starts_with(&mine)
    };
    let found: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| leftover(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    if found.is_empty() {
        return;
    }
    let turn = lock(path);
    for file in found {
        let age = fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if turn.held() || age.is_some_and(|a| a > LEFTOVER_AGE) {
            match fs::remove_file(&file) {
                Ok(()) => log::info!("cleared away {}, left by a write that was cut off", file.display()),
                Err(e) => log::info!("clearing away {}: {e}", file.display()),
            }
        }
    }
}

/// Wait for the turn to change `path`. Where there are no locks (some
/// network folders), or one is held for too long, it goes on without.
pub fn lock(path: &Path) -> Lock {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let beside = path.with_file_name(format!("{name}.lock"));
    let file = path.parent().map_or(Ok(()), make_private_dir).and_then(|()| {
        let mut how = OpenOptions::new();
        how.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
        how.open(&beside)
    });
    let Ok(file) = file else { return Lock { _held: None } };
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Lock { _held: Some(file) },
            Err(TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => {
                log::warn!("{}: going on without a lock: {e}", path.display());
                return Lock { _held: None };
            }
        }
    }
}

/// Keep what is in a file that could not be read under another name beside
/// it, before it is written over: `settings.toml.bad-2026-12-17-201530`.
pub fn set_aside(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let stem = format!("{name}.bad-");
    // The same one again (a run in which nothing was saved) is one too many.
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    for e in fs::read_dir(dir)?.flatten() {
        let mine = e.file_name().to_string_lossy().starts_with(&stem);
        if mine
            && e.metadata().is_ok_and(|m| m.len() == bytes.len() as u64)
            && fs::read(e.path()).is_ok_and(|b| b == bytes)
        {
            return Ok(e.path());
        }
    }
    let stamp = crate::dates::stamp(crate::dialer::now());
    let mut aside = path.with_file_name(format!("{stem}{stamp}"));
    for n in 2.. {
        if !aside.exists() {
            break;
        }
        aside = path.with_file_name(format!("{stem}{stamp}-{n}"));
    }
    write_private(&aside, bytes)?;
    Ok(aside)
}

/// What can be read of a TOML file, and whether that is all of it. One bad
/// line costs that line; one cut short costs the line it ends in (half a
/// value can look like a whole one).
pub fn read_toml(text: &str) -> (Table, bool) {
    let (table, why) = read_toml_why(text);
    if let Some(e) = &why {
        log::warn!("reading line by line: {e}");
    }
    (table, why.is_none())
}

/// The same, with why it is not all of it, for a caller that tells the user
/// itself (in words of its own, not the parser's).
pub fn read_toml_why(text: &str) -> (Table, Option<String>) {
    match text.parse::<Table>() {
        Ok(t) => (t, None),
        // (In toml_error's words: never the line itself, which can be a
        // password.)
        Err(e) => (salvage(text), Some(toml_error(&e, text))),
    }
}

/// What is wrong in a TOML file, and on which line, in a few words: never
/// the line itself, as the toml crate's own message quotes it (a damaged
/// line can be a password, and the log goes into reports).
pub fn toml_error(e: &toml::de::Error, text: &str) -> String {
    match e.span() {
        Some(at) => {
            let line = text.as_bytes()[..at.start.min(text.len())].iter().filter(|&&b| b == b'\n').count() + 1;
            format!("line {line}: {}", e.message())
        }
        None => e.message().to_string(),
    }
}

fn salvage(text: &str) -> Table {
    let mut root = Table::new();
    // The table the lines are in, as `[entry]`, and a value that goes on
    // over several lines.
    let (mut header, mut pending) = (String::new(), String::new());
    for line in text.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
        let trimmed = line.trim();
        if pending.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        pending.push_str(line);
        if let Some(t) = statement(&header, &pending) {
            graft(&mut root, t, false);
            pending.clear();
        } else if let Ok(t) = trimmed.parse::<Table>() {
            // What came before never ended; this line stands by itself.
            pending.clear();
            if trimmed.starts_with('[') {
                header = trimmed.replace("[[", "[").replace("]]", "]");
                graft(&mut root, t, true);
            } else if let Some(t) = statement(&header, line) {
                graft(&mut root, t, false);
            }
        } else if trimmed.starts_with('[') && trimmed.ends_with(']') && !pending.contains('=') {
            // A header that cannot be read: what is under it is nobody's.
            pending.clear();
            header = "!".into();
        }
    }
    root
}

/// A line (or a few) saying `key = value`, in the table `header` names.
fn statement(header: &str, lines: &str) -> Option<Table> {
    if lines.trim_start().starts_with('[') {
        return None;
    }
    format!("{header}\n{lines}").parse().ok()
}

/// Add what `from` has to `into`. The last of an array of tables is the one
/// that is being read; `start` starts another.
fn graft(into: &mut Table, from: Table, start: bool) {
    for (key, value) in from {
        match (into.get_mut(&key), value) {
            (Some(Value::Table(old)), Value::Table(new)) => graft(old, new, start),
            (Some(Value::Array(old)), Value::Table(new)) => {
                if let Some(Value::Table(last)) = old.last_mut() {
                    graft(last, new, start);
                }
            }
            (Some(Value::Array(old)), Value::Array(new)) if start => old.extend(new),
            (Some(_), _) => {}
            (None, value) => {
                into.insert(key, value);
            }
        }
    }
}

/// The part of `table` that a `T` can be read from, key by key: what a newer
/// version wrote, or a hand mistyped, is left out, and only that.
pub fn readable<T: DeserializeOwned>(table: &Table) -> Table {
    let reads = |t: &Table| T::deserialize(Value::Table(t.clone())).is_ok();
    if reads(table) { table.clone() } else { pick(table, &reads) }
}

fn pick(table: &Table, reads: &dyn Fn(&Table) -> bool) -> Table {
    let mut good = Table::new();
    for (key, value) in table {
        let alone = |v: Value| Table::from_iter([(key.clone(), v)]);
        if reads(&alone(value.clone())) {
            good.insert(key.clone(), value.clone());
        } else if let Value::Table(inner) = value {
            let part = Value::Table(pick(inner, &|t| reads(&alone(Value::Table(t.clone())))));
            if reads(&alone(part.clone())) {
                good.insert(key.clone(), part);
            }
        }
    }
    good
}

/// Put what changed from `before` to `now` into `file`, and leave the rest
/// of it alone: what another BadTerm wrote there in the meantime, and what
/// this one cannot read.
pub fn put_changes(file: &mut Table, before: &Table, now: &Table) {
    for (key, value) in now {
        match (before.get(key), value) {
            (Some(old), _) if old == value => {}
            (old, Value::Table(new)) => {
                let none = Table::new();
                let old = old.and_then(Value::as_table).unwrap_or(&none);
                if !file.get(key).is_some_and(Value::is_table) {
                    file.insert(key.clone(), Value::Table(Table::new()));
                }
                if let Some(Value::Table(at)) = file.get_mut(key) {
                    put_changes(at, old, new);
                }
            }
            _ => {
                file.insert(key.clone(), value.clone());
            }
        }
    }
    for key in before.keys().filter(|k| !now.contains_key(*k)) {
        file.remove(key);
    }
}

/// A table as TOML. Single values come before the tables in it, as TOML has
/// to have them.
pub fn toml_text(table: Table) -> Result<String, toml::ser::Error> {
    toml::to_string_pretty(&in_order(table))
}

/// A table with its single values first.
pub fn in_order(table: Table) -> Table {
    let is_table = |v: &Value| match v {
        Value::Table(_) => true,
        Value::Array(a) => !a.is_empty() && a.iter().all(Value::is_table),
        _ => false,
    };
    let within = |v| match v {
        Value::Table(t) => Value::Table(in_order(t)),
        Value::Array(a) => Value::Array(
            a.into_iter()
                .map(|v| match v {
                    Value::Table(t) => Value::Table(in_order(t)),
                    v => v,
                })
                .collect(),
        ),
        v => v,
    };
    let (tables, values): (Vec<_>, Vec<_>) = table.into_iter().partition(|(_, v)| is_table(v));
    values.into_iter().chain(tables).map(|(k, v)| (k, within(v))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("badterm-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// A write cut off (a program killed in the middle of a save) leaves its
    /// temporary file: the next start clears it away, and nothing else. Of
    /// a write that may be going on (its turn held by another), only an
    /// old one.
    #[test]
    fn what_a_write_cut_off_left_is_cleared() {
        let dir = scratch("leftovers");
        let path = dir.join("dialer.toml");
        fs::write(&path, "x").unwrap();
        let gone = std::process::id().wrapping_add(1);
        let left = [format!(".dialer.toml.{gone}-1.tmp"), format!(".dialer.toml.bak.{gone}-0.tmp")];
        let others = [
            ".dialer.toml.notes.tmp".to_string(),
            format!(".dialer.toml.{gone}-x.tmp"),
            format!(".settings.toml.{gone}-1.tmp"),
            format!(".dialer.toml.{}-7.tmp", std::process::id()),
            "dialer.toml.bak".into(),
        ];
        for f in left.iter().chain(&others) {
            fs::write(dir.join(f), "entries").unwrap();
        }
        clear_leftovers(&path);
        assert!(left.iter().all(|f| !dir.join(f).exists()), "cleared");
        assert!(others.iter().all(|f| dir.join(f).exists()), "kept");
        // Another holds the file's turn: a fresh one may be a write going
        // on; one an hour old is not.
        let (fresh, old) =
            (dir.join(format!(".dialer.toml.{gone}-2.tmp")), dir.join(format!(".dialer.toml.{gone}-3.tmp")));
        fs::write(&fresh, "entries").unwrap();
        fs::write(&old, "entries").unwrap();
        let hour_ago = std::time::SystemTime::now() - LEFTOVER_AGE - Duration::from_secs(60);
        File::options().write(true).open(&old).unwrap().set_modified(hour_ago).unwrap();
        let theirs = lock(&path);
        clear_leftovers(&path);
        drop(theirs);
        assert_eq!((fresh.exists(), old.exists()), (true, false));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn private_files_are_the_owners_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("private");
        let file = dir.join("new/folder/dialer.toml");
        write_private(&file, b"one").unwrap();
        assert_eq!((mode(&file), mode(file.parent().unwrap()), mode(&dir.join("new"))), (0o600, 0o700, 0o700));
        // One from before, open to all, is closed by the next save.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&file, b"two").unwrap();
        assert_eq!((mode(&file), fs::read(&file).unwrap().as_slice()), (0o600, b"two".as_slice()));
        // And as it is read.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        make_private(&file);
        assert_eq!(mode(&file), 0o600);
        // A shared one keeps what its owner chose.
        let shared = dir.join("theme.toml");
        fs::write(&shared, "x").unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o640)).unwrap();
        write_shared(&shared, b"y").unwrap();
        assert_eq!(mode(&shared), 0o640);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_link_stays_a_link() {
        let dir = scratch("link");
        fs::create_dir(dir.join("dotfiles")).unwrap();
        fs::write(dir.join("dotfiles/dialer.toml"), "old").unwrap();
        std::os::unix::fs::symlink("dotfiles/dialer.toml", dir.join("dialer.toml")).unwrap();
        write_private(&dir.join("dialer.toml"), b"new").unwrap();
        assert!(fs::symlink_metadata(dir.join("dialer.toml")).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(dir.join("dotfiles/dialer.toml")).unwrap(), "new");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// What cannot be written leaves the old file, and nothing of the new.
    #[test]
    fn a_write_that_fails_changes_nothing() {
        let dir = scratch("fails");
        // A folder is where the file should go.
        fs::create_dir_all(dir.join("file/inside")).unwrap();
        assert!(write_private(&dir.join("file"), b"x").is_err());
        let left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["file"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_lock_waits_its_turn() {
        let dir = scratch("lock");
        let path = dir.join("n");
        fs::write(&path, "0").unwrap();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..25 {
                        let _lock = lock(&path);
                        let n: u32 = fs::read_to_string(&path).unwrap().parse().unwrap();
                        // (A plain write: write_private's sync to the disk
                        // made a hundred turns outlast the lock's patience
                        // on a busy disk, and this is about the lock.)
                        fs::write(&path, (n + 1).to_string()).unwrap();
                    }
                });
            }
        });
        assert_eq!(fs::read_to_string(&path).unwrap(), "100");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_files_are_kept_once() {
        let dir = scratch("aside");
        let path = dir.join("settings.toml");
        let one = set_aside(&path, b"bad").unwrap();
        assert_eq!(set_aside(&path, b"bad").unwrap(), one);
        let two = set_aside(&path, b"worse").unwrap();
        assert_ne!(one, two);
        assert_eq!(
            (fs::read(one).unwrap().as_slice(), fs::read(two).unwrap().as_slice()),
            (&b"bad"[..], &b"worse"[..])
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_damaged_file_costs_the_damage_only() {
        let text = "a = 1\nb = \"two\"\nlist = [\n    \"x\",\n    \"y\",\n]\n\n[folder]\nc = 3\n\n[[entry]]\nname = \"A\"\n\
                    n = 12\n\n[entry.more]\nk = \"v\"\n\n[[entry]]\nname = \"B\"\nn = 34\n";
        let whole: Table = text.parse().unwrap();
        assert_eq!(read_toml(text), (whole.clone(), true));
        // Read line by line it says the same.
        assert_eq!(salvage(text), whole);
        // Cut anywhere, what is before the cut line is all there, and
        // nothing is there that was not.
        for cut in 0..text.len() {
            let (t, all) = read_toml(&text[..cut]);
            if all {
                continue;
            }
            let lines = text[..cut].matches('\n').count();
            assert_eq!(t.get("a").is_some(), lines >= 1, "{cut}");
            assert_eq!(t.get("b").is_some(), lines >= 2, "{cut}");
            assert_eq!(t.get("list").is_some(), lines >= 6, "{cut}");
            for (i, e) in t.get("entry").and_then(Value::as_array).into_iter().flatten().enumerate() {
                for (k, v) in e.as_table().unwrap() {
                    let want = &whole["entry"][i][k];
                    assert!(v == want || v.is_table(), "{cut}: {k} = {v}, not {want}");
                }
            }
        }
        // A bad line in the middle.
        let (t, all) = read_toml(&text.replace("b = \"two\"", "b = two\u{0}!").replace("n = 12", "n = = 12"));
        assert!(!all);
        assert_eq!((t.get("a"), t.get("b")), (Some(&Value::Integer(1)), None));
        assert_eq!(t["folder"], whole["folder"]);
        assert_eq!(t["entry"][0].get("n"), None);
        assert_eq!((&t["entry"][0]["more"], &t["entry"][1]), (&whole["entry"][0]["more"], &whole["entry"][1]));
    }

    std::thread_local! {
        static LOGGED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// What `f` logs, on this thread (the tests run side by side).
    fn logged<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
        struct Kept;
        impl log::Log for Kept {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, r: &log::Record) {
                LOGGED.with(|l| l.borrow_mut().push(r.args().to_string()));
            }
            fn flush(&self) {}
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            if log::set_logger(&Kept).is_ok() {
                log::set_max_level(log::LevelFilter::Warn);
            }
        });
        LOGGED.with(|l| l.borrow_mut().clear());
        let r = f();
        (r, LOGGED.with(|l| l.take()))
    }

    /// The log goes into a report for a public issue tracker: what a damaged
    /// file says, a password say, is never in it; where it is damaged is.
    #[test]
    fn a_damaged_file_is_logged_without_its_lines() {
        let cut = "version = 1\n\n[[entry]]\nname = \"A\"\npassword = \"hunt";
        let twice = "version = 1\n\n[[entry]]\nname = \"A\"\npassword = \"\"\npassword = \"hunter2\"\n";
        for (text, line) in [(cut, "line 5"), (twice, "line 6")] {
            let ((t, whole), lines) = logged(|| read_toml(text));
            assert!(!whole);
            assert_eq!(t["entry"][0]["name"].as_str(), Some("A"));
            assert!(lines.iter().any(|l| l.contains(line)), "{lines:?}");
            assert!(lines.iter().all(|l| !l.contains("hunt") && !l.contains("password")), "{lines:?}");
        }
    }

    #[test]
    fn changes_go_in_and_the_rest_stays() {
        let t = |s: &str| s.parse::<Table>().unwrap();
        let before = t("a = 1\nb = 2\ngone = true\n[f]\nx = \"1\"\ny = \"2\"");
        let now = t("a = 1\nb = 3\n[f]\nx = \"9\"\ny = \"2\"\n[g]\nz = 1");
        let mut file = t("a = 5\nb = 2\nnewer = \"what?\"\ngone = true\n[f]\nx = \"1\"\ny = \"7\"\nw = 4");
        put_changes(&mut file, &before, &now);
        assert_eq!(file, t("a = 5\nb = 3\nnewer = \"what?\"\n[f]\nx = \"9\"\ny = \"7\"\nw = 4\n[g]\nz = 1"));
        // Single values are written first, whatever order they came in.
        let text = toml_text(t("[f]\nx = 1\n[[e]]\ny = 2\n").into_iter().chain(t("a = 1")).collect()).unwrap();
        assert_eq!(t(&text), t("a = 1\n[f]\nx = 1\n[[e]]\ny = 2"), "{text}");
    }
}
