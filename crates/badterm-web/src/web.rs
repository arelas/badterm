//! One call: the session, what is drawn of it, and what is heard.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use badterm_core::audio::{self, Pcm, Sound};
use badterm_core::dialer::Entry;
use badterm_core::mouse::{MouseEvent, MouseMods};
use badterm_core::music::Tone;
use badterm_core::screen::Cell;
use badterm_core::session::{NetEvent, Outgoing, Session, SessionConfig, SessionEvent, State, Writer};
use badterm_core::transfer::{Direction, Outcome};
use badterm_core::{Encoding, Protocol, TermEvent, export, sauce};
use serde::{Deserialize, Serialize};

use crate::keys::{self, Key, Mods};
use crate::render::{Font, Frame, Renderer, bbs_graphics, terminal_rows};
use crate::selection::Selection;
use crate::sound::mixer::{Cmd, Mixer};

/// The blink and cursor clock, as in the desktop app.
const TICK: Duration = Duration::from_millis(267);
/// Bells closer together than this ring once.
const BELL_GAP: Duration = Duration::from_millis(250);
/// The sound cache, in bytes. Less than the desktop's: the browser holds it
/// in memory. js/cache.js trims what it keeps to fit well inside this.
const CACHE_MAX: u64 = 96 << 20;

/// What the page asks for (its element's attributes).
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Options {
    pub name: String,
    /// The BBS's address, only to keep its sound cache apart from others'.
    pub host: String,
    pub port: u16,
    /// Telnet inside the WebSocket; false for plain bytes.
    pub telnet: bool,
    pub encoding: Encoding,
    pub cols: u16,
    pub rows: u16,
    /// A CTerm font ID.
    pub font: u8,
    pub ice: Option<bool>,
    pub scrollback: usize,
    /// "on", "off", or "all" (`CSI M` starts music too).
    pub music: String,
    /// 9-dot cells, as on a VGA.
    pub nine: bool,
    /// Baud rate emulation (0: as fast as it comes).
    pub baud: u32,
    /// The output's sample rate.
    pub rate: u32,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            name: String::new(),
            host: "web".into(),
            port: 0,
            telnet: true,
            encoding: Encoding::default(),
            cols: 80,
            rows: 25,
            font: 0,
            ice: None,
            scrollback: 2000,
            music: "on".into(),
            nine: false,
            baud: 0,
            rate: audio::RATE,
        }
    }
}

/// What the page should know about.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Title {
        text: String,
    },
    Bell,
    Notice {
        text: String,
    },
    /// Text to put on the clipboard.
    Copy {
        text: String,
    },
    /// The BBS waits for files: [`Web::upload`] or [`Web::decline_upload`].
    Upload,
    /// How a transfer is going.
    Progress {
        protocol: String,
        sending: bool,
        file: String,
        bytes: u64,
        size: Option<u64>,
        rate: f64,
    },
    /// A transfer ended; `files` are the paths of what was received.
    Done {
        sending: bool,
        files: Vec<String>,
        error: Option<String>,
    },
    /// The session closed its end.
    Hangup,
}

/// What the mouse did, as the page reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Down,
    Up,
    Move,
    WheelUp,
    WheelDown,
}

/// A sound being decoded by another worker.
struct Waiting {
    id: u32,
    sound: Sound,
}

/// Sounds the BBS loaded that are yet to go to the decoding worker.
static TO_DECODE: Mutex<Vec<(Sound, Vec<u8>)>> = Mutex::new(Vec::new());

pub struct Web {
    session: Session,
    /// What the session sent, until the page takes it.
    out: Arc<Mutex<Vec<u8>>>,
    renderer: Renderer,
    mixer: Mixer,
    rate: u32,
    music: bool,
    events: Vec<Event>,
    cell_w: usize,
    scroll: usize,
    selection: Option<Selection>,
    dragging: bool,
    held: Option<u8>,
    reported: Option<((usize, usize), (usize, usize))>,
    started: Instant,
    tick: u64,
    dirty: bool,
    last_bell: Option<Instant>,
    direction: Option<Direction>,
    progress_at: Option<Instant>,
    waiting: Vec<Waiting>,
    next_id: u32,
}

