//! Network transports. Each connection runs on its own background thread
//! and reports [`NetEvent`]s through a callback; the caller writes through
//! the [`Writer`] handed over in [`NetEvent::Connected`]. A write never
//! waits: it is queued for the connection's own writing thread (or task),
//! so an upload to a slow BBS cannot freeze the window.
//!
//! - Telnet, raw and RLogin connections use a plain TCP socket; RLogin
//!   first sends its login record (see [`rlogin_handshake`]).
//! - Telnet over TLS: see [`crate::tls`].
//! - SSH runs the `russh` client on a single-threaded Tokio runtime, opening
//!   one interactive shell channel with a PTY. Host keys are trusted on first
//!   use and pinned in BadTerm's own `known_hosts` file; a changed key
//!   refuses the connection. Login tries "none", then the entry's own key
//!   file (and, where the entry asks, at most two keys from the SSH agent
//!   and `~/.ssh`), then keyboard-interactive or password, asking the user
//!   through [`NetEvent::Prompt`] for anything not stored. Each refused key
//!   is a failed login to the BBS, which hangs up after three.
//!
//! Every TCP connection is made by [`connect_tcp`]: the addresses of a name
//! are tried a quarter of a second apart, IPv6 and IPv4 in turn, and the
//! first to answer is kept (RFC 8305), with keep-alives on.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use russh::MethodKind;
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::known_hosts::{check_known_hosts_path, learn_known_hosts_path};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use tokio::sync::{mpsc, oneshot};

use crate::dialer::{Entry, Protocol};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// For SSH's and TLS's own greetings, once connected.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Between starting on one address of a name and the next (RFC 8305).
const NEXT_ADDRESS: Duration = Duration::from_millis(250);
/// How much an upload may have waiting to be sent on a network call: the
/// most a cancel waits behind, and how far ahead of the line its progress
/// can be.
pub(crate) const HIGH_WATER: usize = 256 * 1024;
/// The same over a modem, where a second is a few kilobytes.
pub(crate) const HIGH_WATER_MODEM: usize = 8 * 1024;
/// How much a call may have read that the terminal has not taken yet:
/// past it, the reading waits, so a line faster than the window (a board on
/// the LAN, a shell printing a big file) is slowed by TCP's own flow
/// control rather than piling up in memory, and the screen stays near what
/// is being sent now. SyncTERM reads into a 16 KB ring and waits for room
/// the same way (syncterm/conn.h `BUFFER_SIZE`, `conn_buf_wait_free`).
pub(crate) const INBOUND_LIMIT: usize = 256 * 1024;
/// Sent in pieces this big, so a cancel drops the rest soon.
const WRITE_PIECE: usize = 16 * 1024;
/// What the system may hold of what is sent on a call (Linux doubles it).
/// An upload keeps the line full, and what the system holds is beyond a
/// cancel's reach and counted as sent: left to grow by itself (to 4 MB on
/// Linux), a cancel at 1 MB/s reached the BBS after four seconds and the
/// progress ran megabytes ahead. Room enough for a far, fast line (2.5 MB/s
/// at 100 ms); SyncTERM pins 1 MiB.
const SEND_BUFFER: usize = 256 * 1024;
/// Rounds of keyboard-interactive prompts answered before giving up.
const MAX_KBD_INTERACTIVE_ROUNDS: usize = 5;
/// Times the user is asked for a password (or passphrase) before giving up.
const MAX_PROMPTED_ATTEMPTS: usize = 3;
/// Key files tried from the SSH directory, in OpenSSH's order.
const DEFAULT_KEY_FILES: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];
/// Keys offered at most, before the password (see `Login::public_keys`).
const MAX_KEYS: usize = 2;
const LOGIN_CANCELLED: &str = "Login cancelled";

/// Events produced by a connection thread.
#[derive(Debug)]
pub enum NetEvent {
    /// Connected; carries the handle used for writing.
    Connected(Writer),
    Data(Vec<u8>),
    /// Something worth telling the user, e.g. a newly trusted host key.
    Notice(String),
    /// The login needs an answer from the user.
    Prompt(AuthPrompt),
    /// What was queued has mostly gone out: an upload waiting for room may
    /// go on (see [`Writer::room`]).
    Sent,
    /// The connection ended, with an error message if it failed.
    Closed(Option<String>),
}

/// What an [`AuthPrompt`] asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    /// The account password (worth offering to remember).
    Password,
    /// The passphrase of a private key file.
    Passphrase,
    /// A question from the server's keyboard-interactive login, such as a
    /// one-time code.
    Interactive,
    /// The user name to log in with, for an entry that has none.
    User,
}

/// A question the SSH login needs the user to answer. Answer it with
/// [`AuthPrompt::answer`]; dropping it unanswered cancels the login.
pub struct AuthPrompt {
    pub kind: PromptKind,
    /// A heading, e.g. "SSH login to bbs.example.com".
    pub title: String,
    /// Extra text from the server, or why the question is asked again.
    pub instructions: String,
    pub prompt: String,
    /// Whether the answer may be shown as it is typed.
    pub echo: bool,
    reply: oneshot::Sender<Option<String>>,
}

impl AuthPrompt {
    /// Reply with the answer, or `None` to cancel the login.
    pub fn answer(self, answer: Option<String>) {
        let _ = self.reply.send(answer);
    }
}

impl fmt::Debug for AuthPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthPrompt")
            .field("kind", &self.kind)
            .field("title", &self.title)
            .field("instructions", &self.instructions)
            .field("prompt", &self.prompt)
            .field("echo", &self.echo)
            .finish()
    }
}

/// Settings for establishing a connection.
#[derive(Clone, Debug)]
pub struct ConnectOptions {
    pub cols: u16,
    pub rows: u16,
    /// Where SSH host keys are pinned.
    pub known_hosts: PathBuf,
    /// Whether the SSH agent's keys may be offered at all (where the entry
    /// asks for them).
    pub ssh_agent: bool,
    /// Where to look for default SSH keys (usually `~/.ssh`).
    pub ssh_key_dir: Option<PathBuf>,
    /// The modem, for modem entries.
    pub modem: crate::modem::ModemConfig,
    /// Set when the call is hung up before it connected, so a dial or a
    /// login can stop.
    pub cancel: Arc<AtomicBool>,
}

/// What a [`Writer`] asks a connection's writing thread or task to do.
pub(crate) enum Cmd {
    /// Bytes to send, queued in the batch numbered (see [`Writer::discard`]).
    Data(u64, Vec<u8>),
    Close,
}

/// Shared by a [`Writer`] and the thread or task that sends for it.
pub(crate) struct Queue {
    /// Bytes handed over and not yet sent.
    queued: AtomicUsize,
    /// Data of an earlier batch than this is dropped unsent.
    batch: AtomicU64,
    /// A transfer waits for room: say so when there is some.
    wanted: AtomicBool,
    /// When queued, past which [`Writer::room`] is none.
    high_water: usize,
    /// Why sending failed, for the reading side to report.
    error: Mutex<Option<String>>,
    emitter: Emitter,
    /// What has been read and not yet taken (see [`INBOUND_LIMIT`]).
    pub(crate) inbound: Inbound,
}

