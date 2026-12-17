//! File transfers: ZMODEM here, XMODEM and YMODEM in [`crate::xmodem`], and
//! Kermit in [`crate::kermit`].
//!
//! ZMODEM transfers drive the caller-owned state machines of the
//! `zmodem2` crate with file I/O, progress tracking and timeouts.
//!
//! A [`Transfer`] is fed raw (post-telnet) bytes from the remote and appends
//! the bytes it wants sent to an output buffer, so it works the same over
//! telnet, raw TCP and SSH.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Result, bail};
use zmodem2::{Action, Event, FileInfo, Position, Receiver, Sender};

pub use crate::kermit::Kermit;
pub use crate::xmodem::{XyProtocol, XyReceive, XySend};

/// `ZPAD ZPAD ZDLE 'B' "00"`: the hex ZRQINIT header a sender (`sz`) opens with.
pub const ZRQINIT: &[u8] = b"**\x18B00";
/// `ZPAD ZPAD ZDLE 'B' "01"`: the hex ZRINIT header a waiting receiver (`rz`) sends.
pub const ZRINIT: &[u8] = b"**\x18B01";
/// Ten CANs then ten backspaces: makes the other end abandon a session.
pub const CANCEL: &[u8] = b"\x18\x18\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08\x08\x08";

/// Wait this long for input before nudging the other side.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);
/// Give up after this many consecutive timeouts.
pub(crate) const MAX_TIMEOUTS: u32 = 6;
/// ZRQINITs a sender sends before giving up on a receiver: Synchronet's
/// `max_errors` (9) and the first (sbbs3/zmodem.c `zmodem_send_file`).
const MAX_ZRQINITS: u32 = 10;
pub(crate) const MAX_FILE_SIZE: u64 = u32::MAX as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Finished; lists the files saved (download) or sent (upload).
    Completed(Vec<PathBuf>),
    /// An upload finished, but the BBS did not take some of the files (it
    /// has them already, or does not want them).
    Refused {
        sent: Vec<PathBuf>,
        refused: Vec<PathBuf>,
    },
    /// Finished, but some files were passed over and the rest went on,
    /// as SyncTERM's batches do: files that could not be saved here (a
    /// download) or read here (an upload), with why; for an upload, also
    /// those the BBS did not take.
    Skipped {
        /// Saved (a download) or sent (an upload).
        done: Vec<PathBuf>,
        /// The files' names, and why each was passed over.
        skipped: Vec<(String, String)>,
    },
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub direction: Direction,
    pub file_name: String,
    pub file_bytes: u64,
    pub file_size: Option<u64>,
    pub files_done: usize,
    /// Files still waiting to be sent (uploads only).
    pub files_queued: usize,
    pub file_started: Instant,
    /// Where a resumed download picked up, if it was resumed.
    pub resumed_at: Option<u64>,
}

impl Progress {
    pub(crate) fn new(direction: Direction) -> Progress {
        Progress {
            direction,
            file_name: String::new(),
            file_bytes: 0,
            file_size: None,
            files_done: 0,
            files_queued: 0,
            file_started: Instant::now(),
            resumed_at: None,
        }
    }

    /// Average speed of the current file in bytes per second (of what
    /// came this time, for a resumed download).
    pub fn rate(&self) -> f64 {
        let secs = self.file_started.elapsed().as_secs_f64();
        let bytes = self.file_bytes.saturating_sub(self.resumed_at.unwrap_or(0));
        if secs > 0.0 { bytes as f64 / secs } else { 0.0 }
    }
}

/// How much a sender puts out in one go when the line has not said how
/// much room it has (see [`Transfer::set_line`]).
pub(crate) const DEFAULT_ROOM: usize = 256 * 1024;

/// State shared by both directions.
pub(crate) struct Common {
    pub(crate) pending: Vec<u8>,
    pub(crate) progress: Progress,
    pub(crate) outcome: Option<Outcome>,
    pub(crate) last_input: Instant,
    pub(crate) timeouts: u32,
    pub(crate) cancelled: bool,
    /// How many bytes a sender may put out now: the line's room.
    pub(crate) room: usize,
    /// Bytes put out that the line has not sent yet.
    pub(crate) unsent: u64,
    /// A sender stopped at the room, with more to put out: it goes on when
    /// the line has sent some (see [`Transfer::held`]).
    pub(crate) held: bool,
    /// The line took more of what is sent since the last tick.
    flowed: bool,
    /// CANs in a row so far, across reads.
    cans: usize,
}

impl Common {
    pub(crate) fn new(direction: Direction) -> Common {
        Common {
            pending: Vec::new(),
            progress: Progress::new(direction),
            outcome: None,
            last_input: Instant::now(),
            timeouts: 0,
            cancelled: false,
            room: DEFAULT_ROOM,
            unsent: 0,
            held: false,
            flowed: false,
            cans: 0,
        }
    }

    pub(crate) fn input(&mut self, data: &[u8]) {
        self.pending.extend_from_slice(data);
        if !data.is_empty() {
            self.last_input = Instant::now();
            self.timeouts = 0;
        }
    }

    /// Where in `data` the fifth CAN in a row ends, counting those at the
    /// end of the last read. That is how `sz`, `rz` and SEXYZ end a session
    /// on any error (ZMODEM spec 7.2); a CAN in ZMODEM data is always
    /// escaped, so five never come in a row otherwise.
    fn five_cans(&mut self, data: &[u8]) -> Option<usize> {
        for (i, &b) in data.iter().enumerate() {
            if b == 0x18 {
                self.cans += 1;
                if self.cans >= 5 {
                    self.cans = 0;
                    return Some(i + 1);
                }
            } else {
                self.cans = 0;
            }
        }
        None
    }

    /// The line took more of what is sent: the other side is there,
    /// though a streaming receiver says nothing until the end.
    pub(crate) fn alive(&mut self) {
        self.flowed = true;
        self.timeouts = 0;
    }

    /// True when the timeout elapsed; sets a failure once too many have.
    fn timed_out(&mut self, now: Instant) -> bool {
        if std::mem::take(&mut self.flowed) {
            self.last_input = now;
        }
        if self.outcome.is_some() || now.duration_since(self.last_input) < TIMEOUT {
            return false;
        }
        self.last_input = now;
        self.timeouts += 1;
        if self.timeouts >= MAX_TIMEOUTS {
            self.outcome = Some(Outcome::Failed("the other side stopped responding".into()));
        }
        true
    }

    pub(crate) fn aborted(&mut self) {
        let outcome = if self.cancelled { Outcome::Cancelled } else { Outcome::Failed("cancelled by the BBS".into()) };
        self.outcome.get_or_insert(outcome);
    }

    /// Bytes left after the session ended, to hand back to the terminal.
    fn leftover(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

/// Downloads are written under this suffix until they are complete, so an
/// interrupted one can be resumed when the BBS sends the file again.
pub const PARTIAL_SUFFIX: &str = ".part";
/// Beside a `.part`, what it is part of: the size and date the BBS gave,
/// and which BBS. Only a file that matches all three is resumed.
pub const PARTIAL_INFO_SUFFIX: &str = ".part.info";
/// Copies of a name tried (`name (1).ext` ...) before giving up.
const MAX_COPIES: usize = 10_000;
/// Partial ZMODEM downloads of one name looked at for one to resume.
const MAX_PARTS_RESUMED: usize = 100;

/// Why a file operation failed, in words: the system's message without
/// its error number ("Permission denied").
pub fn why(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) if s.ends_with(')') => s[..i].to_string(),
        _ => s,
    }
}

/// A file's name for a notice: its name, not its path (the folder is said
/// elsewhere), cut short, so the reason around it is read first.
pub fn short_name(path: &Path) -> String {
    let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
    let mut short: String = name.chars().take(40).collect();
    if short.len() < name.len() {
        short.push('\u{2026}');
    }
    short
}

