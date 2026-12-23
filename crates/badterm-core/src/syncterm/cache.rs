//! What a BBS keeps on this machine (SyncTERM's cache), on a thread of its
//! own. The thread that takes in what the BBS sends draws the window too,
//! and one small file can cost a disk longer than a frame: so that thread
//! only asks ([`Keeper`]), in the order the BBS says things, and all that
//! touches the BBS's folder, or works a sound out, is done here ([`Cache`]).
//!
//! A file that comes is in memory at once, and goes to the disk when nothing
//! is being asked: a sound played right after it came waits for no disk. It
//! is written beside its place and renamed, so there is never half a file
//! under a name; a crash loses what was not written yet, and no more.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicUsize,
    Ordering::{AcqRel, Relaxed},
};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::decode_b64;
use crate::audio::{self, Sound};

/// Where `C;Append` keeps the pieces of a file too large for memory, and
/// where a file is written before it gets its name: a folder in the BBS's
/// cache that the BBS can neither list nor name (a cache name never starts
/// with a dot).
const STAGING: &str = ".staging";
/// What is left there (by a crash, or a large file's call that ended before
/// its last piece) is swept after this long.
const STAGING_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// How much may have come that is not on the disk yet. Past it the disk goes
/// first, before anything more is done.
const UNWRITTEN: usize = 16 << 20;
/// How much may have been handed over that this thread has not got to (a disk
/// that stands still). Past it what comes is dropped, as on a full disk: it
/// is not in the BBS's next `C;L`, and is sent again.
const WAITING: usize = 64 << 20;
/// The least that anything counts for in what waits, however short: it takes
/// some memory to be kept at all.
pub(super) const LEAST: usize = 1 << 10;
/// How often what is noted of the files goes to disk, at most (and when the
/// call ends).
const SAVE_EVERY: Duration = Duration::from_secs(10);

/// How long a call waits for the one before it, to the same BBS, to have its
/// last files on the disk.
const LAST_CALL: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

type Job = Box<dyn FnOnce(&mut Cache) + Send>;
/// Tells the window that something has an answer: once, until it has looked
/// ([`Keeper::looked`]), and it then finds all there is. (On Windows each
/// time is a message in the window's queue, which holds only so many.)
pub(super) struct Bell {
    ring: Mutex<Box<dyn Fn() + Send>>,
    rung: AtomicBool,
}

impl Bell {
    pub fn new(ring: impl Fn() + Send + 'static) -> Arc<Bell> {
        Arc::new(Bell { ring: Mutex::new(Box::new(ring)), rung: AtomicBool::new(false) })
    }

    pub fn ring(&self) {
        if !self.rung.swap(true, AcqRel) {
            self.ring.lock().unwrap_or_else(|e| e.into_inner())();
        }
    }
}

/// A call that is over, and is still writing its last files.
struct Ended {
    dir: Option<PathBuf>,
    thread: JoinHandle<()>,
    /// It was waited for once, for as long as a call waits: its disk may
    /// stand still for ever, and no call to its BBS waits for it again.
    late: bool,
}

static ENDING: Mutex<Vec<Ended>> = Mutex::new(Vec::new());

/// Wait until no call that is over (with the folder `dir`, or with any) still
/// writes, but no longer than `most`, nor once `over`.
pub(super) fn wait_for_ended(dir: Option<&Path>, most: Duration, over: &AtomicBool) {
    let until = Instant::now() + most;
    while !over.load(Relaxed) {
        {
            let mut ending = ENDING.lock().unwrap_or_else(|e| e.into_inner());
            ending.retain(|e| !e.thread.is_finished());
            let of_it = |e: &Ended| dir.is_none() || e.dir.as_deref() == dir && !e.late;
            if !ending.iter().any(of_it) {
                return;
            }
            if Instant::now() >= until {
                ending.iter_mut().filter(|e| dir.is_some() && of_it(e)).for_each(|e| e.late = true);
                return log::warn!("cache: still writing the last call's files");
            }
        }
        // (The web has no thread to wait for, nor a way to sleep.)
        #[cfg(not(target_family = "wasm"))]
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A call's way to its [`Cache`]: what is asked is done in the order it was
/// asked in, and never here. When it is dropped (the call is over) the thread
/// writes what is left and ends.
pub(super) struct Keeper {
    jobs: Option<Sender<(usize, Job)>>,
    thread: Option<JoinHandle<()>>,
    /// Where no thread can be had (the web), the cache itself, asked here.
    here: Option<Cache>,
    dir: Option<PathBuf>,
    max: u64,
    wake: Option<Arc<Bell>>,
    /// The bytes handed over and not taken up yet.
    waiting: Arc<AtomicUsize>,
    /// It was too much: said once in the log, until much of it is done.
    full: bool,
    over: Arc<AtomicBool>,
}

impl Keeper {
    /// Start on the cache `dir` (none: nothing is kept, and sounds are still
    /// worked out), which may hold `max` bytes: what it holds is read now,
    /// before the BBS asks. `wake` is called when something has an answer.
    /// Its thread, started; none if it is to be done `at_once`, where it is asked.
    pub fn start(dir: Option<PathBuf>, max: u64, wake: Option<Arc<Bell>>, at_once: bool) -> Keeper {
        if at_once {
            return Keeper::here(dir, max);
        }
        let (jobs, asked) = channel();
        let (waiting, over) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (d, k, w, o) = (dir.clone(), wake.clone(), waiting.clone(), over.clone());
        let thread = std::thread::Builder::new()
            .name("cache".into())
            .spawn(move || Cache::new(d, max, k, o).run(&asked, &w))
            .map_err(|e| log::debug!("cache: no thread of its own: {e}"))
            .ok();
        match thread {
            Some(_) => Keeper { jobs: Some(jobs), thread, here: None, dir, max, wake, waiting, full: false, over },
            None => Keeper::here(dir, max),
        }
    }

    /// The same without a thread: asked, it does it at once.
    pub fn here(dir: Option<PathBuf>, max: u64) -> Keeper {
        let over = Arc::new(AtomicBool::new(false));
        let here = Some(Cache::new(dir.clone(), max, None, over.clone()));
        Keeper { jobs: None, thread: None, here, dir, max, wake: None, waiting: Default::default(), full: false, over }
    }

    /// Should its thread have ended with the call still on, which nothing it
    /// is asked makes it do, start another: the call is not without its cache
    /// for that.
    pub fn go_on(&mut self) {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            log::warn!("cache: its thread ended: starting another");
            *self = Keeper::start(self.dir.clone(), self.max, self.wake.clone(), false);
        }
    }

    /// How the window is told: for what is done on other threads.
    pub fn bell(&self) -> Option<Arc<Bell>> {
        self.wake.clone()
    }

    /// The window looks for answers now: of those that come from here on it is
    /// told again.
    pub fn looked(&self) {
        if let Some(wake) = &self.wake {
            wake.rung.swap(false, AcqRel);
        }
    }

    /// Have `what` done, in its turn. `bytes`: what it carries, which counts
    /// against [`WAITING`].
    pub fn tell(&mut self, bytes: usize, what: impl FnOnce(&mut Cache) + Send + 'static) {
        if let Some(cache) = &mut self.here {
            what(cache);
            while cache.write_next() {}
            return cache.save_in_time();
        }
        let bytes = bytes.max(LEAST);
        let waiting = self.waiting.fetch_add(bytes, Relaxed) + bytes;
        if waiting > WAITING {
            self.waiting.fetch_sub(bytes, Relaxed);
            if !std::mem::replace(&mut self.full, true) {
                log::warn!("cache: the disk does not keep up: what the BBS sends and asks is dropped for now");
            }
            return;
        }
        self.full &= waiting > WAITING / 2;
        if let Some(jobs) = &self.jobs {
            // (Fails only if the thread is gone: then nothing is kept.)
            let _ = jobs.send((bytes, Box::new(what)));
        }
    }

    /// Ask: what `what` finds comes when it is there; nothing ever does
    /// (the channel closes) when it could not be done.
    pub fn ask<T: Send + 'static>(
        &mut self,
        bytes: usize,
        what: impl FnOnce(&mut Cache) -> T + Send + 'static,
    ) -> Receiver<T> {
        let (tx, answer) = channel();
        self.tell(bytes, move |cache| {
            // Nobody waits for the answers of a call that is over.
            if !cache.over.load(Relaxed) {
                let _ = tx.send(what(cache));
                if let Some(wake) = &cache.wake {
                    wake.ring();
                }
            }
        });
        answer
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.over.store(true, Relaxed);
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let ended = Ended { dir: self.dir.take(), thread, late: false };
            ENDING.lock().unwrap_or_else(|e| e.into_inner()).push(ended);
        }
    }
}

/// Where in the cache a name the BBS gave is: `door/sfx/3`, folders and
/// all, as Synchronet's doors name their sounds and SyncTERM keeps them.
/// Every part is a plain name that goes nowhere else: none empty, none
/// starting with a dot (`..`, and BadTerm's own `.staging` and records),
/// none of Windows's device names, and not BadTerm's own `RIP` folder,
/// which holds what a caller typed.
pub(crate) fn safe_path(name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.split('/').collect();
    let plain = |p: &str| {
        !p.is_empty()
            && !p.starts_with('.')
            && !p.ends_with(['.', ' '])
            && !crate::files::is_device(p)
            && !p.chars().any(|c| matches!(c, '\\' | ':' | '\0') || c.is_control())
    };
    let ok = name.len() <= 255
        && parts.len() <= 8
        && parts.iter().all(|p| plain(p))
        && !parts[0].eq_ignore_ascii_case("RIP");
    ok.then(|| parts.iter().collect())
}

/// Whether `rel` (in the cache `dir`) can be written without going
/// somewhere else: no part of it that is there already is a link.
fn stays_in(dir: &Path, rel: &Path) -> bool {
    let mut at = dir.to_path_buf();
    rel.components().all(|c| {
        at.push(c);
        std::fs::symlink_metadata(&at).map_or(true, |m| !m.file_type().is_symlink())
    })
}