/// Read and not yet taken: the reading side waits while it is too much,
/// until [`Writer::taken`] says some has been, or the call ends.
pub(crate) struct Inbound {
    held: AtomicUsize,
    limit: usize,
    closed: AtomicBool,
    /// A reading thread waits on this...
    lock: Mutex<()>,
    room: Condvar,
    /// ... and a reading task (SSH, TLS) on this.
    notify: tokio::sync::Notify,
}

impl Inbound {
    fn new(limit: usize) -> Inbound {
        Inbound {
            held: AtomicUsize::new(0),
            limit,
            closed: AtomicBool::new(false),
            lock: Mutex::new(()),
            room: Condvar::new(),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// The call is ending: whoever took what is read has gone.
    pub(crate) fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Too much is waiting to be taken: read no more for now.
    pub(crate) fn full(&self) -> bool {
        self.held.load(Ordering::Acquire) >= self.limit && !self.closed.load(Ordering::Acquire)
    }

    /// `n` bytes read, about to be handed over.
    pub(crate) fn read(&self, n: usize) {
        self.held.fetch_add(n, Ordering::AcqRel);
    }

    /// `n` bytes taken: the reading may go on.
    fn taken(&self, n: usize) {
        // (Never below none: what came before the count began is taken too.)
        let mut held = self.held.load(Ordering::Acquire);
        while let Err(now) =
            self.held.compare_exchange_weak(held, held.saturating_sub(n), Ordering::AcqRel, Ordering::Acquire)
        {
            held = now;
        }
        self.wake();
    }

    /// The call is ending: nobody will take anything more.
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        // (Under the lock, so a thread between its look and its wait
        // cannot miss it.)
        drop(self.lock.lock().unwrap_or_else(|e| e.into_inner()));
        self.room.notify_all();
        self.notify.notify_one();
    }

    /// For a reading thread: wait until there is room (or the call ends,
    /// or `stop` is set).
    pub(crate) fn wait(&self, stop: Option<&AtomicBool>) {
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.full() && !stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            guard = match self.room.wait_timeout(guard, Duration::from_millis(100)) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        }
    }

    /// For a reading task: wait for some to be taken (look again after).
    pub(crate) async fn some_taken(&self) {
        self.notify.notified().await;
    }
}

impl Queue {
    pub(crate) fn new(high_water: usize, emitter: Emitter) -> Arc<Queue> {
        Arc::new(Queue {
            queued: AtomicUsize::new(0),
            batch: AtomicU64::new(0),
            wanted: AtomicBool::new(false),
            high_water,
            error: Mutex::new(None),
            emitter,
            inbound: Inbound::new(INBOUND_LIMIT),
        })
    }

    /// Whether bytes of `batch` are still to be sent (not discarded).
    pub(crate) fn current(&self, batch: u64) -> bool {
        batch == self.batch.load(Ordering::Acquire)
    }

    /// `n` queued bytes went out, or were dropped. Tells a transfer that
    /// waits for room once half of it is free. (Sequentially consistent, as
    /// [`Writer::wait_for_room`] is: one of the two always sees the other.)
    pub(crate) fn done(&self, n: usize) {
        let left = self.queued.fetch_sub(n, Ordering::SeqCst).saturating_sub(n);
        if left <= self.high_water / 2 && self.wanted.swap(false, Ordering::SeqCst) {
            self.emitter.emit(NetEvent::Sent);
        }
    }

    /// Sending failed: kept for the reading side, which ends the call.
    pub(crate) fn failed(&self, why: String) {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(why);
    }

    pub(crate) fn take_error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Send `data` (of `batch`) with `write`, a piece at a time, skipping
    /// what a cancel discarded meanwhile.
    pub(crate) fn send_pieces(
        &self,
        batch: u64,
        data: &[u8],
        piece: usize,
        mut write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        for chunk in data.chunks(piece) {
            let result = if self.current(batch) { write(chunk) } else { Ok(()) };
            self.done(chunk.len());
            result?;
        }
        Ok(())
    }
}

/// The sending side of a connection. What is written is queued for the
/// connection's own writing thread or task, so a write never waits for
/// the line.
pub struct Writer {
    kind: WriterKind,
    queue: Arc<Queue>,
}

pub(crate) enum WriterKind {
    /// A thread that writes (TCP, modem), and how the call is ended.
    Thread(std::sync::mpsc::Sender<Cmd>, Stop),
    /// A task that owns the connection (SSH, TLS).
    Task(mpsc::UnboundedSender<Cmd>),
}

/// How a call with a writing thread is ended.
pub(crate) enum Stop {
    /// Shut the socket: both threads then end.
    Socket(TcpStream),
    /// Tell the modem's thread to hang up.
    Flag(Arc<AtomicBool>),
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            WriterKind::Thread(_, Stop::Socket(_)) => "Writer(TCP)",
            WriterKind::Thread(_, Stop::Flag(_)) => "Writer(modem)",
            WriterKind::Task(_) => "Writer(task)",
        })
    }
}

impl Drop for Writer {
    /// Nobody will take what is read any more: a reading that waits for
    /// room stops waiting.
    fn drop(&mut self) {
        self.queue.inbound.close();
    }
}

impl Writer {
    pub(crate) fn new(kind: WriterKind, queue: Arc<Queue>) -> Writer {
        Writer { kind, queue }
    }

    /// Queue `data` to be sent. Fails only when the connection is gone.
    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let batch = self.queue.batch.load(Ordering::Acquire);
        self.queue.queued.fetch_add(data.len(), Ordering::AcqRel);
        let cmd = Cmd::Data(batch, data.to_vec());
        let sent = match &self.kind {
            WriterKind::Thread(tx, _) => tx.send(cmd).is_ok(),
            WriterKind::Task(tx) => tx.send(cmd).is_ok(),
        };
        if !sent {
            self.queue.queued.fetch_sub(data.len(), Ordering::AcqRel);
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "connection closed"));
        }
        Ok(())
    }

    /// Bytes written and not yet sent.
    pub fn queued(&self) -> usize {
        self.queue.queued.load(Ordering::Acquire)
    }

    /// How much more an upload should queue now. When it is none, a
    /// [`NetEvent::Sent`] comes once half of what waits has gone.
    pub fn room(&self) -> usize {
        let room = self.queue.high_water.saturating_sub(self.queued());
        if room == 0 {
            self.wait_for_room();
        }
        room
    }

    /// An upload has filled the room it was given: a [`NetEvent::Sent`]
    /// comes once half of what waits has gone, or now if it already has.
    /// (Asking only when the room was none, before filling it, left a fast
    /// line to empty unasked, and the upload waited for its timeout.)
    pub fn wait_for_room(&self) {
        self.queue.wanted.store(true, Ordering::SeqCst);
        if self.queue.queued.load(Ordering::SeqCst) <= self.queue.high_water / 2
            && self.queue.wanted.swap(false, Ordering::SeqCst)
        {
            self.queue.emitter.emit(NetEvent::Sent);
        }
    }

    /// Drop what is queued and not yet sent: a cancelled transfer's data,
    /// so the cancel goes out next.
    pub fn discard(&self) {
        self.queue.batch.fetch_add(1, Ordering::AcqRel);
    }

    /// `n` bytes of [`NetEvent::Data`] have been taken (shown, or passed to a
    /// transfer): the connection reads on. It reads no more than
    /// [`INBOUND_LIMIT`] ahead of what has been taken.
    pub fn taken(&self, n: usize) {
        self.queue.inbound.taken(n);
    }

    /// Close the connection; the reading thread then reports `Closed`.
    pub fn shutdown(&self) {
        self.queue.inbound.close();
        match &self.kind {
            WriterKind::Thread(tx, stop) => {
                let _ = tx.send(Cmd::Close);
                match stop {
                    Stop::Socket(s) => {
                        let _ = s.shutdown(Shutdown::Both);
                    }
                    Stop::Flag(f) => f.store(true, Ordering::Relaxed),
                }
            }
            WriterKind::Task(tx) => {
                let _ = tx.send(Cmd::Close);
            }
        }
    }
}