/// What went wrong with a file, the reason first (a notice is read a page
/// at a time): "Permission denied, opening notes.txt".
pub(crate) fn failed_on(e: &std::io::Error, doing: &str, path: &Path) -> String {
    format!("{}, {doing} {}", why(e), short_name(path))
}

/// The `.info` beside a `.part`.
fn info_path(part: &Path) -> PathBuf {
    let mut p = part.as_os_str().to_owned();
    p.push(".info");
    PathBuf::from(p)
}

/// The `n`th `.part` a ZMODEM download of `name` may be written to:
/// `name.part`, then `name (1).part` ... (as [`unique_path`] numbers them).
fn part_path(dir: &Path, name: &str, n: usize) -> PathBuf {
    if n == 0 { dir.join(format!("{name}{PARTIAL_SUFFIX}")) } else { dir.join(format!("{name} ({n}){PARTIAL_SUFFIX}")) }
}

/// Open `path` to write, held: no other download (a call in another tab,
/// or another BadTerm) writes into a `.part` one holds. None when another
/// holds it. Where the disk cannot lock files at all, it is used unheld,
/// as before there were locks. (Read and write, not append: Windows locks
/// and cuts short only a file opened so.)
fn open_held(path: &Path, create: bool) -> std::io::Result<Option<File>> {
    let f = fs::OpenOptions::new().read(true).write(true).create(create).truncate(false).open(path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => {
            log::debug!("cannot lock {}: {e}", path.display());
            Ok(Some(f))
        }
    }
}

/// Where a ZMODEM download of `name` (what `info` says) is written, and
/// from where: a `.part` of this same file left by an interrupted download
/// (more of it to come) is resumed; otherwise the first `.part` that no
/// other download holds, started over. Each download holds its `.part`
/// until it closes it, so two calls bringing files of the same name at
/// once each write their own.
fn open_partial(dir: &Path, name: &str, size: Option<u64>, info: &str) -> std::io::Result<(File, PathBuf, u64)> {
    fs::create_dir_all(dir)?;
    for n in 0..MAX_PARTS_RESUMED {
        let part = part_path(dir, name, n);
        if !part.is_file() || fs::read_to_string(info_path(&part)).ok().as_deref() != Some(info) {
            continue;
        }
        let Ok(Some(mut f)) = open_held(&part, false) else { continue };
        let have = f.metadata()?.len();
        if size.is_some_and(|s| have > 0 && have < s && have <= u64::from(u32::MAX)) {
            f.seek(SeekFrom::End(0))?;
            return Ok((f, part, have));
        }
    }
    let mut first_error = None;
    for n in 0..MAX_COPIES {
        let part = part_path(dir, name, n);
        let existed = part.exists();
        match open_held(&part, true) {
            Ok(Some(f)) => {
                f.set_len(0)?;
                fs::write(info_path(&part), info)?;
                return Ok((f, part, 0));
            }
            Ok(None) => {}
            // One left that cannot be written (a folder of that name, or
            // a file not ours): the next.
            Err(e) if existed => {
                first_error.get_or_insert(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(first_error.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("too many copies of {name}"))
    }))
}

/// What a `.part` file is part of (see [`PARTIAL_INFO_SUFFIX`]).
fn partial_info(size: Option<u64>, modified: Option<u32>, origin: &str) -> String {
    let size = size.map(|s| s.to_string()).unwrap_or_default();
    let modified = modified.map(|m| m.to_string()).unwrap_or_default();
    format!("size={size}\nmodified={modified}\nfrom={origin}\n")
}

/// What to tell the sender about the file it just announced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// Send it, from here.
    At(u32),
    /// Skip it (ZSKIP): it cannot be saved here.
    Skip,
}

pub struct Download {
    /// Boxed: it holds ZedZap's 8K buffer.
    rx: Box<Receiver>,
    dir: PathBuf,
    /// The BBS the files come from, so a `.part` left by another BBS's
    /// file of the same name is not taken for this one.
    origin: String,
    /// The file being written (its `.part`, held), and its name once complete.
    file: Option<(BufWriter<File>, PathBuf, String)>,
    /// Its date, as the BBS gave it.
    modified: Option<u32>,
    /// What to tell the sender about the file just announced, once the
    /// receiver has room to say so.
    answer: Option<Answer>,
    saved: Vec<PathBuf>,
    /// Files that could not be saved here, and why: skipped.
    skipped: Vec<(String, String)>,
    c: Common,
}

impl Download {
    pub fn new(dir: PathBuf) -> Result<Download> {
        // TCP and SSH are reliable and flow-controlled, so let the sender
        // stream without per-buffer acknowledgements.
        let mut rx = Box::new(Receiver::with_flow_control(0, true).map_err(|e| anyhow::anyhow!("{e}"))?);
        // Decide where each file starts: a partial one is resumed.
        rx.set_manual_file_accept(true);
        Ok(Download {
            rx,
            dir,
            origin: String::new(),
            file: None,
            modified: None,
            answer: None,
            saved: Vec::new(),
            skipped: Vec::new(),
            c: Common::new(Direction::Download),
        })
    }

    /// For a download the BBS's sender started (its ZRQINIT seen, and fed
    /// next): the ZRQINIT is answered with one ZRINIT, as SyncTERM and `rz`
    /// answer it, not two. (`sz`, holding a second ZRINIT after its ZFILE,
    /// throws away what comes next up to a `*`: a cancel, for one.)
    pub fn answering_sender(mut self) -> Download {
        if let Action::WriteWire(b) = self.rx.poll() {
            let n = b.len();
            self.rx.wire_written(n);
        }
        self
    }

    /// The BBS the files come from (its address), for resuming.
    pub fn with_origin(mut self, origin: &str) -> Download {
        self.origin = origin.to_string();
        self
    }

    fn fail(&mut self, msg: String) {
        self.c.outcome.get_or_insert(Outcome::Failed(msg));
        let _ = self.rx.abort();
    }

    /// Open the file the sender announced, as a `.part` (see
    /// [`open_partial`]): resumed, or new. Returns what to tell the sender:
    /// where to start, or to skip a file that cannot be saved here (the
    /// batch goes on, as SyncTERM's does: sbbs3/zmodem.c `zmodem_recv_files`).
    fn open(&mut self, wire_name: &[u8], size: Option<u64>, modified: Option<u32>) -> Answer {
        self.close();
        let name = sanitize_file_name(wire_name);
        let info = partial_info(size, modified, &self.origin);
        let p = &mut self.c.progress;
        p.file_name = name.clone();
        p.file_size = size;
        p.file_bytes = 0;
        p.resumed_at = None;
        p.file_started = Instant::now();
        match open_partial(&self.dir, &name, size, &info) {
            Ok((f, part, offset)) => {
                self.file = Some((BufWriter::new(f), part, name));
                self.modified = modified;
                p.file_bytes = offset;
                p.resumed_at = (offset > 0).then_some(offset);
                Answer::At(offset as u32)
            }
            Err(e) => {
                log::warn!("skipping {name}: cannot save it in {}: {e}", self.dir.display());
                self.skipped.push((name, why(&e)));
                Answer::Skip
            }
        }
    }

    /// Finish writing the current file. A complete one gets its own name
    /// (never replacing a file); an incomplete one stays as `name.part`.
    fn close_file(&mut self, complete: bool) -> Option<PathBuf> {
        let (mut f, part, name) = self.file.take()?;
        if let Err(e) = f.flush() {
            self.fail(failed_on(&e, "writing", Path::new(&name)));
            return None;
        }
        // (Closing it lets it go for another download.)
        drop(f);
        if !complete {
            return None;
        }
        let _ = fs::remove_file(info_path(&part));
        match unique_path(&self.dir, &name).and_then(|dest| fs::rename(&part, &dest).map(|()| dest)) {
            Ok(dest) => {
                set_date(&dest, self.modified.map(u64::from));
                Some(dest)
            }
            Err(e) => {
                self.fail(failed_on(&e, "saving", Path::new(&name)));
                None
            }
        }
    }

