//! A live connection to a BBS: protocol decoding, terminal state, ZMODEM
//! transfers and session capture. Networking lives in [`crate::transport`].

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::ansi::{TermEvent, Terminal};
use crate::autologin::{AutoLogin, Step};
use crate::codepage::Charset;
use crate::dialer::Entry;
use crate::screen::Screen;
use crate::telnet::Telnet;
use crate::transfer::{
    self, Download, Kermit, Outcome, TrailerFilter, Transfer, Upload, XyProtocol, XyReceive, XySend,
};
pub use crate::transport::{AuthPrompt, ConnectOptions, NetEvent, PromptKind, Writer, spawn_connection};

/// X/YMODEM's "no" (and a receiver's ask for checksums).
const NAK: u8 = 0x15;
/// How long a receiver's ask on the screen is taken to be a waiting
/// receiver's: one that waits asks again sooner (lrzsz every 10 s).
const ASK_FRESH: Duration = Duration::from_secs(30);
/// How long the BBS must be quiet before the text at the cursor is taken
/// for a prompt.
const PROMPT_QUIET: Duration = Duration::from_millis(250);

/// How soon after answering a BBS that hangs up may be called busy.
const BUSY_WINDOW: Duration = Duration::from_secs(30);

/// Whether the BBS's last lines say it has no free line (not a "busy"
/// further up the screen, such as a who's-online list).
fn says_busy(screen: &Screen) -> bool {
    const WORDS: [&str; 6] = ["busy", "no free node", "all nodes", "all lines", "try again later", "too many users"];
    let (_, y) = screen.cursor();
    (y.saturating_sub(3)..=y.min(screen.rows().saturating_sub(1))).any(|y| {
        let line = Screen::row_text(screen.row(y)).to_ascii_lowercase();
        WORDS.iter().any(|w| line.contains(w))
    })
}

/// Whether a call that could not be made may get through if tried again:
/// the BBS refused it or did not answer, or the modem heard BUSY or no
/// answer. Not a name with no address, an SSH or TLS greeting that failed
/// (no common cipher), or a modem that cannot dial.
fn worth_redialing(error: &str) -> bool {
    const HOPELESS: [&str; 6] =
        ["no such host", "has no addresses", "NO DIALTONE", "NO DIAL TONE", "(ERROR)", "(DELAYED)"];
    error.starts_with("connecting to ") && !HOPELESS.iter().any(|w| error.contains(w))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Connecting,
    Connected,
    Closed,
}

/// Where a session keeps the files it produces.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub scrollback: usize,
    pub known_hosts: PathBuf,
    pub download_dir: PathBuf,
    /// Offer the SSH agent's keys when logging in.
    pub ssh_agent: bool,
    /// Where default SSH keys (`id_ed25519`, ...) are looked for.
    pub ssh_key_dir: Option<PathBuf>,
    /// The modem, for modem entries.
    pub modem: crate::modem::ModemConfig,
}

/// Things the front end should react to.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    /// The connection is up (for SSH, the login succeeded).
    Connected,
    Term(TermEvent),
    Notice(String),
    /// The BBS is waiting to receive files (it sent ZRINIT); ask the user
    /// what to upload, then call [`Session::start_upload`] or
    /// [`Session::decline_upload`].
    UploadRequested,
    /// The BBS stopped waiting for the upload it asked for (it cancelled):
    /// close the file picker.
    UploadWithdrawn,
    /// The login has a question for the user: see [`Session::auth_prompt`],
    /// and reply with [`Session::answer_prompt`].
    AuthPrompt,
    TransferStarted,
    TransferFinished(Outcome),
}

pub struct Session {
    pub entry: Entry,
    pub term: Terminal,
    pub state: State,
    /// Why the session closed, if it failed.
    pub error: Option<String>,
    config: SessionConfig,
    telnet: Option<Telnet>,
    writer: Option<Writer>,
    capture: Option<Capture>,
    transfer: Option<Transfer>,
    /// The transfer is a RIP one whose RIP files are shown as they come.
    rip_shows: bool,
    /// What came while RIP had commands yet to run (see
    /// [`Terminal::rip_waits`]). It may be a transfer, which one of them says
    /// all about.
    unread: Vec<u8>,
    /// The transfer is SkyPix's, of a brush or sample of this mode.
    skypix_load: Option<u32>,
    /// Bytes received since the BBS asked for an upload, held until the user
    /// picks files (they include the ZRINIT the sender needs to see).
    upload_wait: Option<Vec<u8>>,
    /// The last byte the BBS sent that was shown, whether it stood alone
    /// (not the end of a word), and when: a receiver's ask ('C', 'G' or
    /// NAK), when an X/YMODEM upload is chosen after it.
    last_shown: Option<(u8, bool, Instant)>,
    auth_prompt: Option<AuthPrompt>,
    login: AutoLogin,
    /// When data last arrived, until a login prompt check has looked at it.
    quiet_since: Option<Instant>,
    /// Baud rate emulation: received data waiting to be shown, how many
    /// bytes may go now, and when that was worked out.
    paced: VecDeque<u8>,
    /// Bytes read for what waits in `paced`, not yet said to be taken (see
    /// [`Writer::taken`]): the line is held back to the emulated rate.
    paced_owed: usize,
    pace_credit: f64,
    pace_at: Instant,
    /// How far into a DECSCS sequence the data shown so far is.
    speed_watch: SpeedWatch,
    /// The end of the last data chunk, so a ZMODEM header split across two
    /// reads is still recognized.
    scan_tail: Vec<u8>,
    /// Hides ZMODEM's closing bytes from the terminal after a transfer.
    trailer: Option<TrailerFilter>,
    /// Telnet's binary mode was asked for at the start of the transfer, to
    /// be left again at its end (as SyncTERM does).
    binary_for_transfer: bool,
    started: Instant,
    connected_at: Option<Instant>,
    events: Vec<SessionEvent>,
    /// A copy of what is shown, for a script, while it is Some.
    pub tap: Option<Vec<u8>>,
    /// Tells the connection thread the call was hung up (a dial stops).
    cancel: Arc<AtomicBool>,
    /// The BBS ended the call (not a hang-up here).
    ended_by_bbs: bool,
}