/// Connect to `entry` in a background thread, reporting through `sink`.
///
/// `sink` is called from the background thread; the GUI uses it to forward
/// events into its event loop.
pub fn spawn_connection<F>(entry: &Entry, opts: &ConnectOptions, sink: F)
where
    F: Fn(NetEvent) + Send + 'static,
{
    match entry.protocol {
        Protocol::Telnet | Protocol::Raw => spawn_tcp(entry.host.clone(), entry.port, None, sink),
        Protocol::Rlogin => spawn_tcp(entry.host.clone(), entry.port, Some(rlogin_handshake(entry)), sink),
        Protocol::TelnetS => {
            crate::tls::spawn_tls(entry.host.clone(), entry.port, tls_pins_path(&opts.known_hosts), sink)
        }
        Protocol::Ssh => {
            // An SSH login of its own: the entry's user name and password
            // are then the BBS's, for after, and SSH does not get them.
            let (user, password) = match entry.ssh_user.trim() {
                "" => (entry.username.clone(), entry.password.clone()),
                own => (own.to_string(), String::new()),
            };
            let params = SshParams {
                host: entry.host.clone(),
                port: entry.port,
                user,
                password,
                key_file: (!entry.key_file.trim().is_empty()).then(|| expand_home(entry.key_file.trim())),
                agent: opts.ssh_agent && entry.ssh_agent,
                key_dir: opts.ssh_key_dir.clone().filter(|_| entry.ssh_agent),
                term: wire_terminal_name(&terminal_type(entry)),
                cols: opts.cols,
                rows: opts.rows,
                known_hosts: opts.known_hosts.clone(),
                cancel: opts.cancel.clone(),
            };
            spawn_ssh(params, sink);
        }
        Protocol::Modem => crate::modem::spawn_modem(entry.host.clone(), opts.modem.clone(), opts.cancel.clone(), sink),
    }
}

/// Where TLS certificates are pinned: beside SSH's `known_hosts`.
pub fn tls_pins_path(known_hosts: &Path) -> PathBuf {
    known_hosts.with_file_name("tls_known_hosts")
}

/// The terminal names BBSes switch on, as SyncTERM sends them: Synchronet
/// turns PETSCII on for exactly "PETSCII" (`strcmp`), so these keep their
/// capitals everywhere.
const EMULATION_NAMES: [&str; 5] = ["PETSCII", "ATASCII", "Prestel", "Beeb7", "AtariST+VT52"];

/// The terminal type BadTerm gives for `entry` (telnet's TTYPE, RLogin's
/// record, SSH's TERM): the entry's own, or, when it is empty or the
/// stock "ANSI", the name for its emulation, as SyncTERM gives it. RIP and
/// the other ANSI kinds are "ANSI", a name every BBS knows.
pub fn terminal_type(entry: &Entry) -> String {
    let own = entry.term_type.trim();
    if !own.is_empty() && !own.eq_ignore_ascii_case("ANSI") {
        return own.to_string();
    }
    use crate::ansi::Encoding;
    match entry.encoding {
        Encoding::Petscii | Encoding::C128 => "PETSCII",
        Encoding::Atascii => "ATASCII",
        Encoding::Viewdata => "Prestel",
        Encoding::Mode7 => "Beeb7",
        Encoding::Igs => "AtariST+VT52",
        Encoding::Cp437 | Encoding::Utf8 | Encoding::Avatar | Encoding::Rip | Encoding::Skypix => "ANSI",
    }
    .to_string()
}

/// A terminal name as RLogin and SSH give it: in lower case, as Unix keeps
/// its terminal descriptions ("ansi", not "ANSI"), except the emulations'
/// own names.
pub fn wire_terminal_name(name: &str) -> String {
    if EMULATION_NAMES.contains(&name) { name.to_string() } else { name.to_ascii_lowercase() }
}

/// RLogin's opening record (RFC 1282): client user name, server user name
/// and terminal type/speed, each ending in a NUL, after a NUL. As SyncTERM
/// does, BBSes get the password as the client user name and the user name
/// as the server user name, so they can log the caller straight in; an
/// entry with `rlogin_swap` has them the other way round. The speed is the
/// entry's baud rate emulation where it has one, 115200 where not (as
/// SyncTERM gives it, rlogin.c).
pub fn rlogin_handshake(entry: &Entry) -> Vec<u8> {
    let term = wire_terminal_name(&terminal_type(entry));
    let (first, second) = if entry.rlogin_swap {
        (entry.username.as_str(), entry.password.as_str())
    } else {
        (entry.password.as_str(), entry.username.as_str())
    };
    let mut out = vec![0];
    let speed = if entry.baud > 0 { entry.baud } else { 115_200 };
    for field in [first, second, &format!("{term}/{speed}")] {
        out.extend_from_slice(field.as_bytes());
        out.push(0);
    }
    out
}