    fn close(&mut self) {
        self.close_file(false);
    }

    fn pump(&mut self, out: &mut Vec<u8>) {
        loop {
            match self.rx.poll() {
                Action::WriteWire(b) => {
                    out.extend_from_slice(b);
                    let n = b.len();
                    self.rx.wire_written(n);
                }
                Action::WriteFile(b) => {
                    let n = b.len();
                    let written = match &mut self.file {
                        Some((f, _, _)) => f.write_all(b),
                        None => Ok(()),
                    };
                    if let Err(e) = written {
                        let name = self.c.progress.file_name.clone();
                        self.fail(failed_on(&e, "writing", Path::new(&name)));
                        continue;
                    }
                    self.c.progress.file_bytes += n as u64;
                    if let Err(e) = self.rx.file_written(n) {
                        log::debug!("zmodem file_written: {e}");
                    }
                }
                Action::Event(Event::FileStarted(info)) => {
                    let name = info.name.to_vec();
                    let size = info.size.map(|s| u64::from(s.get()));
                    let modified = info.modified;
                    self.answer = Some(self.open(&name, size, modified));
                }
                Action::Event(Event::FileCompleted) => {
                    let path = self.close_file(true);
                    self.saved.extend(path);
                    self.c.progress.files_done += 1;
                }
                Action::Event(Event::SessionCompleted) => {
                    self.close();
                    let outcome = if self.skipped.is_empty() {
                        Outcome::Completed(self.saved.clone())
                    } else {
                        Outcome::Skipped { done: self.saved.clone(), skipped: self.skipped.clone() }
                    };
                    self.c.outcome.get_or_insert(outcome);
                }
                Action::Event(Event::Aborted) => {
                    self.close();
                    self.c.aborted();
                }
                Action::Idle => {
                    if let Some(answer) = self.answer {
                        let told = match answer {
                            Answer::At(offset) => self.rx.accept_file_at(offset),
                            Answer::Skip => self.rx.skip_file(),
                        };
                        match told {
                            Ok(()) => {
                                self.answer = None;
                                continue;
                            }
                            // Outgoing bytes first.
                            Err(zmodem2::Error::Backpressure) => {}
                            Err(e) => {
                                self.answer = None;
                                self.fail(format!("starting {}: {e}", self.c.progress.file_name));
                            }
                        }
                    }
                    if self.c.outcome.is_some() || self.c.pending.is_empty() {
                        break;
                    }
                    match self.rx.submit_wire(&self.c.pending) {
                        Ok(0) => break,
                        Ok(n) => {
                            self.c.pending.drain(..n);
                        }
                        // What the receiver cannot recover from by asking
                        // again ends the transfer, and says why.
                        Err(
                            e @ (zmodem2::Error::OutOfMemory
                            | zmodem2::Error::InvalidState
                            | zmodem2::Error::MalformedFileName
                            | zmodem2::Error::MalformedFileSize
                            | zmodem2::Error::UnsupportedFeature),
                        ) => {
                            self.c.pending.clear();
                            self.fail(format!("the BBS sent what BadTerm cannot take ({e})"));
                        }
                        Err(e) => {
                            // The receiver has asked for a resend; drop the damaged input.
                            log::debug!("zmodem receive error: {e}");
                            self.c.pending.clear();
                        }
                    }
                }
                _ => break,
            }
        }
    }
}

pub struct Upload {
    /// Boxed, as the receiver is: the engine's buffers are large.
    tx: Box<Sender>,
    queue: VecDeque<PathBuf>,
    file: Option<(File, PathBuf)>,
    /// How far into the file the engine has read: what is sent, once the
    /// line has sent what is queued.
    read_to: u64,
    sent: Vec<PathBuf>,
    /// Files the BBS declined.
    refused: Vec<PathBuf>,
    /// Files that could not be read here, and why: passed over.
    unreadable: Vec<(String, String)>,
    /// Start the next file (or finish) once the outgoing buffer drains.
    advance: bool,
    finishing: bool,
    buf: Vec<u8>,
    /// Nothing on the BBS asked for the files yet: each ZRQINIT goes after
    /// "rz" and Enter, which starts the receiver of a BBS that runs one
    /// (see [`Upload::start_receiver`]).
    start_rz: bool,
    /// ZRQINITs sent: one for each time the receiver was asked to start.
    zrqinits: u32,
    c: Common,
}

impl Upload {
    /// Send `paths`. One that cannot be sent (gone, a folder, too big) is
    /// passed over and the rest go, as with SyncTERM; none at all is an error.
    pub fn new(paths: Vec<PathBuf>) -> Result<Upload> {
        if paths.is_empty() {
            bail!("no files to upload");
        }
        let (mut queue, mut unreadable, mut first_error) = (VecDeque::new(), Vec::new(), None);
        for p in paths {
            match check_upload(&p) {
                Ok(()) => queue.push_back(p),
                Err(e) => {
                    unreadable.push((short_name(&p), why_not_sent(&e)));
                    first_error.get_or_insert(e);
                }
            }
        }
        if let (true, Some(e)) = (queue.is_empty(), first_error) {
            return Err(e);
        }
        let mut tx = Box::new(Sender::new().map_err(|e| anyhow::anyhow!("{e}"))?);
        tx.set_streaming_window(usize::MAX);
        let mut up = Upload {
            tx,
            queue,
            file: None,
            read_to: 0,
            sent: Vec::new(),
            refused: Vec::new(),
            unreadable,
            advance: false,
            finishing: false,
            buf: Vec::new(),
            start_rz: false,
            zrqinits: 0,
            c: Common::new(Direction::Upload),
        };
        up.start_next();
        Ok(up)
    }

    /// For an upload the BBS has not asked for: each ZRQINIT goes after
    /// "rz" and Enter, as `sz` and SyncTERM send it (sbbs3/zmodem.c
    /// `zmodem_get_zrinit`), so a BBS that starts its receiver on "rz" does.
    pub fn start_receiver(mut self) -> Upload {
        self.start_rz = true;
        self
    }

    /// Add a file to the batch. Fails once the last file has been sent.
    pub fn enqueue(&mut self, path: PathBuf) -> Result<()> {
        if self.finishing || self.c.outcome.is_some() {
            bail!("the upload is already finishing");
        }
        check_upload(&path)?;
        self.queue.push_back(path);
        self.c.progress.files_queued = self.queue.len();
        Ok(())
    }

    fn fail(&mut self, msg: String) {
        self.c.outcome.get_or_insert(Outcome::Failed(msg));
        self.tx.abort();
    }