/// The BBS's files in the cache `dir`, with their names as the BBS gave them
/// (`door/sfx/3`), in its folders too. Not BadTerm's own: `RIP`, and
/// anything starting with a dot (`.staging`, the records).
fn cached_files(dir: &Path) -> Vec<(String, PathBuf, std::fs::Metadata)> {
    fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, PathBuf, std::fs::Metadata)>) {
        let Ok(d) = std::fs::read_dir(dir) else { return };
        for e in d.filter_map(|e| e.ok()) {
            let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
            let own = name.starts_with('.') || (depth == 0 && name.eq_ignore_ascii_case("RIP"));
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else { continue };
            if own || meta.file_type().is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if meta.is_dir() && depth < 8 {
                walk(&e.path(), &rel, depth + 1, out);
            } else if meta.is_file() {
                out.push((rel, e.path(), meta));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", 0, &mut out);
    out
}

/// The bytes the BBS's files in the cache `dir` take, but `replacing`, a
/// file about to be written over.
#[cfg(test)]
fn used(dir: &Path, replacing: &Path) -> u64 {
    cached_files(dir).iter().filter(|(_, p, _)| p != replacing).map(|(_, _, m)| m.len()).sum()
}

/// Staged files (`C;Append`) older than STAGING_AGE: pieces of a file
/// whose call ended before its last one.
fn sweep(staging: &Path) {
    let Ok(d) = std::fs::read_dir(staging) else { return };
    for e in d.filter_map(|e| e.ok()) {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STAGING_AGE);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// glob(3): `*` and `?` (neither crossing a `/`), and `[...]` with ranges
/// and `!` or `^`. It goes back only to the last `*`, so no pattern takes
/// long whatever the BBS sends.
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    /// Whether the class at the start of `p` (after its `[`) takes `c`, and
    /// how long the class is; None if it is not closed.
    fn class(p: &[u8], c: u8) -> Option<(bool, usize)> {
        let not = matches!(p.first(), Some(b'!' | b'^'));
        let mut i = usize::from(not);
        let mut hit = false;
        let mut first = true;
        while i < p.len() && (first || p[i] != b']') {
            first = false;
            if i + 2 < p.len() && p[i + 1] == b'-' && p[i + 2] != b']' {
                hit |= (p[i]..=p[i + 2]).contains(&c);
                i += 3;
            } else {
                hit |= p[i] == c;
                i += 1;
            }
        }
        (i < p.len()).then_some((hit != not && c != b'/', i + 1))
    }
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        let c = name[n];
        let step = match pattern.get(p) {
            Some(b'*') => {
                star = Some((p + 1, n));
                p += 1;
                continue;
            }
            Some(b'?') if c != b'/' => Some(1),
            Some(b'[') => match class(&pattern[p + 1..], c) {
                Some((true, len)) => Some(1 + len),
                Some((false, _)) => None,
                None => (c == b'[').then_some(1),
            },
            Some(&q) if q == c => Some(1),
            _ => None,
        };
        match (step, star) {
            (Some(len), _) => {
                p += len;
                n += 1;
            }
            // Back to the last star, which takes one more, if not a `/`.
            (None, Some((sp, sn))) if name[sn] != b'/' => {
                star = Some((sp, sn + 1));
                (p, n) = (sp, sn + 1);
            }
            _ => return false,
        }
    }
    pattern[p..].iter().all(|&q| q == b'*')
}

/// What this BBS's cache keeps of its own: when each file was last used,
/// and each file's MD5 sum with the size and time it was taken at, so `C;L`
/// need not read every file each time. In files the BBS cannot name.
#[derive(Default)]
struct Records {
    /// Name -> seconds since 1970.
    used: HashMap<String, u64>,
    /// Name -> (size, modified in nanoseconds, MD5 in hex).
    sums: HashMap<String, (u64, u128, String)>,
}

const USED: &str = ".used";
const SUMS: &str = ".sums";

impl Records {
    fn is_empty(&self) -> bool {
        self.used.is_empty() && self.sums.is_empty()
    }

    fn load(dir: &Path) -> Records {
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
        let used = read(USED)
            .lines()
            .filter_map(|l| {
                let (name, at) = l.rsplit_once('\t')?;
                Some((name.to_string(), at.parse().ok()?))
            })
            .collect();
        let sums = read(SUMS)
            .lines()
            .filter_map(|l| {
                let mut f = l.rsplitn(4, '\t');
                let (sum, time, size, name) = (f.next()?, f.next()?, f.next()?, f.next()?);
                Some((name.to_string(), (size.parse().ok()?, time.parse().ok()?, sum.to_string())))
            })
            .collect();
        Records { used, sums }
    }

    fn save(&self, dir: &Path, naming: &mut Naming) {
        let mut used: Vec<String> = self.used.iter().map(|(n, t)| format!("{n}\t{t}\n")).collect();
        let mut sums: Vec<String> = self.sums.iter().map(|(n, (s, t, m))| format!("{n}\t{s}\t{t}\t{m}\n")).collect();
        used.sort();
        sums.sort();
        for (file, lines) in [(USED, used), (SUMS, sums)] {
            let part = dir.join(format!("{file}.new"));
            if std::fs::write(&part, lines.concat()).and_then(|_| naming.rename(&part, &dir.join(file))).is_err() {
                let _ = std::fs::remove_file(&part);
            }
        }
    }
}

/// One change of a cache's records at a time: they are read, changed and
/// written whole.
static RECORDS: Mutex<()> = Mutex::new(());

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A file's size and modification time, which a cached sum must match.
fn stamp(meta: &std::fs::Metadata) -> (u64, u128) {
    let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    (meta.len(), time.map_or(0, |d| d.as_nanos()))
}

/// Giving files their names.
#[derive(Default)]
struct Naming {
    /// Trying again was no help the last time: this is no moment's hold, and
    /// each file that comes would wait as long for nothing.
    hopeless: bool,
}

impl Naming {
    fn rename(&mut self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.again(cfg!(windows), || std::fs::rename(from, to))
    }

    /// Do `what`, and (`try_again`: on Windows) again for a third of a second
    /// if a file is held by another program: one that looks for viruses opens
    /// each new file, and lets nobody rename it until it has looked.
    fn again(&mut self, try_again: bool, mut what: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
        // ("Access is denied", and the same said of a file in use.)
        let held = |e: &std::io::Error| {
            e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33))
        };
        let mut wait = Duration::from_millis(10);
        loop {
            match what() {
                Err(e) if try_again && !self.hopeless && held(&e) => {
                    if wait > Duration::from_millis(160) {
                        self.hopeless = true;
                        return Err(e);
                    }
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                done => {
                    self.hopeless &= done.is_err();
                    return done;
                }
            }
        }
    }
}

/// A file coming in pieces (`C;Append`): its first `staged` bytes are in
/// [`STAGING`] (none, unless it is large), the rest here.
#[derive(Default)]
struct Part {
    staged: u64,
    data: Vec<u8>,
}

impl Part {
    fn len(&self) -> u64 {
        self.staged + self.data.len() as u64
    }
}

/// A BBS's files: the folder, what it holds (read from the disk when the call
/// begins and at each `C;L`, and kept count of in between: another BadTerm on
/// the same BBS may add or drop files meanwhile), and what is on its way
/// there.
pub(super) struct Cache {
    dir: Option<PathBuf>,
    /// The most it may hold, in bytes.
    max: u64,
    wake: Option<Arc<Bell>>,
    /// The call is over: only what it sent matters now.
    over: Arc<AtomicBool>,
    /// Which of this BadTerm's calls it is.
    call: usize,
    /// Name -> its bytes, and when it was last used (seconds since 1970).
    files: HashMap<String, (u64, u64)>,
    bytes: u64,
    /// Each file's MD5 sum, as [`Records`] has them.
    sums: HashMap<String, (u64, u128, String)>,
    /// Files whose sum has to be taken (again), should the BBS ask.
    unsummed: Vec<String>,
    /// What the records on disk do not have yet.
    unsaved: Records,
    saved: Instant,
    /// The files the BBS has been told are here, this call: stored, used or
    /// listed by `C;L`. Never dropped to make room, as a BBS that has been
    /// told does not send them again (Synchronet lists its sounds once a
    /// call and from then on only plays them).
    touched: HashSet<String>,
    /// Whole files not on the disk yet, the oldest first.
    fresh: VecDeque<(String, Vec<u8>)>,
    parts: HashMap<String, Part>,
    naming: Naming,
}

impl Drop for Cache {
    fn drop(&mut self) {
        while self.write_next() {}
        self.save();
        // (A piece of a file is no use to another call.)
        for (name, _) in self.parts.iter().filter(|(_, part)| part.staged > 0) {
            let _ = std::fs::remove_file(self.staged(name, "part"));
        }
    }
}

impl Cache {
    fn new(dir: Option<PathBuf>, max: u64, wake: Option<Arc<Bell>>, over: Arc<AtomicBool>) -> Cache {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let mut cache = Cache {
            dir,
            max,
            wake,
            over,
            call: CALLS.fetch_add(1, Relaxed),
            files: HashMap::new(),
            bytes: 0,
            sums: HashMap::new(),
            unsummed: Vec::new(),
            unsaved: Records::default(),
            saved: Instant::now(),
            touched: HashSet::new(),
            fresh: VecDeque::new(),
            parts: HashMap::new(),
            naming: Naming::default(),
        };
        cache.look();
        if let Some(dir) = &cache.dir {
            sweep(&dir.join(STAGING));
        }
        cache
    }