/// A TCP connection, sending `handshake` first (RLogin), in which case the
/// server's one-byte NUL reply is not passed on.
fn spawn_tcp<F>(host: String, port: u16, handshake: Option<Vec<u8>>, sink: F)
where
    F: Fn(NetEvent) + Send + 'static,
{
    thread::spawn(move || {
        let emitter = Emitter::new(sink);
        let mut stream = match connect_tcp(&host, port) {
            Ok(s) => s,
            Err(e) => return emitter.emit(NetEvent::Closed(Some(format!("{e:#}")))),
        };
        let mut expect_ack = false;
        if let Some(h) = &handshake {
            if let Err(e) = stream.write_all(h) {
                return emitter.emit(NetEvent::Closed(Some(format!("sending the RLogin login: {e}"))));
            }
            expect_ack = true;
        }
        let queue = Queue::new(HIGH_WATER, emitter.clone());
        let (writer, stop) = match (stream.try_clone(), stream.try_clone()) {
            (Ok(w), Ok(s)) => (w, s),
            (Err(e), _) | (_, Err(e)) => return emitter.emit(NetEvent::Closed(Some(e.to_string()))),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let q = queue.clone();
        thread::spawn(move || tcp_writer(writer, rx, q));
        emitter.emit(NetEvent::Connected(Writer::new(WriterKind::Thread(tx, Stop::Socket(stop)), queue.clone())));
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            // No further ahead of the terminal than the limit.
            queue.inbound.wait(None);
            // Hung up: what is still coming is nobody's (and closing with it
            // unread tells the BBS at once).
            if queue.inbound.closed() {
                return emitter.emit(NetEvent::Closed(queue.take_error()));
            }
            let ended = match stream.read(&mut buf) {
                Ok(0) => None,
                Ok(n) => {
                    let mut data = &buf[..n];
                    if expect_ack {
                        expect_ack = false;
                        data = data.strip_prefix(&[0]).unwrap_or(data);
                    }
                    if !data.is_empty() {
                        queue.inbound.read(data.len());
                        emitter.emit(NetEvent::Data(data.to_vec()));
                    }
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => Some(e),
            };
            let why = queue.take_error().or_else(|| ended.filter(|e| !is_hang_up(e)).map(|e| e.to_string()));
            return emitter.emit(NetEvent::Closed(why));
        }
    });
}

/// Whether a read or write error is only the other end hanging up, as a
/// BBS that closes with typed keys unread does (a reset, not a close):
/// a normal end of a call, not a failure.
pub(crate) fn is_hang_up(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    )
}

/// The writing side of a TCP call, on a thread of its own.
fn tcp_writer(mut stream: TcpStream, rx: std::sync::mpsc::Receiver<Cmd>, queue: Arc<Queue>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Data(batch, data) => {
                if let Err(e) = queue.send_pieces(batch, &data, WRITE_PIECE, |piece| stream.write_all(piece)) {
                    if !is_hang_up(&e) {
                        queue.failed(format!("sending: {e}"));
                    }
                    let _ = stream.shutdown(Shutdown::Both);
                    // What is still queued will not go.
                    for cmd in rx.try_iter() {
                        if let Cmd::Data(_, d) = cmd {
                            queue.done(d.len());
                        }
                    }
                    return;
                }
            }
            Cmd::Close => return,
        }
    }
}

/// Connect to `host`, trying its addresses a quarter of a second apart and
/// keeping the first to answer (RFC 8305's Happy Eyeballs), so a dead IPv6
/// address costs 250 ms rather than the whole time allowed. Within
/// [`CONNECT_TIMEOUT`] in all. The socket has Nagle off (a key goes at
/// once) and keep-alives on (a line a router forgot is noticed, and a
/// router keeps a quiet line).
pub fn connect_tcp(host: &str, port: u16) -> Result<TcpStream> {
    let addrs = interleave(
        (host, port).to_socket_addrs().with_context(|| format!("connecting to {host}:{port}: no such host"))?.collect(),
    );
    if addrs.is_empty() {
        bail!("connecting to {host}:{port}: {host} has no addresses");
    }
    connect_any(&addrs).with_context(|| format!("connecting to {host}:{port}"))
}

/// The first of `addrs` to answer, each started [`NEXT_ADDRESS`] after the
/// one before (or at once when that one failed).
fn connect_any(addrs: &[SocketAddr]) -> io::Result<TcpStream> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut started = 0;
    let mut failed = 0;
    let mut last_err: Option<io::Error> = None;
    loop {
        if started < addrs.len() {
            let (addr, tx) = (addrs[started], tx.clone());
            let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
            thread::spawn(move || {
                let _ = tx.send(TcpStream::connect_timeout(&addr, left));
            });
            started += 1;
        }
        let wait =
            if started < addrs.len() { NEXT_ADDRESS } else { deadline.saturating_duration_since(Instant::now()) };
        let until = Instant::now() + wait;
        // Results until it is time for the next address.
        while let Ok(r) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            match r {
                Ok(s) => {
                    tune(&s);
                    return Ok(s);
                }
                Err(e) => {
                    failed += 1;
                    last_err = Some(e);
                    // All tried and all failed: no need to wait.
                    if failed == addrs.len() {
                        break;
                    }
                    // A failure starts the next address at once.
                    if started < addrs.len() {
                        break;
                    }
                }
            }
        }
        if failed == addrs.len() || Instant::now() >= deadline {
            break;
        }
    }
    match last_err {
        Some(e) if failed == addrs.len() => Err(e),
        _ => Err(io::Error::new(io::ErrorKind::TimedOut, "no answer: timed out")),
    }
}

/// IPv6 and IPv4 in turn, starting with the system's first choice.
fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let first_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (mut a, mut b): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv6() == first_v6);
    let mut out = Vec::with_capacity(a.len() + b.len());
    a.reverse();
    b.reverse();
    while !a.is_empty() || !b.is_empty() {
        out.extend(a.pop());
        out.extend(b.pop());
    }
    out
}

/// Nagle off, keep-alives (after a minute of quiet, then every 15 seconds,
/// as many times as the system tries, eight to ten), and [`SEND_BUFFER`].
fn tune(s: &TcpStream) {
    let _ = s.set_nodelay(true);
    if let Err(e) = socket2::SockRef::from(s).set_send_buffer_size(SEND_BUFFER) {
        log::debug!("send buffer: {e}");
    }
    let keepalive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60));
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows",
        target_os = "freebsd"
    ))]
    let keepalive = keepalive.with_interval(Duration::from_secs(15));
    if let Err(e) = socket2::SockRef::from(s).set_tcp_keepalive(&keepalive) {
        log::debug!("keep-alive: {e}");
    }
}

/// [`connect_tcp`] for a Tokio task (SSH, TLS).
pub(crate) async fn connect_tokio(host: &str, port: u16) -> Result<tokio::net::TcpStream> {
    let (h, p) = (host.to_string(), port);
    let s = tokio::task::spawn_blocking(move || connect_tcp(&h, p)).await.context("connecting")??;
    s.set_nonblocking(true)?;
    Ok(tokio::net::TcpStream::from_std(s)?)
}

struct SshParams {
    host: String,
    port: u16,
    user: String,
    password: String,
    key_file: Option<PathBuf>,
    agent: bool,
    key_dir: Option<PathBuf>,
    term: String,
    cols: u16,
    rows: u16,
    known_hosts: PathBuf,
    cancel: Arc<AtomicBool>,
}

/// A thread-safe wrapper around the caller's sink, so it can be shared with
/// the SSH handler.
#[derive(Clone)]
pub(crate) struct Emitter(Arc<dyn Fn(NetEvent) + Send + Sync>);

impl Emitter {
    /// Wrap a sink that is only `Send`, for sharing between tasks.
    pub(crate) fn new<F: Fn(NetEvent) + Send + 'static>(sink: F) -> Emitter {
        let sink = Mutex::new(sink);
        Emitter(Arc::new(move |ev| (sink.lock().unwrap_or_else(|e| e.into_inner()))(ev)))
    }

    pub(crate) fn emit(&self, ev: NetEvent) {
        (self.0)(ev)
    }
}