    /// Announce the next file that can be read (one that cannot is passed
    /// over, as SyncTERM's `zmodem_upload` does), or finish.
    fn start_next(&mut self) {
        let (path, f, meta) = loop {
            let Some(path) = self.queue.pop_front() else {
                self.finishing = true;
                if let Err(e) = self.tx.finish() {
                    self.fail(format!("finishing upload: {e}"));
                }
                return;
            };
            self.c.progress.files_queued = self.queue.len();
            match File::open(&path).and_then(|f| f.metadata().map(|m| (f, m))) {
                Ok((f, meta)) => break (path, f, meta),
                Err(e) => {
                    log::warn!("not sending {}: {e}", path.display());
                    self.unreadable.push((short_name(&path), why(&e)));
                }
            }
        };
        let name = wire_name(&path);
        let size = meta.len();
        let mut info = FileInfo::new(&name, Some(Position::new(size as u32)));
        if let Some(t) = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
            info = info.with_modified(t.as_secs() as u32);
        }
        if let Err(e) = self.tx.start_file(info) {
            return self.fail(format!("starting {}: {e}", String::from_utf8_lossy(&name)));
        }
        let p = &mut self.c.progress;
        p.file_name = String::from_utf8_lossy(&name).into_owned();
        p.file_size = Some(size);
        p.file_bytes = 0;
        p.file_started = Instant::now();
        self.read_to = 0;
        self.file = Some((f, path));
    }

    /// What of the file has gone: read, less what still waits on the line.
    fn update_progress(&mut self) {
        self.c.progress.file_bytes = self.read_to.saturating_sub(self.c.unsent);
    }

    fn read_chunk(&mut self, offset: u64, max_len: usize) -> std::io::Result<usize> {
        let Some((f, _)) = &mut self.file else { return Ok(0) };
        self.buf.resize(max_len, 0);
        f.seek(SeekFrom::Start(offset))?;
        f.read(&mut self.buf)
    }

    fn pump(&mut self, out: &mut Vec<u8>) {
        self.c.held = false;
        loop {
            match self.tx.poll() {
                Action::WriteWire(b) => {
                    // The sender asks the receiver to start again on each
                    // answer that is not its ZRINIT (an echo of the ask
                    // itself, at a prompt), and on each timeout: no more
                    // than a few times.
                    let zrqinit = b.starts_with(ZRQINIT);
                    if zrqinit && self.zrqinits >= MAX_ZRQINITS {
                        self.fail("no ZMODEM receiver answered: start the BBS's upload first".into());
                        continue;
                    }
                    if zrqinit {
                        self.zrqinits += 1;
                        if self.start_rz {
                            out.extend_from_slice(b"rz\r");
                        }
                    }
                    out.extend_from_slice(b);
                    let n = b.len();
                    self.tx.wire_written(n);
                }
                Action::ReadFile { offset, max_len } => {
                    // No more than the line has room for: the rest goes as
                    // it drains, so a cancel is not stuck behind the file.
                    if out.len() >= self.c.room {
                        self.c.held = true;
                        break;
                    }
                    let offset = u64::from(offset.get());
                    match self.read_chunk(offset, max_len) {
                        Ok(0) => self.fail(format!("{} got shorter while sending", self.c.progress.file_name)),
                        Ok(n) => {
                            if let Err(e) = self.tx.submit_file(&self.buf[..n]) {
                                log::debug!("zmodem submit_file: {e}");
                            }
                            self.read_to = offset + n as u64;
                            self.c.alive();
                        }
                        Err(e) => self.fail(format!("reading {}: {e}", self.c.progress.file_name)),
                    }
                }
                Action::Event(e @ (Event::FileCompleted | Event::FileSkipped)) => {
                    if let Some((_, path)) = self.file.take() {
                        if e == Event::FileSkipped {
                            self.refused.push(path);
                        } else {
                            self.sent.push(path);
                        }
                    }
                    self.c.progress.files_done += 1;
                    self.advance = true;
                }
                Action::Event(Event::SessionCompleted) => {
                    let outcome = if !self.unreadable.is_empty() {
                        let mut skipped = self.unreadable.clone();
                        skipped.extend(self.refused.iter().map(|p| (short_name(p), "the BBS did not take it".into())));
                        Outcome::Skipped { done: self.sent.clone(), skipped }
                    } else if self.refused.is_empty() {
                        Outcome::Completed(self.sent.clone())
                    } else {
                        Outcome::Refused { sent: self.sent.clone(), refused: self.refused.clone() }
                    };
                    self.c.outcome.get_or_insert(outcome);
                }
                Action::Event(Event::Aborted) => self.c.aborted(),
                Action::Event(_) => {}
                Action::Idle => {
                    if self.advance && self.c.outcome.is_none() {
                        self.advance = false;
                        self.start_next();
                        continue;
                    }
                    if self.c.outcome.is_some() || self.c.pending.is_empty() {
                        break;
                    }
                    match self.tx.submit_wire(&self.c.pending) {
                        Ok(0) => break,
                        Ok(n) => {
                            self.c.pending.drain(..n);
                        }
                        Err(e) => {
                            log::debug!("zmodem send error: {e}");
                            self.c.pending.clear();
                        }
                    }
                }
                _ => break,
            }
        }
    }
}

/// A file that can be sent: one that is there, a file, and not too big.
/// Why not says why first, and the name, not the whole path.
pub(crate) fn check_upload(p: &Path) -> Result<()> {
    let meta = fs::metadata(p).map_err(|e| anyhow::anyhow!("{}", failed_on(&e, "reading", p)))?;
    if !meta.is_file() {
        bail!("not a file: {}", short_name(p));
    }
    if meta.len() > MAX_FILE_SIZE {
        bail!("larger than the 4 GiB limit: {}", short_name(p));
    }
    Ok(())
}

/// Why [`check_upload`] passed a file over, without its name (said beside).
fn why_not_sent(e: &anyhow::Error) -> String {
    let s = e.to_string();
    match s.split_once([',', ':']) {
        Some((reason, _)) => reason.to_string(),
        None => s,
    }
}

/// A file's name as it goes to the BBS: its own bytes, as `sz` sends them
/// (on Unix a name need not be UTF-8: an old archive's Latin-1, say).
pub(crate) fn wire_name(path: &Path) -> Vec<u8> {
    let Some(name) = path.file_name() else { return b"file".to_vec() };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().into_owned().into_bytes()
    }
}

pub enum Transfer {
    Download(Download),
    Upload(Upload),
    /// XMODEM or YMODEM.
    XyDownload(XyReceive),
    XyUpload(XySend),
    /// Either way.
    Kermit(Kermit),
}

impl Transfer {
    fn parts(&mut self) -> &mut Common {
        match self {
            Transfer::Download(d) => &mut d.c,
            Transfer::Upload(u) => &mut u.c,
            Transfer::XyDownload(d) => &mut d.c,
            Transfer::XyUpload(u) => &mut u.c,
            Transfer::Kermit(k) => &mut k.c,
        }
    }

    fn pump(&mut self, out: &mut Vec<u8>) {
        match self {
            Transfer::Download(d) => d.pump(out),
            Transfer::Upload(u) => {
                u.pump(out);
                u.update_progress();
            }
            Transfer::XyDownload(d) => d.pump(out),
            Transfer::XyUpload(u) => u.pump(out),
            Transfer::Kermit(k) => k.pump(out),
        }
    }