    /// Do `what`. If that goes wrong (a sound its decoder was not ready for),
    /// it is not done, and that is all: the log has why, and the rest of the
    /// call its cache.
    fn guarded<T>(&mut self, what: impl FnOnce(&mut Cache) -> T) -> Option<T> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| what(self))).ok()
    }

    /// Do what is asked, until the call is over; and in between, what can
    /// wait.
    fn run(mut self, asked: &Receiver<(usize, Job)>, waiting: &AtomicUsize) {
        loop {
            let next = match asked.try_recv() {
                Err(TryRecvError::Empty) if self.guarded(|c| c.write_next() || c.sum_next()) != Some(false) => continue,
                Err(TryRecvError::Empty) => {
                    let rest = if self.unsaved.is_empty() { STAGING_AGE } else { SAVE_EVERY };
                    match asked.recv_timeout(rest) {
                        Err(RecvTimeoutError::Timeout) => {
                            self.save();
                            continue;
                        }
                        next => next.ok(),
                    }
                }
                next => next.ok(),
            };
            let Some((bytes, job)) = next else { return };
            waiting.fetch_sub(bytes, Relaxed);
            self.guarded(job);
            self.guarded(|cache| {
                while cache.unwritten() > UNWRITTEN {
                    if !cache.write_next() {
                        cache.stage_largest();
                    }
                }
                cache.save_in_time();
            });
        }
    }

    fn save_in_time(&mut self) {
        if self.saved.elapsed() >= SAVE_EVERY {
            self.save();
        }
    }

    /// Read what the folder holds.
    fn look(&mut self) -> Vec<(String, PathBuf, std::fs::Metadata)> {
        // What this call has noted goes in first, and what the call before
        // it still had to write.
        self.save();
        let Some(dir) = &self.dir else { return Vec::new() };
        wait_for_ended(Some(dir), LAST_CALL, &self.over);
        let found = cached_files(dir);
        let records = {
            let _one = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
            Records::load(dir)
        };
        self.files = found
            .iter()
            .map(|(name, _, meta)| {
                let when = records.used.get(name).copied().unwrap_or((stamp(meta).1 / 1_000_000_000) as u64);
                (name.clone(), (meta.len(), when))
            })
            .collect();
        self.bytes = self.files.values().map(|f| f.0).sum();
        self.sums = records.sums;
        let known = |name: &str, (size, time)| self.sums.get(name).is_some_and(|s| (s.0, s.1) == (size, time));
        self.unsummed = found.iter().filter(|(n, _, m)| !known(n, stamp(m))).map(|(n, ..)| n.clone()).collect();
        found
    }

    /// Put what the records on disk do not have there, if there is any.
    fn save(&mut self) {
        self.saved = Instant::now();
        let Some(dir) = self.dir.as_ref().filter(|_| !self.unsaved.is_empty()) else { return };
        let new = std::mem::take(&mut self.unsaved);
        let _one = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        let mut records = Records::load(dir);
        records.used.extend(new.used);
        records.sums.extend(new.sums);
        records.sums.retain(|name, _| self.files.contains_key(name));
        records.save(dir, &mut self.naming);
    }

    /// `name` is there now, `len` bytes of it, or is gone.
    fn set(&mut self, name: &str, len: Option<u64>) {
        let when = self.files.get(name).map_or(0, |f| f.1);
        let before = match len {
            Some(len) => {
                self.bytes += len;
                self.files.insert(name.to_string(), (len, when))
            }
            None => self.files.remove(name),
        };
        self.bytes -= before.map_or(0, |f| f.0);
    }

    /// `name` was used just now. Noted at most once an hour for a file, as
    /// a door may play one sound a second.
    fn used_now(&mut self, name: &str) {
        self.touched.insert(name.to_string());
        let now = now_secs();
        if let Some(f) = self.files.get_mut(name)
            && now.saturating_sub(f.1) > 3600
        {
            f.1 = now;
            self.unsaved.used.insert(name.to_string(), now);
        }
    }

    /// Where a name the BBS gave is in its cache, if it can be.
    fn path(&self, name: &str) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        let rel = safe_path(name)?;
        stays_in(dir, &rel).then(|| dir.join(rel))
    }

    /// Where a file is kept until it can have its name, by `kind` (one that
    /// comes in pieces, or one that is whole): one flat folder, a name's own
    /// folders written into its name, and nobody else's: another call to this
    /// BBS, or another BadTerm's, may be sent the same file now. A name too
    /// long to have more written to it (255 bytes, on most disks) is its sum.
    fn staged(&self, name: &str, kind: &str) -> PathBuf {
        let mut flat = name.replace('%', "%25").replace('/', "%2F");
        if flat.len() > 200 {
            flat = format!("{:x}", md5::compute(name));
        }
        // (Asking for the web's process would end it: it has none.)
        let process = if cfg!(target_family = "wasm") { 0 } else { std::process::id() };
        let flat = format!("{flat}%{kind}-{process}-{}", self.call);
        self.dir.clone().unwrap_or_default().join(STAGING).join(flat)
    }

    /// A file of the BBS's, for a picture, a font or a sound: it is used now.
    /// (A name that can be no file here is a file that is not there.)
    pub fn read(&mut self, name: &str) -> std::io::Result<Vec<u8>> {
        let path = self.path(name).ok_or(std::io::ErrorKind::NotFound)?;
        // (Under its name in another case it is the same file to some systems:
        // the last to come is what it is, and the disk knows if it is one.)
        let bytes = match self.fresh.iter().rev().find(|f| f.0.eq_ignore_ascii_case(name)) {
            Some((last, bytes)) if last == name => bytes.clone(),
            Some(_) => {
                while self.write_next() {}
                std::fs::read(path)?
            }
            None => std::fs::read(path)?,
        };
        self.used_now(name);
        Ok(bytes)
    }

    /// `A;Load`, `A;LoadBlob` or `A;Synth`: the sound, worked out as far as
    /// it has to be before it can play, and the slot it is for.
    pub fn sound(&mut self, apc: &[u8]) -> Option<(usize, Sound)> {
        let fields: Vec<&str> = std::str::from_utf8(apc).ok()?.split(';').skip(1).collect();
        audio::make(&fields, |name| self.read(name).ok())
    }

    /// Make room for `need` more bytes (writing over `replacing`): the files
    /// used longest ago go, but never one this call has stored or used.
    /// Whether there is room now.
    fn make_room(&mut self, replacing: &str, need: u64) -> bool {
        let mut have = self.bytes - self.files.get(replacing).map_or(0, |f| f.0);
        if have + need <= self.max {
            return true;
        }
        let mut old: Vec<(u64, String, u64)> = self
            .files
            .iter()
            .filter(|(name, _)| *name != replacing && !self.touched.contains(*name))
            .map(|(name, &(len, when))| (when, name.clone(), len))
            .collect();
        old.sort();
        let freeable: u64 = old.iter().map(|o| o.2).sum();
        if have + need > self.max + freeable {
            return false;
        }
        let dir = self.dir.clone().unwrap_or_default();
        let mut dropped = 0;
        for (_, name, len) in old {
            if have + need <= self.max {
                break;
            }
            // (Gone already: another BadTerm dropped it.)
            let gone = match std::fs::remove_file(dir.join(&name)) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if gone {
                self.set(&name, None);
                have -= len;
                dropped += 1;
                log::debug!("cache: dropped {name}, the least lately used, to make room");
            }
        }
        if dropped > 0 {
            log::info!("cache: dropped {dropped} files used longest ago, to make room");
        }
        have + need <= self.max
    }

    /// `C;S` or `C;Append`, as the BBS sent it.
    pub fn take_in(&mut self, apc: &[u8]) {
        let Ok(text) = std::str::from_utf8(apc) else { return };
        let fields: Vec<&str> = text.split(';').collect();
        match fields[..] {
            [_, "S", ref file @ ..] => self.store(file),
            [_, _, ref piece @ ..] => self.append(piece),
            _ => {}
        }
    }

    /// `C;S;name;base64`: store a file in the cache. An empty one leaves the
    /// file empty, which frees its room however full the cache is.
    fn store(&mut self, fields: &[&str]) {
        let (Some(name), Some(data)) = (fields.first(), fields.get(1)) else { return };
        let (Some(_), Some(bytes)) = (self.path(name), decode_b64(data)) else {
            return log::warn!("not caching {name:?}: a bad name or data");
        };
        if !self.make_room(name, bytes.len() as u64) {
            return log::warn!("not caching {name}: the cache for this BBS is full of what this call uses");
        }
        self.stored(name, bytes);
    }

    /// `C;Append;name;offset;total;base64` (BadTerm's own, 0.4.14): one
    /// piece of a file of `total` bytes, its bytes from `offset`. A file
    /// sent whole in `C;S` is one string, and the screen waits behind all
    /// of it; in pieces, a BBS can send a large file between the frames of
    /// an animation, each piece small enough not to hold the picture.
    ///
    /// The pieces are kept aside and the file appears in the cache, under
    /// its name, only with its last byte - so `C;L` and `A;Load` never see
    /// half a file. Offset 0 starts the file again; a piece that does not
    /// follow the last one (not at the length kept so far) or runs past
    /// `total` drops what was kept, and the BBS starts again at 0. SyncTERM
    /// ignores the verb; a BBS sends it only to a BadTerm that says
    /// (XTVERSION) it is 0.4.14 or later.
    fn append(&mut self, fields: &[&str]) {
        let [name, offset, total, data] = *fields else {
            return log::warn!("not caching a piece: {} fields, not 4", fields.len());
        };
        let (Some(_), Ok(offset), Ok(total)) =
            (self.path(name), offset.trim().parse::<u64>(), total.trim().parse::<u64>())
        else {
            return log::warn!("not caching a piece of {name:?}: a bad name, offset or length");
        };
        let on_disk = self.parts.get(name).is_some_and(|part| part.staged > 0);
        self.append_at(name, offset, total, data);
        // (Given up, or started again: what the disk has of it is no use.)
        if on_disk && self.parts.get(name).is_none_or(|part| part.staged == 0) {
            let _ = std::fs::remove_file(self.staged(name, "part"));
        }
    }

    fn append_at(&mut self, name: &str, offset: u64, total: u64, data: &str) {
        let mut part = self.parts.remove(name).filter(|_| offset > 0).unwrap_or_default();
        let Some(bytes) = decode_b64(data) else {
            return log::warn!("not caching {name}: a piece's data is bad");
        };
        if total > self.max {
            return log::warn!("not caching {name}: {total} bytes is more than the cache holds");
        }
        if offset != part.len() || offset + bytes.len() as u64 > total {
            return log::warn!(
                "not caching {name}: a piece at {offset} ({} bytes of {total}), with {} kept",
                bytes.len(),
                part.len()
            );
        }
        part.data.extend(bytes);
        if part.len() < total {
            self.parts.insert(name.to_string(), part);
            return;
        }
        if !self.make_room(name, total) {
            return log::warn!("not caching {name}: the cache for this BBS is full of what this call uses");
        }
        if part.staged == 0 {
            return self.stored(name, part.data);
        }
        // A large one: it is on the disk already, but for its end.
        let aside = self.staged(name, "part");
        self.fresh.retain(|f| f.0 != name);
        // (What came before it goes there before it: see `read`.)
        if self.fresh.iter().any(|f| f.0.eq_ignore_ascii_case(name)) {
            while self.write_next() {}
        }
        match stage(&aside, &part).and_then(|_| self.place(&aside, name)) {
            Ok(_) => self.set(name, Some(total)),
            Err(e) => log::warn!("caching {name}: {e}"),
        }
        self.used_now(name);
    }

    /// `name` has come, whole.
    fn stored(&mut self, name: &str, bytes: Vec<u8>) {
        self.set(name, Some(bytes.len() as u64));
        self.used_now(name);
        self.fresh.retain(|f| f.0 != name);
        self.fresh.push_back((name.to_string(), bytes));
    }

    /// The bytes that have come and are only here.
    fn unwritten(&self) -> usize {
        self.fresh.iter().map(|f| f.1.len()).sum::<usize>() + self.parts.values().map(|p| p.data.len()).sum::<usize>()
    }

    /// Put the file that has waited longest on the disk. False if none waits.
    pub fn write_next(&mut self) -> bool {
        let Some((name, bytes)) = self.fresh.pop_front() else { return false };
        let aside = self.staged(&name, "new");
        let written = std::fs::create_dir_all(aside.parent().unwrap_or(&aside))
            .and_then(|_| std::fs::write(&aside, &bytes))
            .and_then(|_| self.place(&aside, &name));
        match written {
            // (Its sum is wanted at the next `C;L`: now it is at hand.)
            Ok(meta) => self.summed(&name, stamp(&meta), format!("{:x}", md5::compute(&bytes))),
            Err(e) => {
                log::warn!("caching {name}: {e}");
                let _ = std::fs::remove_file(&aside);
                // What was there before it, if anything, still is.
                let left = self.path(&name).and_then(|p| std::fs::metadata(p).ok());
                self.set(&name, left.map(|m| m.len()));
            }
        }
        true
    }

    /// All that came is on the disk, and what is noted of it.
    #[cfg(test)]
    pub fn write_all(&mut self) {
        while self.write_next() {}
        self.save();
    }

    /// Give the file written at `aside` its name.
    fn place(&mut self, aside: &Path, name: &str) -> std::io::Result<std::fs::Metadata> {
        let path = self.path(name).ok_or(std::io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        self.naming.rename(aside, &path)?;
        std::fs::metadata(&path)
    }

    /// The largest piece of a file that is only here goes to [`STAGING`].
    fn stage_largest(&mut self) {
        let Some(name) = self.parts.iter().max_by_key(|p| p.1.data.len()).map(|p| p.0.clone()) else { return };
        let (aside, Some(mut part)) = (self.staged(&name, "part"), self.parts.remove(&name)) else { return };
        match stage(&aside, &part) {
            Ok(()) => {
                part = Part { staged: part.len(), data: Vec::new() };
                self.parts.insert(name, part);
            }
            Err(e) => {
                log::warn!("caching {}: {e}", aside.display());
                let _ = std::fs::remove_file(&aside);
            }
        }
    }

    fn summed(&mut self, name: &str, (size, time): (u64, u128), sum: String) {
        self.sums.insert(name.to_string(), (size, time, sum.clone()));
        self.unsaved.sums.insert(name.to_string(), (size, time, sum));
    }

    /// The MD5 sum of the file `name`, worked out again only if it changed.
    fn sum(&mut self, name: &str, path: &Path, stamp: (u64, u128)) -> Option<String> {
        if let Some((size, time, sum)) = self.sums.get(name)
            && (*size, *time) == stamp
        {
            return Some(sum.clone());
        }
        let sum = format!("{:x}", md5::compute(std::fs::read(path).ok()?));
        self.summed(name, stamp, sum.clone());
        Some(sum)
    }

    /// Take one of the sums the BBS may ask for. False if all are known.
    fn sum_next(&mut self) -> bool {
        let Some(name) = self.unsummed.pop() else { return false };
        if let Some(path) = self.path(&name)
            && let Ok(meta) = std::fs::metadata(&path)
        {
            self.sum(&name, &path, stamp(&meta));
        }
        true
    }

    /// `C;L[;pattern]`: the cached files and their MD5 sums. Each by its
    /// own name, without its folders, as SyncTERM answers. Listing a file
    /// is not using it (it is no fresher for the next call's room), but the
    /// BBS has been told it is here: this call keeps it.
    pub fn list(&mut self, pattern: &str) -> Vec<u8> {
        let mut out = super::LIST.to_vec();
        while self.write_next() {}
        let mut files = self.look();
        files.retain(|(n, ..)| glob(pattern.as_bytes(), n.as_bytes()));
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path, meta) in files {
            if self.over.load(Relaxed) {
                break;
            }
            let Some(sum) = self.sum(&name, &path, stamp(&meta)) else { continue };
            let leaf = name.rsplit('/').next().unwrap_or(&name);
            out.extend_from_slice(format!("{leaf}\t{sum}\n").as_bytes());
            self.touched.insert(name);
        }
        out.extend_from_slice(super::LIST_END);
        out
    }
}