fn spawn_ssh<F>(params: SshParams, sink: F)
where
    F: Fn(NetEvent) + Send + 'static,
{
    thread::spawn(move || {
        let emitter = Emitter::new(sink);
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => return emitter.emit(NetEvent::Closed(Some(format!("starting SSH runtime: {e}")))),
        };
        let result = rt.block_on(run_ssh(params, emitter.clone()));
        emitter.emit(NetEvent::Closed(result.err().map(|e| format!("{e:#}"))));
    });
}

/// What BadTerm offers after russh's own algorithms, for BBSes that have
/// nothing newer: Mystic's cryptlib has only CBC ciphers, older servers
/// SHA-1 key exchanges and MACs. SSH takes the client's first choice that
/// the server also has, so a modern server still gets a modern one.
/// (Not diffie-hellman-group1-sha1: 1024 bits is too weak to offer.)
const OLD_KEX: [russh::kex::Name; 5] = [
    russh::kex::ECDH_SHA2_NISTP256,
    russh::kex::ECDH_SHA2_NISTP384,
    russh::kex::ECDH_SHA2_NISTP521,
    russh::kex::DH_GEX_SHA1,
    russh::kex::DH_G14_SHA1,
];
const OLD_CIPHERS: [russh::cipher::Name; 3] =
    [russh::cipher::AES_256_CBC, russh::cipher::AES_192_CBC, russh::cipher::AES_128_CBC];
const OLD_MACS: [russh::mac::Name; 1] = [russh::mac::HMAC_SHA1];

/// russh's algorithms, then the old ones (see [`OLD_KEX`]).
fn ssh_algorithms() -> russh::Preferred {
    let d = russh::Preferred::default();
    // The real key exchanges go before russh's extension markers.
    let mut kex: Vec<_> = d
        .kex
        .iter()
        .copied()
        .filter(|k| !k.as_ref().starts_with("ext-info") && !k.as_ref().starts_with("kex-strict"))
        .collect();
    kex.extend(OLD_KEX);
    kex.extend(
        d.kex.iter().copied().filter(|k| k.as_ref().starts_with("ext-info") || k.as_ref().starts_with("kex-strict")),
    );
    let mut cipher = d.cipher.to_vec();
    cipher.extend(OLD_CIPHERS);
    let mut mac = d.mac.to_vec();
    mac.extend(OLD_MACS);
    russh::Preferred { kex: kex.into(), cipher: cipher.into(), mac: mac.into(), ..d }
}

/// The old algorithms in `names`, if any, for a notice.
fn old_algorithms(names: &russh::Names) -> Vec<&'static str> {
    let mut old = Vec::new();
    if let Some(k) = OLD_KEX[3..].iter().find(|k| **k == names.kex) {
        old.push(k.as_ref());
    }
    if let Some(c) = OLD_CIPHERS.iter().find(|c| **c == names.cipher) {
        old.push(c.as_ref());
    }
    if let Some(m) = OLD_MACS.iter().find(|m| **m == names.client_mac || **m == names.server_mac) {
        old.push(m.as_ref());
    }
    old
}

struct HostKeyCheck {
    host: String,
    port: u16,
    known_hosts: PathBuf,
    emitter: Emitter,
    /// Why the key was rejected, reported instead of russh's generic error.
    problem: Arc<Mutex<Option<String>>>,
    /// The old encryption has been mentioned (a later rekey says nothing).
    told_old: bool,
}

impl client::Handler for HostKeyCheck {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => PublicKey::from(cert.public_key().clone()),
        };
        match verify_host_key(&self.host, self.port, &key, &self.known_hosts) {
            Ok(notice) => {
                if let Some(n) = notice {
                    self.emitter.emit(NetEvent::Notice(n));
                }
                Ok(true)
            }
            Err(msg) => {
                *self.problem.lock().unwrap() = Some(msg);
                Ok(false)
            }
        }
    }

    /// Say so when the BBS could only agree on old encryption.
    async fn kex_done(
        &mut self,
        _: Option<&[u8]>,
        names: &russh::Names,
        _: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let old = old_algorithms(names);
        if !old.is_empty() && !std::mem::replace(&mut self.told_old, true) {
            let list = old.join(", ");
            self.emitter
                .emit(NetEvent::Notice(format!("Old encryption with {} ({list}): it has nothing newer", self.host)));
        }
        Ok(())
    }

    /// The BBS's login banner ("log in as new"), shown as SyncTERM shows it.
    async fn auth_banner(&mut self, banner: &str, _: &mut client::Session) -> Result<(), Self::Error> {
        let text = banner.replace("\r\n", "\n").replace('\n', "\r\n");
        self.emitter.emit(NetEvent::Data(text.into_bytes()));
        Ok(())
    }
}

/// Trust-on-first-use host key check. Returns a notice when a new key was
/// recorded, or an error message when the key does not match the pinned one.
pub fn verify_host_key(host: &str, port: u16, key: &PublicKey, known_hosts: &Path) -> Result<Option<String>, String> {
    let fingerprint = key.fingerprint(HashAlg::Sha256);
    match check_known_hosts_path(host, port, key, known_hosts) {
        Ok(true) => Ok(None),
        Ok(false) => {
            learn_known_hosts_path(host, port, key, known_hosts)
                .map_err(|e| format!("saving host key to {}: {e}", known_hosts.display()))?;
            Ok(Some(format!("Trusted new SSH host key for {host}: {fingerprint}")))
        }
        // What to do about it is to accept the new key (the failure box's
        // A, see `Session::accept_new_key`), not to edit a file whose path
        // does not fit the box.
        Err(russh::keys::Error::KeyChanged { line }) => {
            log::warn!("{host}: its pinned key is line {line} of {}", known_hosts.display());
            Err(format!(
                "The SSH host key for {host} has CHANGED (now {fingerprint}). Someone may be intercepting the \
                 connection. Accept the new key only if the BBS really changed it."
            ))
        }
        Err(e) => Err(format!("reading {}: {e}", known_hosts.display())),
    }
}

/// The terminal modes SSH asks for, as SyncTERM does: Backspace is ^H
/// (BadTerm's), no XON/XOFF (a transfer's bytes), eight bits.
const PTY_MODES: [(russh::Pty, u32); 11] = [
    (russh::Pty::VERASE, 8),
    (russh::Pty::IXON, 0),
    (russh::Pty::IXOFF, 0),
    (russh::Pty::ICRNL, 1),
    (russh::Pty::ISTRIP, 0),
    (russh::Pty::CS8, 1),
    (russh::Pty::OPOST, 1),
    (russh::Pty::ONLCR, 1),
    (russh::Pty::ECHO, 1),
    (russh::Pty::TTY_OP_ISPEED, 38400),
    (russh::Pty::TTY_OP_OSPEED, 38400),
];