    /// The protocol's name, for the progress window.
    pub fn name(&self) -> &'static str {
        match self {
            Transfer::Download(_) | Transfer::Upload(_) => "ZMODEM",
            Transfer::XyDownload(d) => d.protocol().name(),
            Transfer::XyUpload(u) => u.protocol().name(),
            Transfer::Kermit(_) => "Kermit",
        }
    }

    /// Start a side that speaks first (a Kermit sender): call once.
    pub fn start(&mut self, out: &mut Vec<u8>) {
        if let Transfer::Kermit(k) = self {
            k.start(out);
        }
    }

    /// What the line can take: `room` more bytes now, with `unsent` of
    /// those already given still waiting to go. A sender puts out no more
    /// than the room (and goes on in [`Transfer::resume`] once there is
    /// more), so its progress is true and a cancel goes out soon.
    pub fn set_line(&mut self, room: usize, unsent: usize) {
        let c = self.parts();
        c.room = room;
        c.unsent = unsent as u64;
        if let Transfer::Upload(u) = self {
            u.update_progress();
        }
    }

    /// Go on sending, as far as the line has room (after
    /// [`Transfer::set_line`]).
    pub fn resume(&mut self, out: &mut Vec<u8>) {
        self.pump(out);
    }

    /// Whether the sender stopped at the line's room with more to send:
    /// the caller asks the line to say when it has room again
    /// ([`crate::transport::Writer::wait_for_room`]), then calls
    /// [`Transfer::resume`].
    pub fn held(&self) -> bool {
        match self {
            Transfer::Upload(u) => u.c.held,
            Transfer::XyUpload(u) => u.c.held,
            _ => false,
        }
    }

    /// Feed bytes received from the remote; bytes to send are appended to `out`.
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) {
        // The BBS's cancel, for ZMODEM (X/YMODEM and Kermit hear it
        // themselves): the transfer ends, and what follows the CANs and
        // their backspaces is the BBS's text again.
        if matches!(self, Transfer::Download(_) | Transfer::Upload(_))
            && let Some(end) = self.parts().five_cans(data)
        {
            let rest = &data[end..];
            let text = rest.iter().position(|&b| b != 0x18 && b != 0x08).unwrap_or(rest.len());
            let c = self.parts();
            c.pending.clear();
            c.pending.extend_from_slice(&rest[text..]);
            c.outcome.get_or_insert(Outcome::Failed("cancelled by the BBS".into()));
            if let Transfer::Download(d) = self {
                d.close();
            }
            return;
        }
        self.parts().input(data);
        self.pump(out);
    }

    /// Call periodically to drive timeouts and retries.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<u8>) {
        // X/YMODEM keep their own time: a receiver asks every few seconds.
        match self {
            Transfer::XyDownload(d) => {
                d.tick(now, out);
                return self.pump(out);
            }
            Transfer::XyUpload(u) => {
                u.tick(now, out);
                return self.pump(out);
            }
            Transfer::Kermit(k) => {
                k.tick(now, out);
                return self.pump(out);
            }
            _ => {}
        }
        if !self.parts().timed_out(now) {
            // An upload goes on as far as the line has room: should the
            // line have emptied before anyone asked it to say so.
            if let Transfer::Upload(_) = self {
                self.pump(out);
            }
            return;
        }
        let gave_up = self.parts().outcome.is_some();
        match self {
            Transfer::Download(d) if gave_up => {
                let _ = d.rx.abort();
            }
            Transfer::Download(d) => {
                let _ = d.rx.timeout();
            }
            Transfer::Upload(u) if gave_up => u.tx.abort(),
            Transfer::Upload(u) => {
                let _ = u.tx.timeout();
            }
            Transfer::XyDownload(_) | Transfer::XyUpload(_) | Transfer::Kermit(_) => {}
        }
        self.pump(out);
    }

    /// Abort the transfer, telling the other side to stop.
    pub fn cancel(&mut self, out: &mut Vec<u8>) {
        self.parts().cancelled = true;
        match self {
            Transfer::Download(d) => {
                let _ = d.rx.abort();
            }
            Transfer::Upload(u) => u.tx.abort(),
            Transfer::XyDownload(d) => return d.cancel(out),
            Transfer::XyUpload(u) => return u.cancel(out),
            Transfer::Kermit(k) => return k.cancel(out),
        }
        self.pump(out);
        // The abort is final whether or not the other side acknowledges it.
        self.parts().outcome.get_or_insert(Outcome::Cancelled);
    }

    pub fn progress(&self) -> &Progress {
        match self {
            Transfer::Download(d) => &d.c.progress,
            Transfer::Upload(u) => &u.c.progress,
            Transfer::XyDownload(d) => d.progress(),
            Transfer::XyUpload(u) => u.progress(),
            Transfer::Kermit(k) => k.progress(),
        }
    }

    pub fn is_finished(&self) -> bool {
        match self {
            Transfer::Download(d) => d.c.outcome.is_some(),
            Transfer::Upload(u) => u.c.outcome.is_some(),
            Transfer::XyDownload(d) => d.c.outcome.is_some(),
            Transfer::XyUpload(u) => u.c.outcome.is_some(),
            Transfer::Kermit(k) => k.c.outcome.is_some(),
        }
    }

    /// The result and any bytes received after the session ended, which
    /// belong to the terminal.
    pub fn finish(mut self) -> (Outcome, Vec<u8>) {
        let c = self.parts();
        let leftover = c.leftover();
        let outcome = c.outcome.take().unwrap_or_else(|| Outcome::Failed("interrupted".into()));
        if let (Transfer::Download(d), Outcome::Failed(_) | Outcome::Cancelled) = (&mut self, &outcome) {
            d.close();
        }
        (outcome, leftover)
    }

    pub fn enqueue(&mut self, path: PathBuf) -> Result<()> {
        match self {
            Transfer::Upload(u) => u.enqueue(path),
            Transfer::XyUpload(u) => u.enqueue(path),
            Transfer::Kermit(k) => k.enqueue(path),
            Transfer::Download(_) | Transfer::XyDownload(_) => bail!("a download is in progress"),
        }
    }
}

/// The longest name a download is saved under, in bytes: what every disk
/// takes (255: ext4, APFS; NTFS counts UTF-16, never more), less what is
/// added while it comes (" (9999).part.info").
pub const MAX_NAME_BYTES: usize = 255 - " (9999).part.info".len();
/// An ending longer than this is not taken for a file type: a name cut
/// short keeps its ending only when it is one.
const MAX_EXTENSION_BYTES: usize = 16;

/// Reduce a file name from the wire to a safe base name: no directories, no
/// control characters, never empty, "." or "..", none of the names Windows
/// keeps for devices (CON, NUL, COM1...), no dot or space at the end, and
/// not too long for any system (see [`MAX_NAME_BYTES`]; a long one loses
/// the end of its stem, and keeps its file type). A name that is not
/// UTF-8 is a BBS's own code page, CP437 (so two names do not fall
/// together as `?`).
pub fn sanitize_file_name(wire: &[u8]) -> String {
    let s = match std::str::from_utf8(wire) {
        Ok(s) => s.to_string(),
        Err(_) => wire.iter().map(|&b| crate::cp437::to_unicode(b)).collect(),
    };
    let base = s.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() {
        return "download".to_string();
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0';
    let name = if device { format!("_{cleaned}") } else { cleaned };
    shorten_name(&name, MAX_NAME_BYTES)
}

/// `name` in no more than `max` bytes: the end of its stem goes, and its
/// file type (a short ending) stays, as the desktop shortens a name.
fn shorten_name(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let ext = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= MAX_EXTENSION_BYTES && name.len() - i < max => &name[i..],
        _ => "",
    };
    let mut cut = max - ext.len();
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    let stem = name[..cut].trim_end_matches(['.', ' ']);
    format!("{stem}{ext}")
}

/// A file being downloaded: written as `name.part` until it is whole,
/// then given its own name (never replacing a file) and the date the BBS
/// gave it. A download cut off stays a `.part`, so it is never taken for
/// the whole file.
pub(crate) struct PartFile {
    out: BufWriter<File>,
    part: PathBuf,
    dir: PathBuf,
    name: String,
}

impl PartFile {
    pub(crate) fn create(dir: &Path, name: &str) -> std::io::Result<PartFile> {
        fs::create_dir_all(dir)?;
        let part = unique_path(dir, &format!("{name}{PARTIAL_SUFFIX}"))?;
        let out = BufWriter::new(File::create(&part)?);
        Ok(PartFile { out, part, dir: dir.to_path_buf(), name: name.to_string() })
    }

    pub(crate) fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.out.write_all(data)
    }

    /// The file's own name (not its `.part`'s).
    pub(crate) fn name(&self) -> &Path {
        Path::new(&self.name)
    }

    /// The name it will be kept under once whole, as things stand now.
    pub(crate) fn stored_as(&self) -> String {
        unique_path(&self.dir, &self.name)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| self.name.clone())
    }

    /// The whole file: under its own name, dated `modified` (seconds since
    /// 1970) when the BBS said.
    pub(crate) fn finish(mut self, modified: Option<u64>) -> std::io::Result<PathBuf> {
        self.out.flush()?;
        drop(self.out);
        let dest = unique_path(&self.dir, &self.name)?;
        fs::rename(&self.part, &dest)?;
        set_date(&dest, modified);
        Ok(dest)
    }

    /// Given up (cancelled, failed): gone.
    pub(crate) fn discard(self) {
        drop(self.out);
        let _ = fs::remove_file(&self.part);
    }
}