impl Web {
    pub fn new(o: &Options) -> Web {
        audio::decode_elsewhere(|sound, data| {
            TO_DECODE.lock().unwrap_or_else(|e| e.into_inner()).push((sound, data.to_vec()));
        });
        let (cols, rows) = match o.encoding.screen_size() {
            Some(size) => size,
            None => (o.cols.clamp(20, 255) as usize, o.rows.clamp(10, 100) as usize),
        };
        let entry = Entry {
            name: o.name.clone(),
            host: o.host.clone(),
            port: o.port,
            protocol: if o.telnet { Protocol::Telnet } else { Protocol::Raw },
            encoding: o.encoding,
            cols: cols as u16,
            rows: rows as u16,
            font: o.font,
            ice: o.ice,
            baud: o.baud,
            ..Entry::default()
        };
        let downloads = PathBuf::from("/downloads");
        let config = SessionConfig {
            scrollback: o.scrollback.min(10_000),
            download_dir: downloads.clone(),
            ..SessionConfig::default()
        };
        let mut session = Session::new(entry, cols, rows, config);
        let music = o.music != "off";
        session.term.music_enabled = music;
        session.term.music_on_csi_m = o.music == "all";
        session.term.syncterm.cache_dir = Some(PathBuf::from("/cache"));
        session.term.syncterm.cache_max = Some(CACHE_MAX);
        session.term.download_dir = Some(downloads);
        let rate = o.rate.clamp(8_000, 192_000);
        Web {
            session,
            out: Arc::default(),
            renderer: Renderer::new(Font::vga_8x16(), cols, rows),
            mixer: Mixer::new(rate),
            rate,
            music,
            events: Vec::new(),
            cell_w: if o.nine { 9 } else { 8 },
            scroll: 0,
            selection: None,
            dragging: false,
            held: None,
            reported: None,
            started: Instant::now(),
            tick: 0,
            dirty: true,
            last_bell: None,
            direction: None,
            progress_at: None,
            waiting: Vec::new(),
            next_id: 0,
        }
    }

    // ---- The line -------------------------------------------------------

    /// The WebSocket opened.
    pub fn connected(&mut self) {
        let out = self.out.clone();
        // (Hanging up ends in Event::Hangup: see `settle`.)
        self.session.handle(NetEvent::Connected(Writer::sink(move |o| {
            if let Outgoing::Data(d) = o {
                out.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(d);
            }
        })));
        self.dirty = true;
        self.settle();
    }

    /// Bytes arrived.
    pub fn receive(&mut self, data: &[u8]) {
        if !self.dragging && self.scroll == 0 {
            self.selection = None;
        }
        self.session.handle(NetEvent::Data(data.to_vec()));
        self.dirty = true;
        self.settle();
    }

    /// The WebSocket closed.
    pub fn closed(&mut self) {
        self.session.handle(NetEvent::Closed(None));
        // As on the desktop: a BBS can't stop music over a line that's down.
        self.mixer.command(Cmd::Stop);
        self.dirty = true;
        self.settle();
    }

    pub fn hang_up(&mut self) {
        self.session.hang_up();
        self.mixer.command(Cmd::Stop);
        self.events.push(Event::Hangup);
        self.dirty = true;
    }

    /// Show a piece of ANSI art without a call (the page's splash).
    pub fn show(&mut self, data: &[u8]) {
        let (art, info) = sauce::split(data);
        let term = &mut self.session.term;
        term.screen.ice_colors |= info.is_some_and(|s| s.ice);
        term.screen.cursor_visible = false;
        term.feed(art);
        // Nobody is there to hear what it says or asks.
        term.take_replies();
        term.take_events();
        self.dirty = true;
    }

    /// What to send, if anything.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut *self.out.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Everything time alone brings: paced text, sound reports, transfer
    /// timeouts, blinking. Call it every frame, and at [`Web::next_due`].
    pub fn poll(&mut self) {
        let now = Instant::now();
        let tick = (now.duration_since(self.started).as_millis() / TICK.as_millis()) as u64;
        let ticked = tick != self.tick;
        self.tick = tick;
        if ticked || self.session.next_tick().is_some_and(|t| now >= t) {
            self.session.tick();
            self.dirty = true;
        }
        if self.session.pacing() {
            self.session.pump();
            self.dirty = true;
        }
        self.settle();
    }

    /// Milliseconds until [`Web::poll`] has something to do, at most a tick.
    pub fn next_due(&self) -> u32 {
        let now = Instant::now();
        let mut wait = TICK;
        if let Some(t) = self.session.next_tick() {
            wait = wait.min(t.saturating_duration_since(now));
        }
        if self.session.pacing() {
            wait = wait.min(Duration::from_millis(16));
        }
        wait.as_millis() as u32
    }