impl Session {
    pub fn new(entry: Entry, cols: usize, rows: usize, config: SessionConfig) -> Session {
        let login = AutoLogin::new(&entry);
        let mut term = Terminal::new(cols, rows, config.scrollback);
        term.encoding = entry.encoding;
        term.screen.base_font = entry.font;
        term.screen.base_ice = entry.ice.unwrap_or(false);
        term.screen.ice_colors = term.screen.base_ice;
        term.screen.look.fonts[0] = entry.font;
        // A Unix host, told it talks to an xterm, holds the wrap at the last
        // column; so does a board SyncTERM's list says needs it (ForceLCF).
        term.screen.base_wrap = crate::screen::Wrap::for_terminal_type(&crate::transport::terminal_type(&entry));
        let forced = entry.syncterm.get("ForceLCF").is_some_and(|v| matches!(v.trim(), "true" | "1" | "yes"));
        if forced {
            term.screen.base_wrap = crate::screen::Wrap::Vt;
            term.screen.wrap_forced = true;
        }
        term.screen.wrap = term.screen.base_wrap;
        // Shown at the entry's baud rate, until the BBS asks for another.
        term.speed = entry.baud;
        // A C64 or Atari system: its colors and font.
        term.start_emulation();
        let telnet = entry.protocol.is_telnet().then(|| {
            let t = Telnet::new(&crate::transport::terminal_type(&entry), cols as u16, rows as u16);
            if entry.telnet_binary { t } else { t.without_binary() }
        });
        Session {
            entry,
            term,
            state: State::Connecting,
            error: None,
            config,
            telnet,
            writer: None,
            capture: None,
            transfer: None,
            rip_shows: false,
            unread: Vec::new(),
            skypix_load: None,
            upload_wait: None,
            last_shown: None,
            auth_prompt: None,
            login,
            quiet_since: None,
            paced: VecDeque::new(),
            paced_owed: 0,
            pace_credit: 0.0,
            pace_at: Instant::now(),
            speed_watch: SpeedWatch::default(),
            scan_tail: Vec::new(),
            trailer: None,
            binary_for_transfer: false,
            started: Instant::now(),
            connected_at: None,
            events: Vec::new(),
            tap: None,
            cancel: Arc::new(AtomicBool::new(false)),
            ended_by_bbs: false,
        }
    }

    /// Start connecting in the background; events arrive through `sink` and
    /// must be passed to [`Session::handle`].
    pub fn connect<F>(&self, sink: F)
    where
        F: Fn(NetEvent) + Send + 'static,
    {
        let opts = ConnectOptions {
            cols: self.term.screen.cols() as u16,
            rows: self.term.screen.rows() as u16,
            known_hosts: self.config.known_hosts.clone(),
            ssh_agent: self.config.ssh_agent,
            ssh_key_dir: self.config.ssh_key_dir.clone(),
            modem: self.config.modem.clone(),
            cancel: self.cancel.clone(),
        };
        spawn_connection(&self.entry, &opts, sink);
    }

    pub fn handle(&mut self, ev: NetEvent) {
        match ev {
            NetEvent::Connected(w) => {
                self.writer = Some(w);
                if let Some(t) = &mut self.telnet {
                    let first = t.start(self.entry.telnet_wait);
                    self.write_raw(&first);
                }
                self.state = State::Connected;
                self.connected_at = Some(Instant::now());
                self.login.connected();
                self.events.push(SessionEvent::Connected);
            }
            NetEvent::Data(bytes) => self.receive(&bytes),
            NetEvent::Sent => self.resume_transfer(),
            NetEvent::Notice(msg) => self.events.push(SessionEvent::Notice(msg)),
            NetEvent::Prompt(p) => {
                self.auth_prompt = Some(p);
                self.events.push(SessionEvent::AuthPrompt);
            }
            NetEvent::Closed(err) => {
                self.ended_by_bbs = self.state != State::Closed;
                self.auth_prompt = None;
                self.state = State::Closed;
                self.error = err;
                self.writer = None;
                self.end_transfer(Some(Outcome::Failed("the connection closed".into())));
                // The call is over: its capture is whole on the disk now,
                // not once the finished call is cleared.
                if let Some(c) = &mut self.capture {
                    let _ = c.file.flush();
                }
            }
        }
    }

    fn receive(&mut self, bytes: &[u8]) {
        let read = bytes.len();
        let data = match &mut self.telnet {
            Some(t) => {
                let (mut data, mut reply) = (Vec::with_capacity(bytes.len()), Vec::new());
                t.receive(bytes, &mut data, &mut reply);
                if !reply.is_empty() {
                    self.write_raw(&reply);
                }
                data
            }
            None => bytes.to_vec(),
        };
        // Transfers are not slowed down.
        if self.term.speed == 0 || self.transfer.is_some() && self.paced.is_empty() {
            self.show_now(data);
            self.quiet_since = Some(Instant::now());
            self.taken(read);
        } else {
            if self.paced.is_empty() {
                self.pace_at = Instant::now();
            }
            self.paced.extend(data);
            self.paced_owed += read;
            self.pump();
        }
    }

    /// Show data as it came, until the BBS asks for a speed (DECSCS): what
    /// follows that waits to be shown at it.
    fn show_now(&mut self, mut data: Vec<u8>) {
        while let Some(end) = self.speed_watch.find(&data) {
            let rest = data.split_off(end);
            self.process(data);
            data = rest;
            if self.term.speed > 0 && self.transfer.is_none() {
                self.pace_at = Instant::now();
                self.pace_credit = 0.0;
                self.paced.extend(data);
                return;
            }
        }
        self.process(data);
    }

    /// `n` bytes read have been taken: the connection reads on (it reads no
    /// further ahead than a limit, so a fast line is held back rather than
    /// piling up here).
    fn taken(&self, n: usize) {
        if let Some(w) = &self.writer {
            w.taken(n);
        }
    }

    /// Whether received data is waiting for baud rate emulation: call
    /// [`Session::pump`] often (every frame) while it is.
    pub fn pacing(&self) -> bool {
        !self.paced.is_empty()
    }

    /// Whether what the BBS sent is still being shown: paced at the baud
    /// rate, or held by the terminal (see [`Terminal::showing`]). A call
    /// the BBS has hung up is over, as in SyncTERM, once it is not.
    pub fn showing(&self) -> bool {
        self.pacing() || self.term.showing()
    }

    /// Show as much paced data as the emulated baud rate allows by now: ten
    /// bits per byte, as with a modem's start and stop bits.
    pub fn pump(&mut self) {
        if self.paced.is_empty() {
            return;
        }
        let now = Instant::now();
        let speed = self.term.speed;
        self.pace_credit += now.duration_since(self.pace_at).as_secs_f64() * speed as f64 / 10.0;
        self.pace_at = now;
        let n = (self.pace_credit as usize).min(self.paced.len());
        if n == 0 {
            return;
        }
        let mut chunk: Vec<u8> = self.paced.drain(..n).collect();
        // A speed asked for in it: what follows goes at that speed.
        if let Some(end) = self.speed_watch.find(&chunk) {
            for b in chunk.split_off(end).into_iter().rev() {
                self.paced.push_front(b);
            }
        }
        self.pace_credit -= chunk.len() as f64;
        self.process(chunk);
        if self.term.speed != speed {
            self.pace_credit = 0.0;
        }
        // A transfer that started in that chunk gets the rest at once; so
        // does all of it when the BBS turns the emulation off.
        if self.transfer.is_some() || self.term.speed == 0 {
            let rest: Vec<u8> = self.paced.drain(..).collect();
            if self.transfer.is_some() {
                self.process(rest);
            } else {
                self.show_now(rest);
            }
        }
        // The line goes on at the emulated rate.
        let owed = if self.paced.is_empty() { self.paced_owed } else { n.min(self.paced_owed) };
        self.paced_owed -= owed;
        self.taken(owed);
        if self.paced.is_empty() {
            self.pace_credit = 0.0;
        }
        self.quiet_since = Some(now);
    }