/// Forget the SSH host key pinned for `host` and `port`, so the next call
/// trusts the one it is shown (the user accepted a changed key).
pub fn forget_host_key(known_hosts: &Path, host: &str, port: u16) -> io::Result<()> {
    let text = match std::fs::read_to_string(known_hosts) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let name = if port == 22 { host.to_ascii_lowercase() } else { format!("[{}]:{port}", host.to_ascii_lowercase()) };
    let kept: String = text
        .lines()
        .filter(|l| {
            let hosts = l.split_whitespace().next().unwrap_or("");
            !hosts.split(',').any(|h| h.eq_ignore_ascii_case(&name))
        })
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(known_hosts, kept)
}

async fn run_ssh(mut p: SshParams, emitter: Emitter) -> Result<()> {
    if p.user.is_empty() {
        // As SyncTERM asks for its "SSH User ID", before connecting.
        let title = format!("SSH login to {}", p.host);
        let why = "Many BBSes take \"new\" or \"guest\" for a first call.".to_string();
        let user = ask(&emitter, PromptKind::User, title, why, "User name:".into(), true).await;
        p.user = user.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()).context(LOGIN_CANCELLED)?;
    }
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        // Keep-alives a BBS busy in a door does not answer do not end the
        // call; the socket's own keep-alives notice a dead line.
        keepalive_max: 0,
        preferred: ssh_algorithms(),
        // OpenSSH's floor; and no more than older cryptlib takes.
        gex: client::GexParams::new(2048, 3072, 8192)?,
        ..Default::default()
    });
    let problem = Arc::new(Mutex::new(None));
    let handler = HostKeyCheck {
        host: p.host.clone(),
        port: p.port,
        known_hosts: p.known_hosts.clone(),
        emitter: emitter.clone(),
        problem: problem.clone(),
        told_old: false,
    };
    let stream = connect_tokio(&p.host, p.port).await?;
    if p.cancel.load(Ordering::Relaxed) {
        bail!(LOGIN_CANCELLED);
    }
    let connect = client::connect_stream(config, stream, handler);
    let mut session = match tokio::time::timeout(HANDSHAKE_TIMEOUT, connect).await {
        Err(_) => bail!("SSH with {}:{}: no answer", p.host, p.port),
        Ok(Err(e)) => {
            if let Some(msg) = problem.lock().unwrap().take() {
                bail!(msg);
            }
            return Err(anyhow!(e)).with_context(|| format!("SSH with {}:{}", p.host, p.port));
        }
        Ok(Ok(s)) => s,
    };

    Login { session: &mut session, p: &p, emitter: &emitter }.run().await?;

    let channel = session.channel_open_session().await.context("opening SSH channel")?;
    channel
        .request_pty(false, &p.term, p.cols.into(), p.rows.into(), 0, 0, &PTY_MODES)
        .await
        .context("requesting a terminal")?;
    channel.request_shell(false).await.context("starting the shell")?;

    let (tx, rx) = mpsc::unbounded_channel();
    let queue = Queue::new(HIGH_WATER, emitter.clone());
    emitter.emit(NetEvent::Connected(Writer::new(WriterKind::Task(tx), queue.clone())));

    let (mut read, write) = channel.split();
    // Writing in a task of its own: waiting for the BBS to take a large
    // write must not stop the reading (its answers, its cancel).
    let mut writing = tokio::spawn(ssh_writer(write, rx, queue.clone()));
    let inbound = &queue.inbound;
    let result = loop {
        // No further ahead of the terminal than the limit (SSH's own window
        // then holds the server back).
        let full = inbound.full();
        tokio::select! {
            msg = read.wait(), if !full => match msg {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    inbound.read(data.len());
                    emitter.emit(NetEvent::Data(data.to_vec()));
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => break Ok(()),
                Some(_) => {}
            },
            () = inbound.some_taken(), if full => {}
            done = &mut writing => break done.unwrap_or(Ok(())),
        }
    };
    writing.abort();
    let _ = session.disconnect(Disconnect::ByApplication, "", "en").await;
    result
}

/// The writing side of an SSH call: what the [`Writer`] queued, a piece at
/// a time, until it closes.
async fn ssh_writer(
    write: russh::ChannelWriteHalf<client::Msg>,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    queue: Arc<Queue>,
) -> Result<()> {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Data(batch, data) => {
                for piece in data.chunks(WRITE_PIECE) {
                    let result = if queue.current(batch) { write.data(piece).await } else { Ok(()) };
                    queue.done(piece.len());
                    result.context("sending data")?;
                }
            }
            Cmd::Close => break,
        }
    }
    Ok(())
}

/// Ask the user through a [`NetEvent::Prompt`]; None if cancelled.
async fn ask(
    emitter: &Emitter,
    kind: PromptKind,
    title: String,
    instructions: String,
    prompt: String,
    echo: bool,
) -> Option<String> {
    let (reply, answer) = oneshot::channel();
    emitter.emit(NetEvent::Prompt(AuthPrompt { kind, title, instructions, prompt, echo, reply }));
    answer.await.ok().flatten()
}

/// Expand a leading `~/` to the home directory.
fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// How a login attempt went.
enum Attempt {
    Success,
    /// Rejected; the server lists the methods still worth trying.
    Failed(Vec<MethodKind>),
}

impl From<AuthResult> for Attempt {
    fn from(r: AuthResult) -> Attempt {
        match r {
            AuthResult::Success => Attempt::Success,
            AuthResult::Failure { remaining_methods, .. } => Attempt::Failed(remaining_methods.to_vec()),
        }
    }
}

/// What to do about a refused SSH login, from what the BBS still takes
/// (`methods`) and whether any key was offered.
fn refusal_hint(methods: &[MethodKind], keys_offered: bool) -> &'static str {
    let passwords = methods.contains(&MethodKind::Password) || methods.contains(&MethodKind::KeyboardInteractive);
    match (passwords, methods.contains(&MethodKind::PublicKey), keys_offered) {
        (false, true, false) => {
            "this BBS takes only SSH keys: give the entry a key file, or turn on its SSH agent keys"
        }
        (false, true, true) => "this BBS takes only SSH keys, and did not take the one offered: check the key file",
        _ => "check the user name and password",
    }
}

/// The SSH login sequence.
struct Login<'a, H: client::Handler> {
    session: &'a mut client::Handle<H>,
    p: &'a SshParams,
    emitter: &'a Emitter,
}