/// Date a downloaded file as the BBS has it (BBS files are dated 1993, and
/// callers sort by that); nothing for an unknown (0) date.
pub(crate) fn set_date(path: &Path, modified: Option<u64>) {
    let Some(secs) = modified.filter(|&s| s > 0) else { return };
    let when = UNIX_EPOCH + Duration::from_secs(secs);
    if let Err(e) = File::options().write(true).open(path).and_then(|f| f.set_modified(when)) {
        log::debug!("dating {}: {e}", path.display());
    }
}

/// `dir/name`, or `dir/name (1).ext`, ... if that already exists.
pub(crate) fn unique_path(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let first = dir.join(name);
    if !first.exists() {
        return Ok(first);
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for i in 1..10_000 {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() {
            return Ok(p);
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("too many copies of {name}")))
}

/// Strips the tail end of a ZMODEM session from data that follows it: the
/// line end (CR LF, or CR and LF with the high bit set, and an XON) that
/// closes the last hex header, and after a download the "OO" ("over and
/// out") that a sender writes after its final ZFIN, taken only as a pair.
/// These can arrive in later packets than the end of the session, so the
/// filter stays armed across calls until real data shows up or it expires.
#[derive(Debug)]
pub struct TrailerFilter {
    until: Instant,
    /// Look for the sender's "OO" (after a download).
    oo: bool,
    phase: Trailer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trailer {
    LineEnd,
    /// The line end is over; an XON may follow.
    AfterLineEnd,
    /// One 'O' is held: the second makes "OO", anything else gives it back.
    HeldO,
}

impl TrailerFilter {
    const WINDOW: Duration = Duration::from_secs(2);

    /// After a ZMODEM download: the line end, then "OO".
    pub fn new() -> TrailerFilter {
        TrailerFilter { until: Instant::now() + Self::WINDOW, oo: true, phase: Trailer::LineEnd }
    }

    /// After a ZMODEM upload: the receiver's last line end only (it sends
    /// no "OO", so a BBS's "OK" is the BBS's).
    pub fn line_end() -> TrailerFilter {
        TrailerFilter { oo: false, ..TrailerFilter::new() }
    }

    /// Remove trailer bytes from the start of `data`. Returns false once the
    /// filter is done and can be dropped.
    pub fn strip(&mut self, data: &mut Vec<u8>) -> bool {
        if Instant::now() > self.until {
            if self.phase == Trailer::HeldO {
                data.insert(0, b'O');
            }
            return false;
        }
        for (n, &b) in data.iter().enumerate() {
            // Where the BBS's own text starts, and an 'O' to give back.
            let end = match (self.phase, b) {
                (Trailer::LineEnd, b'\r' | 0x8D | 0x11 | 0x13) => None,
                (Trailer::LineEnd, b'\n' | 0x8A) => {
                    self.phase = Trailer::AfterLineEnd;
                    None
                }
                (Trailer::AfterLineEnd, 0x11 | 0x13) => None,
                (Trailer::LineEnd | Trailer::AfterLineEnd, b'O') if self.oo => {
                    self.phase = Trailer::HeldO;
                    None
                }
                (Trailer::LineEnd | Trailer::AfterLineEnd, _) => Some((n, false)),
                // "OO" is the very last thing a sender writes.
                (Trailer::HeldO, b'O') => Some((n + 1, false)),
                (Trailer::HeldO, _) => Some((n, true)),
            };
            if let Some((cut, give_back)) = end {
                data.drain(..cut);
                if give_back {
                    data.insert(0, b'O');
                }
                return false;
            }
        }
        data.clear();
        true
    }
}
impl Default for TrailerFilter {
    fn default() -> Self {
        Self::new()
    }
}

/// `data` without ZMODEM's hex headers (`**`, ZDLE, `B`, fourteen hex
/// digits, and the CR LF and XON after them): what a waiting receiver
/// sends between its text.
pub fn without_hex_headers(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(b"**\x18B")
            && data.len() >= i + 18
            && data[i + 4..i + 18].iter().all(u8::is_ascii_hexdigit)
        {
            i += 18;
            while i < data.len() && matches!(data[i], b'\r' | b'\n' | 0x8A | 0x8D | 0x11) {
                i += 1;
            }
            continue;
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

/// Find the first occurrence of `needle` in `hay`.
pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("badterm-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Run an upload against a download in memory until both finish.
    fn run(up: &mut Transfer, down: &mut Transfer) {
        let (mut to_down, mut to_up) = (Vec::new(), Vec::new());
        up.feed(&[], &mut to_down);
        for _ in 0..100_000 {
            if up.is_finished() && down.is_finished() {
                return;
            }
            let data = std::mem::take(&mut to_down);
            down.feed(&data, &mut to_up);
            let data = std::mem::take(&mut to_up);
            up.feed(&data, &mut to_down);
        }
        panic!("transfer did not finish");
    }

    #[test]
    fn upload_to_download_round_trip() {
        let src = temp_dir("src");
        let dst = temp_dir("dst");
        let mut contents = Vec::new();
        for i in 0..300_000u32 {
            contents.push((i.wrapping_mul(2_654_435_761) >> 13) as u8);
        }
        // Include bytes that need escaping on the wire.
        contents.extend_from_slice(&[0x18, 0x11, 0x13, 0xFF, b'\r', 0]);
        fs::write(src.join("big.bin"), &contents).unwrap();
        fs::write(src.join("empty.txt"), b"").unwrap();
        fs::write(dst.join("big.bin"), b"already here").unwrap();

        let mut up = Transfer::Upload(Upload::new(vec![src.join("big.bin"), src.join("empty.txt")]).unwrap());
        let mut down = Transfer::Download(Download::new(dst.clone()).unwrap());
        run(&mut up, &mut down);

        let (up_outcome, _) = up.finish();
        let (down_outcome, _) = down.finish();
        assert_eq!(up_outcome, Outcome::Completed(vec![src.join("big.bin"), src.join("empty.txt")]));
        // The existing file was not overwritten.
        assert_eq!(down_outcome, Outcome::Completed(vec![dst.join("big (1).bin"), dst.join("empty.txt")]));
        assert_eq!(fs::read(dst.join("big (1).bin")).unwrap(), contents);
        assert_eq!(fs::read(dst.join("big.bin")).unwrap(), b"already here");
        assert_eq!(fs::read(dst.join("empty.txt")).unwrap(), b"");
    }

    /// An upload and a download in memory, a step at a time.
    struct Wire {
        up: Transfer,
        down: Transfer,
        to_down: Vec<u8>,
        to_up: Vec<u8>,
    }

    impl Wire {
        fn new(mut up: Transfer, down: Transfer) -> Wire {
            let mut to_down = Vec::new();
            up.feed(&[], &mut to_down);
            Wire { up, down, to_down, to_up: Vec::new() }
        }

        fn step(&mut self) {
            let data = std::mem::take(&mut self.to_down);
            self.down.feed(&data, &mut self.to_up);
            let data = std::mem::take(&mut self.to_up);
            self.up.feed(&data, &mut self.to_down);
        }

        fn done(&self) -> bool {
            self.up.is_finished() && self.down.is_finished()
        }

        /// Both sides' outcomes, once both have finished.
        fn finish(mut self) -> (Outcome, Outcome) {
            for _ in 0..100_000 {
                if self.done() {
                    return (self.up.finish().0, self.down.finish().0);
                }
                self.step();
            }
            panic!("transfer did not finish");
        }
    }

    fn noise(len: u32, seed: u32) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8).collect()
    }

    /// Two calls (tabs) bringing a file of the same name at once each write
    /// their own `.part`: both are saved whole, neither over the other.
    /// From two BBSes; and from one, the same file (two nodes), where the
    /// second must not take the first's `.part` for one of its own to resume.
    #[test]
    fn two_downloads_of_one_name_at_once_keep_both() {
        for (case, origin_b) in [("two-bbses", "b"), ("one-bbs", "a")] {
            let (src_a, src_b) = (temp_dir(&format!("both-{case}-a")), temp_dir(&format!("both-{case}-b")));
            let dst = temp_dir(&format!("both-{case}-dst"));
            let data_a = noise(2_000_000, 1);
            let data_b = if origin_b == "a" { data_a.clone() } else { noise(2_000_000, 7) };
            fs::write(src_a.join("big.bin"), &data_a).unwrap();
            fs::write(src_b.join("big.bin"), &data_b).unwrap();
            let when = UNIX_EPOCH + Duration::from_secs(760_000_000);
            for src in [&src_a, &src_b] {
                File::options().write(true).open(src.join("big.bin")).unwrap().set_modified(when).unwrap();
            }
            let call = |src: &Path, origin: &str| {
                let up = Transfer::Upload(Upload::new(vec![src.join("big.bin")]).unwrap());
                Wire::new(up, Transfer::Download(Download::new(dst.clone()).unwrap().with_origin(origin)))
            };
            // The first call is part of the way through when the second starts.
            let mut a = call(&src_a, "a");
            for _ in 0..5 {
                a.step();
            }
            let got = a.down.progress().file_bytes;
            assert!(got > 0 && got < 2_000_000, "{case}: {got}");
            let (_, down_b) = call(&src_b, origin_b).finish();
            let (_, down_a) = a.finish();
            assert_eq!(down_b, Outcome::Completed(vec![dst.join("big.bin")]), "{case}");
            assert_eq!(down_a, Outcome::Completed(vec![dst.join("big (1).bin")]), "{case}");
            assert!(fs::read(dst.join("big.bin")).unwrap() == data_b, "{case}: the second call's file");
            assert!(fs::read(dst.join("big (1).bin")).unwrap() == data_a, "{case}: the first call's file");
            let mut left: Vec<String> =
                fs::read_dir(&dst).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            left.sort();
            assert_eq!(left, ["big (1).bin", "big.bin"], "{case}");
        }
    }

    /// A file that cannot be saved here (the folder cannot be written, say)
    /// is skipped (ZSKIP) and the batch goes on, as SyncTERM's does; the
    /// sender is told, so the BBS is not left waiting in `sz`.
    #[test]
    fn a_file_that_cannot_be_saved_is_skipped_and_the_batch_goes_on() {
        let src = temp_dir("skip-src");
        let dst = temp_dir("skip-dst");
        // Where the folder would be, a file: nothing can be saved "in" it.
        let blocked = src.join("not-a-folder");
        fs::write(&blocked, b"a file").unwrap();
        let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"].iter().map(|n| src.join(n)).collect();
        for (i, f) in files.iter().enumerate() {
            fs::write(f, vec![b'a' + i as u8; 3000 + i * 1000]).unwrap();
        }
        let up = Transfer::Upload(Upload::new(files.clone()).unwrap());
        let mut w = Wire::new(up, Transfer::Download(Download::new(dst.clone()).unwrap()));
        for _ in 0..100_000 {
            if w.done() {
                break;
            }
            // While b.txt is announced, the folder cannot be written.
            let Transfer::Download(d) = &mut w.down else { unreachable!() };
            d.dir = if w.up.progress().file_name == "b.txt" { blocked.clone() } else { dst.clone() };
            w.step();
        }
        let (up, down) = w.finish();
        assert_eq!(
            up,
            Outcome::Refused { sent: vec![files[0].clone(), files[2].clone()], refused: vec![files[1].clone()] }
        );
        let Outcome::Skipped { done, skipped } = down else { panic!("{down:?}") };
        assert_eq!(done, vec![dst.join("a.txt"), dst.join("c.txt")]);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].0, "b.txt");
        assert!(!skipped[0].1.is_empty() && !skipped[0].1.contains("os error"), "{skipped:?}");
        assert_eq!(fs::read(dst.join("c.txt")).unwrap(), vec![b'c'; 5000]);
    }

    /// Nothing can be saved at all: every file is skipped, and the session
    /// still ends as a session does (ZFIN), with nothing saved.
    #[test]
    fn a_batch_that_cannot_be_saved_ends_cleanly() {
        let src = temp_dir("skipall-src");
        let blocked = src.join("not-a-folder");
        fs::write(&blocked, b"a file").unwrap();
        let files: Vec<PathBuf> = ["one.zip", "two.zip"].iter().map(|n| src.join(n)).collect();
        for f in &files {
            fs::write(f, vec![b'z'; 2000]).unwrap();
        }
        let up = Transfer::Upload(Upload::new(files.clone()).unwrap());
        let (up, down) = Wire::new(up, Transfer::Download(Download::new(blocked).unwrap())).finish();
        assert_eq!(up, Outcome::Refused { sent: vec![], refused: files });
        let Outcome::Skipped { done, skipped } = down else { panic!("{down:?}") };
        assert!(done.is_empty());
        let names: Vec<&str> = skipped.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["one.zip", "two.zip"]);
    }

    /// An upload passes over a file it cannot read (gone since it was
    /// chosen, unreadable) and sends the rest, as SyncTERM does; and says so.
    #[test]
    fn an_upload_passes_over_a_file_it_cannot_read() {
        let src = temp_dir("unread-src");
        let dst = temp_dir("unread-dst");
        let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"].iter().map(|n| src.join(n)).collect();
        for f in &files {
            fs::write(f, b"some text").unwrap();
        }
        let never = src.join("never.txt");
        let up = Upload::new(vec![files[0].clone(), never, files[1].clone(), files[2].clone()]).unwrap();
        // b.txt goes after it was chosen.
        fs::remove_file(&files[1]).unwrap();
        let (up, down) =
            Wire::new(Transfer::Upload(up), Transfer::Download(Download::new(dst.clone()).unwrap())).finish();
        assert_eq!(down, Outcome::Completed(vec![dst.join("a.txt"), dst.join("c.txt")]));
        let Outcome::Skipped { done, skipped } = up else { panic!("{up:?}") };
        assert_eq!(done, vec![files[0].clone(), files[2].clone()]);
        let names: Vec<&str> = skipped.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["never.txt", "b.txt"]);
        // Nothing at all to send is an error, said reason first.
        let Err(e) = Upload::new(vec![src.join("never.txt")]) else { panic!("nothing to send") };
        assert!(e.to_string().ends_with(", reading never.txt"), "{e}");
    }

    /// A long name is cut by its bytes, not its letters, to what every disk
    /// takes with ".part.info" and a copy's number added; and keeps its file
    /// type. Such a name saves.
    #[test]
    fn long_names_are_cut_by_bytes_and_keep_their_type() {
        let ls = format!("{}.bin", "L".repeat(246));
        let name = sanitize_file_name(ls.as_bytes());
        assert_eq!(name, format!("{}.bin", "L".repeat(MAX_NAME_BYTES - 4)));
        let accents = format!("{}.txt", "\u{e9}".repeat(200));
        let name = sanitize_file_name(accents.as_bytes());
        assert!(name.len() <= MAX_NAME_BYTES && name.ends_with(".txt"), "{} bytes: {name}", name.len());
        assert!(name.starts_with("\u{e9}\u{e9}"));
        // A long ending is not a file type.
        assert_eq!(sanitize_file_name(format!("a.{}", "x".repeat(300)).as_bytes()).len(), MAX_NAME_BYTES);
        // CP437 box drawing, three bytes each in UTF-8.
        let boxes = [0xCDu8; 250];
        let name = sanitize_file_name(&boxes);
        assert!(name.len() <= MAX_NAME_BYTES && name.chars().all(|c| c == '\u{2550}'), "{name}");
        // Twice, so the second is a copy: both save. (Not on Windows,
        // whose paths here may pass its old 260-character limit.)
        if cfg!(windows) {
            return;
        }
        let src = temp_dir("longname-src");
        let dst = temp_dir("longname-dst");
        fs::write(src.join(&ls), b"long").unwrap();
        for _ in 0..2 {
            let up = Transfer::Upload(Upload::new(vec![src.join(&ls)]).unwrap());
            let (_, down) = Wire::new(up, Transfer::Download(Download::new(dst.clone()).unwrap())).finish();
            assert!(matches!(down, Outcome::Completed(ref f) if f.len() == 1), "{down:?}");
        }
        let short = format!("{}.bin", "L".repeat(MAX_NAME_BYTES - 4));
        assert_eq!(fs::read(dst.join(&short)).unwrap(), b"long");
        assert_eq!(fs::read(dst.join(format!("{} (1).bin", "L".repeat(MAX_NAME_BYTES - 4)))).unwrap(), b"long");
    }

    #[test]
    fn cancel_sends_abort() {
        let dst = temp_dir("cancel");
        let mut down = Transfer::Download(Download::new(dst).unwrap());
        let mut out = Vec::new();
        down.cancel(&mut out);
        assert!(find(&out, &CANCEL[..10]).is_some());
        assert_eq!(down.finish().0, Outcome::Cancelled);
    }

    #[test]
    fn trailer_filter_spans_chunks() {
        let mut f = TrailerFilter::new();
        let mut a = b"\r\x8a".to_vec();
        assert!(f.strip(&mut a));
        assert!(a.is_empty());
        // The BBS's own line break after "OO" is kept.
        let mut b = b"OO\r\nMenu: ".to_vec();
        assert!(!f.strip(&mut b));
        assert_eq!(b, b"\r\nMenu: ");
        // Only two Os are ever eaten.
        let mut f = TrailerFilter::new();
        let mut c = b"OOOps".to_vec();
        f.strip(&mut c);
        assert_eq!(c, b"Ops");
        // One O is the BBS's, even split from what follows it.
        let mut f = TrailerFilter::new();
        let mut d = b"\r\nO".to_vec();
        assert!(f.strip(&mut d));
        let mut e = b"K, thanks".to_vec();
        assert!(!f.strip(&mut e));
        assert_eq!(e, b"OK, thanks");
        // After an upload: the receiver's line end, and nothing of the BBS's.
        let mut f = TrailerFilter::line_end();
        let mut g = b"\r\n\r\nOK, thanks for the files!".to_vec();
        assert!(!f.strip(&mut g));
        assert_eq!(g, b"\r\nOK, thanks for the files!");
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_file_name(b"../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name(b"C:\\DOS\\GAME.ZIP"), "GAME.ZIP");
        assert_eq!(sanitize_file_name(b".."), "download");
        assert_eq!(sanitize_file_name(b".hidden"), "hidden");
        assert_eq!(sanitize_file_name(b"a\x1bb?.txt"), "a_b_.txt");
        // Windows' device names, and its trailing dots.
        assert_eq!(sanitize_file_name(b"CON"), "_CON");
        assert_eq!(sanitize_file_name(b"nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name(b"COM1.ZIP"), "_COM1.ZIP");
        assert_eq!(sanitize_file_name(b"COM10.ZIP"), "COM10.ZIP");
        assert_eq!(sanitize_file_name(b"game."), "game");
        // A CP437 name keeps its letters.
        assert_eq!(sanitize_file_name(b"caf\x82.zip"), "caf\u{e9}.zip");
        assert_eq!(sanitize_file_name(&[b'x'; 300]).len(), MAX_NAME_BYTES);
    }

    /// A ZMODEM hex header: its type and four bytes (a position, or flags).
    fn zhex(kind: u8, arg: u32) -> Vec<u8> {
        let mut raw = vec![kind];
        raw.extend(arg.to_le_bytes());
        let crc = crate::xmodem::crc16(&raw);
        raw.extend(crc.to_be_bytes());
        let mut out = b"**\x18B".to_vec();
        for b in raw {
            out.extend(format!("{b:02x}").bytes());
        }
        out.extend_from_slice(b"\r\x8a\x11");
        out
    }

    /// An upload to a receiver that says nothing while it streams (`rz`),
    /// over a line that keeps taking data: going on past the minute that
    /// silence is allowed, and never putting out more than the line's room.
    #[test]
    fn a_long_upload_to_a_quiet_receiver_goes_on() {
        let src = temp_dir("quiet");
        fs::write(src.join("big.bin"), vec![b'x'; 3_000_000]).unwrap();
        let mut t = Transfer::Upload(Upload::new(vec![src.join("big.bin")]).unwrap());
        let mut out = Vec::new();
        t.feed(&[], &mut out);
        out.clear();
        // rz's ZRINIT (CANFDX, CANOVIO, CANFC32), then ZRPOS(0).
        t.feed(&zhex(1, 0x2300_0000), &mut out);
        out.clear();
        t.feed(&zhex(9, 0), &mut out);
        let start = Instant::now();
        for i in 1..=8u64 {
            // The line sent what it had and has room for 64K more.
            out.clear();
            t.set_line(65_536, 0);
            t.resume(&mut out);
            assert!(out.len() < 65_536 + 2 * 1100, "{} bytes put out at once", out.len());
            t.tick(start + Duration::from_secs(11 * i), &mut out);
            assert!(!t.is_finished(), "gave up after {} s: {:?}", 11 * i, t.finish().0);
        }
        // Progress counts what is still waiting as not sent.
        t.set_line(0, 30_000);
        let sent = t.progress().file_bytes;
        t.set_line(0, 0);
        assert_eq!(t.progress().file_bytes, sent + 30_000);
        // A line that takes nothing for a minute is a failure.
        for i in 9..=16u64 {
            t.tick(start + Duration::from_secs(11 * i), &mut out);
        }
        assert!(t.is_finished());
    }

    /// A sender that announces a file and then is slow to send it: after
    /// ten quiet seconds the receiver asks for the file from where it got
    /// to (ZRPOS), not for the next one (ZRINIT, which `sz` takes as "done").
    #[test]
    fn a_slow_sender_is_asked_again_for_the_file() {
        let src = temp_dir("slowstart-src");
        fs::write(src.join("a.txt"), vec![b'x'; 3000]).unwrap();
        let mut up = Transfer::Upload(Upload::new(vec![src.join("a.txt")]).unwrap());
        let mut down = Transfer::Download(Download::new(temp_dir("slowstart")).unwrap());
        let (mut a, mut b) = (Vec::new(), Vec::new());
        up.feed(&[], &mut a);
        down.feed(&a, &mut b);
        a.clear();
        up.feed(&b, &mut a);
        b.clear();
        // The ZFILE: answered with ZRPOS(0), then nothing comes.
        down.feed(&a, &mut b);
        let kind = |v: &[u8]| find(v, b"**\x18B").map(|i| v[i + 4..i + 6].to_vec());
        assert_eq!(kind(&b).as_deref(), Some(&b"09"[..]));
        b.clear();
        down.tick(Instant::now() + Duration::from_secs(11), &mut b);
        assert_eq!(kind(&b).as_deref(), Some(&b"09"[..]), "{:?}", String::from_utf8_lossy(&b));
    }
}