    /// Answer a login prompt, once the BBS has been quiet for a moment (so
    /// half a line is not taken for a prompt).
    fn check_login_prompt(&mut self) {
        // (Nor is it all there while some of it waits for a picture or a tune.)
        if self.quiet_since.is_some() && self.term.syncterm.hold.is_some() {
            self.quiet_since = Some(Instant::now());
        }
        let Some(t) = self.quiet_since else { return };
        if t.elapsed() < PROMPT_QUIET || self.transfer.is_some() || self.upload_wait.is_some() {
            return;
        }
        self.quiet_since = None;
        if let Some(step) = self.login.answer(&self.prompt()) {
            self.send_login_step(step);
        }
    }

    /// The text left of the cursor on its line: the question the BBS is
    /// waiting on an answer to, if it asked one.
    pub fn prompt(&self) -> String {
        let screen = &self.term.screen;
        let (x, y) = screen.cursor();
        let row = screen.row(y);
        // A C64's or Atari's screen holds screen codes, not ASCII.
        match self.term.text_codepage().filter(|cp| cp.screen_codes()) {
            Some(cp) => row[..x.min(row.len())].iter().map(|c| cp.decode(c.ch)).collect(),
            None => Screen::row_text(&row[..x.min(row.len())]),
        }
    }

    /// The mouse button went down on the RIP graphics: true if there is
    /// something there to click, shown pressed until it comes up.
    pub fn rip_down(&mut self, x: usize, y: usize) -> bool {
        self.term.rip_down(x, y)
    }

    /// The mouse button came up, on the RIP graphics or off them (None):
    /// send what the click sends. False if it sends nothing (now: a
    /// question for the user may come first).
    pub fn rip_up(&mut self, at: Option<(usize, usize)>) -> bool {
        let out = self.term.rip_up(at);
        if let Some(text) = &out {
            self.send(text);
        }
        self.events.extend(self.term.take_events().into_iter().map(SessionEvent::Term));
        out.is_some()
    }

    /// Answer RIPscrip's question for a text variable (None: cancelled),
    /// sending what was waiting for it.
    pub fn answer_rip(&mut self, answer: Option<String>) {
        self.term.rip_answer(answer);
        let replies = self.term.take_replies();
        if !replies.is_empty() {
            self.send(&replies);
        }
        self.events.extend(self.term.take_events().into_iter().map(SessionEvent::Term));
    }

    /// Send the next part of the stored login (Alt-L): the user name, the
    /// password, then the system password. False when there is nothing
    /// (more) to send.
    pub fn send_login(&mut self) -> bool {
        match self.login.next_step() {
            Some(step) => {
                self.send_login_step(step);
                true
            }
            None => false,
        }
    }

    /// Whether the entry has a user name or password to log in with.
    pub fn has_login(&self) -> bool {
        self.login.has_login()
    }

    /// Whether the protocol (RLogin, SSH) logged in with the entry's user
    /// name and password, leaving only a system password to send.
    pub fn login_by_protocol(&self) -> bool {
        self.login.by_protocol()
    }

    fn send_login_step(&mut self, step: Step) {
        let (text, what) = match step {
            Step::User(u) => (u, "user name"),
            Step::Password(p) => (p, "password"),
            Step::System(p) => (p, "system password"),
        };
        let bytes = self.term.encoding.encode_text(&format!("{text}\r"));
        self.send(&bytes);
        self.events.push(SessionEvent::Notice(format!("Sent your {what}")));
    }

    /// Route decoded data to an active transfer, or detect a new one, or
    /// show it on the terminal.
    fn process(&mut self, mut data: Vec<u8>) {
        if !self.unread.is_empty() || self.rip_first() {
            self.unread.append(&mut data);
            if self.rip_first() {
                return;
            }
            data = std::mem::take(&mut self.unread);
        }
        self.read(data);
    }

    /// Whether what comes has to wait for the commands RIP has yet to run.
    fn rip_first(&self) -> bool {
        self.transfer.is_none() && self.upload_wait.is_none() && self.term.rip_waits()
    }

    /// The user begins a transfer: all that came before it is the screen's.
    /// Not if the BBS has begun one in it, unless that asks for files too.
    fn catch_up(&mut self) -> Result<()> {
        let unread = std::mem::take(&mut self.unread);
        if !unread.is_empty() {
            self.read(unread);
        }
        if !self.unread.is_empty() && !self.unread.starts_with(transfer::ZRINIT) {
            anyhow::bail!("a transfer is already in progress");
        }
        Ok(())
    }

    fn read(&mut self, mut data: Vec<u8>) {
        if let Some(f) = &mut self.trailer
            && !f.strip(&mut data)
        {
            self.trailer = None;
        }
        if let Some(t) = &mut self.transfer {
            let mut out = Vec::new();
            let (room, unsent) = line(&self.writer);
            t.set_line(room, unsent);
            t.feed(&data, &mut out);
            self.send_for_transfer(&out);
            return;
        }
        if let Some(buf) = &mut self.upload_wait {
            buf.extend_from_slice(&data);
            // The BBS gave up waiting (its receiver cancels with CANs): the
            // picker goes, and what it says next is shown.
            if let Some(end) = transfer::find(buf, &[0x18; 5]) {
                let rest = buf.split_off(end + 5);
                self.upload_wait = None;
                self.events.push(SessionEvent::UploadWithdrawn);
                let text = rest.iter().position(|&b| b != 0x18 && b != 0x08).unwrap_or(rest.len());
                self.process(rest[text..].to_vec());
            }
            return;
        }

        let mut scan = std::mem::take(&mut self.scan_tail);
        let already_shown = scan.len();
        scan.extend_from_slice(&data);
        if let Some(i) = transfer::find(&scan, transfer::ZRQINIT) {
            if !self.show_before(&scan[already_shown.min(i)..i], &scan[i..]) {
                return;
            }
            let started = Download::new(self.config.download_dir.clone())
                .map(|d| d.with_origin(&self.entry.system_id()).answering_sender());
            match started {
                Ok(d) => {
                    self.transfer = Some(Transfer::Download(d));
                    self.began_transfer();
                    self.process(scan[i..].to_vec());
                }
                Err(e) => self.events.push(SessionEvent::Notice(format!("Cannot start download: {e:#}"))),
            }
            return;
        }
        if let Some(i) = transfer::find(&scan, transfer::ZRINIT) {
            if !self.show_before(&scan[already_shown.min(i)..i], &scan[i..]) {
                return;
            }
            self.upload_wait = Some(scan[i..].to_vec());
            self.events.push(SessionEvent::UploadRequested);
            return;
        }
        // A Kermit sending: its Send-Init packet.
        if let Some(i) = crate::kermit::find_send_init(&scan) {
            if !self.show_before(&scan[already_shown.min(i)..i], &scan[i..]) {
                return;
            }
            self.transfer = Some(Transfer::Kermit(Kermit::receive(self.config.download_dir.clone())));
            self.began_transfer();
            self.process(scan[i..].to_vec());
            return;
        }
        let keep = scan.len().min(transfer::ZRQINIT.len() - 1);
        self.scan_tail = scan[scan.len() - keep..].to_vec();
        if let Some(&b) = data.last() {
            let before = data.len().checked_sub(2).map(|i| data[i]).or(self.last_shown.map(|(b, ..)| b));
            // A receiver's asks pile up ("CCC"); a word's last letter is not one.
            let alone = before.is_none_or(|p| p == b || !p.is_ascii_alphanumeric());
            self.last_shown = Some((b, alone, Instant::now()));
        }
        self.show(&data);
    }