    /// Act on what the session has to say.
    fn settle(&mut self) {
        for ev in self.session.take_events() {
            match ev {
                SessionEvent::Term(TermEvent::Bell) => self.bell(),
                SessionEvent::Term(TermEvent::Title(text)) => self.events.push(Event::Title { text }),
                SessionEvent::Term(TermEvent::Music(t)) if self.music => self.mixer.command(Cmd::Play(t)),
                SessionEvent::Term(TermEvent::Audio(op)) if self.music => self.mixer.command(Cmd::Audio(op)),
                // The page has no form for RIPscrip's questions.
                SessionEvent::Term(TermEvent::RipQuestion(_)) => self.session.answer_rip(None),
                SessionEvent::Notice(text) => self.events.push(Event::Notice { text }),
                SessionEvent::UploadRequested => self.events.push(Event::Upload),
                SessionEvent::TransferStarted => {
                    self.direction = self.session.transfer().map(|t| t.progress().direction);
                    self.progress_at = None;
                }
                SessionEvent::TransferFinished(outcome) => {
                    let sending = self.direction.take() == Some(Direction::Upload);
                    let (files, error) = match outcome {
                        Outcome::Completed(f) if sending => {
                            remove(&f);
                            (Vec::new(), None)
                        }
                        Outcome::Completed(f) => (f.iter().map(|p| p.display().to_string()).collect(), None),
                        Outcome::Cancelled => (Vec::new(), Some("cancelled".to_string())),
                        Outcome::Failed(why) => (Vec::new(), Some(why)),
                    };
                    self.events.push(Event::Done { sending, files, error });
                }
                _ => {}
            }
        }
        if let Some(t) = self.session.transfer() {
            let now = Instant::now();
            if self.progress_at.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(100)) {
                self.progress_at = Some(now);
                let p = t.progress();
                self.events.push(Event::Progress {
                    protocol: t.name().to_string(),
                    sending: p.direction == Direction::Upload,
                    file: p.file_name.clone(),
                    bytes: p.file_bytes,
                    size: p.file_size,
                    rate: p.rate(),
                });
            }
        }
    }

    fn bell(&mut self) {
        let now = Instant::now();
        if self.last_bell.is_some_and(|t| now.duration_since(t) < BELL_GAP) {
            return;
        }
        self.last_bell = Some(now);
        self.mixer.command(Cmd::Play(vec![Tone { hz: 880, ms: 120 }]));
        self.events.push(Event::Bell);
    }

    fn online(&self) -> bool {
        self.session.state == State::Connected
    }

    // ---- The screen -----------------------------------------------------

    /// Draw a frame if anything changed since the last one. True if so:
    /// [`Web::pixels`] is new, and its size may be.
    pub fn draw(&mut self) -> bool {
        if !std::mem::take(&mut self.dirty) {
            return false;
        }
        let online = self.online();
        let session = &self.session;
        let sc = &session.term.screen;
        self.scroll = self.scroll.min(sc.scrollback_len());
        let rows = terminal_rows(session, self.scroll);
        let live = self.scroll == 0;
        let cursor = (live && sc.cursor_visible && online).then(|| sc.cursor());
        // A C64 or Atari screen is laid out in its 8x8 font.
        let base = if Font::eight_only(sc.look.fonts[0]) { Font::vga_8x8() } else { Font::for_rows(sc.rows()) };
        self.renderer.set_layout(base, self.cell_w, sc.cols(), sc.rows());
        let frame = Frame {
            selection: self.selection,
            look: &sc.look,
            look_rows: sc.rows(),
            graphics: bbs_graphics(session).filter(|_| live),
            tiles: Some(&sc.tiles),
            ..Frame::plain(rows, cursor, sc.ice_colors)
        };
        self.renderer.draw(&frame, (self.tick / 2).is_multiple_of(2), self.tick.is_multiple_of(2));
        true
    }

    /// The frame, as 0x00RRGGBB.
    pub fn pixels(&self) -> &[u32] {
        self.renderer.pixels()
    }

    pub fn size(&self) -> (usize, usize) {
        (self.renderer.native_width(), self.renderer.native_height())
    }

    /// The text on screen, for tests and screen readers.
    pub fn text(&self) -> String {
        let rows = terminal_rows(&self.session, self.scroll);
        export::text_in(&rows, self.session.term.text_codepage())
    }

    // ---- The keyboard and mouse -----------------------------------------

    /// A key, by its DOM name (`KeyboardEvent.key`). False if it means
    /// nothing here, so the page can leave it to the browser.
    pub fn key(&mut self, name: &str, mods: u8) -> bool {
        let mods = Mods { shift: mods & 1 != 0, ctrl: mods & 2 != 0, alt: mods & 4 != 0, logo: false };
        let Some(key) = key_named(name) else { return false };
        let sc = &self.session.term.screen;
        let (rows, max) = (sc.rows(), sc.scrollback_len());
        if self.scroll > 0 {
            self.scroll = match key {
                Key::Up => self.scroll + 1,
                Key::Down => self.scroll - 1,
                Key::PageUp => self.scroll + rows,
                Key::PageDown => self.scroll.saturating_sub(rows),
                Key::Home => max,
                _ => 0,
            }
            .min(max);
            self.dirty = true;
            return true;
        }
        if key == Key::PageUp && mods.shift {
            self.scroll = rows.min(max);
            self.dirty = true;
            return true;
        }
        if !self.online() {
            return false;
        }
        // During a transfer the keyboard has nothing to say to the BBS's
        // protocol, but Esc stops it.
        if self.session.transfer().is_some() {
            if key == Key::Escape {
                self.cancel_transfer();
            }
            return true;
        }
        let term = &mut self.session.term;
        let bytes = keys::encode(key, mods, term.encoding, term.codepage());
        if bytes.is_empty() {
            return false;
        }
        term.interrupt();
        self.session.send(&bytes);
        self.settle();
        true
    }

    /// Text typed without keys: an input method, or a phone's keyboard.
    pub fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let mut utf8 = [0; 4];
            self.key(if c == '\n' { "Enter" } else { c.encode_utf8(&mut utf8) }, 0);
        }
    }

    /// Whether the BBS wants the mouse (so the page's wheel is its, too).
    pub fn tracking(&self) -> bool {
        self.online() && self.session.term.mouse.tracking()
    }

    pub fn paste(&mut self, text: &str) {
        if !self.online() || self.session.transfer().is_some() {
            return;
        }
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        let bytes = self.session.term.paste(&text);
        self.session.send(&bytes);
        self.scroll = 0;
    }

    /// The mouse, at (`fx`, `fy`) of the picture (0 to 1 across and down).
    pub fn mouse(&mut self, kind: MouseKind, button: u8, fx: f64, fy: f64, mods: u8) {
        let (nw, nh) = self.size();
        let sc = &self.session.term.screen;
        let at = |f: f64, n: usize| ((f.clamp(0.0, 1.0) * n as f64) as usize).min(n - 1);
        let cell = (at(fx, sc.cols()), at(fy, sc.rows()));
        let (pw, ph) = sc.size_px();
        let pixel = (at(fx, pw), at(fy, ph));
        let native = (at(fx, nw), at(fy, nh));
        let shift = mods & 1 != 0;
        // A BBS that asked for the mouse gets it, unless Shift is held.
        if self.online()
            && self.scroll == 0
            && !shift
            && !self.dragging
            && self.session.transfer().is_none()
            && self.session.term.mouse.tracking()
        {
            let event = match kind {
                MouseKind::Down => {
                    self.held = Some(button);
                    MouseEvent::Press(button)
                }
                MouseKind::Up => {
                    self.held = None;
                    MouseEvent::Release(button)
                }
                MouseKind::Move => {
                    let pixels = self.session.term.mouse.pixels;
                    if self.reported.is_some_and(|(c, p)| if pixels { p == pixel } else { c == cell }) {
                        return;
                    }
                    MouseEvent::Move(self.held)
                }
                MouseKind::WheelUp => MouseEvent::Wheel(true),
                MouseKind::WheelDown => MouseEvent::Wheel(false),
            };
            let mods = MouseMods { shift: false, ctrl: mods & 2 != 0, alt: mods & 4 != 0 };
            if let Some(bytes) = self.session.term.mouse.report(event, cell, pixel, mods) {
                self.session.send(&bytes);
                self.reported = Some((cell, pixel));
            }
            return;
        }
        match kind {
            MouseKind::WheelUp | MouseKind::WheelDown => {
                let up = kind == MouseKind::WheelUp;
                let to = if up { self.scroll + 3 } else { self.scroll.saturating_sub(3) };
                let to = to.min(sc.scrollback_len());
                if to != self.scroll {
                    self.scroll = to;
                    self.selection = None;
                    self.dirty = true;
                }
            }
            MouseKind::Down if button == 0 => {
                if self.scroll == 0 && self.click_graphics(native) {
                    return self.settle();
                }
                self.selection = Some(Selection::at(cell));
                self.dragging = true;
                self.dirty = true;
            }
            MouseKind::Move if self.dragging => {
                if let Some(s) = self.selection.as_mut().filter(|s| s.head != cell) {
                    s.head = cell;
                    self.dirty = true;
                }
            }
            MouseKind::Up if self.dragging => {
                self.dragging = false;
                self.dirty = true;
                match self.selection.filter(|s| !s.is_empty()) {
                    Some(sel) => {
                        let rows: Vec<&[Cell]> = terminal_rows(&self.session, self.scroll);
                        let text = export::text_in(&sel.lines(&rows), self.session.term.text_codepage());
                        self.events.push(Event::Copy { text: text.trim_end_matches('\n').to_string() });
                    }
                    None => self.selection = None,
                }
            }
            _ => {}
        }
    }

    /// A click on RIPscrip, IGS or SkyPix graphics. True if it did something.
    fn click_graphics(&mut self, (x, y): (usize, usize)) -> bool {
        if !self.online() {
            return false;
        }
        let rows = self.session.term.screen.rows();
        let point = |w, h| self.renderer.graphics_point(x, y, rows, w, h);
        let term = &mut self.session.term;
        if term.rip().is_some() {
            let Some((gx, gy)) = point(badterm_core::rip::WIDTH, badterm_core::rip::HEIGHT) else { return false };
            return self.session.rip_press(gx, gy);
        }
        let sent = if let Some(sky) = term.skypix() {
            point(badterm_core::skypix::WIDTH, badterm_core::skypix::HEIGHT).map(|(x, y)| sky.click(x as i32, y as i32))
        } else if let Some(igs) = term.igs_mut() {
            point(igs.width(), igs.height()).and_then(|(x, y)| igs.click(x as i32, y as i32))
        } else {
            None
        };
        if let Some(text) = &sent {
            self.session.send(text);
        }
        sent.is_some()
    }

    // ---- Files ----------------------------------------------------------

    /// Send files the page put in the file system (to the BBS's waiting
    /// ZMODEM, or starting one).
    pub fn upload(&mut self, paths: Vec<PathBuf>) {
        if let Err(e) = self.session.start_upload(paths.clone()) {
            remove(&paths);
            self.events.push(Event::Done { sending: true, files: Vec::new(), error: Some(format!("{e:#}")) });
        }
        self.settle();
    }

    pub fn decline_upload(&mut self) {
        self.session.decline_upload();
    }

    pub fn cancel_transfer(&mut self) {
        self.session.cancel_transfer();
        self.settle();
    }

    // ---- Sound ----------------------------------------------------------

    /// Whether there is anything to hear.
    pub fn audible(&self) -> bool {
        !self.mixer.idle()
    }

    /// The next `frames` frames of sound, interleaved stereo.
    pub fn mix(&mut self, frames: u32) -> Vec<f32> {
        self.mixer.output(frames)
    }

    /// Let `ms` of sound go by unheard, while the page has no output.
    pub fn skip(&mut self, ms: u32) {
        let mut left = self.rate as u64 * ms.min(2000) as u64 / 1000;
        while left > 0 && !self.mixer.idle() {
            let n = left.min(1024);
            self.mixer.output(n as u32);
            left -= n;
        }
    }

    /// Music on or off, from now on.
    pub fn set_music(&mut self, on: bool) {
        self.music = on;
        self.session.term.music_enabled = on;
        if !on {
            self.mixer.command(Cmd::Stop);
        }
    }

    /// A sound file for the decoding worker, with the number to give
    /// [`Web::decoded`].
    pub fn take_undecoded(&mut self) -> Option<(u32, Vec<u8>)> {
        let mut q = TO_DECODE.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return None;
        }
        let (sound, data) = q.remove(0);
        self.next_id += 1;
        self.waiting.push(Waiting { id: self.next_id, sound });
        Some((self.next_id, data))
    }

    /// The decoded frames of a sound (none, if it couldn't be).
    pub fn decoded(&mut self, id: u32, pcm: Pcm) {
        if let Some(i) = self.waiting.iter().position(|w| w.id == id) {
            self.waiting.swap_remove(i).sound.fill(pcm);
        }
    }
}

fn remove(files: &[PathBuf]) {
    for f in files {
        if f.starts_with(Path::new("/uploads")) {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// The key a DOM key name stands for.
fn key_named(name: &str) -> Option<Key> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(Key::Char(c));
    }
    Some(match name {
        "Enter" => Key::Enter,
        "Escape" => Key::Escape,
        "Backspace" => Key::Backspace,
        "Tab" => Key::Tab,
        "ArrowUp" => Key::Up,
        "ArrowDown" => Key::Down,
        "ArrowLeft" => Key::Left,
        "ArrowRight" => Key::Right,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Insert" => Key::Insert,
        "Delete" => Key::Delete,
        _ => return name.strip_prefix('F')?.parse().ok().filter(|n| (1..=12).contains(n)).map(Key::F),
    })
}