impl<H: client::Handler> Login<'_, H> {
    /// Try "none" (common for BBSes that run their own login), then the
    /// entry's keys, then keyboard-interactive or password, prompting for
    /// whatever is not stored.
    async fn run(&mut self) -> Result<()> {
        let user = self.p.user.clone();
        let mut methods = match self.session.authenticate_none(&user).await?.into() {
            Attempt::Success => return Ok(()),
            Attempt::Failed(m) => m,
        };
        let mut keys_offered = false;
        if methods.contains(&MethodKind::PublicKey) {
            match self.public_keys().await? {
                Some(Attempt::Success) => return Ok(()),
                Some(Attempt::Failed(m)) => {
                    keys_offered = true;
                    methods = m;
                }
                None => {}
            }
        }
        // Like OpenSSH, keyboard-interactive first: servers that offer it
        // (PAM, one-time codes) often refuse plain password logins. If it
        // already asked the user, the password method would only ask again.
        let mut asked = false;
        if methods.contains(&MethodKind::KeyboardInteractive) {
            let (attempt, a) = self.keyboard_interactive().await?;
            asked = a;
            match attempt {
                Attempt::Success => return Ok(()),
                Attempt::Failed(m) => methods = m,
            }
        }
        if !asked && methods.contains(&MethodKind::Password) {
            match self.password().await? {
                Attempt::Success => return Ok(()),
                Attempt::Failed(m) => methods = m,
            }
        }
        let offered: Vec<&str> = methods.iter().map(<&str>::from).collect();
        log::debug!("SSH login refused; server still offers {offered:?}");
        bail!("SSH login as \"{user}\" was refused: {}", refusal_hint(&methods, keys_offered))
    }

    async fn ask(&self, kind: PromptKind, instructions: String, prompt: String, echo: bool) -> Option<String> {
        let title = format!("SSH login to {}", self.p.host);
        ask(self.emitter, kind, title, instructions, prompt, echo).await
    }

    async fn ask_password(&self, retry: bool) -> Result<String> {
        let why = if retry { "That password was not accepted." } else { "" };
        let prompt = format!("Password for {}:", self.p.user);
        self.ask(PromptKind::Password, why.into(), prompt, false).await.context(LOGIN_CANCELLED)
    }

    /// The stored password once, then up to [`MAX_PROMPTED_ATTEMPTS`]
    /// typed ones.
    async fn password(&mut self) -> Result<Attempt> {
        let mut stored = (!self.p.password.is_empty()).then(|| self.p.password.clone());
        let (mut retry, mut asked) = (false, 0);
        let mut last = Attempt::Failed(vec![MethodKind::Password]);
        while asked < MAX_PROMPTED_ATTEMPTS {
            let pw = match stored.take() {
                Some(pw) => pw,
                None => {
                    asked += 1;
                    self.ask_password(retry).await?
                }
            };
            last = self.session.authenticate_password(&self.p.user, pw).await?.into();
            match &last {
                Attempt::Failed(m) if m.contains(&MethodKind::Password) => retry = true,
                _ => break,
            }
        }
        Ok(last)
    }

    /// Answer the server's questions. A lone hidden question is taken to be
    /// the password, so a stored one answers it the first time. Also returns
    /// whether the user was asked anything.
    async fn keyboard_interactive(&mut self) -> Result<(Attempt, bool)> {
        let user = self.p.user.clone();
        let mut stored = (!self.p.password.is_empty()).then(|| self.p.password.clone());
        let (mut retry, mut asked) = (false, false);
        let mut last = Attempt::Failed(vec![MethodKind::KeyboardInteractive]);
        // A stored password gets one try ahead of the typed ones.
        let attempts = MAX_PROMPTED_ATTEMPTS + usize::from(stored.is_some());
        'attempts: for _ in 0..attempts {
            let mut resp = self.session.authenticate_keyboard_interactive_start(&user, None).await?;
            for _ in 0..MAX_KBD_INTERACTIVE_ROUNDS {
                let (name, instructions, prompts) = match resp {
                    KeyboardInteractiveAuthResponse::Success => return Ok((Attempt::Success, asked)),
                    KeyboardInteractiveAuthResponse::Failure { remaining_methods, .. } => {
                        last = Attempt::Failed(remaining_methods.to_vec());
                        // Retry only after a wrong answer: one the user typed,
                        // or the stored password (the user is asked next time).
                        let used_stored = stored.is_none() && !self.p.password.is_empty();
                        if !remaining_methods.contains(&MethodKind::KeyboardInteractive) || !asked && !used_stored {
                            break 'attempts;
                        }
                        retry = true;
                        continue 'attempts;
                    }
                    KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                        (name, instructions, prompts)
                    }
                };
                let mut answers = Vec::with_capacity(prompts.len());
                if let ([only], Some(pw)) = (prompts.as_slice(), stored.as_ref())
                    && !only.echo
                {
                    answers.push(pw.clone());
                    stored = None;
                } else {
                    let mut info = [name.trim(), instructions.trim()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if retry && info.is_empty() {
                        info = "That answer was not accepted.".into();
                    }
                    for q in &prompts {
                        let kind = if q.echo { PromptKind::Interactive } else { PromptKind::Password };
                        let text = if q.prompt.trim().is_empty() { "Password:" } else { q.prompt.trim() };
                        asked = true;
                        let answer = self.ask(kind, info.clone(), text.into(), q.echo).await;
                        answers.push(answer.context(LOGIN_CANCELLED)?);
                    }
                }
                resp = self.session.authenticate_keyboard_interactive_respond(answers).await?;
            }
            break;
        }
        Ok((last, asked))
    }

    /// The entry's key file; and where the entry asks for them, the agent's
    /// keys and the default key files: [`MAX_KEYS`] in all, as each refused
    /// key is a failed login to the BBS (Synchronet and ENiGMA hang up at
    /// the third, ENiGMA locks the account at the ninth), and the password
    /// must still get its turn. Returns None if no key was offered at all.
    async fn public_keys(&mut self) -> Result<Option<Attempt>> {
        let rsa_hash = self.session.best_supported_rsa_hash().await.ok().flatten().flatten();
        let mut offered: Vec<PublicKey> = Vec::new();
        let mut last = None;

        if let Some(path) = self.p.key_file.clone()
            && let Some(key) = self.load_key(&path, true).await?
        {
            offered.push(key.public_key().clone());
            let r = self.offer_key(key, rsa_hash).await?;
            if matches!(r, Attempt::Success) {
                return Ok(Some(r));
            }
            last = Some(r);
        }

        if self.p.agent
            && let Some(mut agent) = connect_agent().await
        {
            let identities = agent.request_identities().await.unwrap_or_else(|e| {
                log::debug!("listing SSH agent keys: {e}");
                Vec::new()
            });
            for id in identities {
                let AgentIdentity::PublicKey { key, .. } = id else { continue };
                if offered.len() >= MAX_KEYS {
                    return Ok(last);
                }
                if offered.contains(&key) {
                    continue;
                }
                offered.push(key.clone());
                let hash = if key.algorithm().is_rsa() { rsa_hash } else { None };
                match self.session.authenticate_publickey_with(&self.p.user, key, hash, &mut agent).await {
                    Ok(r) => match Attempt::from(r) {
                        Attempt::Success => return Ok(Some(Attempt::Success)),
                        failed => last = Some(failed),
                    },
                    Err(e) => log::debug!("SSH agent signing failed: {e}"),
                }
            }
        }

        if let Some(dir) = self.p.key_dir.clone() {
            for name in DEFAULT_KEY_FILES {
                if offered.len() >= MAX_KEYS {
                    break;
                }
                let path = dir.join(name);
                if Some(&path) == self.p.key_file.as_ref() || !path.exists() {
                    continue;
                }
                // Encrypted default keys are skipped rather than asking for
                // their passphrase on every BBS that offers public keys;
                // load them into the agent, or name one in the entry.
                let Some(key) = self.load_key(&path, false).await? else { continue };
                if offered.contains(key.public_key()) {
                    continue;
                }
                offered.push(key.public_key().clone());
                match self.offer_key(key, rsa_hash).await? {
                    Attempt::Success => return Ok(Some(Attempt::Success)),
                    failed => last = Some(failed),
                }
            }
        }
        Ok(last)
    }

    async fn offer_key(&mut self, key: PrivateKey, rsa_hash: Option<HashAlg>) -> Result<Attempt> {
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash);
        Ok(self.session.authenticate_publickey(&self.p.user, key).await?.into())
    }

    /// Load a private key. For the entry's own key (`ask`), an encrypted key
    /// prompts for its passphrase and problems are reported; otherwise they
    /// only skip the key.
    async fn load_key(&self, path: &Path, ask: bool) -> Result<Option<PrivateKey>> {
        let shown = path.display().to_string();
        let mut why = String::new();
        let mut passphrase: Option<String> = None;
        for _ in 0..=MAX_PROMPTED_ATTEMPTS {
            match russh::keys::load_secret_key(path, passphrase.as_deref()) {
                Ok(key) => return Ok(Some(key)),
                Err(e) if !ask => {
                    log::debug!("skipping SSH key {shown}: {e}");
                    return Ok(None);
                }
                Err(russh::keys::Error::KeyIsEncrypted) => {}
                // A wrong passphrase shows up as a decryption error.
                Err(russh::keys::Error::SshKey(_)) if passphrase.is_some() => {
                    why = "That passphrase was not accepted.".into();
                }
                Err(e) => {
                    self.emitter.emit(NetEvent::Notice(format!("Cannot use SSH key {shown}: {e}")));
                    return Ok(None);
                }
            }
            let prompt = format!("Passphrase for {shown}:");
            match self.ask(PromptKind::Passphrase, why.clone(), prompt, false).await {
                Some(p) => passphrase = Some(p),
                // Skip the key; other methods may still work.
                None => return Ok(None),
            }
        }
        Ok(None)
    }
}