    /// Show what came before a transfer. False if the transfer is not to be
    /// begun now: that began it (RIP says where its files go), or has yet to.
    fn show_before(&mut self, data: &[u8], transfer: &[u8]) -> bool {
        self.show(data);
        if self.transfer.is_none() && !self.term.rip_waits() {
            return true;
        }
        self.process(transfer.to_vec());
        false
    }

    fn show(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if let Some(c) = &mut self.capture {
            c.write(data, self.term.charset());
            // What a slowed-down screen shows after the call ended.
            if self.state == State::Closed {
                let _ = c.file.flush();
            }
        }
        if let Some(t) = &mut self.tap {
            t.extend_from_slice(data);
        }
        self.term.feed(data);
        self.shown();
    }

    /// What came of what the terminal was fed, or of time passing: replies,
    /// events, and a transfer the BBS begins.
    fn shown(&mut self) {
        // (Not into a transfer: a reply that was long in coming waits for its
        // end.)
        if self.transfer.is_none() {
            let replies = self.term.take_replies();
            self.send(&replies);
        }
        self.events.extend(self.term.take_events().into_iter().map(SessionEvent::Term));
        if let Some((block, rest)) = self.term.take_rip_block() {
            // (What waited came after it: it is the transfer's too.)
            let unread = std::mem::take(&mut self.unread);
            self.start_rip_block(&block);
            self.process(rest);
            self.process(unread);
        }
        if let Some((t, rest)) = self.term.take_skypix_transfer() {
            // To the BBS's folder in the cache (BRU:, on the Amiga).
            let dir = match &self.term.syncterm.cache_dir {
                Some(c) => c.join("SkyPix"),
                None => self.config.download_dir.clone(),
            };
            let name = transfer::sanitize_file_name(t.name.as_bytes());
            let started = std::fs::create_dir_all(&dir)
                .map_err(anyhow::Error::from)
                .and_then(|()| self.start_xy_download_to(XyProtocol::XmodemCrc, dir, Some(name)));
            match started {
                Ok(()) => self.skypix_load = Some(t.mode),
                Err(e) => {
                    self.send(transfer::CANCEL);
                    self.events.push(SessionEvent::Notice(format!("SkyPix transfer: {e:#}")));
                }
            }
            self.process(rest);
        }
    }

    /// A file transfer RIPscrip started: files go to (or come from) the
    /// BBS's RIP folder.
    fn start_rip_block(&mut self, b: &crate::rip::BlockTransfer) {
        let dir = match &self.term.syncterm.cache_dir {
            Some(c) => c.join("RIP"),
            None => self.config.download_dir.clone(),
        };
        let xy = match b.protocol {
            0 => Some(XyProtocol::Xmodem),
            1 => Some(XyProtocol::XmodemCrc),
            2 | 3 => Some(XyProtocol::Xmodem1k),
            5 => Some(XyProtocol::Ymodem),
            6 => Some(XyProtocol::YmodemG),
            _ => None,
        };
        let started: Result<()> = (|| {
            if b.upload {
                // Only a file in the RIP folder, by its name.
                let path = b.name.as_ref().map(|n| dir.join(n)).filter(|p| p.is_file());
                let Some(path) = path else { anyhow::bail!("the BBS asked for a file that isn't here") };
                match (b.protocol, xy) {
                    (_, Some(p)) => self.start_xy_upload(p, vec![path]),
                    (4, _) => self.start_kermit_upload(vec![path]),
                    _ => {
                        self.transfer = Some(Transfer::Upload(Upload::new(vec![path])?));
                        self.began_transfer();
                        Ok(())
                    }
                }
            } else {
                std::fs::create_dir_all(&dir)?;
                match (b.protocol, xy) {
                    (_, Some(p)) => self.start_xy_download_to(p, dir.clone(), b.name.clone()),
                    (4, _) => {
                        self.transfer = Some(Transfer::Kermit(Kermit::receive(dir.clone())));
                        self.began_transfer();
                        Ok(())
                    }
                    _ => {
                        let d = Download::new(dir.clone())?.with_origin(&self.entry.system_id());
                        self.transfer = Some(Transfer::Download(d));
                        self.began_transfer();
                        Ok(())
                    }
                }
            }
        })();
        match started {
            Ok(()) => self.rip_shows = !b.upload && b.shows(),
            Err(e) => {
                // As RIPterm refuses: ten CANs.
                self.send(&[0x18; 10]);
                self.events.push(SessionEvent::Notice(format!("RIP file transfer: {e:#}")));
            }
        }
    }

    /// A transfer began: say so, and over telnet ask for binary mode if it
    /// is off, as SyncTERM does (a file is eight-bit data).
    fn began_transfer(&mut self) {
        self.events.push(SessionEvent::TransferStarted);
        if let Some(t) = &mut self.telnet
            && !t.is_binary()
        {
            let mut out = Vec::new();
            t.binary(true, &mut out);
            self.binary_for_transfer = !out.is_empty();
            self.write_raw(&out);
        }
    }

