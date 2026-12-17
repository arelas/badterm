//! The directory's file, `dialer.toml`, which every BadTerm that is running
//! shares: each telnet link opens one more. None of them writes its own
//! copy over the others' changes. A save takes the file as it is by then
//! and puts in what was changed here since it was last read, entry by entry
//! and setting by setting; the entries are told apart by their ids.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use toml::{Table, Value};

use super::{Directory, Entry, Extra, id_of, new_id};
use crate::files;

/// What kind of file this is, for BadTerms to come. One that changes what
/// an older one must not touch would say 2.
pub const VERSION: i64 = 1;

/// The settings of an entry that BadTerm 0.4 has: what it writes. It writes
/// its whole directory, as it read it when it started, with no `version`:
/// the rest of an entry it leaves out, and an entry added since it started
/// is not in what it writes.
const OLD_KEYS: [&str; 32] = [
    "name",
    "host",
    "port",
    "protocol",
    "encoding",
    "username",
    "password",
    "auto_login",
    "term_type",
    "cols",
    "rows",
    "font",
    "font_file",
    "ice",
    "baud",
    "crt",
    "bell",
    "capture",
    "capture_file",
    "key_file",
    "download_dir",
    "upload_dir",
    "hide_status",
    "group",
    "script",
    "macros",
    "comment",
    "keychain",
    "pinned",
    "added",
    "last_connected",
    "calls",
];

/// The file, as it was last read or written here.
#[derive(Debug)]
pub struct DirectoryFile {
    path: PathBuf,
    /// Its text, and when that was written; None when there was none.
    text: Option<String>,
    written: Option<(SystemTime, u64)>,
    /// What it said: the directory in memory has changed where it differs.
    base: Directory,
    /// The file from before this run is in `dialer.toml.bak`.
    backed_up: bool,
    /// It says which version of the file it is, as BadTerm 1.0 and after
    /// write it.
    versioned: bool,
    /// What [`DirectoryFile::look`] found was written by a BadTerm from
    /// before versions, over one that had one.
    older: bool,
    /// It could be read, if it was there.
    readable: bool,
    damaged: bool,
    /// The last save could not be made: what the directory in memory has
    /// changed is not in the file yet.
    unsaved: bool,
    /// Keeping the backup has failed, and the log has said so.
    backup_failed: bool,
    /// Something to tell the user about it.
    problem: Option<String>,
}

pub(super) struct Contents {
    pub directory: Directory,
    text: String,
    /// The bytes, when not all of them could be read.
    damaged: Option<Vec<u8>>,
}

/// Read a directory file; None if it isn't there, or has nothing in it.
pub(super) fn read(path: &Path) -> Result<Option<Contents>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    // Letters that are not UTF-8 (a hand edit in an editor of a code page)
    // are read as U+FFFD: the file as it was is kept too.
    let utf8 = std::str::from_utf8(&bytes).is_ok();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if text.trim().is_empty() {
        return Ok(None);
    }
    // (What is damaged is told by whoever reads it: see DirectoryFile.)
    let (table, why) = files::read_toml_why(&text);
    if let Some(why) = &why {
        log::info!("{}: reading line by line: {why}", path.display());
    }
    let mut directory = Directory::from_table(table);
    give_ids(&mut directory, None);
    Ok(Some(Contents { directory, text, damaged: (why.is_some() || !utf8).then_some(bytes) }))
}