/// Add what of `part` is only in memory to the file at `aside`.
fn stage(aside: &Path, part: &Part) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(aside.parent().unwrap_or(aside))?;
    let again = part.staged == 0;
    let mut f = std::fs::OpenOptions::new().create(true).write(true).append(!again).truncate(again).open(aside)?;
    f.write_all(&part.data)
}

#[cfg(test)]
mod tests {
    use super::super::SyncTerm;
    use super::super::tests::{READY_HERE, apc, scratch, store, wav};
    use super::super::{Kind, Ready};
    use super::*;
    use crate::ansi::{TermEvent, Terminal};
    use crate::audio::AudioOp;
    use crate::screen::Screen;
    use data_encoding::BASE64;

    #[test]
    fn globbing() {
        assert!(glob(b"*", b"a.ppm") && glob(b"*.ppm", b"a.ppm") && glob(b"a?ppm", b"a.ppm"));
        assert!(!glob(b"*.jxl", b"a.ppm") && !glob(b"a", b"ab"));
        // Classes, and nothing but a star or a class crossing a folder.
        assert!(glob(b"[a-c]x", b"bx") && !glob(b"[!a-c]x", b"bx") && glob(b"[^a]x", b"zx") && glob(b"[]]", b"]"));
        assert!(
            glob(b"door/sfx/*", b"door/sfx/3") && !glob(b"*", b"door/sfx/3") && !glob(b"door?sfx/3", b"door/sfx/3")
        );
        assert!(glob(b"*/*/3", b"door/sfx/3") && glob(b"**", b"") && glob(b"a*", b"a") && !glob(b"[ab", b"a"));
        // A pattern made to take for ever takes nothing.
        let (name, pattern) = ("a".repeat(255), "*a".repeat(30) + "b");
        let start = Instant::now();
        assert!(!glob(pattern.as_bytes(), name.as_bytes()));
        assert!(start.elapsed() < Duration::from_millis(10), "{:?}", start.elapsed());
    }