    /// If the transfer finished (or `force` gives a reason to stop it),
    /// report the outcome and return its trailing bytes to the terminal.
    fn end_transfer(&mut self, force: Option<Outcome>) {
        let done = self.transfer.as_ref().is_some_and(Transfer::is_finished);
        if !done && force.is_none() {
            return;
        }
        let Some(t) = self.transfer.take() else { return };
        // Which ZMODEM end this was: its closing bytes are hidden.
        let zmodem_download = match &t {
            Transfer::Download(_) => Some(true),
            Transfer::Upload(_) => Some(false),
            _ => None,
        };
        if std::mem::take(&mut self.binary_for_transfer)
            && let Some(tel) = &mut self.telnet
        {
            let mut out = Vec::new();
            tel.binary(false, &mut out);
            self.write_raw(&out);
        }
        let (outcome, leftover) = t.finish();
        let outcome = if done { outcome } else { force.unwrap_or(outcome) };
        // RIP files a RIP transfer brought, to be shown.
        let show: Vec<PathBuf> = match &outcome {
            Outcome::Completed(files) if std::mem::take(&mut self.rip_shows) => {
                files.iter().filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("rip"))).cloned().collect()
            }
            _ => Vec::new(),
        };
        self.rip_shows = false;
        // A SkyPix brush or sample, for it to use.
        if let (Some(mode), Outcome::Completed(files)) = (self.skypix_load.take(), &outcome)
            && let Some(data) = files.first().and_then(|f| std::fs::read(f).ok())
            && let Some(sky) = self.term.skypix_mut()
        {
            sky.load(mode, &data);
        }
        let trailer = match (zmodem_download, &outcome) {
            (Some(true), Outcome::Completed(_) | Outcome::Skipped { .. }) => Some(TrailerFilter::new()),
            (Some(false), Outcome::Completed(_) | Outcome::Skipped { .. }) => Some(TrailerFilter::line_end()),
            _ => None,
        };
        self.events.push(SessionEvent::TransferFinished(outcome));
        self.scan_tail.clear();
        self.trailer = trailer;
        for f in show {
            match std::fs::read(&f) {
                Ok(data) => self.show(&data),
                Err(e) => log::warn!("showing {}: {e}", f.display()),
            }
        }
        self.process(leftover);
    }

    pub fn take_events(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn transfer(&self) -> Option<&Transfer> {
        self.transfer.as_ref()
    }

    /// The login question waiting for an answer, if any.
    pub fn auth_prompt(&self) -> Option<&AuthPrompt> {
        self.auth_prompt.as_ref()
    }

    /// Whether the answer to the waiting login question is the entry's own
    /// password, worth offering to keep: not for an SSH login of its own,
    /// whose entry's password is the BBS's.
    pub fn prompt_is_the_entrys_password(&self) -> bool {
        self.auth_prompt.as_ref().is_some_and(|p| p.kind == PromptKind::Password)
            && self.entry.ssh_user.trim().is_empty()
    }

    /// Answer the waiting login question; `None` cancels the login.
    pub fn answer_prompt(&mut self, answer: Option<String>) {
        if let Some(p) = self.auth_prompt.take() {
            p.answer(answer);
        }
    }

    /// Whether the BBS is waiting for the user to choose files to upload.
    pub fn upload_requested(&self) -> bool {
        self.upload_wait.is_some()
    }

    /// Send files with ZMODEM. If a batch is already being sent, the files
    /// are added to it.
    pub fn start_upload(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        self.catch_up()?;
        if let Some(t) = &mut self.transfer {
            for p in paths {
                t.enqueue(p)?;
            }
            return Ok(());
        }
        let up = match Upload::new(paths) {
            Ok(up) => up,
            Err(e) => {
                // Nothing can be sent: the BBS's receiver, if it is
                // waiting, is told so, not left to wait.
                self.decline_upload();
                return Err(e);
            }
        };
        // Replay what the BBS sent while waiting (its ZRINIT), if anything;
        // if nothing on the BBS asked, start its receiver.
        let (up, waiting) = match self.upload_wait.take() {
            Some(waiting) => (up, waiting),
            None => (up.start_receiver(), Vec::new()),
        };
        self.transfer = Some(Transfer::Upload(up));
        self.began_transfer();
        self.process(waiting);
        Ok(())
    }

    /// Send files with XMODEM or YMODEM, once the BBS's receiver starts.
    pub fn start_xy_upload(&mut self, proto: XyProtocol, paths: Vec<PathBuf>) -> Result<()> {
        self.catch_up()?;
        if self.transfer.is_some() {
            anyhow::bail!("a transfer is already in progress");
        }
        let up = XySend::new(proto, paths)?;
        self.upload_wait = None;
        self.transfer = Some(Transfer::XyUpload(up));
        self.began_transfer();
        // A receiver started before the files were chosen has asked
        // already, and asks again only after its timeout (10 s for lrzsz):
        // the last thing the BBS sent, if it is that ask, starts the upload
        // now, as SyncTERM's `lastch` does.
        if let Some((ask @ (b'C' | b'G' | NAK), true, at)) = self.last_shown.take()
            && at.elapsed() < ASK_FRESH
        {
            self.process(vec![ask]);
        }
        Ok(())
    }

    /// Receive with XMODEM or YMODEM: asks the BBS's sender to start.
    /// `name` is what an XMODEM file is saved as (YMODEM sends names).
    pub fn start_xy_download(&mut self, proto: XyProtocol, name: Option<String>) -> Result<()> {
        self.catch_up()?;
        self.start_xy_download_to(proto, self.config.download_dir.clone(), name)
    }

    fn start_xy_download_to(&mut self, proto: XyProtocol, dir: PathBuf, name: Option<String>) -> Result<()> {
        if self.transfer.is_some() {
            anyhow::bail!("a transfer is already in progress");
        }
        let mut t = Transfer::XyDownload(XyReceive::new(proto, dir, name));
        let mut out = Vec::new();
        t.tick(Instant::now(), &mut out);
        self.transfer = Some(t);
        self.send(&out);
        self.began_transfer();
        Ok(())
    }

    /// Send files with Kermit to the BBS's Kermit, once it is receiving.
    pub fn start_kermit_upload(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        self.catch_up()?;
        if self.transfer.is_some() {
            anyhow::bail!("a transfer is already in progress");
        }
        let mut t = Transfer::Kermit(Kermit::send(paths)?);
        let mut out = Vec::new();
        t.start(&mut out);
        self.upload_wait = None;
        self.transfer = Some(t);
        self.send(&out);
        self.began_transfer();
        Ok(())
    }

    /// Receive with Kermit: for a BBS whose Kermit is already sending (one
    /// that starts afterwards is picked up by itself).
    pub fn start_kermit_download(&mut self) -> Result<()> {
        self.catch_up()?;
        if self.transfer.is_some() {
            anyhow::bail!("a transfer is already in progress");
        }
        self.transfer = Some(Transfer::Kermit(Kermit::receive(self.config.download_dir.clone())));
        self.began_transfer();
        Ok(())
    }

    /// The user chose not to upload: make the BBS's receiver give up, and
    /// show what it said meanwhile that was not ZMODEM's.
    pub fn decline_upload(&mut self) {
        if let Some(held) = self.upload_wait.take() {
            self.send(transfer::CANCEL);
            let text = transfer::without_hex_headers(&held);
            self.process(text);
        }
    }

    pub fn cancel_transfer(&mut self) {
        if let Some(t) = &mut self.transfer {
            // What is queued of the transfer is dropped: the cancel goes
            // out next, not after the rest of the file.
            if let Some(w) = &self.writer {
                w.discard();
            }
            let mut out = Vec::new();
            t.cancel(&mut out);
            self.send(&out);
            self.end_transfer(None);
        }
    }

    /// Call periodically (a few times a second) to drive transfer timeouts.
    pub fn tick(&mut self) {
        self.pump();
        // Sound reports, and reading again after waiting for a sound.
        self.term.poll(Instant::now());
        self.shown();
        if !self.unread.is_empty() {
            self.process(Vec::new());
        }
        // One that came to light after the BBS had hung up.
        if self.state == State::Closed && self.transfer.is_some() {
            self.end_transfer(Some(Outcome::Failed("the connection closed".into())));
        }
        if let Some(t) = &mut self.transfer {
            let mut out = Vec::new();
            let (room, unsent) = line(&self.writer);
            t.set_line(room, unsent);
            t.tick(Instant::now(), &mut out);
            self.send_for_transfer(&out);
        }
        self.check_login_prompt();
    }

    /// The line has room again: an upload goes on.
    fn resume_transfer(&mut self) {
        if let Some(t) = &mut self.transfer {
            let mut out = Vec::new();
            let (room, unsent) = line(&self.writer);
            t.set_line(room, unsent);
            t.resume(&mut out);
            self.send_for_transfer(&out);
        }
    }

    /// Send what the transfer put out. One that stopped at the line's room
    /// hears when there is more ([`NetEvent::Sent`]); one that finished
    /// ends.
    fn send_for_transfer(&mut self, out: &[u8]) {
        self.send(out);
        if let (Some(t), Some(w)) = (&self.transfer, &self.writer)
            && t.held()
        {
            w.wait_for_room();
        }
        self.end_transfer(None);
    }

    /// When [`Session::tick`] next has something to do for the terminal.
    pub fn next_tick(&self) -> Option<Instant> {
        self.term.next_poll()
    }

    /// Send application data (keystrokes, paste, transfer data) to the remote.
    pub fn send(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let encoded = match &self.telnet {
            Some(t) => t.encode(data),
            None => data.to_vec(),
        };
        self.write_raw(&encoded);
    }

    fn write_raw(&mut self, data: &[u8]) {
        if let Some(w) = &mut self.writer
            && let Err(e) = w.write_all(data)
        {
            self.error = Some(e.to_string());
            self.hang_up();
        }
    }

    pub fn hang_up(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.answer_prompt(None);
        if let Some(w) = self.writer.take() {
            w.shutdown();
        }
        self.state = State::Closed;
        self.stop_capture();
    }

    /// Whether a call that has ended is worth dialing again: the connection
    /// could not be made (refused, timed out, busy), or the BBS hung up soon
    /// after answering, its last words saying it is busy. Not for failed
    /// logins, changed host keys, no common cipher and the like.
    pub fn should_redial(&self) -> bool {
        if self.state != State::Closed {
            return false;
        }
        match self.connected_at {
            None => self.error.as_deref().is_some_and(worth_redialing),
            Some(t) => {
                self.ended_by_bbs && self.error.is_none() && t.elapsed() < BUSY_WINDOW && says_busy(&self.term.screen)
            }
        }
    }

    /// Why a call that never connected failed, in a word or two, for the
    /// heading over [`Session::error`]; None if it did not.
    pub fn failure(&self) -> Option<&'static str> {
        let e = self.error.as_deref().filter(|_| self.state == State::Closed && self.connected_at.is_none())?;
        let has = |w: &str| e.contains(w);
        Some(if self.key_changed() {
            "Key changed"
        } else if has("no such host") || has("has no addresses") {
            "No such host"
        } else if has("refused (os error") || has("Connection refused") {
            "Refused"
        } else if has("timed out") || has("no answer") || has("NO ANSWER") || has("NO CARRIER") {
            "No answer"
        } else if has("BUSY") {
            "Busy"
        } else if has("was refused") {
            "Login refused"
        } else if has("Login cancelled") {
            "Login cancelled"
        } else if has("No common") {
            "No common encryption"
        } else {
            "Could not connect"
        })
    }

    /// Whether the call failed because the BBS's SSH key or TLS certificate
    /// is not the one pinned for it: see [`Session::accept_new_key`].
    pub fn key_changed(&self) -> bool {
        self.error.as_deref().is_some_and(|e| {
            e.contains("has CHANGED")
                || e.contains("no longer signed")
                || e.contains("certificate of") && e.contains("expired")
        })
    }

    /// The user trusts the BBS's new key or certificate: forget the pinned
    /// one, so the next call trusts what it is shown (and says so).
    pub fn accept_new_key(&self) -> std::io::Result<()> {
        let (host, port) = (&self.entry.host, self.entry.port);
        match self.entry.protocol {
            crate::dialer::Protocol::Ssh => crate::transport::forget_host_key(&self.config.known_hosts, host, port),
            crate::dialer::Protocol::TelnetS => {
                crate::tls::forget_pin(&crate::transport::tls_pins_path(&self.config.known_hosts), host, port)
            }
            _ => Ok(()),
        }
    }

    /// Whether the call got through (it may have ended since).
    pub fn was_connected(&self) -> bool {
        self.connected_at.is_some()
    }

    /// Time since connecting (or since dialing, while still connecting).
    pub fn elapsed(&self) -> Duration {
        self.connected_at.unwrap_or(self.started).elapsed()
    }

    pub fn download_dir(&self) -> &Path {
        &self.config.download_dir
    }

    pub fn capture_path(&self) -> Option<&Path> {
        self.capture.as_ref().map(|c| c.path.as_path())
    }

    /// Start recording received data (after telnet decoding) to a file: all
    /// of it, or for a `.txt` file only the text (see [`CaptureKind`]).
    pub fn start_capture(&mut self, path: PathBuf) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let f = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        let kind = CaptureKind::for_path(&path);
        self.capture = Some(Capture { path, file: BufWriter::new(f), kind, text: TextState::Ground });
        Ok(())
    }

    pub fn stop_capture(&mut self) {
        if let Some(mut c) = self.capture.take() {
            let _ = c.file.flush();
        }
    }
}