impl Directory {
    /// The directory a file's table is. What cannot be read of an entry is
    /// kept with it, so that one from a newer BadTerm is listed, and goes
    /// back as it came.
    pub fn from_table(mut table: Table) -> Directory {
        let entries = match table.remove("entry") {
            Some(Value::Array(all)) => all
                .into_iter()
                .filter_map(|v| match v {
                    Value::Table(t) => Some(Entry::from_table(t)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let good = files::readable::<Directory>(&table);
        let top: Directory = Value::Table(good.clone()).try_into().unwrap_or_default();
        let mut extra = top.extra;
        extra.0.extend(table.into_iter().filter(|(k, v)| good.get(k) != Some(v)));
        Directory { entries, extra, ..top }
    }

    /// All but the entries, as the file has it.
    fn top(&self) -> Table {
        let top = Directory { entries: Vec::new(), ..self.clone() };
        let mut table = Table::from_iter([("version".to_string(), Value::Integer(VERSION))]);
        table.extend(Table::try_from(&top).unwrap_or_default());
        table.remove("entry");
        table
    }

    /// The directory as the file's text.
    pub fn to_toml(&self) -> Result<String> {
        let mut table = self.top();
        table.insert("entry".into(), Value::Array(self.entries.iter().map(|e| Value::Table(e.to_table())).collect()));
        Ok(files::toml_text(table)?)
    }
}

/// Give the entries that have none an id, and those that share one (an
/// entry copied by hand, in the file) one each. `known`: the directory as
/// it was; a BadTerm from before ids has written the file since, and the
/// entries are still the ones they were.
fn give_ids(dir: &mut Directory, known: Option<&Directory>) {
    let mut used = HashSet::new();
    for e in &mut dir.entries {
        if !e.id.is_empty() && !used.insert(e.id.clone()) {
            e.id.clear();
        }
    }
    let alike: [fn(&Entry, &Entry) -> bool; 3] = [
        |a, b| a.system_id() == b.system_id() && a.username == b.username && a.name == b.name,
        |a, b| a.system_id() == b.system_id() && a.username == b.username,
        |a, b| a.system_id() == b.system_id() && a.name == b.name,
    ];
    for same in alike {
        for e in dir.entries.iter_mut().filter(|e| e.id.is_empty()) {
            let was = known.and_then(|k| k.entries.iter().find(|b| !used.contains(&b.id) && same(b, e)));
            if let Some(was) = was {
                e.id.clone_from(&was.id);
                used.insert(was.id.clone());
            }
        }
    }
    for e in dir.entries.iter_mut().filter(|e| e.id.is_empty()) {
        e.id = (0..).map(|n| id_of(e, n)).find(|id| !used.contains(id)).unwrap_or_default();
        used.insert(e.id.clone());
    }
}

/// What an older BadTerm (see [`OLD_KEYS`]) has said in `theirs`: what it
/// cannot have changed, as `base` has it. An entry missing from it is one
/// it never knew of, not one taken out: see [`merged`].
fn as_older_saw_it(base: &Directory, mut theirs: Directory) -> Directory {
    theirs.extra = base.extra.clone();
    for e in &mut theirs.entries {
        let Some(b) = base.position(&e.id) else { continue };
        let (was, mut table) = (base.entries[b].to_table(), e.to_table());
        table.retain(|k, _| OLD_KEYS.contains(&k));
        table.extend(was.into_iter().filter(|(k, _)| !OLD_KEYS.contains(&k.as_str())));
        *e = Entry::from_table(table);
    }
    theirs
}

/// `theirs`, the file as it is now, with what was changed from `base` to
/// `mine`. `older`: a BadTerm from before versions (0.4) wrote it, over one
/// that a newer one wrote; it has what that one could say, and no more.
fn merged(base: &Directory, mine: &Directory, theirs: Directory, older: bool) -> Directory {
    let theirs = if older { as_older_saw_it(base, theirs) } else { theirs };
    let by_id = |d: &Directory| d.entries.iter().enumerate().map(|(i, e)| (e.id.clone(), i)).collect::<HashMap<_, _>>();
    let (in_base, in_mine, in_theirs) = (by_id(base), by_id(mine), by_id(&theirs));
    let mut top = theirs.top();
    files::put_changes(&mut top, &base.top(), &mine.top());
    let mut out = Directory::from_table(top);
    out.defaults_offered.clone_from(&theirs.defaults_offered);
    for id in &mine.defaults_offered {
        if !out.defaults_offered.contains(id) {
            out.defaults_offered.push(id.clone());
        }
    }
    for e in theirs.entries {
        match (in_base.get(&e.id), in_mine.get(&e.id)) {
            // Removed here.
            (Some(_), None) => {}
            (Some(&b), Some(&m)) => out.entries.push(merged_entry(&base.entries[b], &mine.entries[m], e)),
            (None, _) => out.entries.push(e),
        }
    }
    for e in mine.entries.iter().filter(|e| !in_theirs.contains_key(&e.id)) {
        match in_base.get(&e.id) {
            // Removed there; but not if it has been worked on here, nor by
            // an older BadTerm, which may never have seen it.
            Some(&b) if !older && !edited(&base.entries[b], e) => {}
            _ => out.entries.push(e.clone()),
        }
    }
    out
}

fn merged_entry(base: &Entry, mine: &Entry, theirs: Entry) -> Entry {
    if *mine == *base {
        return theirs;
    }
    if theirs == *base {
        return mine.clone();
    }
    let mut table = theirs.to_table();
    files::put_changes(&mut table, &base.to_table(), &mine.to_table());
    let mut e = Entry::from_table(table);
    // Calls are counted, wherever they were made.
    e.calls = theirs.calls.saturating_add(mine.calls.saturating_sub(base.calls));
    e.last_connected = theirs.last_connected.max(mine.last_connected);
    e
}

/// Whether the user has changed the entry, beyond calling it.
fn edited(before: &Entry, now: &Entry) -> bool {
    let by_hand = |e: &Entry| Entry {
        calls: 0,
        last_connected: None,
        // (These go to the keychain by themselves.)
        password: String::new(),
        keychain: false,
        system_password: String::new(),
        system_keychain: false,
        ..e.clone()
    };
    by_hand(before) != by_hand(now)
}

impl DirectoryFile {
    /// Read the directory, for a program that will change it. Without a
    /// file it is empty.
    pub fn open(path: &Path) -> (DirectoryFile, Directory) {
        files::make_private(path);
        files::clear_leftovers(path);
        let mut file = DirectoryFile {
            path: path.to_path_buf(),
            text: None,
            written: written(path),
            base: Directory::default(),
            backed_up: false,
            versioned: false,
            older: false,
            readable: true,
            damaged: false,
            unsaved: false,
            backup_failed: false,
            problem: None,
        };
        match read(path) {
            Ok(None) => {}
            Ok(Some(c)) => {
                if let Some(bytes) = &c.damaged {
                    file.set_aside(bytes, c.directory.entries.len());
                }
                file.text = Some(c.text);
                file.versioned = c.directory.extra.0.contains_key("version");
                file.base = c.directory;
            }
            Err(e) => {
                file.readable = false;
                file.problem = Some(format!(
                    "Could not read the dialing directory: {e:#}. It is left as it is, and what you change is \
                     saved once it can be read."
                ));
            }
        }
        let directory = file.base.clone();
        (file, directory)
    }

    /// Whether the file could be read, or isn't there yet.
    pub fn readable(&self) -> bool {
        self.readable
    }

    /// Whether the file wants to be saved, whole again.
    pub fn damaged(&self) -> bool {
        self.damaged
    }

    /// What there is to tell the user about the file, once.
    pub fn problem(&mut self) -> Option<String> {
        self.problem.take()
    }

    fn set_aside(&mut self, bytes: &[u8], entries: usize) {
        self.damaged = true;
        let kept = match files::set_aside(&self.path, bytes) {
            Ok(to) => format!("The file as it was is kept as {}.", to.display()),
            Err(e) => format!("It could not be kept: {e}."),
        };
        self.problem = Some(match std::str::from_utf8(bytes) {
            Ok(_) => {
                format!("The dialing directory's file was damaged. {entries} of its entries could be read. {kept}")
            }
            Err(_) => format!(
                "The dialing directory's file has letters in it that are not UTF-8, which are read as unknown \
                 ones. {kept}"
            ),
        });
    }

    /// The file as it is now, if that is not as it was last read here. One
    /// that has gone, or that somebody has spoiled, has nothing to say.
    fn look(&mut self) -> Result<Option<Directory>> {
        let now = read(&self.path)?;
        self.readable = true;
        self.older = false;
        let Some(mut c) = now.filter(|c| self.text.as_ref() != Some(&c.text)) else { return Ok(None) };
        if let Some(bytes) = &c.damaged {
            self.set_aside(bytes, c.directory.entries.len());
            return Ok(None);
        }
        // Again: an entry without an id may be one that had one.
        c.directory = Directory::from_table(files::read_toml(&c.text).0);
        give_ids(&mut c.directory, Some(&self.base));
        let versioned = c.directory.extra.0.contains_key("version");
        self.older = self.versioned && !versioned;
        self.versioned = versioned;
        self.text = Some(c.text);
        Ok(Some(c.directory))
    }

    /// Save what was changed in `dir` since it was last read or saved, and
    /// take in what other BadTerms have changed in the file. What could not
    /// be saved is still changed in `dir`, and goes in with the next save.
    pub fn save(&mut self, dir: &mut Directory) -> Result<()> {
        let saved = self.save_now(dir);
        self.unsaved = saved.is_err();
        saved
    }

    /// Whether the last save could not be made (a full disk, a folder that
    /// cannot be written), so that changes are here and not in the file.
    pub fn unsaved(&self) -> bool {
        self.unsaved
    }

    fn save_now(&mut self, dir: &mut Directory) -> Result<()> {
        for e in &mut dir.entries {
            if e.id.is_empty() {
                e.id = new_id(e);
            }
            if let Some(b) = self.base.position(&e.id) {
                e.drop_chosen(&self.base.entries[b]);
            }
        }
        let _turn = files::lock(&self.path);
        let before = self.text.clone();
        let there = self.look()?;
        self.put(dir, there, before)
    }

    /// Write `dir` with what is `there` in the file now (None: as it was
    /// last read or written here), if that changes it. `before`: the file's
    /// text from before, for the backup.
    fn put(&mut self, dir: &mut Directory, there: Option<Directory>, before: Option<String>) -> Result<()> {
        let mut new = match &there {
            Some(theirs) => merged(&self.base, dir, theirs.clone(), self.older),
            None => dir.clone(),
        };
        new.sort();
        let mut old = there.unwrap_or_else(|| self.base.clone());
        old.sort();
        if new != old || !self.path.exists() || self.damaged {
            let text = new.to_toml()?;
            self.back_up(before);
            files::write_private(&self.path, text.as_bytes())
                .with_context(|| format!("writing {}", self.path.display()))?;
            // Until a save is made, the file is still the one from before
            // this run, and it is kept at the next try.
            self.backed_up = true;
            self.text = Some(text);
            self.versioned = true;
            self.damaged = false;
        }
        self.written = written(&self.path);
        self.base = new.clone();
        *dir = new;
        Ok(())
    }

    /// Take in what other BadTerms have changed in the file, if they have.
    /// True if there was something.
    pub fn refresh(&mut self, dir: &mut Directory) -> Result<bool> {
        let now = written(&self.path);
        if now == self.written {
            return Ok(false);
        }
        let _turn = files::lock(&self.path);
        let before = self.text.clone();
        let there = self.look()?;
        self.written = now;
        let Some(theirs) = there else { return Ok(false) };
        // What an older BadTerm left out goes back in the file at once, not
        // only once something is changed here.
        if self.older {
            let was = dir.clone();
            self.put(dir, Some(theirs), before)?;
            return Ok(*dir != was);
        }
        let mut new = merged(&self.base, dir, theirs.clone(), false);
        new.sort();
        self.base = theirs;
        let changed = new != *dir;
        *dir = new;
        Ok(changed)
    }

    /// Keep the directory from before this run's first change beside it.
    /// Until a save is made it is tried again at each (said in the log
    /// once).
    fn back_up(&mut self, before: Option<String>) {
        if self.backed_up {
            return;
        }
        let Some(text) = before else { return };
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let to = self.path.with_file_name(format!("{name}.bak"));
        if let Err(e) = files::write_private(&to, text.as_bytes())
            && !std::mem::replace(&mut self.backup_failed, true)
        {
            log::warn!("keeping {}: {e}", to.display());
        }
    }
}

/// When a file was last written, and how long it is.
fn written(path: &Path) -> Option<(SystemTime, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

impl Extra {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialer::{CrtMode, SortOrder};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("badterm-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("dialer.toml")
    }

    fn clear(path: &Path) {
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    fn bbs(name: &str) -> Entry {
        Entry { name: name.into(), host: format!("{}.example", name.to_lowercase()), ..Entry::default() }
    }

    fn names(d: &Directory) -> Vec<&str> {
        d.entries.iter().map(|e| e.name.as_str()).collect()
    }

    fn at<'a>(d: &'a mut Directory, name: &str) -> &'a mut Entry {
        d.entries.iter_mut().find(|e| e.name == name).unwrap()
    }

    /// A file as BadTerm 0.4 wrote it: no version, and no ids.
    const OLD: &str = "defaults_offered = [\"telnet://vortexbbs.com:23\"]\n\n[[entry]]\nname = \"One\"\nhost = \"one.example\"\n\
        port = 23\nprotocol = \"telnet\"\nencoding = \"cp437\"\nusername = \"me\"\npassword = \"pw\"\nterm_type = \"ANSI\"\n\
        comment = \"\"\ncalls = 5\nlast_connected = 1000\n\n[[entry]]\nname = \"Two\"\nhost = \"two.example\"\nport = 2323\n\
        calls = 1\n\n[[entry]]\nname = \"Three\"\nhost = \"three.example\"\n\n[[entry]]\nname = \"Three\"\nhost = \"three.example\"\n";

    #[test]
    fn two_windows_keep_each_others_changes() {
        let path = scratch("two");
        fs::write(&path, OLD).unwrap();
        // Both read the file from before entries had ids, and agree on them.
        let ((mut fa, mut a), (mut fb, mut b)) = (DirectoryFile::open(&path), DirectoryFile::open(&path));
        assert_eq!(a, b);
        let ids: HashSet<&String> = a.entries.iter().map(|e| &e.id).collect();
        assert_eq!(ids.len(), 4, "two alike are still two");

        // A adds a board and renames one; B, which has not seen that, makes
        // a call to the same one and removes another; A counts a call too.
        a.add(bbs("New"));
        at(&mut a, "One").name = "Uno".into();
        fa.save(&mut a).unwrap();
        at(&mut b, "One").calls += 1;
        at(&mut b, "One").last_connected = Some(3000);
        b.entries.retain(|e| e.name != "Two");
        b.sort = SortOrder::Calls;
        fb.save(&mut b).unwrap();
        at(&mut a, "Uno").calls += 1;
        at(&mut a, "Uno").last_connected = Some(2000);
        at(&mut a, "New").crt = Some(CrtMode::Green);
        fa.save(&mut a).unwrap();

        let (_, mut now) = DirectoryFile::open(&path);
        assert_eq!(names(&now), ["New", "Three", "Three", "Uno"]);
        assert_eq!(now.sort, SortOrder::Calls);
        assert_eq!(at(&mut now, "New").crt, Some(CrtMode::Green));
        let uno = at(&mut now, "Uno");
        assert_eq!((uno.calls, uno.last_connected, uno.password.as_str()), (7, Some(3000), "pw"));
        // A has it all by now; B, once it looks.
        assert_eq!(a.entries, now.entries);
        assert!(fb.refresh(&mut b).unwrap());
        assert_eq!(b.entries, now.entries);
        assert!(!fb.refresh(&mut b).unwrap());
        clear(&path);
    }

    #[test]
    fn two_windows_on_a_new_computer() {
        let path = scratch("new");
        let ((mut fa, mut a), (mut fb, mut b)) = (DirectoryFile::open(&path), DirectoryFile::open(&path));
        assert!(a.offer_defaults() && b.offer_defaults());
        fa.save(&mut a).unwrap();
        fb.save(&mut b).unwrap();
        assert_eq!(DirectoryFile::open(&path).1.entries.len(), 1);
        clear(&path);
    }

    #[test]
    fn what_is_edited_here_outlives_its_removal_there() {
        let path = scratch("edited");
        fs::write(&path, OLD).unwrap();
        let ((mut fa, mut a), (mut fb, mut b)) = (DirectoryFile::open(&path), DirectoryFile::open(&path));
        a.entries.retain(|e| e.name == "Three");
        fa.save(&mut a).unwrap();
        // A call alone does not bring it back; an edit does.
        at(&mut b, "One").calls += 1;
        at(&mut b, "One").password.clear();
        at(&mut b, "One").keychain = true;
        at(&mut b, "Two").comment = "mine".into();
        fb.save(&mut b).unwrap();
        assert_eq!(names(&b), ["Three", "Three", "Two"]);
        clear(&path);
    }

    /// Two versions of BadTerm, used in turns: the old one drops the ids.
    #[test]
    fn an_older_badterm_in_between() {
        let path = scratch("older");
        let (mut file, mut d) = DirectoryFile::open(&path);
        for n in ["One", "Two"] {
            d.add(bbs(n));
        }
        file.save(&mut d).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let without: String = text.split_inclusive('\n').filter(|l| !l.starts_with("id = ")).collect();
        fs::write(&path, without.replace("\"Two\"", "\"Zwei\"")).unwrap();
        at(&mut d, "One").calls = 1;
        file.save(&mut d).unwrap();
        assert_eq!(names(&d), ["One", "Zwei"]);
        assert_eq!(d.entries[0].calls, 1);
        clear(&path);
    }

    /// BadTerm 0.4 still open beside this one (the updater restarts only the
    /// window it was asked in): it writes its whole directory as it read it
    /// when it started, without what was added here since and without the
    /// settings it does not have. They are kept, and go back in the file.
    #[test]
    fn an_old_badterm_window_beside_this_one() {
        let path = scratch("old-window");
        fs::write(&path, OLD).unwrap();
        let (mut file, mut d) = DirectoryFile::open(&path);
        d.add(Entry { system_password: "sys".into(), ..bbs("Added") });
        (at(&mut d, "One").ssh_user, at(&mut d, "One").telnet_binary) = ("bbs".into(), false);
        file.save(&mut d).unwrap();
        let check = |d: &Directory, when: &str| {
            let find =
                |name: &str| d.entries.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name}: {when}"));
            assert_eq!(find("Added").system_password, "sys", "{when}");
            let one = find("One");
            assert_eq!((one.ssh_user.as_str(), one.telnet_binary, one.calls), ("bbs", false, 5), "{when}");
            // What 0.4 did is kept too.
            assert!(find("Two").pinned, "{when}");
            assert_eq!(d.entries.len(), 5, "{when}");
        };
        // 0.4 pins Two, and saves: as it read the file, with the pin.
        let by_04 = OLD.replace("port = 2323\n", "port = 2323\npinned = true\n");
        fs::write(&path, &by_04).unwrap();
        assert!(file.refresh(&mut d).unwrap());
        check(&d, "here");
        check(&DirectoryFile::open(&path).1, "in the file at once");
        // Again, seen as this one saves (its directory closed meanwhile).
        fs::write(&path, by_04.replace("calls = 5", "calls = 6")).unwrap();
        at(&mut d, "Three").comment = "mine".into();
        file.save(&mut d).unwrap();
        let now = DirectoryFile::open(&path).1;
        assert_eq!(now.entries.iter().find(|e| e.name == "One").unwrap().calls, 6);
        assert!(now.entries.iter().any(|e| e.comment == "mine"));
        assert_eq!(now.entries.iter().find(|e| e.name == "Added").unwrap().system_password, "sys");
        assert!(fs::read_to_string(&path).unwrap().starts_with("version = 1\n"));
        clear(&path);
    }

    /// An entry copied by hand, in the file, id and all.
    #[test]
    fn ids_are_one_each() {
        let entry = "[[entry]]\nid = \"x\"\nname = \"A\"\nhost = \"a\"\n";
        let path = scratch("ids");
        fs::write(&path, [entry, entry, entry].concat()).unwrap();
        let (_, a) = DirectoryFile::open(&path);
        let (_, b) = DirectoryFile::open(&path);
        assert_eq!(a, b);
        let ids: HashSet<&String> = a.entries.iter().map(|e| &e.id).collect();
        assert_eq!((ids.len(), a.entries[0].id.as_str()), (3, "x"));
        clear(&path);
    }

    /// A newer BadTerm's entry is changed here, and what only that one
    /// knows is there afterwards; also when both change the file.
    #[test]
    fn a_newer_badterm_beside_this_one() {
        let path = scratch("newer");
        let (mut file, mut d) = DirectoryFile::open(&path);
        d.add(bbs("One"));
        file.save(&mut d).unwrap();
        let newer = fs::read_to_string(&path).unwrap().replace("version = 1", "version = 2\nflavour = \"x\"")
            + "proxy = \"socks5://p\"\n\n[[entry]]\nid = \"w\"\nname = \"W\"\nhost = \"w.example\"\nprotocol = \"websocket\"\n";
        fs::write(&path, newer).unwrap();
        // This one's window has been open all along.
        at(&mut d, "One").calls = 3;
        file.save(&mut d).unwrap();
        at(&mut d, "W").comment = "what is it?".into();
        file.save(&mut d).unwrap();
        let now: Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!((now["version"].as_integer(), now["flavour"].as_str()), (Some(2), Some("x")));
        let one = &now["entry"][0];
        assert_eq!((one["proxy"].as_str(), one["calls"].as_integer()), (Some("socks5://p"), Some(3)));
        let w = &now["entry"][1];
        assert_eq!((w["protocol"].as_str(), w["comment"].as_str()), (Some("websocket"), Some("what is it?")));
        assert!(!path.with_file_name("dialer.toml.lock").is_dir());
        assert!(
            fs::read_dir(path.parent().unwrap()).unwrap().flatten().all(|e| !is_bad(&e.path())),
            "nothing set aside"
        );
        clear(&path);
    }

    fn is_bad(p: &Path) -> bool {
        p.to_string_lossy().contains(".bad-")
    }

    #[test]
    fn a_damaged_file_gives_what_it_has_and_is_kept() {
        let path = scratch("damaged");
        let cut = &OLD[..OLD.find("two.example").unwrap() + 5];
        fs::write(&path, cut).unwrap();
        let (mut file, mut d) = DirectoryFile::open(&path);
        assert_eq!(names(&d), ["One", "Two"]);
        assert_eq!((d.entries[0].calls, d.entries[0].password.as_str()), (5, "pw"));
        let said = file.problem().unwrap();
        assert!(file.damaged() && said.contains("2 of its entries") && said.contains(".bad-"), "{said}");
        file.save(&mut d).unwrap();
        assert!(!file.damaged());
        let bad = fs::read_dir(path.parent().unwrap()).unwrap().flatten().find(|e| is_bad(&e.path())).unwrap();
        assert_eq!(fs::read_to_string(bad.path()).unwrap(), cut);
        assert_eq!(names(&DirectoryFile::open(&path).1), ["One", "Two"]);
        // Spoiled while BadTerm runs: what is in memory is what there was.
        fs::write(&path, "<html>").unwrap();
        at(&mut d, "Two").calls = 9;
        file.save(&mut d).unwrap();
        assert_eq!(names(&DirectoryFile::open(&path).1), ["One", "Two"]);
        // And emptied, or removed.
        for gone in [true, false] {
            if gone {
                fs::remove_file(&path).unwrap()
            } else {
                fs::write(&path, "\n").unwrap()
            }
            at(&mut d, "Two").calls += 1;
            file.save(&mut d).unwrap();
            assert_eq!(names(&DirectoryFile::open(&path).1), ["One", "Two"]);
        }
        clear(&path);
    }

    /// Letters that are not UTF-8 (Latin-1, as an older editor saves a hand
    /// edit) are read as they can be, and the file as it was is kept.
    #[test]
    fn a_file_not_in_utf8_is_kept() {
        let path = scratch("latin1");
        let mut bytes = OLD.replace("\"Two\"", "\"Caf\u{1}\"").into_bytes();
        let at = bytes.iter().position(|&b| b == 1).unwrap();
        bytes[at] = 0xE9;
        fs::write(&path, &bytes).unwrap();
        let (mut file, mut d) = DirectoryFile::open(&path);
        assert_eq!(d.entries.len(), 4);
        assert!(d.entries.iter().any(|e| e.name == "Caf\u{FFFD}"));
        let said = file.problem().unwrap();
        assert!(file.damaged() && said.contains(".bad-"), "{said}");
        file.save(&mut d).unwrap();
        let bad = fs::read_dir(path.parent().unwrap()).unwrap().flatten().find(|e| is_bad(&e.path())).unwrap();
        assert_eq!(fs::read(bad.path()).unwrap(), bytes);
        clear(&path);
    }

    /// One that cannot be read stays as it is.
    #[test]
    fn an_unreadable_file_is_left_alone() {
        let path = scratch("unreadable");
        // (A folder is one even to the superuser.)
        fs::create_dir(&path).unwrap();
        let (mut file, mut d) = DirectoryFile::open(&path);
        assert!(!file.readable() && file.problem().unwrap().contains("left as it is"));
        d.add(bbs("Mine"));
        assert!(file.save(&mut d).is_err());
        assert!(path.is_dir());
        // Once it can be, both are there.
        fs::remove_dir(&path).unwrap();
        fs::write(&path, OLD).unwrap();
        file.save(&mut d).unwrap();
        assert_eq!(names(&d), ["Mine", "One", "Three", "Three", "Two"]);
        clear(&path);
    }

    /// A save the folder would not take (as a full disk): the change is
    /// held, said to be, and saved at the next try once it can be; and the
    /// file from before this run is kept then, though the first try failed.
    /// (Unix: a folder closed to writing; not as root, who writes anyway.)
    #[cfg(unix)]
    #[test]
    fn a_change_the_folder_would_not_take_is_held() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("closed");
        let folder = path.parent().unwrap().to_path_buf();
        let was = "version = 1\n\n[[entry]]\nname = \"One\"\nhost = \"one.example\"\n";
        fs::write(&path, was).unwrap();
        let (mut file, mut d) = DirectoryFile::open(&path);
        let open = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
        open(0o500);
        if fs::write(folder.join("probe"), "").is_ok() {
            open(0o700);
            return clear(&path);
        }
        d.add(bbs("Two"));
        assert!(file.save(&mut d).is_err());
        assert!(file.unsaved());
        assert_eq!(names(&d), ["One", "Two"], "held");
        open(0o700);
        file.save(&mut d).unwrap();
        assert!(!file.unsaved());
        assert_eq!(names(&Directory::load(&path).unwrap()), ["One", "Two"]);
        assert_eq!(fs::read_to_string(path.with_file_name("dialer.toml.bak")).unwrap(), was);
        clear(&path);
    }

    /// A save cut off (the program killed) left its temporary file: the
    /// next start clears it away.
    #[test]
    fn a_start_clears_what_a_save_cut_off_left() {
        let path = scratch("leftover");
        fs::write(&path, OLD).unwrap();
        let left = path.with_file_name(format!(".dialer.toml.{}-1.tmp", std::process::id().wrapping_add(1)));
        fs::write(&left, OLD).unwrap();
        let (_, d) = DirectoryFile::open(&path);
        assert!(!left.exists());
        assert_eq!(d, DirectoryFile::open(&path).1, "the file itself is as it was");
        clear(&path);
    }

    #[test]
    fn the_file_is_private_and_has_a_backup() {
        let path = scratch("backup");
        fs::write(&path, OLD).unwrap();
        #[cfg(unix)]
        let mode = |p: &Path| std::os::unix::fs::PermissionsExt::mode(&fs::metadata(p).unwrap().permissions()) & 0o777;
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let (mut file, mut d) = DirectoryFile::open(&path);
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600, "as it is read");
        d.entries.clear();
        file.save(&mut d).unwrap();
        d.add(bbs("One"));
        file.save(&mut d).unwrap();
        let bak = path.with_file_name("dialer.toml.bak");
        assert_eq!(fs::read_to_string(&bak).unwrap(), OLD, "as it was before this run");
        #[cfg(unix)]
        assert_eq!((mode(&path), mode(&bak)), (0o600, 0o600));
        // Nothing changed is nothing written.
        let before = written(&path);
        file.save(&mut d).unwrap();
        assert_eq!(written(&path), before);
        clear(&path);
    }
}