    /// A full cache makes room by dropping what was used longest ago, and
    /// never a file this call has stored, used or listed; an empty file
    /// always fits.
    #[test]
    fn a_full_cache_makes_room() {
        let (dir, mut old) = scratch("room");
        let mut s = Screen::new(80, 25, 0);
        old.limit = 1000;
        for name in ["a", "b", "c"] {
            store(&mut old, &mut s, name, &[1; 300]);
        }
        // An earlier call's: a used longest ago, then b, then c.
        let mut r = Records::load(&dir);
        r.used.extend([("a".to_string(), 100), ("b".to_string(), 200), ("c".to_string(), 300)]);
        r.save(&dir, &mut Naming::default());
        let mut st = SyncTerm { cache_dir: Some(dir.clone()), limit: 1000, ..Default::default() };
        let names = || {
            let mut n: Vec<String> = cached_files(&dir).into_iter().map(|f| f.0).collect();
            n.sort();
            n
        };
        // A file listed has been told to the BBS, which will not send it
        // again (Synchronet lists its sounds once a call, then only plays
        // them): this call keeps it, and the stalest of the rest goes.
        let listed = apc(&mut st, &mut s, "SyncTERM:C;L;a");
        assert!(String::from_utf8_lossy(&listed).contains("a\t"));
        store(&mut st, &mut s, "d", &[2; 300]);
        assert_eq!(names(), ["a", "c", "d"]);
        // Listed is not used: it is no fresher for the next call's room.
        assert_eq!(Records::load(&dir).used.get("a"), Some(&100));
        // Playing one keeps it too: c stays, and with nothing left that this
        // call has not told, a new file is refused, nothing dropped.
        apc(&mut st, &mut s, "SyncTERM:C;LoadPBM;c");
        store(&mut st, &mut s, "e", &[2; 300]);
        assert_eq!(names(), ["a", "c", "d"]);
        // An empty store frees a file's room, however full.
        store(&mut st, &mut s, "d", b"");
        assert_eq!(std::fs::metadata(dir.join("d")).unwrap().len(), 0);
        store(&mut st, &mut s, "f", &[3; 200]);
        assert_eq!(names(), ["a", "c", "d", "f"]);
        // BadTerm's own files are not counted.
        std::fs::create_dir_all(dir.join("RIP")).unwrap();
        std::fs::write(dir.join("RIP/big.icn"), [0; 900]).unwrap();
        assert_eq!(used(&dir, Path::new("")), 800);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cache is looked through once, not for every file that comes: what
    /// is held is kept count of, right through storing, replacing, pieces and
    /// making room, and the uses are on disk when the call ends.
    #[test]
    fn a_file_that_comes_does_not_have_the_cache_looked_through() {
        let (dir, mut st) = scratch("held");
        let mut s = Screen::new(80, 25, 0);
        st.limit = 1000;
        std::fs::create_dir_all(dir.join("door/sfx")).unwrap();
        std::fs::write(dir.join("door/sfx/old"), [0; 200]).unwrap();
        let count = |st: &mut SyncTerm| st.keeper().ask(0, |cache| cache.bytes).recv().unwrap();
        store(&mut st, &mut s, "a", &[1; 300]);
        assert_eq!((count(&mut st), used(&dir, Path::new(""))), (500, 500));
        store(&mut st, &mut s, "a", &[1; 100]);
        assert_eq!((count(&mut st), used(&dir, Path::new(""))), (300, 300));
        for off in [0, 200] {
            apc(&mut st, &mut s, &format!("SyncTERM:C;Append;b;{off};400;{}", BASE64.encode(&[2; 200])));
        }
        assert_eq!((count(&mut st), used(&dir, Path::new(""))), (700, 700));
        // Put there by something else, it is not seen until the BBS asks what
        // is here: nothing looked.
        std::fs::write(dir.join("stray"), [0; 50]).unwrap();
        store(&mut st, &mut s, "c", &[3; 100]);
        assert_eq!(count(&mut st), 800);
        apc(&mut st, &mut s, "SyncTERM:C;L;c");
        assert_eq!((count(&mut st), used(&dir, Path::new(""))), (850, 850));
        // Room is made from the count too (what this call has not stored,
        // used or listed goes), a file already gone among it.
        std::fs::remove_file(dir.join("stray")).unwrap();
        store(&mut st, &mut s, "d", &[4; 400]);
        assert!(!dir.join("door/sfx/old").exists());
        assert_eq!((count(&mut st), used(&dir, Path::new(""))), (1000, 1000));
        drop(st);
        crate::syncterm::finish(Duration::from_secs(10));
        let used = Records::load(&dir).used;
        assert!(["a", "b", "c", "d"].iter().all(|n| used.contains_key(*n)), "{used:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Names that would reach outside the cache, or into BadTerm's own
    /// files, are written nowhere.
    #[test]
    fn names_that_go_elsewhere() {
        let (dir, mut st) = scratch("elsewhere");
        let mut s = Screen::new(80, 25, 0);
        let outside = dir.with_extension("outside");
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        let bad = [
            "door/../../evil",
            "/etc/x",
            "a//b",
            "a/",
            ".staging/x",
            "door/.hidden",
            "RIP/variables.ini",
            "rip/x",
            "CON",
            "nul.txt",
            "com1",
            "LPT9.dat",
            "COM1 .wav",
            "nul  .a.b",
            "lpt\u{b9}.x",
            "conout$",
            "trailing.",
            "trailing ",
            "a\\b",
            "c:x",
            "1/2/3/4/5/6/7/8/9",
        ];
        // (Only where the link could be made: elsewhere it is a plain folder.)
        let through_the_link = cfg!(unix).then_some("link/x");
        for name in bad.into_iter().chain(through_the_link) {
            store(&mut st, &mut s, name, b"x");
            apc(&mut st, &mut s, &format!("SyncTERM:C;Append;{name};0;1;{}", BASE64.encode(b"x")));
        }
        let left: Vec<_> = cached_files(&dir).into_iter().map(|f| f.0).collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none(), "written through the link");
        assert!(!dir.join("RIP").exists() && !dir.parent().unwrap().join("evil").exists());
        for name in ["common.wav", "COM10", "com", "null", "aux1.x", "my com1.wav"] {
            store(&mut st, &mut s, name, b"x");
            assert!(dir.join(name).is_file(), "{name}");
        }
        // An ordinary name is fine, and so is a long folder path within bounds.
        store(&mut st, &mut s, "1/2/3/4/5/6/7/8", b"x");
        assert!(dir.join("1/2/3/4/5/6/7/8").is_file());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// A call whose cache's thread stands still, as with a disk that does,
    /// until the gate is dropped: what the BBS says meanwhile is all asked by
    /// then, and nothing of it done.
    fn stuck(name: &str, before: &[(&str, &[u8])]) -> (PathBuf, Terminal, Sender<()>) {
        let (dir, st) = scratch(name);
        for (name, bytes) in before {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let mut t = Terminal::new(80, 25, 0);
        t.syncterm = st;
        let (gate, shut) = channel::<()>();
        t.syncterm.keeper().tell(0, move |_| {
            let _ = shut.recv();
        });
        (dir, t, gate)
    }

    /// The same from now on, for a call that is on: its thread has done all it
    /// was asked, and does nothing more.
    fn stick(t: &mut Terminal) -> Sender<()> {
        let ((gate, shut), (at, there)) = (channel::<()>(), channel());
        t.syncterm.keeper().tell(0, move |_| {
            at.send(()).unwrap();
            let _ = shut.recv();
        });
        there.recv().unwrap();
        gate
    }

    fn say(t: &mut Terminal, what: &str) {
        t.feed(format!("\x1b_SyncTERM:{what}\x1b\\").as_bytes());
    }

    fn send(t: &mut Terminal, name: &str, bytes: &[u8]) {
        say(t, &format!("C;S;{name};{}", BASE64.encode(bytes)));
    }

    fn row(t: &Terminal) -> String {
        Screen::row_text(t.screen.row(0))
    }

    /// Poll until `what` finds something, as a window does.
    fn until<T>(t: &mut Terminal, what: impl Fn(&mut Terminal) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            t.poll(Instant::now());
            if let Some(found) = what(t) {
                return found;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "it never came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// What starts to play, by its channel and how long it is.
    fn plays(t: &mut Terminal) -> Option<Vec<(usize, usize)>> {
        let ops: Vec<_> = t
            .take_events()
            .into_iter()
            .filter_map(|e| match e {
                TermEvent::Audio(AudioOp::Queue { channel, sound, .. }) => Some((channel, sound.wait().len() / 2)),
                _ => None,
            })
            .collect();
        (!ops.is_empty()).then_some(ops)
    }

    /// The next `n` of them.
    fn plays_of(t: &mut Terminal, n: usize) -> Vec<(usize, usize)> {
        let mut all = Vec::new();
        while all.len() < n {
            all.extend(until(t, plays));
        }
        all
    }

    fn list(files: &[(&str, &[u8])]) -> Vec<u8> {
        let lines: String = files.iter().map(|(n, b)| format!("{n}\t{:x}\n", md5::compute(b))).collect();
        format!("\x1b_SyncTERM:C;L\n{lines}\x1b\\").into_bytes()
    }

    fn done(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Store, then play: it plays, though the disk has not seen it, and the
    /// text goes on meanwhile.
    #[test]
    fn a_sound_plays_right_after_it_came() {
        let (dir, mut t, gate) = stuck("store-play", &[]);
        send(&mut t, "a.wav", &wav(80));
        say(&mut t, "A;Load;S=1;a.wav");
        say(&mut t, "A;Queue;S=1;C=2");
        t.feed(b"more");
        let on_disk = t.syncterm.keeper().ask(0, |cache| cache.fresh.is_empty());
        t.poll(Instant::now());
        assert_eq!((row(&t).as_str(), plays(&mut t)), ("more", None));
        drop(gate);
        assert_eq!(until(&mut t, plays), [(2, 441)]);
        assert!(!on_disk.recv().unwrap(), "it waited for the disk");
        done(&dir);
    }

    /// Play, then store another under its name: the one that was there plays.
    /// And in pieces, the same.
    #[test]
    fn a_sound_plays_as_it_was_when_asked_for() {
        let (dir, mut t, gate) = stuck("play-store", &[("a.wav", &wav(80))]);
        for channel in [2, 3, 4] {
            say(&mut t, "A;Load;S=1;a.wav");
            say(&mut t, &format!("A;Queue;S=1;C={channel}"));
            let next = wav(80 * channel);
            let (head, tail) = next.split_at(50);
            if channel == 2 {
                send(&mut t, "a.wav", &next);
            } else {
                say(&mut t, &format!("C;Append;a.wav;0;{};{}", next.len(), BASE64.encode(head)));
                say(&mut t, "A;Load;S=1;a.wav");
                say(&mut t, "A;Queue;S=1;C=9");
                say(&mut t, &format!("C;Append;a.wav;50;{};{}", next.len(), BASE64.encode(tail)));
            }
        }
        drop(gate);
        assert_eq!(plays_of(&mut t, 5), [(2, 441), (3, 882), (9, 882), (4, 1323), (9, 1323)]);
        done(&dir);
    }

    /// A list has what came before it, and not what came after; the replies
    /// to what the BBS asked after it come after it, and the text does not
    /// wait for any of them.
    #[test]
    fn a_list_keeps_its_place() {
        let (old, new, late) = (wav(1), wav(2), wav(3));
        let (dir, mut t, gate) = stuck("list", &[("old.wav", &old)]);
        t.feed(b"\x1b[5n");
        send(&mut t, "new.wav", &new);
        say(&mut t, "C;L;*");
        t.feed(b"abc\x1b[6n");
        send(&mut t, "late.wav", &late);
        say(&mut t, "C;L;late*");
        say(&mut t, "Q;JXL");
        assert_eq!((t.take_replies(), row(&t).as_str()), (b"\x1b[0n".to_vec(), "abc"));
        t.poll(Instant::now());
        assert_eq!(t.take_replies(), b"");
        drop(gate);
        let mut got = Vec::new();
        let whole = [&list(&[("new.wav", &new), ("old.wav", &old)]), &b"\x1b[1;4R"[..], &list(&[("late.wav", &late)])];
        let whole = [&whole.concat(), &b"\x1b[=1;1-n"[..]].concat();
        while got.len() < whole.len() {
            got.extend(until(&mut t, |t| Some(t.take_replies()).filter(|r| !r.is_empty())));
        }
        assert_eq!(String::from_utf8(got).unwrap(), String::from_utf8(whole).unwrap());
        done(&dir);
    }

    /// What is said about sound while one is being read is done in its turn:
    /// a file that is not there leaves its slot as it was, a channel is said
    /// to play once it does, `A;Wait` holds the text after it (and only that)
    /// for as long as the sound is, and the terminal's own music goes on.
    #[test]
    fn what_is_said_about_sound_keeps_its_order() {
        let (dir, mut t, gate) = stuck("order", &[("a.wav", &wav(800))]);
        say(&mut t, "A;Synth;S=1;W=SIN;F=440;T=1000f");
        say(&mut t, "A;Load;S=1;missing.wav");
        say(&mut t, "A;Queue;S=1;C=2");
        say(&mut t, "A;Load;S=1;a.wav");
        say(&mut t, "A;Copy;S=1;D=7");
        say(&mut t, "A;Queue;S=7;C=3");
        t.feed(b"\x1b[=7;3n\x1b[=7;4n");
        say(&mut t, "A;Volume;C=0;V=50");
        assert!(matches!(t.take_events()[..], [TermEvent::Audio(AudioOp::Volume { channel: 0, .. })]));
        t.feed(b"before");
        say(&mut t, "A;Wait;C=3");
        t.feed(b"after");
        t.poll(Instant::now());
        assert_eq!((row(&t).as_str(), t.take_replies(), plays(&mut t)), ("before", vec![], None));
        assert!(t.showing(), "a call that hangs up now is not over yet");
        drop(gate);
        assert_eq!(plays_of(&mut t, 2), [(2, 1000), (3, 4410)]);
        let begun = Instant::now();
        assert_eq!(t.take_replies(), b"\x1b[=7;3;1n\x1b[=7;4;0n");
        assert_eq!(row(&t), "before");
        until(&mut t, |t| (row(t) == "beforeafter").then_some(()));
        assert!(begun.elapsed() > Duration::from_millis(80), "{:?}: a tenth of a second long", begun.elapsed());
        assert!(!t.showing());
        done(&dir);
    }

    /// A cached picture is under the text that came after it, however long it
    /// took to read; drawn again, it is at hand; stored again, it is the new.
    #[test]
    fn text_waits_for_a_picture_from_the_cache() {
        let red = |rgb: &[u8]| [b"P6 1 1 255 ", rgb].concat();
        let (dir, mut t, gate) = stuck("picture", &[("a.ppm", &red(b"\xff\x00\x00"))]);
        say(&mut t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
        t.feed(b"x\x1b[6n");
        t.poll(Instant::now());
        assert_eq!((row(&t).as_str(), t.screen.pixel_at(100, 100)), ("", 0));
        assert_eq!(t.take_replies(), b"");
        drop(gate);
        until(&mut t, |t| (row(t) == "x").then_some(()));
        assert_eq!((t.screen.pixel_at(100, 100), t.take_replies()), (0xFF0000, b"\x1b[1;2R".to_vec()));
        t.feed(b"\x1b[2J");
        say(&mut t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
        assert_eq!(t.screen.pixel_at(100, 100), 0xFF0000, "at once");
        send(&mut t, "a.ppm", &red(b"\x00\x00\xff"));
        say(&mut t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
        until(&mut t, |t| (t.screen.pixel_at(100, 100) == 0x0000FF).then_some(()));
        done(&dir);
    }

    /// Whether the disk takes a name in another case for the same (Windows's
    /// and the Mac's do).
    fn ignores_case(dir: &Path) -> bool {
        std::fs::write(dir.join("case"), "").unwrap();
        let same = dir.join("CASE").exists();
        std::fs::remove_file(dir.join("case")).unwrap();
        same
    }

    /// Another BadTerm stored a picture anew, and the BBS is told so: it is the
    /// new one that is drawn.
    #[test]
    fn a_picture_another_call_stored_is_the_new_one() {
        let of = |rgb: &[u8]| [b"P6 1 1 255 ", rgb].concat();
        let (dir, mut t, gate) = stuck("two-calls", &[("a.ppm", &of(b"\xff\0\0"))]);
        drop(gate);
        for (rgb, seen) in [(b"\xff\0\0", 0xFF0000), (b"\0\0\xff", 0x0000FF)] {
            std::fs::write(dir.join("a.ppm"), of(rgb)).unwrap();
            say(&mut t, "C;L");
            say(&mut t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
            assert_eq!(until(&mut t, |t| (!t.showing()).then(|| t.screen.pixel_at(100, 100))), seen);
        }
        done(&dir);
    }

    /// Stored under two names that differ in their case only, and neither on
    /// the disk yet: it is what it will be there, the last one if the disk
    /// takes them for one.
    #[test]
    fn a_name_in_another_case_is_what_the_disk_makes_of_it() {
        let (dir, mut t, gate) = stuck("case", &[]);
        let last = if ignores_case(&dir) { 0xFF0000 } else { 0x0000FF };
        send(&mut t, "a.ppm", b"P6 1 1 255 \0\0\xff");
        send(&mut t, "A.PPM", b"P6 1 1 255 \xff\0\0");
        say(&mut t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
        drop(gate);
        assert_eq!(until(&mut t, |t| (!t.showing()).then(|| t.screen.pixel_at(100, 100))), last);
        done(&dir);
    }

    /// A file that is not there is asked for once: drawn again, the text does
    /// not wait for the disk to say so again, until the BBS stores it or asks
    /// what is here.
    #[test]
    fn a_picture_that_is_not_there_is_looked_for_once() {
        let (dir, mut t, gate) = stuck("missing", &[]);
        let one_name = ignores_case(&dir);
        drop(gate);
        let ppm = b"P6 1 1 255 \xff\0\0";
        let draw = |t: &mut Terminal| {
            t.feed(b"\x1b[2J\x1b[H");
            say(t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
            t.feed(b"x");
        };
        let drawn =
            |t: &mut Terminal| until(t, |t| (!t.showing() && row(t) == "x").then(|| t.screen.pixel_at(100, 100)));
        draw(&mut t);
        assert_eq!(drawn(&mut t), 0);
        let gate = stick(&mut t);
        draw(&mut t);
        assert_eq!(row(&t), "x", "at once");
        // (Another BadTerm stored it, and the BBS is told so.)
        std::fs::write(dir.join("a.ppm"), ppm).unwrap();
        say(&mut t, "C;L");
        draw(&mut t);
        assert_eq!(row(&t), "");
        drop(gate);
        assert_eq!(drawn(&mut t), 0xFF0000);
        std::fs::remove_file(dir.join("a.ppm")).unwrap();
        for store in ["C;S;A.PPM;", "C;Append;a.ppm;0;14;"] {
            say(&mut t, "C;S;a.ppm;eA==");
            draw(&mut t);
            assert_eq!(drawn(&mut t), 0, "no picture");
            say(&mut t, "C;DrawPPM;b.ppm");
            say(&mut t, &format!("{store}{}", BASE64.encode(ppm)));
            draw(&mut t);
            // (Its name in another case is another file to some disks.)
            let there = !store.contains("A.PPM") || one_name;
            assert_eq!(drawn(&mut t), if there { 0xFF0000 } else { 0 });
        }
        done(&dir);
    }

    /// Large pictures of one color, and a mask that shows every other four
    /// pixels.
    fn pictures(side: usize) -> Vec<(&'static str, Vec<u8>)> {
        let ppm = |rgb: [u8; 3]| [format!("P6 {side} {side} 255\n").into_bytes(), rgb.repeat(side * side)].concat();
        let mask = [format!("P4 {side} {side}\n").into_bytes(), vec![0xF0; side * side / 8]].concat();
        vec![("red", ppm([255, 0, 0])), ("blue", ppm([0, 0, 255])), ("half", mask)]
    }

    /// A picture is worked out beside the window, however it came, and the text
    /// after it waits: it is over what was there before, and under what comes
    /// after. Drawn again it is there at once.
    #[test]
    fn a_picture_is_drawn_ready_and_in_its_place() {
        let files = pictures(400);
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, f)| (*n, &f[..])).collect();
        let (dir, mut t, gate) = stuck("ready", &files);
        drop(gate);
        READY_HERE.set(0);
        let (red, blue, mask) = (BASE64.encode(files[0].1), BASE64.encode(files[1].1), BASE64.encode(files[2].1));
        let ways = [
            vec!["C;DrawPPM;red".to_string()],
            vec!["C;LoadPPM;B=1;red".into(), "P;Paste;B=1".into()],
            vec![format!("C;DrawPPMBlob;{red}")],
            vec![format!("C;LoadPPMBlob;B=0;{red}"), "P;Paste;B=0".into()],
        ];
        for (i, way) in ways.iter().chain(&ways).enumerate() {
            // Blue; red over it, with an x on it; blue through a mask, with a y.
            t.feed(b"\x1b[0m\x1b[2J\x1b[H");
            say(&mut t, "C;DrawPPM;DX=8;blue");
            t.feed(b"abc");
            way.iter().for_each(|w| say(&mut t, w));
            t.feed(b"\x1b[1;2Hx");
            let inline = i % 4 > 1;
            assert_eq!(t.showing(), i == 0 || inline, "{i}: what is at hand is drawn at once");
            if inline {
                say(&mut t, &format!("C;LoadPBMBlob;{mask}"));
                say(&mut t, &format!("C;DrawPPMBlob;DX=80;MBUF;{blue}"));
            } else {
                say(&mut t, "C;DrawPPM;DX=80;MFILE=half;blue");
            }
            t.feed(b"\x1b[1;12Hy\x1b[6n");
            until(&mut t, |t| (!t.showing()).then_some(()));
            assert_eq!(t.take_replies(), b"\x1b[1;13R", "{i}");
            assert_eq!(row(&t), "axc        y", "{i}");
            let at = |x, y| t.screen.pixel_at(x, y);
            assert_eq!([at(4, 4), at(20, 4), at(20, 100)], [0xFF0000; 3], "{i}: red over what was there");
            assert!((8..16).chain(88..96).all(|x| at(x, 1) == 0), "{i}: text over the pictures before it");
            assert_eq!([at(80, 100), at(84, 100), at(402, 100)], [0x0000FF, 0xFF0000, 0x0000FF], "{i}: blue between");
        }
        // (Only the mask is small enough to be worked out here.)
        assert_eq!(READY_HERE.get(), 4);
        // A picture stored anew is the new one.
        send(&mut t, "RED", files[1].1);
        send(&mut t, "red", files[1].1);
        say(&mut t, "C;DrawPPM;red");
        until(&mut t, |t| (!t.showing()).then_some(()));
        assert_eq!(t.screen.pixel_at(20, 100), 0x0000FF);
        done(&dir);
    }

    /// Text, pictures of every kind and questions, all at once and in pieces of
    /// any size: the screen and the answers are what they are when each waits
    /// for the one before it to be done.
    #[test]
    fn all_is_drawn_in_the_order_it_was_sent() {
        let files = pictures(184);
        assert!(files[0].1.len() * 4 / 3 > super::super::AT_ONCE, "worked out on a thread, sent inline");
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, f)| (*n, &f[..])).collect();
        let green: &[u8] = include_bytes!("../../tests/data/green4x2.jxl");
        let mut seed = 7u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..4 {
            let mut said: Vec<Vec<u8>> = Vec::new();
            for i in 0..40 {
                let (x, y) = (any(600), any(300));
                let color = ["red", "blue", "none"][any(3)];
                let blob = BASE64.encode(files[any(2)].1);
                let place = format!("DX={x};DY={y}");
                let apc = |what: String| format!("\x1b_SyncTERM:{what}\x1b\\").into_bytes();
                said.push(match any(14) {
                    0 => apc(format!("C;DrawPPM;{place};{color}")),
                    1 => apc(format!("C;DrawPPM;{place};MFILE=half;{color}")),
                    2 => apc(format!("C;DrawPPMBlob;{place};{blob}")),
                    3 => apc(format!("C;DrawPPMBlob;{place};MFILE=half;{blob}")),
                    4 => apc(format!("C;LoadPPM;B={};{color}", i % 2)),
                    5 => apc(format!("C;LoadPPMBlob;B={};{blob}", i % 2)),
                    6 => apc(format!("P;Paste;{place};B={}", i % 2)),
                    7 => apc(format!("P;Copy;X={x};Y={y};W=90;H=70;B={}", i % 2)),
                    8 => apc(format!("C;DrawJXL;{place};ZX=30;ZY=30;green.jxl")),
                    9 => apc(format!("C;DrawJXLBlob;{place};ZX=30;ZY=30;{}", BASE64.encode(green))),
                    10 => apc(format!("C;S;{color};{blob}")),
                    11 => apc("C;L;*".into()),
                    12 => b"\x1b[6n".to_vec(),
                    _ => format!("\x1b[{};{}Hround {round}, {i}", y / 16 + 1, x / 8 + 1).into_bytes(),
                });
            }
            let answers = |t: &mut Terminal| {
                until(t, |t| (!t.showing()).then_some(()));
                let mut replies = t.take_replies();
                while !t.syncterm.places.is_empty() {
                    std::thread::sleep(Duration::from_millis(1));
                    replies.extend(t.take_replies());
                }
                replies
            };
            let see = |t: &Terminal| {
                let (w, h) = t.screen.size_px();
                let pixels: Vec<u32> = (0..w * h).map(|i| t.screen.pixel_at(i % w, i / w)).collect();
                let rows: Vec<String> = (0..t.screen.rows()).map(|y| Screen::row_text(t.screen.row(y))).collect();
                (rows, pixels)
            };
            let start = || {
                let kept: Vec<(&str, &[u8])> = files.iter().copied().chain([("green.jxl", green)]).collect();
                let (dir, t, gate) = stuck("order", &kept);
                drop(gate);
                (dir, t)
            };
            let (dir, mut one) = start();
            let mut replies = Vec::new();
            for what in &said {
                one.feed(what);
                replies.extend(answers(&mut one));
            }
            let (rows, pixels) = see(&one);
            done(&dir);
            let (dir, mut all) = start();
            let mut rest = &said.concat()[..];
            while !rest.is_empty() {
                let (piece, after) = rest.split_at((any(1 << 17) + 1).min(rest.len()));
                all.feed(piece);
                rest = after;
                if any(3) == 0 {
                    all.poll(Instant::now());
                }
            }
            let text = |r: &[u8]| String::from_utf8_lossy(r).into_owned();
            assert_eq!(text(&answers(&mut all)), text(&replies), "round {round}");
            let (rows_all, pixels_all) = see(&all);
            assert_eq!(rows_all, rows, "round {round}");
            assert_eq!(pixels_all.iter().zip(&pixels).filter(|(a, b)| a != b).count(), 0, "round {round}: pixels");
            assert!(pixels.iter().filter(|p| [0xFF0000, 0xFF].contains(*p)).count() > 10_000, "something is drawn");
            done(&dir);
        }
    }

    /// A picture and its mask are both there, though what was kept of the
    /// pictures before had to go to make room for one of them.
    #[test]
    fn a_picture_and_its_mask_are_read_together() {
        let ppm = b"P6 1 1 255 \xff\0\0";
        let (dir, mut t, gate) =
            stuck("mask", &[("a.ppm", ppm), ("none.pbm", b"P4 1 1 \x00"), ("all.pbm", b"P4 1 1 \x80")]);
        drop(gate);
        let whole = |t: &mut Terminal| until(t, |t| (!t.showing()).then(|| t.screen.pixel_at(0, 0)));
        say(&mut t, "C;DrawPPM;MFILE=all.pbm;a.ppm");
        assert_eq!(whole(&mut t), 0xFF0000);
        t.feed(b"\x1b[2J");
        say(&mut t, "C;DrawPPM;MFILE=none.pbm;a.ppm");
        assert_eq!(whole(&mut t), 0);
        let large = (Kind::Font, "large".to_string());
        t.syncterm.kept.add(vec![(Some(Ready::Font(vec![0; super::super::KEPT + 1].into())), large.clone())]);
        t.syncterm.kept.remove(&(Kind::Ppm, "a.ppm".into()));
        say(&mut t, "C;DrawPPM;MFILE=none.pbm;a.ppm");
        assert_eq!((whole(&mut t), t.syncterm.kept.has(&large)), (0, false));
        done(&dir);
    }

    /// Without a thread (the web) it is all done where it is asked.
    #[test]
    fn without_a_thread_it_is_done_at_once() {
        let (dir, mut t, _) = stuck("here", &[]);
        t.syncterm.keeper = Some(Keeper::here(Some(dir.clone()), 1 << 20));
        let sound = wav(8000);
        send(&mut t, "a.wav", &sound);
        assert_eq!(std::fs::read(dir.join("a.wav")).unwrap(), sound);
        say(&mut t, "A;Load;S=1;a.wav");
        say(&mut t, "A;Queue;S=1;C=2");
        assert_eq!(plays(&mut t), Some(vec![(2, 44100)]));
        say(&mut t, "C;L;*");
        t.feed(b"\x1b[=7;2n");
        assert_eq!(t.take_replies(), [&list(&[("a.wav", &sound)]), &b"\x1b[=7;2;1n"[..]].concat());
        send(&mut t, "a.ppm", b"P6 1 1 255 \xff\x00\x00");
        say(&mut t, "C;DrawPPM;ZX=640;ZY=400;a.ppm");
        t.feed(b"x");
        assert_eq!((row(&t).as_str(), t.screen.pixel_at(100, 100), t.showing()), ("x", 0xFF0000, false));
        done(&dir);
    }

    /// A file that is looked at is not polled as a call is: nothing in it waits.
    #[test]
    fn a_file_that_is_looked_at_waits_for_nothing() {
        let files = pictures(400);
        let (dir, mut t, _) = stuck("looked", &[("red", &files[0].1)]);
        t.syncterm.keeper = None;
        t.syncterm.at_once = true;
        say(&mut t, "C;DrawPPM;red");
        t.feed(b"\x1b[|MFT60A\x0e");
        say(&mut t, "A;Synth;S=1;F=440;T=1000");
        say(&mut t, "A;Queue;S=1;C=2");
        say(&mut t, "A;Wait;C=2");
        say(&mut t, &format!("C;DrawPPMBlob;DY=200;{}", BASE64.encode(&files[1].1)));
        t.feed(b"x");
        let at = |x, y| t.screen.pixel_at(x, y);
        assert_eq!((at(9, 9), at(9, 209), row(&t).as_str(), t.showing()), (0xFF0000, 0x0000FF, "x", false));
        done(&dir);
    }

    /// What waited for a picture may be all a fast line brought meanwhile: it
    /// is shown a few milliseconds at a time, to its end.
    #[test]
    fn what_waited_is_shown_a_little_at_a_time() {
        let (dir, mut t, gate) = stuck("backlog", &[("red", &pictures(8)[0].1)]);
        say(&mut t, "C;DrawPPM;red");
        let lines: Vec<String> = (0..30_000).map(|i| format!("{i}\r\n")).collect();
        t.feed(lines.concat().as_bytes());
        t.feed(b"end");
        drop(gate);
        let turns = std::cell::Cell::new(0);
        until(&mut t, |t| {
            turns.set(turns.get() + usize::from(!row(t).trim().is_empty()));
            (!t.showing()).then_some(())
        });
        assert!(turns.get() > 1, "all at once");
        let last = |y| Screen::row_text(t.screen.row(y)).trim_end().to_string();
        assert_eq!((last(0), last(23), last(24)), ("29976".into(), "29999".into(), "end".into()));
        done(&dir);
    }

    /// What may wait is bounded: a disk that stands still has the newest
    /// dropped, and what came before is kept.
    #[test]
    fn what_waits_for_a_disk_that_stands_still_is_bounded() {
        let (dir, mut t, gate) = stuck("waits", &[]);
        let large = vec![7; 15 << 20];
        for name in ["a", "b", "c", "d"] {
            send(&mut t, name, &large);
        }
        send(&mut t, "small", b"x");
        drop(gate);
        t.syncterm.keeper().ask(0, |cache| cache.write_all()).recv().unwrap();
        let mut names: Vec<String> = cached_files(&dir).into_iter().map(|f| f.0).collect();
        names.sort();
        assert_eq!(names, ["a", "b", "c", "small"]);
        done(&dir);
    }

    /// Short things a disk that stands still never gets to take memory too: so
    /// many are kept and no more. The BBS still gets an answer to each it asked
    /// for, and when the disk is back all is as it was.
    #[test]
    fn short_things_that_wait_are_bounded() {
        let (dir, mut t, gate) = stuck("short", &[("a.wav", &wav(80))]);
        let room = 1 << 20;
        t.syncterm.keeper().tell(WAITING - room, |_| ());
        for _ in 0..5000 {
            say(&mut t, "C;L;a*");
        }
        for _ in 0..50_000 {
            say(&mut t, "A;Load;S=1;a.wav");
            say(&mut t, "A;Queue;S=1;C=2");
            t.feed(b"\x1b[=7;2n");
        }
        assert!(t.syncterm.places.len() < 25_000, "{} replies", t.syncterm.places.len());
        assert!(t.syncterm.later.len() < 25_000, "{} said about sound", t.syncterm.later.len());
        assert!(t.syncterm.keeper().waiting.load(Relaxed) <= WAITING);
        drop(gate);
        let mut got = Vec::new();
        while !t.syncterm.places.is_empty() || t.syncterm.sound_to_come() {
            t.poll(Instant::now());
            got.extend(t.take_replies());
            std::thread::sleep(Duration::from_millis(1));
        }
        let count = |got: &[u8], what: &[u8]| got.windows(what.len()).filter(|w| *w == what).count();
        assert_eq!(count(&got, b"\x1b[=7;2;"), 50_000);
        assert_eq!(count(&got, b"\x1b_SyncTERM:C;L\n"), 5000);
        assert!(count(&got, b"a.wav\t") >= 1000);
        let _ = t.take_events();
        say(&mut t, "A;Load;S=3;a.wav");
        say(&mut t, "A;Queue;S=3;C=4");
        assert_eq!(until(&mut t, plays), [(4, 441)]);
        done(&dir);
    }

    /// A sound that could not be taken in leaves its slot empty: what was there
    /// before is not what the BBS plays next.
    #[test]
    fn a_dropped_sound_does_not_play_as_the_one_before_it() {
        let (dir, mut t, gate) = stuck("dropped", &[]);
        drop(gate);
        let load = |t: &mut Terminal, frames: usize| {
            say(t, &format!("A;LoadBlob;S=1;{}", BASE64.encode(&wav(frames))));
        };
        load(&mut t, 80);
        until(&mut t, |t| (!t.syncterm.sound_to_come()).then_some(()));
        let gate = stick(&mut t);
        t.syncterm.keeper().tell(WAITING, |_| ());
        load(&mut t, 160);
        say(&mut t, "A;Queue;S=1;C=4");
        drop(gate);
        while t.syncterm.keeper().waiting.load(Relaxed) > 0 {
            std::thread::yield_now();
        }
        load(&mut t, 240);
        say(&mut t, "A;Queue;S=1;C=6");
        assert_eq!(plays_of(&mut t, 1), [(6, 1323)]);
        // And so it is when what is said about sound is too much, once what
        // was said before that is done.
        load(&mut t, 80);
        say(&mut t, "A;Load;S=2;none.wav");
        until(&mut t, |t| (!t.syncterm.sound_to_come()).then_some(()));
        let gate = stick(&mut t);
        say(&mut t, "A;Load;S=2;none.wav");
        say(&mut t, "A;Queue;S=1;C=7");
        let junk = "x".repeat(1 << 20);
        (0..17).for_each(|_| say(&mut t, &format!("A;Volume;{junk}")));
        load(&mut t, 160);
        say(&mut t, "A;Queue;S=1;C=8");
        drop(gate);
        until(&mut t, |t| (!t.syncterm.sound_to_come()).then_some(()));
        say(&mut t, "A;Queue;S=1;C=9");
        load(&mut t, 240);
        say(&mut t, "A;Queue;S=1;C=10");
        assert_eq!(plays_of(&mut t, 2), [(7, 441), (10, 1323)]);
        done(&dir);
    }

    /// A file in pieces too large for memory goes to the disk as it comes, out
    /// of the BBS's sight until it is whole.
    #[test]
    fn a_large_file_in_pieces_does_not_stay_in_memory() {
        let (dir, mut t, gate) = stuck("large", &[]);
        drop(gate);
        let file: Vec<u8> = (0..20u32 << 20).map(|i| (i % 251) as u8).collect();
        let aside = t.syncterm.keeper().ask(0, |cache| cache.staged("a/big.wav", "part")).recv().unwrap();
        std::fs::create_dir_all(dir.join(STAGING)).unwrap();
        std::fs::write(&aside, b"left there").unwrap();
        for (i, piece) in file.chunks(1 << 20).enumerate() {
            assert!(!dir.join("a").exists());
            say(&mut t, &format!("C;Append;a/big.wav;{};{};{}", i << 20, file.len(), BASE64.encode(piece)));
            let here = t.syncterm.keeper().ask(0, |cache| cache.unwritten()).recv().unwrap();
            assert!(here <= UNWRITTEN, "{here} bytes");
        }
        let read = t.syncterm.keeper().ask(0, |cache| cache.read("a/big.wav")).recv().unwrap();
        say(&mut t, &format!("C;Append;never;0;{};{}", 40 << 20, BASE64.encode(&file[..17 << 20])));
        t.syncterm.keeper().ask(0, |_| ()).recv().unwrap();
        assert_eq!(std::fs::read_dir(dir.join(STAGING)).unwrap().count(), 1);
        drop(t);
        crate::syncterm::finish(Duration::from_secs(10));
        assert!(read.is_ok_and(|read| read == file) && std::fs::read(dir.join("a/big.wav")).unwrap() == file);
        assert_eq!(std::fs::read_dir(dir.join(STAGING)).unwrap().count(), 0);
        done(&dir);
    }

    /// A large file in pieces that is given up, or started again, leaves
    /// nothing of itself on the disk.
    #[test]
    fn a_large_file_given_up_leaves_nothing() {
        let (dir, mut t, gate) = stuck("given-up", &[]);
        drop(gate);
        let piece = BASE64.encode(&vec![7u8; UNWRITTEN + 1]);
        let more = UNWRITTEN + 1;
        let kept = |t: &mut Terminal| {
            t.syncterm.keeper().ask(0, |_| ()).recv().unwrap();
            std::fs::read_dir(dir.join(STAGING)).map_or(0, |d| d.count())
        };
        for (last, why) in [
            (format!("C;Append;big;{};{};eA==", more + 9, more * 2), "a piece out of its turn"),
            (format!("C;Append;big;{more};{};*", more * 2), "a piece whose data is bad"),
            (format!("C;Append;big;0;{};eA==", more * 2), "started again"),
        ] {
            say(&mut t, &format!("C;Append;big;0;{};{piece}", more * 2));
            assert_eq!(kept(&mut t), 1, "{why}: it was on the disk");
            say(&mut t, &last);
            assert_eq!(kept(&mut t), 0, "{why}");
        }
        done(&dir);
    }

    /// A name as long as a disk takes is stored like any other.
    #[test]
    fn a_long_name_is_stored() {
        let (dir, _) = scratch("long-name");
        let mut cache = Cache::new(Some(dir.clone()), 1 << 20, None, Default::default());
        for name in ["n".repeat(255), "%".repeat(100)] {
            cache.store(&[&name, "eA=="]);
            cache.write_all();
            assert_eq!(std::fs::read(dir.join(&name)).unwrap(), b"x");
        }
        drop(cache);
        done(&dir);
    }

    /// Hanging up waits for nothing, and what came is on the disk soon after;
    /// the next call to the same BBS sees it. Sounds nobody will hear are not
    /// worked out.
    #[test]
    fn what_came_before_a_hang_up_is_kept() {
        let (dir, mut t, gate) = stuck("hangup", &[]);
        let sound = wav(80);
        send(&mut t, "a.wav", &sound);
        say(&mut t, "A;Load;S=1;a.wav");
        say(&mut t, "C;L");
        drop(t);
        assert!(!dir.join("a.wav").exists());
        // (The call before is still at it when the next is dialed.)
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(gate);
        });
        let mut next = SyncTerm { cache_dir: Some(dir.clone()), ..Default::default() };
        let mut s = Screen::new(80, 25, 0);
        assert_eq!(apc(&mut next, &mut s, "SyncTERM:C;L"), list(&[("a.wav", &sound)]));
        later.join().unwrap();
        assert_eq!(std::fs::read_dir(dir.join(STAGING)).unwrap().count(), 0);
        done(&dir);
    }

    /// Something that goes wrong on the cache's thread costs only what it was
    /// for: what was asked after it is done, and the cache is still there. And
    /// should the thread be gone all the same, there is another.
    #[test]
    fn the_cache_outlives_what_goes_wrong_in_it() {
        let (dir, mut t, gate) = stuck("goes-wrong", &[("old", b"old")]);
        let wrong = t.syncterm.keeper().ask(0, |_| panic!("on purpose"));
        send(&mut t, "new", b"new");
        say(&mut t, "C;L");
        drop(gate);
        let replies = |t: &mut Terminal| until(t, |t| Some(t.take_replies()).filter(|r| !r.is_empty()));
        let both = list(&[("new", b"new"), ("old", b"old")]);
        assert_eq!(String::from_utf8(replies(&mut t)), String::from_utf8(both.clone()));
        assert!(wrong.recv().is_err());

        let (wake, woken) = channel();
        t.syncterm.open(move || wake.send(()).unwrap());
        t.syncterm.keeper().jobs = None;
        let begun = Instant::now();
        while !t.syncterm.keeper.as_ref().unwrap().thread.as_ref().unwrap().is_finished() {
            assert!(begun.elapsed() < Duration::from_secs(10));
        }
        say(&mut t, "C;L");
        woken.recv_timeout(Duration::from_secs(10)).expect("the window is still told");
        assert_eq!(String::from_utf8(replies(&mut t)), String::from_utf8(both));
        done(&dir);
    }

    /// On Windows a program that looks at every new file (for viruses) may keep
    /// it from its name for a moment: it is tried again, for a while. Once that
    /// was no help, the next is tried once, until one succeeds.
    #[test]
    fn a_file_held_for_a_moment_still_gets_its_name() {
        let held = || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        let (mut naming, mut tries) = (Naming::default(), 0);
        let mut third = |naming: &mut Naming, try_again| {
            tries = 0;
            let done = naming.again(try_again, || {
                tries += 1;
                if tries < 3 { held() } else { Ok(()) }
            });
            (done.is_ok(), tries)
        };
        assert_eq!(third(&mut naming, true), (true, 3));
        assert_eq!(third(&mut naming, false), (false, 1), "nothing there holds a file so");
        let (begun, mut tries) = (Instant::now(), 0);
        let mut never = |naming: &mut Naming| {
            tries = 0;
            let _ = naming.again(true, || {
                tries += 1;
                held()
            });
            tries
        };
        assert_eq!((never(&mut naming), never(&mut naming)), (6, 1));
        assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
        assert!(naming.again(true, || Ok(())).is_ok());
        assert_eq!(never(&mut naming), 6);
        // Another error is no moment's.
        let mut tries = 0;
        let gone = naming.again(true, || {
            tries += 1;
            Err(std::io::ErrorKind::NotFound.into())
        });
        assert_eq!((gone.is_err(), tries), (true, 1));
    }

    /// The window is told once that there are answers, however many come before
    /// it looks; and again of the next one after it did.
    #[test]
    fn the_window_is_told_once_until_it_looks() {
        let (dir, mut t, _) = stuck("told", &[("a.wav", &wav(80))]);
        let told = Arc::new(AtomicUsize::new(0));
        let tell = told.clone();
        t.syncterm.open(move || _ = tell.fetch_add(1, Relaxed));
        let round = |t: &mut Terminal| {
            for _ in 0..100 {
                say(t, "A;Load;S=1;a.wav");
            }
            let (all, asked) = channel();
            t.syncterm.keeper().tell(0, move |_| all.send(()).unwrap());
            asked.recv().unwrap();
        };
        round(&mut t);
        assert_eq!(told.load(Relaxed), 1);
        until(&mut t, |t| (!t.syncterm.sound_to_come()).then_some(()));
        let before = told.load(Relaxed);
        round(&mut t);
        assert_eq!(told.load(Relaxed), before + 1);
        done(&dir);
    }

    /// A call that never ends its writing (its disk stands still) is waited for
    /// once, and not again at each list, nor by the call after.
    #[test]
    fn a_call_that_never_ends_is_waited_for_once() {
        let (dir, t, gate) = stuck("never-ends", &[("a", b"a")]);
        drop(t);
        let begun = Instant::now();
        let mut cache = Cache::new(Some(dir.clone()), 1 << 20, None, Default::default());
        assert!(begun.elapsed() >= LAST_CALL, "{:?}", begun.elapsed());
        let begun = Instant::now();
        for _ in 0..3 {
            assert_eq!(cache.list("*"), list(&[("a", b"a")]));
        }
        drop(Cache::new(Some(dir.clone()), 1 << 20, None, Default::default()));
        assert!(begun.elapsed() < LAST_CALL, "{:?}", begun.elapsed());
        // (The program's end still waits for it, in case.)
        let begun = Instant::now();
        wait_for_ended(None, Duration::from_millis(50), &false.into());
        assert!(begun.elapsed() >= Duration::from_millis(50));
        drop(gate);
        done(&dir);
    }

    /// There is never part of a file under its name, whenever it is looked at,
    /// and with two calls to the BBS that are both sent it.
    #[test]
    fn a_file_is_never_there_by_half() {
        let (dir, mut t, gate) = stuck("half", &[]);
        drop(gate);
        let mut other = Terminal::new(80, 25, 0);
        other.syncterm.cache_dir = Some(dir.clone());
        let over = Arc::new(AtomicBool::new(false));
        let (path, stop) = (dir.join("a"), over.clone());
        let looked = std::thread::spawn(move || {
            let mut seen = 0;
            while !stop.load(Relaxed) {
                if let Ok(bytes) = std::fs::read(&path) {
                    assert!(bytes.len() == 3 << 20 && bytes.iter().all(|&b| b == bytes[0]), "{} bytes", bytes.len());
                    seen += 1;
                }
            }
            seen
        });
        for i in 0..20 {
            let all = [(&mut t, i), (&mut other, 100 + i)].map(|(t, what)| {
                send(t, "a", &vec![what; 3 << 20]);
                t.syncterm.keeper().ask(0, |cache| cache.write_all())
            });
            all.into_iter().for_each(|written| written.recv().unwrap());
        }
        over.store(true, Relaxed);
        assert!(looked.join().expect("half a file") > 0);
        done(&dir);
    }

    /// The sums the BBS may ask for are taken before it does, and are on the
    /// disk for the next call; a file that came this call has its own already.
    #[test]
    fn sums_are_taken_beforehand() {
        let (dir, mut t, gate) = stuck("sums", &[("old", b"old")]);
        send(&mut t, "new", b"new");
        drop(gate);
        until(&mut t, |t| t.syncterm.keeper().ask(0, |c| (c.sums.len() == 2).then_some(())).recv().unwrap());
        drop(t);
        crate::syncterm::finish(Duration::from_secs(10));
        let sums = Records::load(&dir).sums;
        for name in ["old", "new"] {
            let (size, time) = stamp(&std::fs::metadata(dir.join(name)).unwrap());
            assert_eq!(sums[name], (size, time, format!("{:x}", md5::compute(name))));
        }
        done(&dir);
    }
}