/// Connect to the user's SSH agent, if one is running.
async fn connect_agent() -> Option<AgentClient<Box<dyn AgentStream + Send + Unpin>>> {
    #[cfg(unix)]
    {
        match AgentClient::connect_env().await {
            Ok(a) => Some(a.dynamic()),
            Err(e) => {
                log::debug!("no SSH agent: {e}");
                None
            }
        }
    }
    #[cfg(windows)]
    {
        // The Windows OpenSSH agent service, then PuTTY's Pageant.
        if let Ok(a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            return Some(a.dynamic());
        }
        match AgentClient::connect_pageant().await {
            Ok(a) => Some(a.dynamic()),
            Err(e) => {
                log::debug!("no SSH agent: {e}");
                None
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaves_ipv6_and_ipv4() {
        let a: Vec<SocketAddr> = ["[::1]:23", "[::2]:23", "127.0.0.1:23", "127.0.0.2:23", "[::3]:23"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        let got: Vec<String> = interleave(a).iter().map(ToString::to_string).collect();
        assert_eq!(got, ["[::1]:23", "127.0.0.1:23", "[::2]:23", "127.0.0.2:23", "[::3]:23"]);
    }

    /// An address that never answers (here a listener whose queue is
    /// full, so its SYNs are dropped, as a dead IPv6 route's are) costs a
    /// quarter of a second, not the 15 s allowed.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "a full queue drops SYNs on Linux; macOS answers them")]
    fn an_address_that_never_answers_is_passed_over() {
        use socket2::{Domain, Socket, Type};
        let dead = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        dead.bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into()).unwrap();
        dead.listen(0).unwrap();
        let dead_addr = dead.local_addr().unwrap().as_socket().unwrap();
        // Fill its queue.
        let _held: Vec<_> =
            (0..3).filter_map(|_| TcpStream::connect_timeout(&dead_addr, Duration::from_millis(300)).ok()).collect();
        let good = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let good_addr = good.local_addr().unwrap();
        let started = Instant::now();
        let s = connect_any(&[dead_addr, good_addr]).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(s.peer_addr().unwrap(), good_addr);
        // Nagle off, keep-alives on, the send buffer held (Linux reports
        // twice what was asked).
        assert!(s.nodelay().unwrap());
        assert!(socket2::SockRef::from(&s).keepalive().unwrap());
        let held = socket2::SockRef::from(&s).send_buffer_size().unwrap();
        assert!((SEND_BUFFER..=2 * SEND_BUFFER).contains(&held), "{held}");
    }

    #[test]
    fn terminal_names() {
        use crate::ansi::Encoding;
        let name =
            |encoding, term: &str| terminal_type(&Entry { encoding, term_type: term.into(), ..Entry::default() });
        assert_eq!(name(Encoding::Cp437, "ANSI"), "ANSI");
        assert_eq!(name(Encoding::Petscii, "ANSI"), "PETSCII");
        assert_eq!(name(Encoding::Petscii, ""), "PETSCII");
        assert_eq!(name(Encoding::Atascii, "ansi"), "ATASCII");
        assert_eq!(name(Encoding::Mode7, ""), "Beeb7");
        assert_eq!(name(Encoding::Rip, ""), "ANSI");
        assert_eq!(name(Encoding::Petscii, "xterm"), "xterm");
        // Over SSH and RLogin: the ANSI kinds in lower case, the emulations
        // as BBSes compare them.
        assert_eq!(wire_terminal_name("ANSI"), "ansi");
        assert_eq!(wire_terminal_name("PETSCII"), "PETSCII");
    }

    /// A refused login says what to do about it: a key, where the BBS
    /// takes only keys, and none was offered.
    #[test]
    fn refused_logins_say_why() {
        use MethodKind::*;
        assert!(refusal_hint(&[PublicKey], false).contains("give the entry a key file"));
        assert!(refusal_hint(&[PublicKey], true).contains("did not take the one offered"));
        assert_eq!(refusal_hint(&[PublicKey, Password], true), "check the user name and password");
        assert_eq!(refusal_hint(&[KeyboardInteractive], false), "check the user name and password");
    }

    #[test]
    fn rlogin_records() {
        let e = Entry { username: "user".into(), password: "pw".into(), ..Entry::default() };
        assert_eq!(rlogin_handshake(&e), b"\0pw\0user\0ansi/115200\0");
        let e = Entry { rlogin_swap: true, encoding: crate::ansi::Encoding::Petscii, ..e };
        assert_eq!(rlogin_handshake(&e), b"\0user\0pw\0PETSCII/115200\0");
        // A board called at a baud rate is told it.
        let e = Entry { baud: 2400, ..e };
        assert_eq!(rlogin_handshake(&e), b"\0user\0pw\0PETSCII/2400\0");
    }
}