/// Watches what is shown for the end of a DECSCS sequence (`CSI Ps1 ; Ps2 *
/// r`), as SyncTERM's speedwatch does, so a speed takes effect from the byte
/// after it.
#[derive(Default)]
struct SpeedWatch(u8);

impl SpeedWatch {
    /// Where in `data` (which follows what was looked at before) the first
    /// such sequence ends; the watch is left at that point.
    fn find(&mut self, data: &[u8]) -> Option<usize> {
        for (i, &b) in data.iter().enumerate() {
            self.0 = match (self.0, b) {
                (_, 0x1B) => 1,
                (1, b'[') => 2,
                (2, b'0'..=b'9' | b';') => 2,
                (2, b'*') => 3,
                (3, b'r') => {
                    self.0 = 0;
                    return Some(i + 1);
                }
                _ => 0,
            };
        }
        None
    }
}

/// What the line can take now, and what of it is still waiting (see
/// [`Transfer::set_line`]); no limit without a connection.
fn line(writer: &Option<Writer>) -> (usize, usize) {
    match writer {
        Some(w) => (w.room(), w.queued()),
        None => (usize::MAX, 0),
    }
}

/// What a capture keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureKind {
    /// Everything the BBS sent, ANSI codes and all (`.ans`), to view later.
    Raw,
    /// Only the text, as UTF-8 (`.txt`): a log to read or search.
    Text,
}

impl CaptureKind {
    pub fn for_path(path: &Path) -> CaptureKind {
        match path.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("txt") || e.eq_ignore_ascii_case("log") => CaptureKind::Text,
            _ => CaptureKind::Raw,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextState {
    Ground,
    Escape,
    Csi,
    /// An OSC or other string, up to BEL or ST.
    String,
}

struct Capture {
    path: PathBuf,
    file: BufWriter<File>,
    kind: CaptureKind,
    text: TextState,
}

impl Capture {
    /// Keep `data`: all of it, or its text, read in `charset` as the screen
    /// shows it.
    fn write(&mut self, data: &[u8], charset: Charset) {
        if self.kind == CaptureKind::Raw {
            let _ = self.file.write_all(data);
            return;
        }
        let (utf8, ansi) = (matches!(charset, Charset::Utf8), charset.ansi());
        let mut out = Vec::with_capacity(data.len());
        for &b in data {
            self.text = match (self.text, b) {
                (_, 0x18 | 0x1A) if ansi => TextState::Ground,
                (TextState::Ground, 0x1B) if ansi => TextState::Escape,
                (TextState::Ground, _) if charset.line_end(b) => {
                    out.push(b'\n');
                    TextState::Ground
                }
                (TextState::Ground, b'\t') if ansi => {
                    out.push(b);
                    TextState::Ground
                }
                (TextState::Ground, 0x0C) if ansi => {
                    out.extend_from_slice(b"\n\n");
                    TextState::Ground
                }
                (TextState::Ground, 0x80..) if utf8 => {
                    out.push(b);
                    TextState::Ground
                }
                (TextState::Ground, _) => {
                    if let Some(c) = charset.char(b) {
                        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                    }
                    TextState::Ground
                }
                (TextState::Escape, b'[') => TextState::Csi,
                (TextState::Escape, b']' | b'P' | b'X' | b'^' | b'_') => TextState::String,
                (TextState::Escape, 0x20..=0x2F) => TextState::Escape,
                (TextState::Escape, _) => TextState::Ground,
                (TextState::Csi, 0x40..=0x7E) => TextState::Ground,
                (TextState::Csi, _) => TextState::Csi,
                (TextState::String, 0x07) => TextState::Ground,
                (TextState::String, 0x1B) => TextState::Escape,
                (TextState::String, _) => TextState::String,
            };
        }
        let _ = self.file.write_all(&out);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.hang_up();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ansi::Encoding;

    /// The wrap rule follows the terminal type the BBS is told, and SyncTERM's
    /// ForceLCF holds the old one.
    #[test]
    fn the_wrap_rule_for_an_entry() {
        use crate::screen::Wrap;
        let make = |term_type: &str, force: Option<&str>| {
            let mut entry = Entry { term_type: term_type.into(), ..Entry::default() };
            if let Some(v) = force {
                entry.syncterm.insert("ForceLCF".into(), v.into());
            }
            let dir = std::env::temp_dir();
            let config = SessionConfig {
                scrollback: 10,
                known_hosts: dir.join("known"),
                download_dir: dir,
                ssh_agent: false,
                ssh_key_dir: None,
                modem: Default::default(),
            };
            let s = Session::new(entry, 80, 25, config);
            (s.term.screen.wrap, s.term.screen.wrap_forced)
        };
        assert_eq!(make("ANSI", None), (Wrap::Immediate, false));
        assert_eq!(make("xterm-256color", None), (Wrap::Vt, false));
        assert_eq!(make("ANSI", Some("true")), (Wrap::Vt, true));
        assert_eq!(make("ANSI", Some("false")), (Wrap::Immediate, false));
    }

    /// A transfer RIP begins, right after an icon that is still being read:
    /// its first bytes wait for the command that says where the files go.
    #[test]
    fn a_transfer_after_a_rip_icon_is_the_one_rip_begins() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-then-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = SessionConfig {
            scrollback: 10,
            known_hosts: dir.join("known"),
            download_dir: dir.join("downloads"),
            ssh_agent: false,
            ssh_key_dir: None,
            modem: Default::default(),
        };
        let begin = b"!|9\x1b07000000<>\r\n";
        for together in [true, false] {
            let mut s = Session::new(Entry { encoding: Encoding::Rip, ..Entry::default() }, 80, 43, config.clone());
            s.term.syncterm.cache_dir = Some(dir.join("cache"));
            let (gate, shut) = std::sync::mpsc::channel::<()>();
            s.term.syncterm.have_done(0, move || _ = shut.recv());
            let screen = [&b"!|1I000000000NONE\r\n"[..], begin].concat();
            if together {
                s.process([&screen, transfer::ZRQINIT].concat());
            } else {
                s.process(screen);
                s.process(transfer::ZRQINIT.to_vec());
            }
            s.tick();
            assert!(s.transfer.is_none() && s.term.rip_waits(), "{together}");
            drop(gate);
            let begun = Instant::now();
            while s.transfer.is_none() {
                assert!(begun.elapsed() < Duration::from_secs(10), "it never began");
                std::thread::sleep(Duration::from_millis(1));
                s.tick();
            }
            assert!(s.rip_shows && s.unread.is_empty(), "{together}: to RIP's folder");
            assert!(dir.join("cache/RIP").is_dir() && !dir.join("downloads").exists());
        }
        // (And with nothing to wait for.)
        let mut s = Session::new(Entry { encoding: Encoding::Rip, ..Entry::default() }, 80, 43, config);
        s.process([begin, transfer::ZRQINIT].concat());
        assert!(s.transfer.is_some() && s.rip_shows);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A RIP session with its folders under `dir`, for the tests below.
    fn rip_session(dir: &Path) -> Session {
        let config = SessionConfig {
            scrollback: 10,
            known_hosts: dir.join("known"),
            download_dir: dir.join("downloads"),
            ssh_agent: false,
            ssh_key_dir: None,
            modem: Default::default(),
        };
        let mut s = Session::new(Entry { encoding: Encoding::Rip, ..Entry::default() }, 80, 43, config);
        s.term.syncterm.cache_dir = Some(dir.join("cache"));
        s
    }

    /// Tick until `done`: how many transfers began, and whether the first was
    /// RIP's own.
    fn tick_until(s: &mut Session, done: impl Fn(&Session) -> bool) -> (usize, Option<bool>) {
        let (mut starts, mut rips) = (0, None);
        let begun = Instant::now();
        loop {
            s.tick();
            for e in s.take_events() {
                assert!(e != SessionEvent::UploadRequested, "RIP says which file");
                if e == SessionEvent::TransferStarted {
                    starts += 1;
                    // (Nothing else sends a file unasked, or shows what came.)
                    rips.get_or_insert(s.rip_shows || matches!(s.transfer, Some(Transfer::Upload(_))));
                }
            }
            if done(s) {
                return (starts, rips);
            }
            assert!(begun.elapsed() < Duration::from_secs(60), "it never came to that");
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// A transfer RIP begins behind a long screen, which is shown a part at a
    /// time: the protocol's first bytes come before the line that says where
    /// the files go has had its turn. So whatever the screen waited for, and
    /// whichever way and by whatever protocol the file goes.
    #[test]
    fn a_transfer_behind_a_long_rip_screen_is_the_one_rip_begins() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cache/RIP")).unwrap();
        std::fs::write(dir.join("cache/RIP/MINE.ICN"), b"an icon").unwrap();
        let bars = b"!|B00000HR9P\r\n".repeat(400);
        std::fs::write(dir.join("cache/RIP/LONG.RIP"), [b"!|1I000000000NONE\r\n", &bars[..]].concat()).unwrap();
        let waits: [&[u8]; 4] =
            [b"!|1I000000000NONE\r\n", b"!|1R00000000LONG.RIP\r\n", b"!|1F020000NONE.ICN\r\n", b"!|Y01000400\r\n"];
        let starts: [(&[u8], &[u8]); 3] = [
            (b"!|9\x1b07000000<>\r\n", transfer::ZRQINIT),
            (b"!|9\x1b17000000MINE.ICN<>\r\n", transfer::ZRINIT),
            (b"!|9\x1b04000000<>\r\n", b"\x01) S"),
        ];
        for wait in waits {
            for (begin, first) in starts {
                let mut s = rip_session(&dir);
                s.process([wait, &bars, begin].concat());
                s.process(first.to_vec());
                let began = tick_until(&mut s, |s| s.transfer.is_some() && !s.term.showing());
                let of = (String::from_utf8_lossy(wait), String::from_utf8_lossy(begin));
                assert_eq!(began, (1, Some(true)), "{of:?}: transfers begun, and whether the first was RIP's");
                assert!(s.unread.is_empty() && s.upload_wait.is_none(), "{of:?}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With no RIP there is nothing to say where the files go: a transfer
    /// begins at once, whatever the text before it waits for.
    #[test]
    fn a_plain_boards_transfer_does_not_wait() {
        let dir = std::env::temp_dir().join(format!("badterm-plain-then-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for first in [transfer::ZRQINIT, transfer::ZRINIT, b"\x01) S"] {
            let mut s = rip_session(&dir);
            s = Session::new(Entry::default(), 80, 25, s.config.clone());
            s.process(b"\x1b[|MFT60L1CDE\x0eand then".to_vec());
            assert!(s.term.showing());
            s.process(first.to_vec());
            assert!(s.transfer.is_some() || s.upload_wait.is_some(), "{first:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A BBS that hung up while a RIP screen waited: what comes to light of a
    /// transfer then is over as it begins.
    #[test]
    fn no_transfer_is_left_on_a_call_that_ended() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for begin in [&b"!|9\x1b07000000<>\r\n"[..], b"text\r\n"] {
            let mut s = rip_session(&dir);
            let (gate, shut) = std::sync::mpsc::channel::<()>();
            s.term.syncterm.have_done(0, move || _ = shut.recv());
            s.state = State::Connected;
            s.handle(NetEvent::Data([b"!|1I000000000NONE\r\n", begin].concat()));
            s.handle(NetEvent::Data(transfer::ZRQINIT.to_vec()));
            s.handle(NetEvent::Closed(None));
            drop(gate);
            tick_until(&mut s, |s| !s.showing());
            assert!(s.transfer.is_none() && s.unread.is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A transfer the user begins while a RIP screen waits: what came before
    /// it is shown, and the BBS's ask at the end of that is answered.
    #[test]
    fn a_transfer_the_user_begins_while_rip_waits() {
        let dir = std::env::temp_dir().join(format!("badterm-rip-user-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"a file").unwrap();
        for upload in [true, false] {
            let mut s = rip_session(&dir);
            let (gate, shut) = std::sync::mpsc::channel::<()>();
            s.term.syncterm.have_done(0, move || _ = shut.recv());
            s.process(b"!|1I000000000NONE\r\n".to_vec());
            s.process(b"Start your transfer now\r\nC".to_vec());
            assert!(s.term.rip_waits());
            if upload {
                s.start_xy_upload(XyProtocol::Ymodem, vec![dir.join("a.txt")]).unwrap();
                assert!(s.last_shown.is_none(), "the ask was heard");
            } else {
                s.start_kermit_download().unwrap();
            }
            drop(gate);
            tick_until(&mut s, |s| !s.showing());
            assert_eq!(Screen::row_text(s.term.screen.row(0)).trim_end(), "Start your transfer now", "{upload}");
            assert!(s.unread.is_empty());
        }
        // The BBS has begun one already: that is the one.
        let mut s = rip_session(&dir);
        s.process(b"!|1I000000000NONE\r\n".to_vec());
        s.process([b"Sending\r\n", transfer::ZRQINIT].concat());
        assert!(s.start_kermit_download().is_err());
        tick_until(&mut s, |s| s.transfer.is_some());
        assert!(matches!(s.transfer, Some(Transfer::Download(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_captures_keep_only_the_words() {
        let path = std::env::temp_dir().join(format!("badterm-capture-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(CaptureKind::for_path(&path), CaptureKind::Text);
        assert_eq!(CaptureKind::for_path(Path::new("x.ans")), CaptureKind::Raw);
        let f = File::create(&path).unwrap();
        let mut c =
            Capture { path: path.clone(), file: BufWriter::new(f), kind: CaptureKind::Text, text: TextState::Ground };
        // Colors, a title, CR LF and a CP437 box character, split mid-sequence.
        c.write(b"\x1b[1;3", Charset::Pc(None));
        c.write(b"1mHello\x1b]2;title\x07\r\n\xc4\xc4 bye\x07", Charset::Pc(None));
        c.file.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Hello\n\u{2500}\u{2500} bye");
        let _ = std::fs::remove_file(&path);
    }

    /// A capture is whole on the disk once the BBS hangs up, not only once
    /// the finished call is cleared (Alt-H) or BadTerm closes; so is the
    /// rest of a slowed-down screen shown after it.
    #[test]
    fn a_capture_is_on_the_disk_when_the_call_ends() {
        let dir = std::env::temp_dir().join(format!("badterm-capture-ends-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = SessionConfig {
            scrollback: 10,
            known_hosts: dir.join("known"),
            download_dir: dir.clone(),
            ssh_agent: false,
            ssh_key_dir: None,
            modem: Default::default(),
        };
        let path = dir.join("evening.txt");
        let mut s = Session::new(Entry::default(), 80, 25, config.clone());
        s.start_capture(path.clone()).unwrap();
        s.state = State::Connected;
        s.handle(NetEvent::Data(b"Goodbye from Evening BBS\r\n".to_vec()));
        s.handle(NetEvent::Closed(None));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Goodbye from Evening BBS\n");
        // At 300 baud the last words come after the line has gone.
        let path = dir.join("slow.txt");
        let mut s = Session::new(Entry { baud: 300, ..Entry::default() }, 80, 25, config);
        s.start_capture(path.clone()).unwrap();
        s.state = State::Connected;
        s.handle(NetEvent::Data(b"NO CARRIER".to_vec()));
        s.handle(NetEvent::Closed(None));
        let until = Instant::now() + Duration::from_secs(5);
        while s.pacing() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            s.pump();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "NO CARRIER");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A C64's, an Atari's and a Russian board's text log reads as their
    /// screens did.
    #[test]
    fn text_captures_in_each_computers_characters() {
        let path = std::env::temp_dir().join(format!("badterm-capture-cs-{}.txt", std::process::id()));
        let log = |bytes: &[u8], encoding: Encoding, font: u8| {
            let mut term = Terminal::new(80, 25, 0);
            term.encoding = encoding;
            term.screen.look.fonts[0] = font;
            let _ = std::fs::remove_file(&path);
            let f = File::create(&path).unwrap();
            let mut c = Capture {
                path: path.clone(),
                file: BufWriter::new(f),
                kind: CaptureKind::Text,
                text: TextState::Ground,
            };
            c.write(bytes, term.charset());
            c.file.flush().unwrap();
            std::fs::read_to_string(&path).unwrap()
        };
        // "LOGIN:" typed with Shift in the C64's lower/upper case set; a
        // color code; RETURN; then unshifted, which is lower case there.
        assert_eq!(log(b"\x05\xcc\xcf\xc7\xc9\xce:\x0dNAME", Encoding::Petscii, 33), "LOGIN:\nname");
        // In the upper case set, the same letters are capitals.
        assert_eq!(log(b"LOGIN:\x0d", Encoding::Petscii, 32), "LOGIN:\n");
        // The Atari's EOL, and its clear-screen code.
        assert_eq!(log(b"\x7dLOGIN:\x9bOK", Encoding::Atascii, 36), "LOGIN:\nOK");
        // CP866: "Привет".
        assert_eq!(
            log(b"\x8f\xe0\xa8\xa2\xa5\xe2\r\n", Encoding::Cp437, 5),
            "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}\n"
        );
        let _ = std::fs::remove_file(&path);
    }
}
