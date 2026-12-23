//! ANSI-BBS / ANSI X3.64 terminal emulation.
//!
//! [`Terminal`] consumes the byte stream from the remote system, drives a
//! [`Screen`], and collects any replies (cursor position reports, etc.) that
//! must be sent back.

use serde::{Deserialize, Serialize};

use crate::cp437;
use crate::music::{self, Tone};
use crate::palette::{ANSI_TO_VGA, rgb};
use crate::screen::{Cell, Color, DEFAULT_BG, DEFAULT_FG, Look, Screen, Wrap, flags};

/// How incoming bytes are interpreted: the character set, and the
/// emulations that go with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    #[default]
    Cp437,
    Utf8,
    /// Commodore 64 (see [`crate::petscii`]).
    Petscii,
    /// Commodore 128's 80 columns (see [`crate::petscii`]).
    C128,
    /// Atari 8-bit (see [`crate::atascii`]).
    Atascii,
    /// CP437 with AVT/0+ codes as well as ANSI (see [`crate::avatar`]).
    Avatar,
    /// CP437 ANSI with RIPscrip graphics (see [`crate::rip`]).
    Rip,
    /// Prestel viewdata (see [`crate::viewdata`]).
    Viewdata,
    /// The BBC Micro's teletext screen, Mode 7 (see [`crate::viewdata`]).
    Mode7,
    /// Atari ST: VT-52 with IGS graphics (see [`crate::igs`]).
    Igs,
    /// Amiga: ANSI with SkyPix graphics (see [`crate::skypix`]).
    Skypix,
}

impl Encoding {
    pub const ALL: [Encoding; 11] = [
        Encoding::Cp437,
        Encoding::Utf8,
        Encoding::Petscii,
        Encoding::C128,
        Encoding::Atascii,
        Encoding::Viewdata,
        Encoding::Mode7,
        Encoding::Igs,
        Encoding::Skypix,
        Encoding::Avatar,
        Encoding::Rip,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Encoding::Cp437 => "CP437",
            Encoding::Utf8 => "UTF-8",
            Encoding::Petscii => "PETSCII",
            Encoding::C128 => "C128",
            Encoding::Atascii => "ATASCII",
            Encoding::Avatar => "Avatar",
            Encoding::Rip => "RIPscrip",
            Encoding::Viewdata => "Viewdata",
            Encoding::Mode7 => "Mode 7",
            Encoding::Igs => "IGS",
            Encoding::Skypix => "SkyPix",
        }
    }

    /// A C64 or Atari system, with its own screen size and font.
    pub fn is_retro(self) -> bool {
        matches!(self, Encoding::Petscii | Encoding::C128 | Encoding::Atascii)
    }

    /// The screen such a system has, if it has its own.
    pub fn screen_size(self) -> Option<(usize, usize)> {
        match self {
            Encoding::Petscii => Some((crate::petscii::COLS, crate::petscii::ROWS)),
            Encoding::C128 => Some((crate::petscii::C128_COLS, crate::petscii::ROWS)),
            Encoding::Atascii => Some((crate::atascii::COLS, crate::atascii::ROWS)),
            Encoding::Rip => Some((crate::rip::COLS, crate::rip::ROWS)),
            Encoding::Viewdata => Some((crate::viewdata::COLS, crate::viewdata::ROWS)),
            Encoding::Mode7 => Some((crate::viewdata::COLS, crate::viewdata::BEEB_ROWS)),
            Encoding::Igs => Some((crate::igs::COLS, crate::igs::ROWS)),
            Encoding::Skypix => Some((crate::skypix::COLS, crate::skypix::ROWS)),
            _ => None,
        }
    }

    /// Typed or pasted text as the remote expects it. A CR (Enter) becomes
    /// the system's own end of line.
    pub fn encode_text(self, text: &str) -> Vec<u8> {
        use crate::cp437::encode_with;
        match self {
            Encoding::Cp437 | Encoding::Avatar | Encoding::Rip | Encoding::Igs => {
                encode_with(text, cp437::to_send, Some(b'?'))
            }
            // The Amiga's character set is ISO-8859-1.
            Encoding::Skypix => encode_with(text, |c| u8::try_from(c as u32).ok(), Some(b'?')),
            Encoding::Utf8 => text.as_bytes().to_vec(),
            Encoding::Petscii | Encoding::C128 => {
                encode_with(text, |c| if c == '\r' { Some(0x0D) } else { crate::petscii::encode_char(c) }, None)
            }
            Encoding::Atascii => {
                encode_with(text, |c| if c == '\r' { Some(0x9B) } else { crate::atascii::encode_char(c) }, None)
            }
            Encoding::Viewdata => encode_with(text, crate::viewdata::encode_char, None),
            Encoding::Mode7 => encode_with(text, crate::viewdata::beeb_encode_char, None),
        }
    }
}

const MAX_PARAMS: usize = 32;
/// The longest music string there is, as in CTerm.
const MAX_MUSIC: usize = 1024;
/// An OSC string: room for a whole palette (`OSC 4` with 256 colors is
/// over 4 KB).
const MAX_STRING: usize = 64 * 1024;
/// The Device Attributes reply: "CTerm" and the revision whose sequences
/// BadTerm follows (1.332: the blob, flip and zoom graphics commands).
pub const CTERM_DA: &[u8] = b"\x1b[=67;84;101;114;109;1;332c";
/// The XTVERSION reply (`ESC [ > q`): BadTerm's name and version, in xterm's
/// DCS form, so a BBS can tell BadTerm from other CTerm terminals.
pub const XTVERSION: &str = concat!("\x1bP>|BadTerm ", env!("CARGO_PKG_VERSION"), "\x1b\\");
use crate::screen::FIRST_LOADABLE_FONT;
/// CTerm's built-in fonts that BadTerm has: the PC's, the code pages, the
/// C64's, the Atari's and the Amiga's.
const LAST_BUILT_IN_FONT: u32 = 42;
/// A DCS string (a sixel picture) can be large; longer ones are cut off.
const MAX_DCS: usize = 32 << 20;

/// How long what waited is shown at a time, in parts of this many bytes: it
/// may be all a fast line brought in seconds, and a frame is due every few
/// milliseconds.
const AT_A_TIME: std::time::Duration = std::time::Duration::from_millis(3);
const PART: usize = 4 << 10;

/// A scene file (RIP) playing.
struct Scene {
    text: Vec<u8>,
    /// How much of it has.
    at: usize,
    /// The LF after the line that asked for it is still to come.
    eat_lf: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    /// ESC followed by an intermediate byte, e.g. `ESC ( B`; waiting for the final byte.
    EscIntermediate,
    Csi,
    /// OSC: collected for the window title.
    Osc,
    /// DCS: collected (sixel graphics).
    Dcs,
    /// APC: collected (SyncTERM's commands).
    Apc,
    /// SOS, PM: ignored until ST.
    IgnoreString,
    /// `CSI = slot ; size {`: this many bytes of a font follow.
    FontBlock(u8, usize),
    /// Saw ESC inside a string; `\` terminates it.
    StringEsc,
    /// An ANSI music string, up to Ctrl-N.
    Music,
    /// DoorWay mode's NUL: the next byte is a glyph, whatever it is.
    Doorway,
}

/// Things the front end may want to react to.
#[derive(Clone, Debug, PartialEq)]
pub enum TermEvent {
    Bell,
    Title(String),
    /// ANSI music to play.
    Music(Vec<Tone>),
    /// Sound from SyncTERM's audio commands.
    Audio(crate::audio::AudioOp),
    /// RIPscrip wants the user to answer this (see [`Terminal::rip_answer`]).
    RipQuestion(crate::rip::Question),
}

pub struct Terminal {
    pub screen: Screen,
    pub encoding: Encoding,
    /// Treat `ESC [ M` with no parameter as the start of ANSI music, as
    /// many BBS doors expect, instead of "delete one line". `ESC [ N` and
    /// `ESC [ |` always start music.
    pub music_on_csi_m: bool,
    /// Whether music is played at all (it isn't waited for if not).
    pub music_enabled: bool,
    /// `MF` (the default, as in BASIC and CTerm): the BBS's text waits
    /// while a tune plays; `MB`: it plays behind. Kept from tune to tune.
    music: music::Player,
    /// What the BBS set with `CSI = Ps M` (CTSAM).
    music_asked: Option<u32>,
    /// What holds the text is a tune.
    music_hold: bool,
    /// How long after it is sent on a sound is heard.
    pub audio_delay: std::time::Duration,
    /// The tune began with `CSI M`, whose `M` may be the start of `MF`.
    music_bare: bool,
    /// `CSI ? 80 h` (DECSDM): sixel pictures go at the top left of the
    /// screen and don't scroll it.
    pub sixel_display_mode: bool,
    /// The sixel color registers, kept from picture to picture as CTerm
    /// keeps them: doors define a color once and use it in later frames.
    sixel_registers: crate::sixel::Registers,
    /// `CSI ? 1070 h`: each picture starts from the default colors and
    /// keeps its own (xterm's choice); off, as at the start, they are shared.
    sixel_private_registers: bool,
    state: State,
    /// The kind of string being read: OSC, DCS or another.
    string_kind: State,
    dcs: Vec<u8>,
    /// SyncTERM's file cache, pictures and pixel buffers.
    pub syncterm: crate::syncterm::SyncTerm,
    /// The mouse reporting the BBS has asked for.
    pub mouse: crate::mouse::MouseModes,
    /// The key reports the BBS has asked for (kitty's or CTerm's).
    pub keys: crate::keyreport::KeyReports,
    /// `CSI ? 2004 h`: pasted text comes between `ESC [ 200 ~` and
    /// `ESC [ 201 ~`, so the BBS can tell it from typing.
    pub bracketed_paste: bool,
    /// DECBKM (`CSI ? 67 h`, set at the start): Backspace sends BS and
    /// Delete DEL. Reset, Backspace sends DEL and Delete `ESC [ 3 ~`, as in
    /// CTerm.
    pub backarrow_bs: bool,
    private: u8,
    intermediate: u8,
    params: Vec<u32>,
    /// Which parameters were joined to the one before by `:` (ITU T.416's
    /// sub-parameters, as in `38:2::r:g:b`), a bit each.
    sub_params: u32,
    param_present: bool,
    osc: Vec<u8>,
    utf8_buf: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
    replies: Vec<u8>,
    events: Vec<TermEvent>,
    petscii: crate::petscii::Petscii,
    atascii: crate::atascii::Atascii,
    avatar: crate::avatar::Avatar,
    viewdata: crate::viewdata::Viewdata,
    /// The RIPscrip canvas, when the encoding is RIP.
    rip: Option<Box<crate::rip::Rip>>,
    /// Where downloads go: RIP looks there for icons and scenes too.
    pub download_dir: Option<std::path::PathBuf>,
    /// The user's fonts: SkyPix finds Amiga disk fonts there, and RIP
    /// BGI's stroked fonts.
    pub fonts_dir: Option<std::path::PathBuf>,
    /// A RIP file transfer just started, and what came after it (the
    /// protocol's first bytes), for the session.
    rip_block: Option<(crate::rip::BlockTransfer, Vec<u8>)>,
    /// The RIP scene files that are playing, one inside the other: they go
    /// before the rest of what the BBS sent.
    scenes: Vec<Scene>,
    /// The Atari ST screen, when the encoding is IGS.
    igs: Option<Box<crate::igs::Igs>>,
    /// The Amiga screen, when the encoding is SkyPix.
    skypix: Option<Box<crate::skypix::Skypix>>,
    /// Nothing has been printed on this line yet (where a RIP line can
    /// start).
    line_start: bool,
    /// Bytes not read yet because the BBS asked to wait for a sound
    /// (`A;Wait`), or they wait for a picture, until then; but for the first
    /// `let_go` of them, which have been.
    held: Vec<u8>,
    let_go: usize,
    /// What Avatar's repeats may still show of the one being shown.
    avatar_budget: Option<usize>,
    /// DEC modes kept by `CSI ? s`; None until one comes (and after a reset).
    saved_modes: Option<Vec<(u32, bool)>>,
    /// The glyph just shown, and whether it is a wide one, for REP (`CSI n
    /// b`); a control or a sequence in between forgets it, as in CTerm.
    last_glyph: Option<(u8, bool)>,
    /// The DCS or APC string being read went past [`MAX_DCS`].
    string_cut: bool,
    /// How the last font selection went, as `CSI = 1 n` tells it: 0 done,
    /// 1 refused, 99 none asked for since the call began or a reset.
    font_result: u8,
    /// LF also goes back to the first column, as in a text file written on
    /// Unix (the viewer's, for a file with no CR in it).
    pub lf_newline: bool,
    /// The output speed emulated, in bits per second (0: as fast as it
    /// comes): the entry's baud rate to begin with, then what the BBS asks
    /// for with DECSCS (`CSI Ps1 ; Ps2 * r`), as SyncTERM does. The session
    /// shows what arrives at this speed.
    pub speed: u32,
}

/// DECSCS's speeds, by its `Ps2` (cterm.adoc, "Select Communication
/// Speed"; cterm_cterm.c `cterm_handle_decscs`): 0 is no limit.
pub const DECSCS_SPEEDS: [u32; 12] = [0, 300, 600, 1200, 2400, 4800, 9600, 19200, 38400, 57600, 76800, 115200];

impl Terminal {
    pub fn new(cols: usize, rows: usize, scrollback: usize) -> Self {
        Terminal {
            screen: Screen::new(cols, rows, scrollback),
            encoding: Encoding::Cp437,
            music_on_csi_m: false,
            music_enabled: true,
            music: Default::default(),
            music_asked: None,
            music_hold: false,
            audio_delay: Default::default(),
            music_bare: false,
            sixel_display_mode: false,
            sixel_registers: Default::default(),
            sixel_private_registers: false,
            state: State::Ground,
            string_kind: State::IgnoreString,
            dcs: Vec::new(),
            syncterm: Default::default(),
            mouse: Default::default(),
            keys: Default::default(),
            bracketed_paste: false,
            backarrow_bs: true,
            private: 0,
            intermediate: 0,
            params: Vec::with_capacity(MAX_PARAMS),
            sub_params: 0,
            param_present: false,
            osc: Vec::new(),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
            replies: Vec::new(),
            events: Vec::new(),
            petscii: Default::default(),
            atascii: Default::default(),
            avatar: Default::default(),
            viewdata: Default::default(),
            rip: None,
            download_dir: None,
            fonts_dir: None,
            rip_block: None,
            scenes: Vec::new(),
            igs: None,
            skypix: None,
            line_start: true,
            held: Vec::new(),
            let_go: 0,
            avatar_budget: None,
            saved_modes: None,
            last_glyph: None,
            string_cut: false,
            font_result: 99,
            lf_newline: false,
            speed: 0,
        }
    }

    /// Set up the screen for the encoding: a C64 or Atari system gets that
    /// machine's colors and font.
    pub fn start_emulation(&mut self) {
        match self.encoding {
            Encoding::Petscii => self.petscii.start(&mut self.screen),
            Encoding::C128 => {
                self.petscii = crate::petscii::Petscii::c128();
                self.petscii.start(&mut self.screen);
            }
            Encoding::Atascii => self.atascii.start(&mut self.screen),
            Encoding::Rip => {
                self.rip = Some(Box::default());
                // SyncTERM forces the last column flag on for RIPscrip.
                self.screen.wrap_forced = true;
                self.screen.wrap = Wrap::Vt;
            }
            Encoding::Viewdata => self.viewdata.start(&mut self.screen),
            Encoding::Mode7 => {
                self.viewdata = crate::viewdata::Viewdata::new(crate::viewdata::Kind::Beeb);
                self.viewdata.start(&mut self.screen);
            }
            Encoding::Igs => self.igs = Some(Box::default()),
            Encoding::Skypix => self.skypix = Some(Box::default()),
            _ => {}
        }
    }

    /// The RIPscrip canvas, for a RIP system.
    pub fn rip(&self) -> Option<&crate::rip::Rip> {
        self.rip.as_deref()
    }

    pub fn rip_mut(&mut self) -> Option<&mut crate::rip::Rip> {
        self.rip.as_deref_mut()
    }

    /// Show a teletext page's concealed text, or hide it again (Viewdata
    /// and Mode 7); the new state, or None for other systems.
    pub fn toggle_reveal(&mut self) -> Option<bool> {
        matches!(self.encoding, Encoding::Viewdata | Encoding::Mode7)
            .then(|| self.viewdata.toggle_reveal(&mut self.screen))
    }

    /// The Atari ST screen, for an IGS system.
    pub fn igs(&self) -> Option<&crate::igs::Igs> {
        self.igs.as_deref()
    }

    pub fn igs_mut(&mut self) -> Option<&mut crate::igs::Igs> {
        self.igs.as_deref_mut()
    }

    /// The Amiga screen, for a SkyPix system.
    pub fn skypix_mut(&mut self) -> Option<&mut crate::skypix::Skypix> {
        self.skypix.as_deref_mut()
    }

    /// A file transfer SkyPix started, and the bytes after it.
    pub fn take_skypix_transfer(&mut self) -> Option<(crate::skypix::Transfer, Vec<u8>)> {
        self.skypix.as_deref_mut()?.transfer.take()
    }

    pub fn skypix(&self) -> Option<&crate::skypix::Skypix> {
        self.skypix.as_deref()
    }

    /// A whole music string has come.
    fn music_string(&mut self) {
        self.state = State::Ground;
        let mut tune = std::mem::take(&mut self.osc);
        // After CSI M and CSI |, a tune starting B, F, L, S (or N without a
        // number) means M and that: CSI MF is MF, not F.
        if self.music_bare {
            let first = tune.first().map(|b| b.to_ascii_uppercase());
            let digit_next = tune.get(1).is_some_and(u8::is_ascii_digit);
            if matches!(first, Some(b'B' | b'F' | b'L' | b'S')) || first == Some(b'N') && !digit_next {
                tune.insert(0, b'M');
            }
        }
        let tones = self.music.play(&tune);
        self.osc = tune;
        if tones.is_empty() {
            return;
        }
        let length = std::time::Duration::from_millis(tones.iter().map(|t| t.ms as u64).sum());
        let end = self.syncterm.audio.music(length) + self.audio_delay;
        self.events.push(TermEvent::Music(tones));
        // In the foreground, nothing more shows until it has been heard, and
        // what was playing before it (a minute at most).
        if self.music.foreground && self.music_enabled {
            let longest = std::time::Instant::now() + std::time::Duration::from_secs(60);
            self.syncterm.hold = Some(end.min(longest));
            self.music_hold = true;
        }
    }

    /// Play music, or not: a screen that waits for a tune stops waiting when
    /// music is turned off.
    pub fn play_music(&mut self, on: bool) {
        self.music_enabled = on;
        if !on && std::mem::take(&mut self.music_hold) && self.syncterm.hold.is_some() {
            self.syncterm.hold = Some(std::time::Instant::now());
        }
    }

    /// Which sequences start music: `CSI |` always, from 1 `CSI N`, and at 2
    /// `CSI M`. The BBS's word for it (`CSI = Ps M`), or the user's.
    fn music_level(&self) -> u32 {
        self.music_asked.unwrap_or(if self.music_on_csi_m { 2 } else { 1 })
    }

    /// After SkyPix has drawn: its replies, bells and cursor.
    fn skypix_done(&mut self) {
        let Some(sky) = self.skypix.as_deref_mut() else { return };
        self.replies.append(&mut sky.replies);
        for _ in 0..std::mem::take(&mut sky.bells) {
            self.events.push(TermEvent::Bell);
        }
        for op in sky.audio.drain(..) {
            if self.music_enabled {
                self.events.push(TermEvent::Audio(op));
            }
        }
        let (x, y) = sky.cursor();
        self.screen.move_to(x, y);
        self.screen.cursor_visible = sky.cursor_on;
    }

    /// After IGS has drawn: its replies, bells and cursor.
    fn igs_done(&mut self) {
        let Some(igs) = self.igs.as_deref_mut() else { return };
        self.replies.append(&mut igs.replies);
        for _ in 0..std::mem::take(&mut igs.bells) {
            self.events.push(TermEvent::Bell);
        }
        for op in igs.audio.drain(..) {
            if self.music_enabled {
                self.events.push(TermEvent::Audio(op));
            }
        }
        let (x, y) = igs.cursor();
        self.screen.move_to(x, y);
        self.screen.cursor_visible = igs.cursor_on;
    }

    /// The code page the BBS's text is in, when it has chosen a code-page
    /// font for its screen (CP866, KOI8-R...): typing, pasting and copying
    /// go through it rather than CP437.
    pub fn codepage(&self) -> Option<&'static crate::codepage::CodePage> {
        matches!(self.encoding, Encoding::Cp437 | Encoding::Avatar | Encoding::Rip)
            .then(|| crate::codepage::for_font(self.screen.look.fonts[0]))
            .flatten()
    }

    /// What the characters on the screen are, for copying them as text:
    /// the code page, or the C64's or Atari's screen codes.
    pub fn text_codepage(&self) -> Option<&'static crate::codepage::CodePage> {
        match self.encoding {
            Encoding::Petscii | Encoding::C128 | Encoding::Atascii => {
                crate::codepage::screen_codes(self.screen.look.fonts[0])
            }
            _ => self.codepage(),
        }
    }

    /// How the bytes the BBS sends read as text, for scripts and text
    /// captures (copying reads the screen: [`Terminal::text_codepage`]).
    pub fn charset(&self) -> crate::codepage::Charset {
        use crate::codepage::{Charset, screen_codes};
        let font = self.screen.look.fonts[0];
        match self.encoding {
            Encoding::Utf8 => Charset::Utf8,
            Encoding::Petscii | Encoding::C128 => {
                screen_codes(font).or(screen_codes(32)).map_or(Charset::Pc(None), Charset::Petscii)
            }
            Encoding::Atascii => screen_codes(36).map_or(Charset::Pc(None), Charset::Atascii),
            _ => Charset::Pc(self.codepage()),
        }
    }

    /// Text typed or pasted, as the BBS expects its bytes.
    pub fn encode_text(&self, text: &str) -> Vec<u8> {
        match self.codepage() {
            Some(cp) => cp.encode_str(&text.replace("\r\n", "\r")),
            None => self.encoding.encode_text(text),
        }
    }

    /// Pasted text, as the BBS should get it: in brackets if it asked for
    /// them (with any escape taken out, so the text can't end them early).
    pub fn paste(&self, text: &str) -> Vec<u8> {
        if !self.bracketed_paste {
            return self.encode_text(text);
        }
        let text: String = text.chars().filter(|&c| c != '\x1b').collect();
        let mut out = b"\x1b[200~".to_vec();
        out.extend(self.encode_text(&text));
        out.extend_from_slice(b"\x1b[201~");
        out
    }

    /// Bytes the terminal wants sent to the remote (e.g. CPR replies).
    pub fn take_replies(&mut self) -> Vec<u8> {
        self.syncterm.sendable(&mut self.replies)
    }

    pub fn take_events(&mut self) -> Vec<TermEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn feed(&mut self, data: &[u8]) {
        match self.encoding {
            Encoding::Petscii | Encoding::C128 => {
                for &b in data {
                    self.petscii.byte(&mut self.screen, b, &mut self.events);
                }
            }
            Encoding::Atascii => {
                for &b in data {
                    self.atascii.byte(&mut self.screen, b, &mut self.events);
                }
            }
            Encoding::Viewdata | Encoding::Mode7 => self.viewdata.feed(&mut self.screen, data, &mut self.events),
            Encoding::Igs => {
                if let Some(igs) = self.igs.as_deref_mut() {
                    igs.feed(data);
                }
                self.igs_done();
            }
            Encoding::Skypix => {
                if let Some(sky) = self.skypix.as_deref_mut() {
                    if sky.fonts_dir.is_none() {
                        sky.fonts_dir.clone_from(&self.fonts_dir);
                    }
                    sky.feed(data);
                }
                self.skypix_done();
            }
            _ => {
                if self.syncterm.hold.is_none() {
                    let taken = self.take_in(data, usize::MAX);
                    self.held.extend_from_slice(&data[taken..]);
                    return;
                }
                // (What was let go of goes once it is most of it.)
                if self.let_go > self.held.len() / 2 {
                    self.held.drain(..std::mem::take(&mut self.let_go));
                }
                self.held.extend_from_slice(data);
            }
        }
    }

    /// Show `data`, up to where the rest of it has to wait, or about `most` of
    /// it: how much that is.
    fn take_in(&mut self, data: &[u8], most: usize) -> usize {
        let mut at = 0;
        while self.play_scenes() {
            // A RIP file transfer: the rest is the protocol's.
            if let Some(block) = self.rip.as_mut().and_then(|r| r.block.take()) {
                let rest = data[at..].strip_prefix(b"\n").unwrap_or(&data[at..]);
                self.rip_block = Some((block, rest.to_vec()));
                at = data.len();
            }
            if at >= most && at < data.len() {
                return at;
            }
            // The inside of a string all at once: it may be a sound, or a
            // picture.
            if matches!(self.state, State::Dcs | State::Apc) {
                let inside = data[at..].iter().take(MAX_DCS - self.dcs.len());
                let end = at + inside.take_while(|b| matches!(b, 0x20..=0x7E)).count();
                self.dcs.extend_from_slice(&data[at..end]);
                at = end;
            }
            let Some(&b) = data.get(at) else {
                self.rip.iter_mut().for_each(|rip| rip.caught_up());
                return at;
            };
            self.byte(b);
            at += 1;
        }
        let scene = self.scenes.pop();
        if let Some((rip, _, mut io)) = self.rip_io() {
            rip.look_ahead(scene.as_ref().map_or(&data[at..], |s| &s.text[s.at..]), &mut io);
        }
        self.scenes.extend(scene);
        at
    }

    /// Whether what follows has to wait: for a picture, a file, or music.
    fn holds(&mut self) -> bool {
        if self.syncterm.at_once {
            self.syncterm.hold = None;
        }
        self.syncterm.hold.is_some()
    }

    /// The scene files that are playing, to their end: false if something in
    /// one has to be waited for, or already is.
    fn play_scenes(&mut self) -> bool {
        while !self.holds() {
            let Some(scene) = self.scenes.last_mut() else { return true };
            let Some(&b) = scene.text.get(scene.at) else {
                let eat_lf = scene.eat_lf;
                self.scenes.pop();
                if let Some(rip) = self.rip.as_mut() {
                    rip.scene_depth = rip.scene_depth.saturating_sub(1);
                    rip.eat_lf = eat_lf;
                }
                self.line_start = true;
                continue;
            };
            scene.at += 1;
            self.byte(b);
        }
        false
    }

    /// Time passing: sound reports the BBS asked for, what came of what the
    /// cache was asked, and reading again after a wait for a sound or a
    /// picture.
    pub fn poll(&mut self, now: std::time::Instant) {
        self.syncterm.audio.poll(now, &mut self.replies);
        if let Some(igs) = self.igs.as_deref_mut().filter(|g| g.hold.is_some()) {
            igs.poll(now);
            self.igs_done();
        }
        if let Some(sky) = self.skypix.as_deref_mut().filter(|s| s.hold.is_some()) {
            sky.poll(now);
            self.skypix_done();
        }
        self.syncterm.poll(now, &mut self.screen);
        self.events.extend(self.syncterm.audio_ops.drain(..).map(TermEvent::Audio));
        if let Some((rip, screen, mut io)) = self.rip_io() {
            let waited = rip.poll(screen, &mut io);
            let waits = rip.waits();
            self.rip_done();
            if waited {
                self.syncterm.hold = Some(if waits { now + crate::syncterm::LOOK } else { now });
            }
        }
        if self.syncterm.hold.is_some_and(|t| now >= t) {
            self.syncterm.hold = None;
            self.music_hold = false;
            // It stays where it is while some of it still waits, or has yet to
            // have its turn: the window draws in between.
            let (held, mut at) = (std::mem::take(&mut self.held), std::mem::take(&mut self.let_go));
            loop {
                at += self.take_in(&held[at..], PART);
                if at == held.len() || self.syncterm.hold.is_some() {
                    break;
                }
                if now.elapsed() >= AT_A_TIME {
                    self.syncterm.hold = Some(now);
                    break;
                }
            }
            if at < held.len() {
                (self.held, self.let_go) = (held, at);
            }
        }
    }

    /// A key was pressed: an IGS pause or color cycle stops for it.
    pub fn interrupt(&mut self) {
        if let Some(igs) = self.igs.as_deref_mut() {
            igs.interrupt();
            self.igs_done();
        }
    }

    /// Whether what the BBS sent is still being shown: text waiting behind
    /// a tune in the foreground, a sound or a picture being decoded, or an
    /// IGS or SkyPix pause. [`Terminal::poll`] lets it go in time. (An IGS
    /// color cycle, which may go on for ever, is not counted.)
    pub fn showing(&self) -> bool {
        self.syncterm.hold.is_some()
            || self.syncterm.sound_to_come()
            || self.igs.as_ref().is_some_and(|g| g.pausing())
            || self.skypix.as_ref().is_some_and(|s| s.hold.is_some())
    }

    /// When [`Terminal::poll`] has something to do.
    pub fn next_poll(&self) -> Option<std::time::Instant> {
        let igs = self.igs.as_ref().and_then(|g| g.hold);
        let sky = self.skypix.as_ref().and_then(|s| s.hold);
        [self.syncterm.hold, self.syncterm.audio.next_due(), igs, sky].into_iter().flatten().min()
    }

    fn byte(&mut self, b: u8) {
        if self.state == State::Ground {
            let taken = match self.encoding {
                Encoding::Avatar => self.avatar_byte(b),
                Encoding::Rip => self.rip_byte(b),
                _ => false,
            };
            if taken {
                return;
            }
        }
        // CAN and SUB abort any sequence in progress (ECMA-48).
        if self.state != State::Ground
            && !matches!(self.state, State::FontBlock(..) | State::Doorway)
            && (b == 0x18 || b == 0x1A)
        {
            self.state = State::Ground;
            return;
        }
        match self.state {
            State::Ground => self.ground(b),
            State::Doorway => {
                self.state = State::Ground;
                self.line_start = false;
                self.last_glyph = Some((b, false));
                self.screen.put(b);
            }
            State::Escape => self.escape(b),
            // `ESC ( B` and the like: intermediates until the final byte. A
            // control breaks it off and is done, as in CTerm.
            State::EscIntermediate => match b {
                0x20..=0x2F => {}
                0x1B => self.state = State::Escape,
                0x00..=0x1F => {
                    self.state = State::Ground;
                    self.byte(b);
                }
                _ => self.state = State::Ground,
            },
            State::Csi => self.csi(b),
            State::Osc | State::IgnoreString => match b {
                0x07 if self.state == State::Osc => self.finish_string(),
                0x1B => self.state = State::StringEsc,
                // A title may be UTF-8.
                _ if !in_string(b) && !(self.state == State::Osc && b >= 0x80) => self.abandon_string(b),
                0x00 => {}
                _ if self.state == State::Osc && self.osc.len() < MAX_STRING => self.osc.push(b),
                _ => {}
            },
            State::FontBlock(slot, len) => {
                self.dcs.push(b);
                if self.dcs.len() >= len {
                    self.state = State::Ground;
                    let font = std::mem::take(&mut self.dcs);
                    self.screen.look.load_font(slot, &font);
                }
            }
            State::Dcs | State::Apc => match b {
                0x1B => self.state = State::StringEsc,
                _ if !in_string(b) => self.abandon_string(b),
                0x00 => {}
                _ if self.dcs.len() < MAX_DCS => self.dcs.push(b),
                _ => self.string_cut = true,
            },
            State::Music => match b {
                0x0E => self.music_string(),
                _ if music::is_music(b) => {
                    if self.osc.len() < MAX_MUSIC {
                        self.osc.push(b);
                    }
                }
                // Not music after all, or a tune cut short: it is dropped,
                // and this is the next of what the BBS is sending.
                _ => {
                    self.state = State::Ground;
                    self.byte(b);
                }
            },
            State::StringEsc => {
                if b == b'\\' {
                    self.finish_string();
                } else {
                    // Not ST: abandon the string and treat this as a new escape.
                    self.state = State::Escape;
                    self.escape(b);
                }
            }
        }
    }

    /// A byte no string may hold: the string was never ended, so it is
    /// dropped and the byte is the next of what the BBS is showing, as in
    /// CTerm (a lost ST would otherwise hide the screen until the next ESC).
    fn abandon_string(&mut self, b: u8) {
        self.state = State::Ground;
        self.osc.clear();
        if self.dcs.capacity() > 1 << 20 {
            self.dcs = Vec::new();
        }
        self.dcs.clear();
        self.byte(b);
    }

    /// AVATAR codes, in the text stream (see [`crate::avatar`]).
    fn avatar_byte(&mut self, b: u8) -> bool {
        use crate::avatar::Outcome;
        match self.avatar.byte(&mut self.screen, b) {
            Outcome::Pass => false,
            Outcome::Done => true,
            Outcome::Show(mut bytes) => {
                // A pattern may hold repeats of its own: all of them share
                // the budget of the one that came from the line.
                let outermost = self.avatar_budget.is_none();
                let budget = self.avatar_budget.get_or_insert(crate::avatar::MAX_REPEAT);
                bytes.truncate(*budget);
                *budget -= bytes.len();
                for b in bytes {
                    self.byte(b);
                }
                if outermost {
                    self.avatar_budget = None;
                }
                true
            }
        }
    }

    fn rip_io(&mut self) -> Option<(&mut crate::rip::Rip, &mut Screen, crate::rip::Io<'_>)> {
        let rip = self.rip.as_deref_mut()?;
        let io = crate::rip::Io {
            syncterm: &mut self.syncterm,
            downloads: self.download_dir.as_deref(),
            fonts: self.fonts_dir.as_deref(),
            replies: &mut self.replies,
        };
        Some((rip, &mut self.screen, io))
    }

    /// Whether RIP has commands yet to run: one waits for a file, or some of
    /// what came is still to have its turn.
    pub(crate) fn rip_waits(&self) -> bool {
        self.rip.as_ref().is_some_and(|r| r.waits() || self.held.len() > self.let_go || !self.scenes.is_empty())
    }

    /// A file transfer RIP started, and the bytes after it.
    pub fn take_rip_block(&mut self) -> Option<(crate::rip::BlockTransfer, Vec<u8>)> {
        self.rip_block.take()
    }

    /// What came of a RIP command: a scene file plays here, as if the BBS had
    /// sent it; and what is after one that waits for a file waits.
    fn rip_done(&mut self) {
        let Some(rip) = self.rip.as_deref_mut() else { return };
        if rip.waits() {
            self.syncterm.hold = Some(std::time::Instant::now());
        }
        if let Some(text) = rip.take_scene() {
            rip.scene_depth += 1;
            self.scenes.push(Scene { text, at: 0, eat_lf: std::mem::take(&mut rip.eat_lf) });
            self.line_start = true;
        }
        if !rip.audio.is_empty() || rip.has_question() {
            self.rip_events();
        }
    }

    /// A RIP question or sound, as an event. Its sounds are the BBS's, so
    /// Alt-M's "off" silences them as it does IGS's and SyncTERM's.
    fn rip_events(&mut self) {
        let Some(rip) = self.rip.as_deref_mut() else { return };
        for op in rip.audio.drain(..) {
            if self.music_enabled {
                self.events.push(TermEvent::Audio(op));
            }
        }
        if let Some(q) = rip.take_question() {
            self.events.push(TermEvent::RipQuestion(q));
        }
    }

    /// A click on the RIP graphics at (x, y), down and up at once: what to
    /// send, if anything (see [`crate::rip::Rip::press`]).
    pub fn rip_press(&mut self, x: usize, y: usize) -> Option<Vec<u8>> {
        let (rip, screen, mut io) = self.rip_io()?;
        let out = rip.press(screen, x, y, &mut io);
        self.rip_events();
        out
    }

    /// The mouse button went down on the RIP graphics at (x, y): true if
    /// there is something there to click (see [`crate::rip::Rip::down`]).
    pub fn rip_down(&mut self, x: usize, y: usize) -> bool {
        self.rip.as_deref_mut().is_some_and(|rip| rip.down(x, y))
    }

    /// The mouse button came up, at (x, y) on the RIP graphics or off them:
    /// what to send, if anything (see [`crate::rip::Rip::up`]).
    pub fn rip_up(&mut self, at: Option<(usize, usize)>) -> Option<Vec<u8>> {
        let (rip, screen, mut io) = self.rip_io()?;
        let out = rip.up(screen, at, &mut io);
        self.rip_events();
        out
    }

    /// Where the mouse pointer is on the RIP graphics.
    pub fn rip_pointer(&mut self, x: usize, y: usize) {
        if let Some(rip) = self.rip.as_deref_mut() {
            rip.pointer(x, y);
        }
    }

    /// A key typed, as the bytes for the BBS: with RIP, a button's hot key
    /// sends the button's command in its place (see
    /// [`crate::rip::Rip::hotkey`]).
    pub fn rip_hotkey(&mut self, typed: &[u8]) -> Option<Vec<u8>> {
        let [key] = typed else { return None };
        let (rip, screen, mut io) = self.rip_io()?;
        let out = rip.hotkey(screen, *key, &mut io);
        self.rip_events();
        out
    }

    /// The answer to a [`TermEvent::RipQuestion`] (None: cancelled); what
    /// it lets be sent is in the replies.
    pub fn rip_answer(&mut self, answer: Option<String>) {
        if let Some((rip, screen, mut io)) = self.rip_io() {
            rip.answer(screen, answer, &mut io);
        }
        self.rip_events();
    }

    /// RIP lines, which start a line with `!|` (see [`crate::rip`]).
    fn rip_byte(&mut self, b: u8) -> bool {
        use crate::rip::Feed;
        let Some(left) = self.rip.as_ref().map(|r| r.text_left()) else { return false };
        // A line starts after CR or LF, and also wherever the cursor is
        // where a CR would put it: a BBS clears the screen or moves the
        // cursor to column 1 and then sends its menu (SyncTERM does the same).
        let at_line_start = self.line_start || self.screen.cursor().0 == left;
        let Some((rip, screen, mut io)) = self.rip_io() else { return false };
        match rip.byte(screen, b, at_line_start, &mut io) {
            Feed::Pass => false,
            Feed::Done => {
                self.rip_done();
                true
            }
            Feed::Text(bytes) => {
                self.line_start = false;
                // The `!` is printed as it is, or it would start a RIP line
                // again where it stands.
                let (first, rest) = bytes.split_first().map_or((None, &[][..]), |(f, r)| (Some(*f), r));
                if let Some(f) = first {
                    self.ground(f);
                }
                for &b in rest {
                    self.byte(b);
                }
                true
            }
        }
    }

    fn ground(&mut self, b: u8) {
        if self.encoding == Encoding::Utf8 && self.utf8_need > 0 {
            if b & 0xC0 == 0x80 {
                self.utf8_buf[self.utf8_len] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_need {
                    let ch = std::str::from_utf8(&self.utf8_buf[..self.utf8_len]).ok().and_then(|s| s.chars().next());
                    self.utf8_need = 0;
                    match ch {
                        Some(c) => self.put_unicode(c),
                        None => self.screen.put(b'?'),
                    }
                }
                return;
            }
            // Truncated sequence: show a replacement and handle this byte normally.
            self.utf8_need = 0;
            self.screen.put(b'?');
        }
        if matches!(b, 0x00 | 0x07..=0x0D) {
            self.last_glyph = None;
        }
        match b {
            // In DoorWay mode a NUL puts the next byte on the screen, as
            // CTerm does (cterm.adoc, "NUL").
            0x00 if self.keys.doorway() => self.state = State::Doorway,
            0x00 => {}
            // DEL is the house glyph to CTerm and ANSI.SYS; xterm skips it.
            0x7F if self.encoding == Encoding::Utf8 => {}
            0x07 => self.events.push(TermEvent::Bell),
            0x08 => self.screen.backspace(),
            0x09 => self.screen.tab(),
            0x0A => {
                // Down first, then back: a new line in a file written on
                // Unix is a bare LF, which takes a held wrap's place in art.
                self.screen.line_feed();
                if self.lf_newline {
                    self.screen.carriage_return();
                }
                self.line_start = true;
            }
            0x0C => self.screen.erase_display(2),
            0x0D => {
                self.screen.carriage_return();
                // In a RIP text window, to the window's left edge.
                if let Some(left) = self.rip.as_ref().map(|r| r.text_left()).filter(|&l| l > 0) {
                    let y = self.screen.cursor().1;
                    self.screen.move_to(left, y);
                }
                self.line_start = true;
            }
            0x1B => self.state = State::Escape,
            _ => match self.encoding {
                // Like ANSI.SYS, every other byte is a glyph, including the
                // "graphic" control characters (☺, ♥, ►, ...).
                Encoding::Cp437
                | Encoding::Petscii
                | Encoding::C128
                | Encoding::Atascii
                | Encoding::Avatar
                | Encoding::Rip
                | Encoding::Viewdata
                | Encoding::Mode7
                | Encoding::Igs
                | Encoding::Skypix => {
                    if self.avatar.insert {
                        self.screen.insert_chars(1);
                    }
                    self.line_start = false;
                    self.last_glyph = Some((b, false));
                    self.screen.put(b)
                }
                Encoding::Utf8 => match b {
                    0x01..=0x1F => {}
                    0x20..=0x7E => {
                        self.last_glyph = Some((b, false));
                        self.screen.put(b)
                    }
                    0xC2..=0xDF => self.utf8_start(b, 2),
                    0xE0..=0xEF => self.utf8_start(b, 3),
                    0xF0..=0xF4 => self.utf8_start(b, 4),
                    _ => self.screen.put(b'?'),
                },
            },
        }
    }

    /// A character from a UTF-8 BBS: its CP437 glyph or the nearest there
    /// is, in as many cells as the BBS counts for it (none for a mark that
    /// shows nothing; a wide one, the glyph and a blank).
    fn put_unicode(&mut self, c: char) {
        let width = crate::unicode::width(c);
        if width == 0 {
            // An accent after a letter: the accented letter, if the PC has
            // it; otherwise the letter as it is.
            if crate::unicode::combining(c)
                && let Some((glyph, false)) = self.last_glyph
                && let Some((x, y)) = self.screen.last_written()
                && let Some(cell) = self.screen.cell_mut(x, y).filter(|cell| cell.ch == glyph)
                && let Some(both) = crate::unicode::compose(cp437::to_unicode(glyph), c)
                && let Some(g) = cp437::from_unicode(both).or_else(|| crate::unicode::nearest(both))
            {
                cell.ch = g;
                self.last_glyph = Some((g, false));
            }
            return;
        }
        let glyph = cp437::from_unicode(c).or_else(|| crate::unicode::nearest(c)).unwrap_or(b'?');
        self.last_glyph = Some((glyph, width == 2));
        self.screen.put(glyph);
        if width == 2 {
            self.screen.put(b' ');
        }
    }

    fn utf8_start(&mut self, b: u8, need: usize) {
        self.utf8_buf[0] = b;
        self.utf8_len = 1;
        self.utf8_need = need;
    }

    fn escape(&mut self, b: u8) {
        self.state = State::Ground;
        // A sequence forgets the glyph REP would repeat (a CSI, once it ends).
        if b != b'[' {
            self.last_glyph = None;
        }
        match b {
            b'[' => {
                self.state = State::Csi;
                self.private = 0;
                self.intermediate = 0;
                self.params.clear();
                self.sub_params = 0;
                self.param_present = false;
            }
            b']' => {
                self.state = State::Osc;
                self.string_kind = State::Osc;
                self.osc.clear();
            }
            b'P' => {
                self.state = State::Dcs;
                self.string_kind = State::Dcs;
                self.dcs.clear();
                self.string_cut = false;
            }
            b'_' => {
                self.state = State::Apc;
                self.string_kind = State::Apc;
                self.dcs.clear();
                self.string_cut = false;
            }
            b'X' | b'^' => {
                self.state = State::IgnoreString;
                self.string_kind = State::IgnoreString;
            }
            0x20..=0x2F => self.state = State::EscIntermediate,
            // A control after ESC breaks it off and is read as it would have
            // been (by Avatar too), as in CTerm.
            0x00..=0x1A | 0x1C..=0x1F => self.byte(b),
            b'7' => self.screen.save_cursor(),
            // DECSC and DECRC: the position only, as `CSI s` and `CSI u`
            // (CTerm), not the colors too (a VT100).
            b'8' => self.screen.restore_cursor(),
            b'c' => {
                self.screen.reset();
                self.sixel_display_mode = false;
                self.sixel_registers = Default::default();
                self.sixel_private_registers = false;
                self.mouse = Default::default();
                self.keys.reset();
                self.bracketed_paste = false;
                self.backarrow_bs = true;
                self.music = Default::default();
                self.music_asked = None;
                self.font_result = 99;
                self.saved_modes = None;
            }
            b'D' => self.screen.line_feed(),
            b'H' => self.screen.set_tab_stop(),
            b'E' => {
                self.screen.carriage_return();
                self.screen.line_feed();
            }
            b'M' => self.screen.reverse_index(),
            0x1B => self.state = State::Escape,
            _ => log::debug!("unhandled ESC {:?}", b as char),
        }
    }

    fn finish_string(&mut self) {
        self.state = State::Ground;
        // A picture or a file cut short is not shown or kept short: a file
        // kept short would be sent again on every call.
        if matches!(self.string_kind, State::Dcs | State::Apc) && std::mem::take(&mut self.string_cut) {
            log::debug!("dropped a string longer than {MAX_DCS} bytes");
            if self.dcs.capacity() > 1 << 20 {
                self.dcs = Vec::new();
            }
            return self.dcs.clear();
        }
        match self.string_kind {
            State::Osc => {}
            State::Dcs => return self.finish_dcs(),
            State::Apc => {
                let mut apc = std::mem::take(&mut self.dcs);
                // Synchronet's logon asks any CTerm from 1.323 on, and waits
                // three seconds for the answer: this one says it isn't SyncTERM.
                if apc == b"SyncTERM:VER" {
                    let reply = concat!("\x1b_SyncTERM:VER;BadTerm ", env!("CARGO_PKG_VERSION"), "\x1b\\");
                    self.replies.extend_from_slice(reply.as_bytes());
                } else if !self.syncterm.apc(&mut apc, &mut self.screen, &mut self.replies) {
                    log::debug!("unhandled APC {:?}", String::from_utf8_lossy(&apc[..apc.len().min(32)]));
                }
                self.events.extend(self.syncterm.audio_ops.drain(..).map(TermEvent::Audio));
                if apc.capacity() <= 1 << 20 {
                    self.dcs = apc;
                    self.dcs.clear();
                }
                return;
            }
            _ => return,
        }
        let s = String::from_utf8_lossy(&self.osc).into_owned();
        let (code, rest) = s.split_once(';').unwrap_or((s.as_str(), ""));
        match code {
            // Set the window title.
            "0" | "2" => self.events.push(TermEvent::Title(rest.to_string())),
            "4" => self.set_palette(rest),
            "104" => self.reset_palette(rest),
            "8" => self.hyperlink(rest),
            // The default text and background colors, asked for.
            "10" | "11" if rest == "?" => {
                let c = self.screen.look.rgb(if code == "10" { DEFAULT_FG } else { DEFAULT_BG });
                let (r, g, b) = (c >> 16, (c >> 8) & 0xFF, c & 0xFF);
                // Two hex digits a channel, as CTerm answers (and OSC 4).
                let reply = format!("\x1b]{code};rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\");
                self.replies.extend_from_slice(reply.as_bytes());
            }
            _ => log::debug!("unhandled OSC {code}"),
        }
    }

    /// A DCS string: `p1 ; p2 q ...` is a sixel picture.
    fn finish_dcs(&mut self) {
        let dcs = std::mem::take(&mut self.dcs);
        // CTerm's loadable font: `CTerm:Font:slot:base64`.
        if let Some(rest) = dcs.strip_prefix(b"CTerm:Font:") {
            let text = String::from_utf8_lossy(rest);
            if let Some((slot, b64)) = text.split_once(':')
                && let (Ok(slot), Some(data)) = (slot.trim().parse::<u8>(), crate::syncterm::decode_b64(b64))
                && !self.screen.look.load_font(slot, &data)
            {
                log::debug!("not loading a {}-byte font into slot {slot}", data.len());
            }
            return;
        }
        // DECRQSS: the colors in use, or the scrolling region.
        if let Some(what) = dcs.strip_prefix(b"$q") {
            let reply = match what {
                b"m" => format!("\x1bP1$r{}m\x1b\\", sgr_state(&self.screen.pen)),
                b"r" => {
                    let (top, bottom) = self.screen.scroll_region();
                    format!("\x1bP1$r{};{}r\x1b\\", top + 1, bottom + 1)
                }
                // The speed, as DECSCS sets it (cterm_dec.c): 0 for none,
                // and for a rate DECSCS has no number for.
                b"*r" => {
                    let ps2 = DECSCS_SPEEDS.iter().position(|&s| s == self.speed && s != 0).unwrap_or(0);
                    format!("\x1bP1$r;{ps2}*r\x1b\\")
                }
                _ => "\x1bP0$r\x1b\\".to_string(),
            };
            self.replies.extend_from_slice(reply.as_bytes());
            self.dcs = dcs;
            self.dcs.clear();
            return;
        }
        let start = dcs.iter().position(|b| !matches!(b, b'0'..=b'9' | b';')).unwrap_or(dcs.len());
        if dcs.get(start) == Some(&b'q') {
            let params: Vec<u32> =
                String::from_utf8_lossy(&dcs[..start]).split(';').map(|p| p.parse().unwrap_or(0)).collect();
            let (fg, _, _) = self.screen.pen.resolve_with(self.screen.ice_colors, &self.screen.look);
            let background = self.screen.look.rgb(self.screen.pen.bg);
            let mut own = crate::sixel::Registers::default();
            let registers = if self.sixel_private_registers { &mut own } else { &mut self.sixel_registers };
            let (img, drawn) = crate::sixel::decode_drawn(&params, &dcs[start + 1..], (fg, background), registers);
            self.screen.place_image(&img, drawn, !self.sixel_display_mode);
        } else {
            log::debug!("unhandled DCS {:?}", String::from_utf8_lossy(&dcs[..dcs.len().min(32)]));
        }
        // Keep the buffer for the next one unless it was a big picture.
        if dcs.capacity() <= 1 << 20 {
            self.dcs = dcs;
            self.dcs.clear();
        }
    }

    /// `OSC 8 ; params ; uri`: the text that follows is a link to `uri`, or
    /// with none it ends. Only the web's (http, https, ftp, ftps), as CTerm
    /// takes them: the link is the BBS's to say and the user's computer opens
    /// it.
    fn hyperlink(&mut self, rest: &str) {
        let uri = rest.split_once(';').map_or("", |(_, uri)| uri);
        let web = ["http://", "https://", "ftp://", "ftps://"]
            .iter()
            .any(|s| uri.len() > s.len() && uri.get(..s.len()).is_some_and(|p| p.eq_ignore_ascii_case(s)));
        let plain = uri.len() <= 2048 && !uri.chars().any(|c| c.is_whitespace() || c.is_control());
        self.screen.set_link((web && plain).then_some(uri));
    }

    /// `OSC 4 ; index ; color [; index ; color ...]`, where a color is
    /// `rgb:R/G/B` (1-4 hex digits each), `#RRGGBB`, or `?` to ask for it.
    fn set_palette(&mut self, args: &str) {
        let mut parts = args.split(';');
        while let (Some(i), Some(spec)) = (parts.next(), parts.next()) {
            let Ok(i) = i.trim().parse::<u8>() else { continue };
            if spec == "?" {
                let c = self.screen.look.palette[i as usize];
                let reply = format!("\x1b]4;{i};rgb:{:02x}/{:02x}/{:02x}\x1b\\", c >> 16, (c >> 8) & 0xFF, c & 0xFF);
                self.replies.extend_from_slice(reply.as_bytes());
            } else if let Some(c) = parse_color(spec) {
                self.screen.look.palette[i as usize] = c;
            }
        }
    }

    /// `OSC 104` resets the whole palette; `OSC 104 ; index ...` just those.
    fn reset_palette(&mut self, args: &str) {
        let standard = &Look::standard().palette;
        if args.trim().is_empty() {
            self.screen.look.palette = *standard;
            return;
        }
        for i in args.split(';').filter_map(|i| i.trim().parse::<u8>().ok()) {
            self.screen.look.palette[i as usize] = standard[i as usize];
        }
    }

    fn csi(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                if self.params.is_empty() {
                    self.params.push(0);
                }
                let p = self.params.last_mut().unwrap();
                *p = p.saturating_mul(10).saturating_add((b - b'0') as u32);
                self.param_present = true;
            }
            b';' | b':' => {
                if self.params.is_empty() {
                    self.params.push(0);
                }
                if self.params.len() < MAX_PARAMS {
                    self.params.push(0);
                    if b == b':' {
                        self.sub_params |= 1 << (self.params.len() - 1);
                    }
                }
                self.param_present = true;
            }
            0x3C..=0x3F => {
                if !self.param_present && self.private == 0 {
                    self.private = b;
                }
            }
            // `ESC [ !` or `ESC [ 0 !` asks whether this is a RIPscrip
            // terminal; `ESC [ 1 !` turns RIP off, `ESC [ 2 !` on again.
            b'!' if self.encoding == Encoding::Rip && self.params.len() <= 1 && self.private == 0 => {
                self.state = State::Ground;
                match self.params.first().copied().unwrap_or(0) {
                    0 => self.replies.extend_from_slice(crate::rip::VERSION_REPLY),
                    n @ (1 | 2) => {
                        if let Some(rip) = self.rip.as_mut() {
                            rip.enabled = n == 2;
                        }
                    }
                    _ => {}
                }
            }
            0x20..=0x2F => self.intermediate = b,
            0x40..=0x7E => {
                self.state = State::Ground;
                self.dispatch_csi(b);
            }
            // C0 controls are executed even in the middle of a sequence.
            0x00..=0x1F => {
                if b == 0x1B {
                    self.state = State::Escape;
                } else {
                    self.ground(b);
                }
            }
            _ => self.state = State::Ground,
        }
    }

    /// Parameter `i`, with 0 or missing replaced by `default`.
    fn p(&self, i: usize, default: u32) -> u32 {
        match self.params.get(i) {
            Some(&v) if v != 0 => v,
            _ => default,
        }
    }

    fn dispatch_csi(&mut self, b: u8) {
        let last_glyph = self.last_glyph.take();
        if self.intermediate != 0 {
            // CTerm font selection: `CSI slot ; font SP D`.
            // A font BadTerm hasn't got is refused, and the font stays.
            if self.intermediate == b' ' && b == b'D' && self.private == 0 {
                let slot = self.params.first().copied().unwrap_or(0) as usize;
                let font = self.params.get(1).copied().unwrap_or(0);
                if slot < 4 {
                    let have = font <= LAST_BUILT_IN_FONT
                        || u8::try_from(font).is_ok_and(|f| self.screen.look.loaded_font(f).is_some());
                    if have && self.screen.look.fonts[slot] != font as u8 {
                        self.screen.keep_fonts();
                        self.screen.look.fonts[slot] = font as u8;
                    }
                    self.font_result = if have { 0 } else { 1 };
                }
                return;
            }
            // SL, SR: the region's rows sideways; TSR: a tab stop removed.
            if self.intermediate == b' ' && self.private == 0 && matches!(b, b'@' | b'A' | b'd') {
                let n = self.p(0, 1) as usize;
                match b {
                    b'd' => self.screen.remove_tab_stop(n - 1),
                    _ => self.screen.scroll_sideways(n, b == b'@'),
                }
                return;
            }
            // DECSCS (`CSI Ps1 ; Ps2 * r`): the speed to show what follows
            // at. CTerm takes it with Ps1 empty, 0 or 1, and a Ps2 it knows.
            if self.intermediate == b'*' && b == b'r' && self.private == 0 {
                if self.params.first().copied().unwrap_or(0) < 2
                    && let Some(&speed) = DECSCS_SPEEDS.get(self.params.get(1).copied().unwrap_or(0) as usize)
                {
                    self.speed = speed;
                }
                return;
            }
            // DECTABSR (`CSI 2 $ w`): where the tab stops are.
            if self.intermediate == b'$' && b == b'w' && self.private == 0 && self.params.first() == Some(&2) {
                let stops: Vec<String> = self.screen.tab_stop_columns().iter().map(|x| x.to_string()).collect();
                let reply = format!("\x1bP2$u{}\x1b\\", stops.join("/"));
                return self.replies.extend_from_slice(reply.as_bytes());
            }
            // CTerm's own modes, asked after (`CSI = Ps $ p`).
            if self.intermediate == b'$' && b == b'p' && self.private == b'=' {
                let mode = self.params.first().copied().unwrap_or(0);
                let state = match mode {
                    4 => 2 - u8::from(self.screen.wrap == Wrap::Vt),
                    5 => 2 + u8::from(self.screen.wrap_forced),
                    _ => self.keys.state(mode),
                };
                let reply = format!("\x1b[={mode};{state}$y");
                return self.replies.extend_from_slice(reply.as_bytes());
            }
            // The DEC ones (`CSI ? Ps $ p`): set, reset, or not known here.
            if self.intermediate == b'$' && b == b'p' && self.private == b'?' {
                let mode = self.params.first().copied().unwrap_or(0);
                // (DECBKM is known, but not among the modes `CSI = 2 n`
                // reports, as in CTerm.)
                let known = self.dec_modes().into_iter().find(|m| m.0 == mode).map(|m| m.1).or(self.mouse.state(mode));
                let known = known.or((mode == 67).then_some(self.backarrow_bs));
                let state = known.map_or(0, |on| if on { 1 } else { 2 });
                return self.replies.extend_from_slice(format!("\x1b[?{mode};{state}$y").as_bytes());
            }
            log::debug!("unhandled CSI with intermediate {:?} {:?}", self.intermediate as char, b as char);
            return;
        }
        match self.private {
            0 => {}
            // CTSMS and CTRMS (`CSI ? Ps s`, `CSI ? Ps u`): DEC modes saved and
            // put back. `CSI ? u` alone is kitty's question, until a `CSI ? s`.
            b'?' if b == b's' => return self.save_modes(),
            b'?' if b == b'u' && (!self.params.is_empty() || self.saved_modes.is_some()) => {
                return self.restore_modes();
            }
            // The kitty keyboard protocol.
            which if b == b'u' => {
                let reply = self.keys.kitty_request(which, &self.params);
                return self.replies.extend_from_slice(&reply);
            }
            b'?' if b == b'S' => return self.graphics_attributes(),
            b'?' => return self.dec_mode(b),
            b'=' if b == b'n' => return self.cterm_report(),
            // CTerm's own modes: the key reports.
            b'=' if b == b'h' || b == b'l' => {
                for &mode in &self.params {
                    // The last column flag: on, off, and on for good.
                    if mode == 4 || mode == 5 {
                        if mode == 5 && b == b'h' {
                            self.screen.wrap_forced = true;
                        }
                        if mode == 4 || b == b'h' {
                            self.screen.set_last_column_flag(b == b'h');
                        }
                        continue;
                    }
                    match self.keys.set(mode, b == b'h') {
                        Some(report) => self.replies.extend_from_slice(&report),
                        None => log::debug!("unhandled CTerm mode {mode} {:?}", b as char),
                    }
                }
                return;
            }
            // CTSAM: which sequences start music.
            b'=' if b == b'M' => {
                self.music_asked = Some(self.params.first().copied().unwrap_or(0).min(2));
                return;
            }
            // CTerm's older way to load a font: the font's bytes follow.
            b'=' if b == b'{' => {
                let slot = self.params.first().copied().unwrap_or(255).min(255) as u8;
                let len = match self.params.get(1).copied().unwrap_or(0) {
                    1 => 3584,
                    2 => 2048,
                    _ => 4096,
                };
                self.dcs.clear();
                self.state = State::FontBlock(slot, len);
                return;
            }
            // CTerm Device Attributes: what this CTerm-like terminal can do.
            b'<' if b == b'c' && self.params.first().is_none_or(|&v| v == 0) => {
                let keys = if self.keys.available { ";8" } else { "" };
                return self.replies.extend_from_slice(format!("\x1b[<0;1;2;3;4;5;6;7{keys}c").as_bytes());
            }
            // XTVERSION (xterm's name-and-version report): who this terminal is. BadTerm answers Device
            // Attributes exactly as CTerm does, so this is how a BBS tells BadTerm from SyncTERM.
            b'>' if b == b'q' && self.params.first().is_none_or(|&v| v == 0) => {
                return self.replies.extend_from_slice(XTVERSION.as_bytes());
            }
            _ => {
                log::debug!("unhandled private CSI {:?}{:?} {:?}", self.private as char, b as char, self.params);
                return;
            }
        }
        let no_params = self.params.is_empty();
        if b == b'|' || no_params && (b == b'N' && self.music_level() >= 1 || b == b'M' && self.music_level() >= 2) {
            self.state = State::Music;
            self.music_bare = b != b'N';
            self.osc.clear();
            return;
        }
        let n = self.p(0, 1) as usize;
        let s = &mut self.screen;
        match b {
            b'@' => s.insert_chars(n),
            b'A' => s.move_by(0, -(n as isize)),
            b'B' | b'e' => s.move_by(0, n as isize),
            b'C' | b'a' => s.move_by(n as isize, 0),
            b'D' => s.move_by(-(n as isize), 0),
            b'E' => {
                s.move_by(0, n as isize);
                s.carriage_return();
            }
            b'F' => {
                s.move_by(0, -(n as isize));
                s.carriage_return();
            }
            b'G' | b'`' => {
                let y = s.cursor().1;
                s.move_to(n - 1, y);
            }
            b'd' => {
                let x = s.cursor().0;
                s.go_to(x, n - 1);
            }
            b'H' | b'f' => {
                let (row, col) = (self.p(0, 1) as usize, self.p(1, 1) as usize);
                self.screen.go_to(col - 1, row - 1);
            }
            b'J' => s.erase_display(self.params.first().copied().unwrap_or(0)),
            b'K' => s.erase_line(self.params.first().copied().unwrap_or(0)),
            b'L' => s.insert_lines(n),
            b'M' => s.delete_lines(n),
            b'P' => s.delete_chars(n),
            b'S' => s.scroll_up(n),
            b'T' => s.scroll_down(n),
            b'X' => s.erase_chars(n),
            b'Z' => s.back_tab(n),
            // CHT: on `n` tab stops, line after line.
            b'I' => {
                for _ in 0..n.min(s.cols() * s.rows()) {
                    s.tab();
                }
            }
            // HPB, VPB: back along the row, up the screen.
            b'j' => s.move_by(-(n as isize), 0),
            b'k' => s.move_by(0, -(n as isize)),
            // TBC: the stop at the cursor (0), or all (3).
            b'g' => match self.params.first().copied().unwrap_or(0) {
                0 => s.clear_tab_stops(false),
                3 | 5 => s.clear_tab_stops(true),
                _ => {}
            },
            // REP: the glyph just shown, n more times (no more than fill the
            // screen). Curses programs use it for lines and runs when told
            // the terminal is "ansi", BadTerm's own name.
            b'b' => {
                if let Some((glyph, wide)) = last_glyph {
                    for _ in 0..n.min(s.cols() * s.rows()) {
                        s.put(glyph);
                        if wide {
                            s.put(b' ');
                        }
                    }
                }
            }
            // Device Attributes: CTerm, SyncTERM's emulation, which BBSes
            // look for before sending its pictures and sounds; what it can
            // do is asked next (`CSI < c`), and answered truthfully.
            b'c' if self.params.first().is_none_or(|&v| v == 0) => self.replies.extend_from_slice(CTERM_DA),
            b'm' => self.sgr(),
            b'n' => match self.params.first().copied().unwrap_or(0) {
                5 => self.replies.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let (x, y) = self.screen.reported_cursor();
                    self.replies.extend_from_slice(format!("\x1b[{};{}R", y + 1, x + 1).as_bytes());
                }
                // CTerm's: the screen's size, as the bottom right corner's
                // position (ENiGMA asks when the size wasn't negotiated).
                255 => {
                    let (cols, rows) = (self.screen.cols(), self.screen.rows());
                    self.replies.extend_from_slice(format!("\x1b[{rows};{cols}R").as_bytes());
                }
                _ => {}
            },
            // A region that isn't top above bottom is ignored, as CTerm and
            // the VT100 do; a bottom past the screen is the screen's.
            // DECSTBM: a region reaching past the screen is ignored, the
            // cursor staying put, as in CTerm.
            b'r' => {
                let rows = self.screen.rows() as u32;
                let (top, bottom) = (self.p(0, 1), self.p(1, rows));
                if top < bottom && bottom <= rows {
                    self.screen.set_scroll_region(top as usize - 1, bottom as usize - 1);
                }
            }
            b's' => s.save_cursor(),
            b'u' => s.restore_cursor(),
            // CTerm/PabloDraw 24-bit color: CSI 0;r;g;b t (bg) / CSI 1;r;g;b t (fg).
            b't' if self.params.len() == 4 => {
                let c = Color::Rgb(rgb(self.params[1] as u8, self.params[2] as u8, self.params[3] as u8));
                match self.params[0] {
                    0 => self.screen.pen.bg = c,
                    1 => self.screen.pen.fg = c,
                    _ => {}
                }
            }
            b'h' | b'l' => {}
            _ => log::debug!("unhandled CSI {:?} {:?}", b as char, self.params),
        }
    }

    /// The DEC private modes kept here, and which are set (the mouse's, and
    /// they alone, are in [`crate::mouse`]).
    fn dec_modes(&self) -> [(u32, bool); 10] {
        let (s, l) = (&self.screen, &self.screen.look);
        [
            (6, s.origin),
            (7, s.autowrap),
            (25, s.cursor_visible),
            (31, l.bright_font),
            (32, l.bright_plain),
            (33, s.ice_colors),
            (34, l.blink_font),
            (35, l.blink_steady),
            (80, self.sixel_display_mode),
            (2004, self.bracketed_paste),
        ]
    }

    /// CTerm's state reports (`CSI = Ps n`).
    fn cterm_report(&mut self) {
        let reply = match self.params.first().copied().unwrap_or(1) {
            // Fonts: the first loadable slot, the last selection's result
            // (Synchronet's font library gives up on anything but 0), and
            // the four slots' fonts.
            1 => {
                let f = self.screen.look.fonts;
                let result = self.font_result;
                format!("\x1b[=1;{FIRST_LOADABLE_FONT};{result};{};{};{};{}n", f[0], f[1], f[2], f[3])
            }
            // The DEC modes that are set.
            2 => {
                let mut modes: Vec<String> = self.dec_modes().iter().filter(|m| m.1).map(|m| m.0.to_string()).collect();
                modes.extend(self.mouse.set_modes().iter().map(|m| m.to_string()));
                format!("\x1b[=2;{}n", modes.join(";"))
            }
            // A cell's height and width in pixels.
            3 => {
                let (w, h) = self.screen.cell_px();
                format!("\x1b[=3;{h};{w}n")
            }
            // The last column flag, whether it is forced; OSC 8 links.
            4 => format!("\x1b[=4;{}n", u8::from(self.screen.wrap == Wrap::Vt)),
            5 => format!("\x1b[=5;{}n", u8::from(self.screen.wrap_forced)),
            6 => "\x1b[=6;1n".to_string(),
            // Audio: the channels playing.
            7 => {
                let channel = self.params.get(1).map(|&c| c as usize);
                return self.syncterm.report(channel, &mut self.replies);
            }
            _ => return,
        };
        self.replies.extend_from_slice(reply.as_bytes());
    }

    /// XTSMGRAPHICS (`CSI ? Pi ; Pa S`): the number of sixel color
    /// registers (1) and the graphics size (2), read only.
    fn graphics_attributes(&mut self) {
        let reply = match (self.params.first().copied(), self.params.get(1).copied()) {
            (Some(1), Some(1 | 4)) => "\x1b[?1;0;256S".to_string(),
            (Some(2), Some(1 | 4)) => {
                let (w, h) = self.screen.size_px();
                format!("\x1b[?2;0;{w};{h}S")
            }
            (Some(i @ 1..=3), _) => format!("\x1b[?{i};3;0S"),
            (Some(i), _) => format!("\x1b[?{i};1;0S"),
            (None, _) => return,
        };
        self.replies.extend_from_slice(reply.as_bytes());
    }

    /// The DEC modes CTSMS saves, and whether each is set.
    fn dec_mode_on(&self, mode: u32) -> Option<bool> {
        let (s, l) = (&self.screen, &self.screen.look);
        Some(match mode {
            6 => s.origin,
            7 => s.autowrap,
            25 => s.cursor_visible,
            31 => l.bright_font,
            32 => l.bright_plain,
            33 => s.ice_colors,
            34 => l.blink_font,
            35 => l.blink_steady,
            67 => self.backarrow_bs,
            80 => self.sixel_display_mode,
            2004 => self.bracketed_paste,
            9 | 1000 | 1002 | 1003 | 1006 | 1016 => self.mouse.set_modes().contains(&mode),
            _ => return None,
        })
    }

    /// CTSMS: the modes asked for (all of them, if none is) are kept.
    fn save_modes(&mut self) {
        const ALL: [u32; 17] = [6, 7, 25, 31, 32, 33, 34, 35, 67, 80, 2004, 9, 1000, 1002, 1003, 1006, 1016];
        let modes = if self.params.is_empty() { ALL.to_vec() } else { self.params.clone() };
        let mut saved = self.saved_modes.take().unwrap_or_default();
        for mode in modes {
            if let Some(on) = self.dec_mode_on(mode) {
                saved.retain(|m| m.0 != mode);
                saved.push((mode, on));
            }
        }
        self.saved_modes = Some(saved);
    }

    /// CTRMS: the modes asked for (all that were kept, if none is) as they
    /// were.
    fn restore_modes(&mut self) {
        let saved = self.saved_modes.clone().unwrap_or_default();
        for (mode, on) in saved {
            if self.params.is_empty() || self.params.contains(&mode) {
                if mode == 6 {
                    self.screen.origin = on;
                } else {
                    self.set_dec_mode(mode, on);
                }
            }
        }
    }

    fn dec_mode(&mut self, b: u8) {
        let on = match b {
            b'h' => true,
            b'l' => false,
            _ => return,
        };
        for i in 0..self.params.len() {
            let mode = self.params[i];
            self.set_dec_mode(mode, on);
        }
    }

    fn set_dec_mode(&mut self, mode: u32, on: bool) {
        if self.mouse.set(mode, on) {
            return;
        }
        match mode {
            7 => self.screen.autowrap = on,
            6 => {
                self.screen.origin = on;
                self.screen.go_to(0, 0);
            }
            80 => self.sixel_display_mode = on,
            1070 => self.sixel_private_registers = on,
            2004 => self.bracketed_paste = on,
            25 => self.screen.cursor_visible = on,
            67 => self.backarrow_bs = on,
            // CTerm: blink attribute selects bright background (iCE colors).
            // CTerm: bright and blink select fonts, and need not
            // brighten or blink.
            // Text already written keeps its font.
            31 | 34 => {
                let l = &self.screen.look;
                if on != if mode == 31 { l.bright_font } else { l.blink_font } {
                    self.screen.keep_fonts();
                    let l = &mut self.screen.look;
                    if mode == 31 { l.bright_font = on } else { l.blink_font = on }
                }
            }
            32 => self.screen.look.bright_plain = on,
            33 => self.screen.ice_colors = on,
            35 => self.screen.look.blink_steady = on,
            _ => log::debug!("unhandled DEC mode {mode} {on}"),
        }
    }

    fn sgr(&mut self) {
        if self.params.is_empty() {
            self.params.push(0);
        }
        // An underline is drawn for a Unix host (UTF-8), where it means
        // something; a BBS's screen has none, as a VGA in color had none,
        // so CTerm and ansilove ignore SGR 4 (cterm.c apply_sgr).
        let underline = self.encoding == Encoding::Utf8;
        let pen = &mut self.screen.pen;
        let mut i = 0;
        while i < self.params.len() {
            let p = self.params[i];
            // The colon forms: `38:5:n`, `38:2:r:g:b`, `38:2::r:g:b`
            // (with a color space), `4:3` (an underline style), `58:...`
            // (the underline's color, not drawn).
            if self.sub_params & 2 << i != 0 {
                let end =
                    (i + 1..self.params.len()).find(|&j| self.sub_params & 1 << j == 0).unwrap_or(self.params.len());
                let subs = &self.params[i + 1..end];
                let color = match subs {
                    [5, n, ..] => Some(Color::Xterm(*n as u8)),
                    [2, .., r, g, b] if subs.len() >= 4 => Some(Color::Rgb(rgb(*r as u8, *g as u8, *b as u8))),
                    _ => None,
                };
                match (p, color) {
                    (38, Some(c)) => pen.fg = c,
                    (48, Some(c)) => pen.bg = c,
                    (4, _) if subs.first() == Some(&0) => pen.flags &= !flags::UNDERLINE,
                    (4, _) if underline => pen.flags |= flags::UNDERLINE,
                    _ => {}
                }
                i = end;
                continue;
            }
            match p {
                // (A link goes on until the BBS ends it.)
                0 => *pen = Cell { ch: b' ', link: pen.link, ..Cell::default() },
                1 => pen.flags = (pen.flags | flags::BOLD) & !flags::FAINT,
                2 => pen.flags = (pen.flags | flags::FAINT) & !flags::BOLD,
                4 if underline => pen.flags |= flags::UNDERLINE,
                5 | 6 => pen.flags |= flags::BLINK,
                7 => pen.flags |= flags::REVERSE,
                8 => pen.flags |= flags::CONCEAL,
                21 | 22 => pen.flags &= !(flags::BOLD | flags::FAINT),
                24 => pen.flags &= !flags::UNDERLINE,
                25 => pen.flags &= !flags::BLINK,
                27 => pen.flags &= !flags::REVERSE,
                28 => pen.flags &= !flags::CONCEAL,
                30..=37 => pen.fg = Color::Pc(ANSI_TO_VGA[(p - 30) as usize]),
                39 => pen.fg = DEFAULT_FG,
                40..=47 => pen.bg = Color::Pc(ANSI_TO_VGA[(p - 40) as usize]),
                49 => pen.bg = DEFAULT_BG,
                90..=97 => pen.fg = Color::Pc(ANSI_TO_VGA[(p - 90) as usize] + 8),
                100..=107 => pen.bg = Color::Pc(ANSI_TO_VGA[(p - 100) as usize] + 8),
                // The underline's color: its arguments are not colors of ours.
                58 => {
                    i += match self.params.get(i + 1) {
                        Some(5) => 2,
                        Some(2) => 4,
                        _ => 0,
                    };
                }
                59 => {}
                38 | 48 => {
                    let color = match self.params.get(i + 1) {
                        Some(5) => {
                            let c = self.params.get(i + 2).map(|&v| Color::Xterm(v as u8));
                            i += 2;
                            c
                        }
                        Some(2) => {
                            let c = (i + 4 < self.params.len()).then(|| {
                                let v = &self.params[i + 2..i + 5];
                                Color::Rgb(rgb(v[0] as u8, v[1] as u8, v[2] as u8))
                            });
                            i += 4;
                            c
                        }
                        _ => None,
                    };
                    if let Some(c) = color {
                        if p == 38 { pen.fg = c } else { pen.bg = c }
                    }
                }
                _ => log::debug!("unhandled SGR {p}"),
            }
            i += 1;
        }
    }
}

/// The pen as SGR parameters, for DECRQSS: what a BBS set is what it
/// reads back (Synchronet sets `38;2;1;2;3` and looks for it, to learn
/// that 24-bit color works).
fn sgr_state(pen: &Cell) -> String {
    let mut p = vec!["0".to_string()];
    for (bit, code) in [
        (flags::BOLD, "1"),
        (flags::FAINT, "2"),
        (flags::UNDERLINE, "4"),
        (flags::BLINK, "5"),
        (flags::REVERSE, "7"),
        (flags::CONCEAL, "8"),
    ] {
        if pen.flags & bit != 0 {
            p.push(code.into());
        }
    }
    let ansi = |i: u8| ANSI_TO_VGA[i as usize & 7];
    for (color, base, default) in [(pen.fg, 30, DEFAULT_FG), (pen.bg, 40, DEFAULT_BG)] {
        p.push(match color {
            c if c == default => continue,
            Color::Pc(i) | Color::Ui(i) if i >= 8 => format!("{}", base + 60 + ansi(i)),
            Color::Pc(i) | Color::Ui(i) => format!("{}", base + ansi(i)),
            Color::Xterm(i) => format!("{};5;{i}", base + 8),
            Color::Rgb(c) => format!("{};2;{};{};{}", base + 8, c >> 16, (c >> 8) & 0xFF, c & 0xFF),
        });
    }
    p.join(";")
}

/// What a DCS, APC, OSC, PM or SOS string may hold, as CTerm reads one: text,
/// BS to CR, and NUL (filler).
fn in_string(b: u8) -> bool {
    matches!(b, 0x00 | 0x08..=0x0D | 0x20..=0x7E)
}

/// An X11-style color: `rgb:R/G/B` with 1-4 hex digits per channel, or
/// `#RRGGBB`.
fn parse_color(spec: &str) -> Option<crate::palette::Rgb> {
    let spec = spec.trim();
    if let Some(hex) = spec.strip_prefix('#') {
        return (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten();
    }
    let mut channels = spec.strip_prefix("rgb:")?.split('/').map(|c| {
        let v = u32::from_str_radix(c, 16).ok().filter(|_| (1..=4).contains(&c.len()))?;
        // Scale to 8 bits: "f" and "ffff" are both full.
        Some((v * 255 / ((1 << (4 * c.len())) - 1)) as u8)
    });
    let (r, g, b) = (channels.next()??, channels.next()??, channels.next()??);
    channels.next().is_none().then(|| rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term() -> Terminal {
        Terminal::new(80, 25, 100)
    }

    /// What the cache was asked is all done.
    fn settle(t: &mut Terminal) {
        t.syncterm.settle(&mut t.screen, &mut t.replies);
        t.poll(std::time::Instant::now());
    }

    fn line(t: &Terminal, y: usize) -> String {
        Screen::row_text(t.screen.row(y))
    }

    #[test]
    fn cursor_position_and_text() {
        let mut t = term();
        t.feed(b"\x1b[3;5HHi");
        assert_eq!(line(&t, 2), "    Hi");
        assert_eq!(t.screen.cursor(), (6, 2));
    }

    #[test]
    fn sgr_colors() {
        let mut t = term();
        t.feed(b"\x1b[1;31;44mX");
        let c = t.screen.row(0)[0];
        assert_eq!(c.fg, Color::Pc(4));
        assert_eq!(c.bg, Color::Pc(1));
        assert!(c.flags & flags::BOLD != 0);
        t.feed(b"\x1b[0;38;2;10;20;30mY");
        assert_eq!(t.screen.row(0)[1].fg, Color::Rgb(0x0A141E));
        t.feed(b"\x1b[38;5;196mZ");
        assert_eq!(t.screen.row(0)[2].fg, Color::Xterm(196));
    }

    #[test]
    fn cursor_position_report() {
        let mut t = term();
        t.feed(b"\x1b[10;20H\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[10;20R");
    }

    /// DECSCS sets the speed text is shown at, as SyncTERM takes it
    /// (cterm_handle_decscs), and DECRQSS tells it (cterm_test.c,
    /// test_ansi_decrqss_starr): Synchronet's `@BPS:2400@` sends `CSI ; 4 * r`.
    #[test]
    fn the_board_sets_the_speed() {
        let mut t = term();
        let ask = |t: &mut Terminal, q: &[u8]| {
            t.feed(q);
            String::from_utf8(t.take_replies()).unwrap()
        };
        assert_eq!(ask(&mut t, b"\x1bP$q*r\x1b\\"), "\x1bP1$r;0*r\x1b\\");
        for (seq, speed) in [
            (&b"\x1b[;4*r"[..], 2400),
            (b"\x1b[0;11*r", 115200),
            (b"\x1b[1;1*r", 300),
            // Ps1 past 1, or a Ps2 it has no speed for: ignored.
            (b"\x1b[2;6*r", 300),
            (b"\x1b[;12*r", 300),
            (b"\x1b[;0*r", 0),
            (b"\x1b[;6*r", 9600),
            (b"\x1b[*r", 0),
        ] {
            t.feed(seq);
            assert_eq!(t.speed, speed, "{seq:?}");
        }
        assert_eq!(ask(&mut t, b"\x1b[;4*r\x1bP$q*r\x1b\\"), "\x1bP1$r;4*r\x1b\\");
        // A baud rate DECSCS has no number for is told as none.
        t.speed = 14400;
        assert_eq!(ask(&mut t, b"\x1bP$q*r\x1b\\"), "\x1bP1$r;0*r\x1b\\");
        // Nothing of it is drawn.
        assert_eq!(Screen::row_text(t.screen.row(0)), "");
    }

    /// What Synchronet and ENiGMA ask at connect, and editors after.
    #[test]
    fn questions_the_boards_ask() {
        let mut t = term();
        let ask = |t: &mut Terminal, q: &[u8]| {
            t.feed(q);
            String::from_utf8(t.take_replies()).unwrap()
        };
        // ENiGMA's size question, when telnet gave none.
        assert_eq!(ask(&mut t, b"\x1b[999;999H\x1b[255n"), "\x1b[25;80R");
        // Synchronet's color depth: what it set comes back.
        assert_eq!(ask(&mut t, b"\x1b[38;2;1;2;3m\x1bP$qm\x1b\\"), "\x1bP1$r0;38;2;1;2;3m\x1b\\");
        assert_eq!(ask(&mut t, b"\x1b[0;1;34;47m\x1bP$qm\x1b\\"), "\x1bP1$r0;1;34;47m\x1b\\");
        assert_eq!(ask(&mut t, b"\x1b[3;20r\x1bP$qr\x1b\\\x1bP$qz\x1b\\"), "\x1bP1$r3;20r\x1b\\\x1bP0$r\x1b\\");
        // Its logon script's version question gets an answer, not a wait.
        let ver = format!("\x1b_SyncTERM:VER;BadTerm {}\x1b\\", env!("CARGO_PKG_VERSION"));
        assert_eq!(ask(&mut t, b"\x1b_SyncTERM:VER\x1b\\"), ver);
        assert_eq!(
            ask(&mut t, b"\x1b]10;?\x07\x1b]11;?\x1b\\"),
            "\x1b]10;rgb:aa/aa/aa\x1b\\\x1b]11;rgb:00/00/00\x1b\\"
        );
    }

    /// An underline on a Unix host; none on a BBS, as in SyncTERM.
    #[test]
    fn underline_only_for_a_unix_host() {
        for (encoding, drawn) in [(Encoding::Cp437, false), (Encoding::Avatar, false), (Encoding::Utf8, true)] {
            let mut t = term();
            t.encoding = encoding;
            t.feed(b"\x1b[4mA\x1b[4:3mB\x1b[24mC");
            let row = t.screen.row(0);
            let lines: Vec<bool> = row[..3].iter().map(|c| c.flags & flags::UNDERLINE != 0).collect();
            assert_eq!(lines, [drawn, drawn, false], "{encoding:?}");
        }
    }

    /// One color, every way it is spelled; and what is not a color of ours.
    #[test]
    fn sgr_in_its_colon_forms() {
        for spelling in ["38;2;10;20;30", "38:2:10:20:30", "38:2::10:20:30", "38:2:0:10:20:30"] {
            let mut t = term();
            t.feed(format!("\x1b[{spelling}mX").as_bytes());
            assert_eq!(t.screen.row(0)[0].fg, Color::Rgb(0x0A141E), "{spelling}");
        }
        let mut t = term();
        t.encoding = Encoding::Utf8;
        t.feed(b"\x1b[38:5:196;1mX\x1b[0;58;5;5;4:3mY\x1b[4:0mZ\x1b[58:2::1:2:3mW");
        let row = t.screen.row(0);
        assert_eq!((row[0].fg, row[0].flags), (Color::Xterm(196), flags::BOLD));
        assert_eq!(row[1].flags, flags::UNDERLINE, "no blink from an underline's color");
        assert_eq!((row[2].flags, row[3].flags, row[3].fg), (0, 0, DEFAULT_FG));
    }

    /// Small things CTerm does and BadTerm now does too.
    #[test]
    fn as_cterm_does_it() {
        // ED 3 leaves the screen (and the scrollback) alone.
        let mut t = term();
        t.feed(b"keep me\x1b[3J");
        assert_eq!(line(&t, 0), "keep me");
        // Insert and delete line keep the column.
        t.feed(b"\x1b[3;10H\x1b[L\x1b[6n\x1b[M\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[3;10R\x1b[3;10R");
        // An erased bar in bright reverse video is as bright as its text.
        t.feed(b"\x1b[5;1H\x1b[0;1;37;7mAB\x1b[K\x1b[0m");
        let look = t.screen.look.clone();
        let bg = |x: usize| t.screen.row(4)[x].resolve_with(false, &look).1;
        assert_eq!(bg(0), bg(5));
        // CSI u and ESC 8 bring back the place, not the colors (CTerm).
        t.feed(b"\x1b[6;1H\x1b[s\x1b[31mA\x1b[u\x1b[1CB\x1b7\x1b[32m\x1b8C");
        let row = t.screen.row(5);
        assert_eq!((row[1].ch, row[1].fg, row[2].fg), (b'B', Color::Pc(4), Color::Pc(2)));
        // A control after ESC is done, and the ESC dropped.
        t.feed(b"\x1b[8;1Habc\x1b\r\ndef");
        assert_eq!(line(&t, 8), "def");
        t.feed(b"\x1b$(Bok");
        assert_eq!(line(&t, 8), "defok");
        // A whole palette in one OSC 4.
        let all: String = (0..256).map(|i| format!(";{i};rgb:ffff/0000/{i:04x}")).collect();
        t.feed(format!("\x1b]4{all}\x1b\\").as_bytes());
        assert_eq!(t.screen.look.palette[255], 0xFF0000);
        assert_eq!(t.screen.look.palette[254], 0xFF0000);
        // A reset takes sixel display mode back.
        t.feed(b"\x1b[?80h\x1bc");
        assert!(!t.sixel_display_mode);
    }

    /// CTSMS and CTRMS, which Synchronet's font test uses; kitty's question
    /// is the same bytes, and is still answered until a mode is saved.
    #[test]
    fn modes_saved_and_put_back() {
        let mut t = term();
        t.keys.available = true;
        t.feed(b"\x1b[?33h\x1b[?s\x1b[?33l\x1b[?u");
        assert!(t.screen.ice_colors);
        assert!(t.take_replies().is_empty(), "not typed at the BBS");
        t.feed(b"\x1b[?7l\x1b[?7s\x1b[?7h\x1b[?33l\x1b[?7u");
        assert!(!t.screen.autowrap && !t.screen.ice_colors);
        t.feed(b"\x1bc\x1b[?u");
        assert_eq!(t.take_replies(), b"\x1b[?0u");
    }

    /// Tab stops set, cleared and reported; and the other moves CTerm 1.332
    /// promises: CHT, HPB, VPB, and the region sideways.
    #[test]
    fn tab_stops_and_more_moves() {
        let mut t = Terminal::new(40, 5, 0);
        t.feed(b"\tA\x1b[2I B");
        assert_eq!(line(&t, 0), format!("{}A{}B", " ".repeat(8), " ".repeat(16)));
        t.feed(b"\x1b[2$w");
        assert_eq!(t.take_replies(), b"\x1bP2$u9/17/25/33\x1b\\");
        // Clear them all, set two of our own.
        t.feed(b"\x1b[3g\x1b[2;4H\x1bH\x1b[2;30H\x1bH\x1b[2;1H\tX\tY\tZ");
        // With no stop left, the tab goes on to the next line, as in CTerm.
        assert_eq!((line(&t, 1), line(&t, 2)), (format!("   X{}Y", " ".repeat(25)), "Z".to_string()));
        t.feed(b"\x1b[4 d\x1b[2$w\x1b[2;30H\x1b[g\x1b[2$w");
        assert_eq!(t.take_replies(), b"\x1bP2$u30\x1b\\\x1bP2$u\x1b\\");
        // Back along the row and up; back tab.
        t.feed(b"\x1b[3;10H\x1b[3j\x1b[2k\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[1;7R");
        // The rows of the region move sideways.
        t.feed(b"\x1bc\x1b[4;1Habcdef\x1b[2 @");
        assert_eq!(line(&t, 3), "cdef");
        t.feed(b"\x1b[3 A");
        assert_eq!(line(&t, 3), "   cdef");
        // A reset puts the stops back every 8.
        t.feed(b"\x1b[3g\x1bc\t*");
        assert_eq!(t.screen.row(0)[8].ch, b'*');
    }

    /// 28 rows are cells of 14 lines (the VGA's 8x14 font), 50 of 8.
    #[test]
    fn cells_as_the_mode_draws_them() {
        let mut t = Terminal::new(80, 28, 0);
        t.feed(b"\x1b[=3n\x1b[?2;1S");
        assert_eq!(t.take_replies(), b"\x1b[=3;14;8n\x1b[?2;0;640;392S");
        let mut t = Terminal::new(132, 52, 0);
        t.feed(b"\x1b[=3n");
        assert_eq!(t.take_replies(), b"\x1b[=3;16;8n");
        let mut t = Terminal::new(80, 50, 0);
        t.feed(b"\x1b[=3n");
        assert_eq!(t.take_replies(), b"\x1b[=3;8;8n");
    }

    #[test]
    fn device_attributes() {
        let mut t = term();
        t.feed(b"\x1b[c\x1b[0c");
        assert_eq!(t.take_replies(), [CTERM_DA, CTERM_DA].concat());
        // Secondary DA (`CSI > c`) and `CSI 1 c` are not answered.
        t.feed(b"\x1b[>c\x1b[1c");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn xtversion() {
        let mut t = term();
        t.feed(b"\x1b[>q\x1b[>0q");
        let one = format!("\x1bP>|BadTerm {}\x1b\\", env!("CARGO_PKG_VERSION"));
        assert_eq!(t.take_replies(), [one.as_bytes(), one.as_bytes()].concat());
        assert_eq!(XTVERSION, one);
        // Only that question: `CSI > 1 q` is not it.
        t.feed(b"\x1b[>1q");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn the_vortex_asks_name_then_ice() {
        // The Vortex BBS asks a CTerm caller its name, turns iCE on and asks which modes are set, in one write
        // (its lib/icenego.js), and reads the name first: the name must come back before the mode report.
        let mut t = term();
        t.feed(b"\x1b[>q\x1b[?33h\x1b[=2n");
        let name = format!("\x1bP>|BadTerm {}\x1b\\", env!("CARGO_PKG_VERSION"));
        let replies = t.take_replies();
        assert!(replies.starts_with(name.as_bytes()), "{:?}", String::from_utf8_lossy(&replies));
        let modes = String::from_utf8_lossy(&replies[name.len()..]).into_owned();
        assert!(modes.starts_with("\x1b[=2;") && modes.ends_with('n'), "{modes:?}");
        assert!(modes[4..modes.len() - 1].split(';').any(|m| m == "33"), "iCE not reported: {modes:?}");
    }

    #[test]
    fn ice_mode_toggle() {
        let mut t = term();
        t.feed(b"\x1b[?33h");
        assert!(t.screen.ice_colors);
        t.feed(b"\x1b[?33l");
        assert!(!t.screen.ice_colors);
    }

    #[test]
    fn del_is_a_glyph_but_in_utf8() {
        let mut t = term();
        t.feed(b"A\x7fB");
        assert_eq!(line(&t, 0), "A\u{2302}B");
        t.encoding = Encoding::Utf8;
        t.feed(b"\r\nA\x7fB");
        assert_eq!(line(&t, 1), "AB");
    }

    #[test]
    fn cp437_glyphs_and_utf8() {
        let mut t = term();
        t.feed(&[0xDB, 0x03]);
        assert_eq!(t.screen.row(0)[0].ch, 0xDB);
        assert_eq!(t.screen.row(0)[1].ch, 0x03);
        t.encoding = Encoding::Utf8;
        t.feed("█é".as_bytes());
        assert_eq!(t.screen.row(0)[2].ch, 0xDB);
        assert_eq!(t.screen.row(0)[3].ch, 0x82);
    }

    /// A UTF-8 BBS's punctuation reads as text, and its rows are as long as
    /// the BBS counted them.
    #[test]
    fn utf8_text_from_the_board() {
        let mut t = term();
        t.encoding = Encoding::Utf8;
        t.feed("\u{201C}don\u{2019}t\u{201D} \u{2013} ok\u{200B}\u{FEFF}|".as_bytes());
        assert_eq!(line(&t, 0), "\"don't\" - ok|");
        t.feed("\r\n\u{4E2D}|\u{256D}\u{2501}".as_bytes());
        assert_eq!(t.screen.row(1)[2].ch, b'|');
        assert_eq!((t.screen.row(1)[3].ch, t.screen.row(1)[4].ch), (0xDA, 0xC4));
    }

    /// REP repeats the glyph just shown; anything in between forgets it.
    #[test]
    fn repeat_the_last_glyph() {
        let mut t = term();
        t.feed(b"=\x1b[9b|");
        assert_eq!(line(&t, 0), "==========|");
        t.feed(b"\r\n-\x1b[0m\x1b[5b.\x1b[b\x1b[b");
        assert_eq!(line(&t, 1), "-..");
        // Across two reads, in UTF-8, and huge counts end at once.
        t.encoding = Encoding::Utf8;
        t.feed("\r\n\u{2500}\x1b[".as_bytes());
        t.feed(b"3b");
        assert_eq!(line(&t, 2), "\u{2500}".repeat(4));
        t.feed(b"\r\nx\x1b[99999999b");
        assert!(t.screen.row(23).iter().all(|c| c.ch == b'x') && line(&t, 24) == "x");
    }

    #[test]
    fn osc_title_and_strings_ignored() {
        let mut t = term();
        t.feed(b"\x1b]0;My BBS\x07\x1bPjunk\x1b\\ok");
        assert_eq!(t.take_events(), vec![TermEvent::Title("My BBS".into())]);
        assert_eq!(line(&t, 0), "ok");
        t.feed("\x1b]2;Caf\u{e9}\x1b\\".as_bytes());
        assert_eq!(t.take_events(), vec![TermEvent::Title("Caf\u{e9}".into())]);
    }

    /// A DCS or APC string longer than it may be is dropped, not run cut
    /// short: a cached file stored short would be sent again every call.
    #[test]
    fn a_string_too_long_is_dropped() {
        let picture = |extra: usize| {
            let mut t = term();
            let mut seq = b"\x1bPq#1;2;100;0;0#1~".to_vec();
            seq.resize(2 + MAX_DCS + extra, b'$');
            seq.extend_from_slice(b"\x1b\\");
            t.feed(&seq);
            t.screen.row(0)[0].tile != 0
        };
        assert!(picture(0), "the longest there may be is shown");
        assert!(!picture(1), "one byte more is dropped");
        let dir = std::env::temp_dir().join(format!("badterm-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut t = term();
        t.syncterm.cache_dir = Some(dir.clone());
        // The name makes what is kept of it whole base64, as the old code stored it.
        let mut apc = b"\x1b_SyncTERM:C;S;cutoff.bin;".to_vec();
        apc.resize(2 + MAX_DCS + 1, b'A');
        apc.extend_from_slice(b"\x1b\\after");
        t.feed(&apc);
        settle(&mut t);
        let stored = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(stored, 0, "nothing is stored");
        assert_eq!(line(&t, 0), "after");
    }

    /// A string whose end never comes is dropped at the first byte no string
    /// may hold, and the screen goes on from there; CR, LF and text are
    /// still the string's, as in CTerm.
    #[test]
    fn a_string_that_never_ends_costs_little() {
        for start in [&b"\x1b_"[..], b"\x1bP", b"\x1b]", b"\x1b^", b"\x1bX"] {
            let mut t = term();
            t.feed(&[start, b"oops\r\nstill the string \x01\x1b[1;31mMain menu".as_slice()].concat());
            assert_eq!((t.screen.row(0)[0].ch, line(&t, 0).as_str()), (0x01, " Main menu"), "{start:?}");
            assert_eq!(t.screen.row(0)[1].fg, Color::Pc(4), "{start:?}");
            // A title may be UTF-8; the others end at a byte above 0x7E.
            if start != b"\x1b]" {
                let mut t = term();
                t.feed(&[start, b"oops\xc9\xcdMenu".as_slice()].concat());
                assert_eq!(line(&t, 0), "\u{2554}\u{2550}Menu", "{start:?}");
            }
        }
        // A picture with line ends in it still arrives whole.
        let mut t = term();
        t.feed(b"\x1bPq#1;2;100;0;0\r\n#1~\x1b\\");
        assert!(t.screen.row(0)[0].tile != 0 && line(&t, 0).is_empty());
    }

    /// On a call a full row wraps at once, as in SyncTERM, CTerm and
    /// ANSI.SYS: a row of 80 and CR LF leave an empty row, and a skip at the
    /// start of the next row (as art editors write one) lands there.
    #[test]
    fn ansi_art_line_of_exactly_80_columns() {
        let mut t = term();
        let mut data = vec![b'#'; 80];
        data.extend_from_slice(b"\r\nnext");
        t.feed(&data);
        assert_eq!((line(&t, 1).as_str(), line(&t, 2).as_str()), ("", "next"));
        let mut t = term();
        t.feed(&[b'#'; 80]);
        t.feed(b"\x1b[6n\x1b[5CX");
        assert_eq!(t.take_replies(), b"\x1b[2;1R");
        assert_eq!((t.screen.row(1)[5].ch, t.screen.row(0)[79].ch), (b'X', b'#'));
        // The last cell of the screen scrolls it.
        t.feed(b"\x1b[25;80HZ");
        assert_eq!((line(&t, 23).chars().last(), t.screen.cursor()), (Some('Z'), (0, 24)));
    }

    /// CTerm's last column flag: asked for, reported, taken back, forced.
    #[test]
    fn the_last_column_flag() {
        let mut t = term();
        t.feed(b"\x1b[=4n\x1b[=5n\x1b[=4$p\x1b[=5$p");
        assert_eq!(t.take_replies(), b"\x1b[=4;0n\x1b[=5;0n\x1b[=4;2$y\x1b[=5;2$y");
        t.feed(b"\x1b[=4h");
        t.feed(&[b'#'; 80]);
        t.feed(b"\x1b[6n\x1b[5CX\x1b[=4n\x1b[=4$p");
        assert_eq!(t.take_replies(), b"\x1b[1;80R\x1b[=4;1n\x1b[=4;1$y");
        assert_eq!(t.screen.row(0)[79].ch, b'X');
        // Off again, and a reset puts it back to the entry's.
        t.feed(b"\x1b[=4l");
        assert_eq!(t.screen.wrap, Wrap::Immediate);
        t.feed(b"\x1b[=4h\x1bc");
        assert_eq!(t.screen.wrap, Wrap::Immediate);
        // Forced: neither `= 4 l` nor a reset takes it away.
        t.feed(b"\x1b[=5h\x1b[=4l\x1bc\x1b[=4n\x1b[=5n\x1b[=5$p");
        assert_eq!(t.take_replies(), b"\x1b[=4;1n\x1b[=5;1n\x1b[=5;3$y");
        assert_eq!(t.screen.wrap, Wrap::Vt);
    }

    /// Moves stop at the scrolling region's edges; origin mode counts from
    /// its top; a wrong region is ignored.
    #[test]
    fn the_scrolling_region_holds_the_cursor() {
        let mut t = term();
        let at = |t: &mut Terminal, seq: &[u8]| {
            t.feed(seq);
            t.feed(b"\x1b[6n");
            String::from_utf8(t.take_replies()).unwrap()
        };
        assert_eq!(at(&mut t, b"\x1b[5;10r\x1b[7;3H\x1b[99B"), "\x1b[10;3R");
        assert_eq!(at(&mut t, b"\x1b[99A"), "\x1b[5;3R");
        // From outside it, a move goes in but not out the other side.
        assert_eq!(at(&mut t, b"\x1b[20;1H\x1b[99A"), "\x1b[5;1R");
        assert_eq!(at(&mut t, b"\x1b[2;1H\x1b[99B"), "\x1b[10;1R");
        assert_eq!(at(&mut t, b"\x1b[20;1H\x1b[99B"), "\x1b[25;1R");
        // Origin mode: from the region's top, and kept in it.
        assert_eq!(at(&mut t, b"\x1b[?6h\x1b[1;1HX"), "\x1b[1;2R");
        assert_eq!(t.screen.row(4)[0].ch, b'X');
        assert_eq!(at(&mut t, b"\x1b[99;1H"), "\x1b[6;1R");
        assert_eq!(at(&mut t, b"\x1b[?6l\x1b[1;1H"), "\x1b[1;1R");
        // A region that is not one stays as it was, and so does the cursor.
        assert_eq!(at(&mut t, b"\x1b[12;7H\x1b[5;5r"), "\x1b[12;7R");
        assert_eq!(t.screen.scroll_region(), (4, 9));
        t.feed(b"\x1b[r");
        assert_eq!(t.screen.scroll_region(), (0, 24));
    }

    /// Text that waits is not copied again each time some of it is let go: it
    /// may be megabytes, and wait for hundreds of pictures one after another.
    #[test]
    fn text_that_waits_stays_where_it_is() {
        let mut t = Terminal::new(80, 25, 0);
        let wait = "\x1b_SyncTERM:C;DrawJXLBlob;none\x1b\\";
        t.feed(format!("{wait}a{wait}b{wait}c{wait}d").as_bytes());
        t.feed(&[b'.'; 1000]);
        let at = t.held.as_ptr();
        for row in ["a", "ab", "abc"] {
            t.poll(t.next_poll().expect("held") + std::time::Duration::from_secs(1));
            while Screen::row_text(t.screen.row(0)) != row {
                std::thread::yield_now();
                t.poll(std::time::Instant::now());
            }
            assert_eq!(t.held.as_ptr(), at);
        }
        t.feed(b"more");
        while t.showing() {
            t.poll(std::time::Instant::now());
        }
        assert_eq!((t.held.len(), t.screen.cursor()), (0, ((4 + 1000 + 4) % 80, 1008 / 80)));
    }

    /// RIPscrip keeps the VT wrap, as SyncTERM forces it there.
    #[test]
    fn rip_holds_the_wrap() {
        let mut t = Terminal::new(80, 25, 0);
        t.encoding = Encoding::Rip;
        t.start_emulation();
        t.feed(&[b'#'; 80]);
        t.feed(b"\x1b[=4l\x1bc\x1b[=5n");
        assert_eq!(t.take_replies(), b"\x1b[=5;1n");
        assert_eq!(t.screen.wrap, Wrap::Vt);
    }

    /// A region set for a taller screen than the caller's is ignored, and
    /// the cursor stays where it was (CTerm); one that fits homes it.
    #[test]
    fn a_region_past_the_screen_is_ignored() {
        let mut t = term();
        t.feed(b"\x1b[3;20r\x1b[10;10H\x1b[1;49r\x1b[6n");
        assert_eq!((t.take_replies(), t.screen.scroll_region()), (b"\x1b[10;10R".to_vec(), (2, 19)));
        t.feed(b"\x1b[1;25r\x1b[6n");
        assert_eq!((t.take_replies(), t.screen.scroll_region()), (b"\x1b[1;1R".to_vec(), (0, 24)));
    }

    #[test]
    fn save_restore_cursor() {
        let mut t = term();
        t.feed(b"\x1b[5;5H\x1b[s\x1b[1;1H\x1b[uX");
        assert_eq!(t.screen.row(4)[4].ch, b'X');
        // ESC 7 and ESC 8 are the same, the colors set since staying (CTerm):
        // a clock drawn in yellow leaves the text after it in its color.
        t.feed(b"\x1b[31m\x1b[3;3H\x1b7\x1b[1;70H\x1b[32m12:34\x1b8Z");
        let z = t.screen.row(2)[2];
        assert_eq!((z.ch, z.fg), (b'Z', Color::Pc(2)));
    }

    #[test]
    fn ansi_music() {
        let mut t = term();
        // Muted, so the text doesn't wait for the tunes (see below).
        t.music_enabled = false;
        t.feed(b"Hi\x1b[NMLO2A\x0e there\x1b[|MLO2A8\x0e");
        assert_eq!(line(&t, 0), "Hi there");
        let a = Tone { hz: 440.0, ms: 500 };
        assert_eq!(t.take_events(), [TermEvent::Music(vec![a]), TermEvent::Music(vec![Tone { ms: 250, ..a }])]);

        // ESC [ M is delete-line unless music is wanted there.
        t.feed(b"\x1b[2;1Hx\x1b[1;1H\x1b[M");
        assert_eq!(line(&t, 0), "x");
        t.music_on_csi_m = true;
        t.feed(b"\x1b[MMLO2A4\x0e\x1b[1M");
        assert_eq!(t.take_events(), [TermEvent::Music(vec![a])]);
        assert_eq!(line(&t, 0), "");
    }

    /// CTSAM: the BBS says which sequences start music, until a reset.
    #[test]
    fn the_bbs_says_what_starts_music() {
        let mut t = term();
        t.music_enabled = false;
        t.feed(b"\x1b[=2M\x1b[MFO3C\x0e");
        assert!(matches!(t.take_events()[..], [TermEvent::Music(_)]));
        assert_eq!(line(&t, 0), "");
        t.feed(b"\x1b[=0M\x1b[NO3C\x0e");
        assert!(t.take_events().iter().all(|e| !matches!(e, TermEvent::Music(_))));
        t.feed(b"\x1b[|O3C\x0e");
        assert!(t.take_events().iter().any(|e| matches!(e, TermEvent::Music(_))));
        t.feed(b"\x1bc\x1b[NO3C\x0e");
        assert!(matches!(t.take_events()[..], [TermEvent::Music(_)]));
    }

    /// A string that is not music, or is cut short, costs nothing of the
    /// screen that follows.
    #[test]
    fn what_is_not_music_is_shown() {
        let mut t = term();
        t.feed(b"before \x1b[N\r\n\x1b[1;32mWelcome");
        assert_eq!((line(&t, 0).as_str(), line(&t, 1).as_str()), ("before", "Welcome"));
        assert!(t.screen.row(1)[0].flags & crate::screen::flags::BOLD != 0 && t.screen.row(1)[0].fg == Color::Pc(2));
        t.feed(b"\x1b[NT120O3CDEF\x1b[3;1HNext!");
        assert_eq!(line(&t, 2), "Next!");
        assert!(t.take_events().iter().all(|e| !matches!(e, TermEvent::Music(_))));
        // One that goes on for ever is cut, and ends where it says it does.
        t.feed(b"\x1b[N");
        t.feed(&b"C".repeat(5000));
        t.feed(b"\x0e\x1b[4;1HAfter");
        assert!(matches!(&t.take_events()[..], [TermEvent::Music(m)] if m.len() == 2 * MAX_MUSIC || m.len() > 100));
    }

    /// The text waits for what was already playing too, and not at all once
    /// music is turned off.
    #[test]
    fn the_text_waits_for_all_of_the_music() {
        let mut t = term();
        t.feed(b"\x1b[NMBMLT60L1CC\x0e\x1b[NMFT240L8C\x0eText");
        let left = t.next_poll().expect("held") - std::time::Instant::now();
        assert!(left > std::time::Duration::from_millis(7900), "{left:?}");
        t.play_music(false);
        t.poll(t.next_poll().expect("held"));
        assert_eq!(line(&t, 0), "Text");
    }

    #[test]
    fn music_in_the_foreground_holds_the_text() {
        let mut t = term();
        // By default a tune plays in the foreground: the text after waits.
        t.feed(b"\x1b[NT120L4C\x0eafter");
        assert_eq!(line(&t, 0), "");
        let at = t.next_poll().expect("held");
        t.poll(at);
        assert_eq!(line(&t, 0), "after");
        // MB plays it behind, and that stays for the next tune.
        t.feed(b"\x1b[NMBC\x0e!\x1b[NC\x0e?");
        assert_eq!(line(&t, 0), "after!?");
        // After CSI M, "F..." is MF: here, back to the foreground.
        t.music_on_csi_m = true;
        t.feed(b"\x1b[MFC\x0e#");
        assert_eq!(line(&t, 0), "after!?");
        assert!(matches!(t.take_events().last(), Some(TermEvent::Music(tones)) if tones.len() == 2));
    }

    #[test]
    fn cterm_palette_and_fonts() {
        let mut t = Terminal::new(80, 25, 0);
        // Red (ANSI 1, VGA 4) becomes orange; bright blue (ANSI 12) too.
        t.feed(b"\x1b]4;1;rgb:ff/80/00;12;#123456\x1b\\");
        assert_eq!(t.screen.look.palette[1], 0xFF8000);
        assert_eq!(t.screen.look.rgb(Color::Pc(4)), 0xFF8000);
        assert_eq!(t.screen.look.rgb(Color::Pc(9)), 0x123456);
        t.feed(b"\x1b[31mX");
        assert_eq!(t.screen.row(0)[0].resolve_with(false, &t.screen.look).0, 0xFF8000);
        // Queried, then reset.
        t.feed(b"\x1b]4;1;?\x07");
        assert_eq!(t.take_replies(), b"\x1b]4;1;rgb:ff/80/00\x1b\\");
        t.feed(b"\x1b]104;1\x07");
        assert_eq!(t.screen.look.palette[1], 0xAA0000);
        assert_eq!(t.screen.look.palette[12], 0x123456);
        t.feed(b"\x1b]104\x07");
        assert_eq!(t.screen.look, *Look::standard());

        // Font slots, and bright text in slot 1 without brightening.
        t.feed(b"\x1b[0;42 D\x1b[1;40 D\x1b[?31h\x1b[?32h\x1b[1;32mB");
        let cell = t.screen.row(0)[1];
        assert_eq!(t.screen.look.fonts, [42, 40, 0, 0]);
        assert_eq!(t.screen.look.font_for(&cell), 40);
        assert_eq!(cell.resolve_with(false, &t.screen.look).0, 0x00AA00);
        t.feed(b"\x1b[?31l\x1b[?32l");
        assert_eq!(t.screen.look.font_for(&cell), 42);
        assert_eq!(cell.resolve_with(false, &t.screen.look).0, 0x55FF55);
        assert_eq!(parse_color("rgb:f/0/8"), Some(0xFF0088));
        assert_eq!(parse_color("rgb:ffff/0000/8080"), Some(0xFF0080));
        assert_eq!(parse_color("rgb:1/2"), None);
    }

    #[test]
    fn sixel_pictures() {
        let mut t = term();
        // 16 x 36 pixels (a pixel per sixel row, six bands), red, at 3;5.
        let mut seq = b"\x1b[3;5HA\x1bP0;1;0q\"1;1#1;2;100;0;0".to_vec();
        for _ in 0..6 {
            seq.extend_from_slice(b"!16~-");
        }
        seq.extend_from_slice(b"\x1b\\B");
        t.feed(&seq);
        let s = &t.screen;
        // The picture covers columns 5-6 (from the cursor, which was after
        // the A) of rows 3-5; the last band ends at pixel 36, so the cursor
        // is on the row holding pixel 36 (row 3 + 36 / 16), in the column it
        // started in, where the B went.
        let tile = s.tiles.get(s.row(2)[5].tile).expect("a tile");
        assert_eq!((tile.width, tile.height), (8, 16));
        assert_eq!(tile.pixels[0], crate::sixel::solid(0xFF0000));
        assert!(s.row(4)[6].tile != 0 && s.row(2)[7].tile == 0);
        assert_eq!(s.row(4)[5].ch, b'B');
        assert_eq!(s.row(4)[5].tile, 0, "text replaces the picture");
        assert_eq!(t.screen.cursor(), (6, 4));

        // The size of the screen in pixels, and the color registers.
        t.feed(b"\x1b[?2;1S\x1b[?1;1S\x1b[<c");
        assert_eq!(t.take_replies(), b"\x1b[?2;0;640;400S\x1b[?1;0;256S\x1b[<0;1;2;3;4;5;6;7c");
        t.feed(b"\x1b[=1n\x1b[=2n\x1b[=3n\x1b[=7n");
        assert_eq!(t.take_replies(), b"\x1b[=1;43;99;0;0;0;0n\x1b[=2;7;25n\x1b[=3;16;8n\x1b[=7n");
    }

    #[test]
    fn sixel_colors_are_kept_between_pictures() {
        // Register 5 defined red in one picture, used alone in the next, as
        // Synchronet's doors do once a frame has set the palette.
        let first = b"\x1bP0;1q#5;2;100;0;0#5~~~~~~~~\x1b\\";
        let second = b"\x1b[5;1H\x1bP0;1q#5~~~~~~~~\x1b\\";
        let mut t = term();
        t.feed(first);
        t.feed(second);
        assert_eq!((t.screen.pixel_at(2, 2), t.screen.pixel_at(2, 66)), (0xFF0000, 0xFF0000));
        // With mode 1070 each picture starts from the defaults.
        let mut t = term();
        t.feed(b"\x1b[?1070h");
        t.feed(first);
        t.feed(second);
        assert_eq!((t.screen.pixel_at(2, 2), t.screen.pixel_at(2, 66)), (0xFF0000, 0x33CCCC));
        // And back to sharing; a reset puts the defaults back.
        t.feed(b"\x1b[?1070l");
        t.feed(first);
        t.feed(b"\x1bc");
        t.feed(second);
        assert_eq!(t.screen.pixel_at(2, 66), 0x33CCCC);
    }

    #[test]
    fn a_sixel_picture_starts_in_the_texts_color() {
        // Green text, a picture that picks no color: drawn green, as CTerm.
        let mut t = term();
        t.feed(b"\x1b[1;32m\x1bPq~~~~\x1b\\");
        assert_eq!(t.screen.pixel_at(1, 1), 0x55FF55);
    }

    #[test]
    fn sixel_pixels_take_the_raster_shape() {
        let size = |raster: &[u8]| {
            let mut data = raster.to_vec();
            data.extend_from_slice(b"#1~~~~");
            let img = crate::sixel::decode(&[0, 1], &data, (0, 0), &mut Default::default());
            (img.width, img.height)
        };
        // `"pan;pad;w;h`: each sixel pad pixels wide and pan high, the size
        // in sixels; SyncDOOM sends pan 1, pad 2 to a CTerm terminal.
        assert_eq!(size(b"\"2;2;4;6"), (8, 12));
        assert_eq!(size(b"\"2;1;4;6"), (4, 12));
        assert_eq!(size(b"\"1;2;4;6"), (8, 6));
        assert_eq!(size(b"\"1;1;4;6"), (4, 6));
        // A repeat that runs off the right edge stops at it, whole sixels.
        let img = crate::sixel::decode(&[0, 1], b"\"1;3!5000~", (0, 0), &mut Default::default());
        assert_eq!((img.width, img.height), (2046, 6));
        // On the screen, a 4x6 picture at 2;2 covers 8x12 pixels.
        let mut t = term();
        t.feed(b"\x1bP0;1q\"2;2;4;6#1;2;0;100;0#1~~~~\x1b\\");
        assert_eq!((t.screen.pixel_at(7, 11), t.screen.pixel_at(8, 0), t.screen.pixel_at(0, 12)), (0x00FF00, 0, 0));
    }

    #[test]
    fn copied_pixels_hold_the_text() {
        // HELLO copied, the screen cleared, pasted back: the letters return,
        // in their color (and no underline: a BBS's screen has none).
        let mut t = term();
        t.feed(b"\x1b[1;33mHEL\x1b[4mLO\x1b[0m\x1b_SyncTERM:P;Copy;X=0;Y=0;W=40;H=16\x1b\\");
        t.feed(b"\x1b[2J\x1b_SyncTERM:P;Paste;DX=0;DY=0\x1b\\");
        let lit = (0..16).flat_map(|y| (0..40).map(move |x| (x, y))).filter(|&(x, y)| t.screen.pixel_at(x, y) != 0);
        assert!(lit.clone().count() > 100, "{}", lit.clone().count());
        assert!(lit.clone().all(|(x, y)| t.screen.pixel_at(x, y) == 0xFFFF55), "in bright yellow");
        assert!((0..40).all(|x| t.screen.pixel_at(x, 15) == 0), "no underline");
    }

    #[test]
    fn jpeg_xl_is_decoded_aside_and_text_waits_for_it() {
        let blob = data_encoding::BASE64.encode(include_bytes!("../tests/data/green4x2.jxl"));
        let mut t = term();
        t.feed(format!("\x1b_SyncTERM:C;DrawJXLBlob;DX=100;DY=0;{blob}\x1b\\after").as_bytes());
        // Decoding, on a thread of its own: what follows waits.
        assert_eq!(Screen::row_text(t.screen.row(0)), "");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while let Some(at) = t.next_poll() {
            assert!(std::time::Instant::now() < until, "still decoding");
            std::thread::sleep(at.saturating_duration_since(std::time::Instant::now()));
            t.poll(std::time::Instant::now());
        }
        assert_eq!(Screen::row_text(t.screen.row(0)), "after");
        let [_, r, g, b] = t.screen.pixel_at(100, 0).to_be_bytes();
        assert!(r < 8 && g > 0xF0 && b < 8);
    }

    #[test]
    fn pictures_in_the_scrollback_are_kept_within_a_limit() {
        // A slide show: a full-screen picture, the screen cleared between
        // them, each kept in the scrollback (a megabyte each).
        let mut frame = String::from("\x1b[H\x1bP0;1q\"1;1;640;384#1;2;100;0;0");
        frame += &"!640~-".repeat(64);
        frame += "\x1b\\";
        let mut t = Terminal::new(80, 25, 10_000);
        t.feed(b"some text\r\n");
        for _ in 0..100 {
            t.feed(b"\x1b[2J");
            t.feed(frame.as_bytes());
        }
        assert!(t.screen.tiles.bytes() <= crate::screen::MAX_TILE_BYTES, "{}", t.screen.tiles.bytes());
        // The newest pictures are kept, the last screen whole; the oldest
        // lines lost theirs, and kept their text.
        assert!((0..24).all(|y| t.screen.row(y).iter().all(|c| t.screen.tiles.get(c.tile).is_some())));
        let newest = t.screen.scrollback_line(t.screen.scrollback_len() - 1);
        assert!(newest.iter().all(|c| t.screen.tiles.get(c.tile).is_some()));
        assert_eq!(Screen::row_text(t.screen.scrollback_line(0)), "some text");
        assert!(t.screen.scrollback_line(1).iter().all(|c| c.tile == 0));
    }

    #[test]
    fn sixel_pictures_scroll_the_screen() {
        let mut t = term();
        t.feed(b"\x1b[25;1HX\x1bPq\"1;1;8;32~-~-~-~-~-~\x1b\\");
        // 36 pixels drawn: two rows and a bit; the screen scrolled two lines
        // (the cursor ends on the row holding pixel 36).
        assert_eq!(line(&t, 22), "X");
        assert!(t.screen.row(22)[1].tile != 0 && t.screen.row(23)[1].tile != 0);
        assert_eq!(t.screen.cursor(), (1, 24));
        // In display mode it goes at the top left and the cursor stays.
        t.feed(b"\x1b[?80h\x1b[10;10H\x1bPq\"1;1;8;16\x1b\\");
        assert!(t.screen.row(0)[0].tile != 0);
        assert_eq!(t.screen.cursor(), (9, 9));
    }

    /// An opaque sixel that declares far more than its data draws (a raster
    /// size of 3000 pixels, and one band) is placed for the band, as CTerm
    /// places it: the rest is its background, painted where it falls on the
    /// screen, and the screen is not scrolled away for it.
    #[test]
    fn a_sixels_raster_size_does_not_scroll_the_screen_away() {
        let mut t = term();
        for i in 1..=24 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        t.feed(b"\x1b[3;1H\x1bP0;0q\"1;1;64;3000#1;2;100;0;0!64~\x1b\\AFTER");
        assert_eq!([line(&t, 0), line(&t, 1), line(&t, 2)], ["line 1", "line 2", "AFTER3"]);
        assert_eq!(t.screen.cursor(), (5, 2));
        // The band's red, and below it the picture's background over what
        // was there, as far as the screen goes, 64 pixels across.
        let red = t.screen.tiles.get(t.screen.row(2)[6].tile).expect("the band");
        assert_eq!(red.pixels[0], crate::sixel::solid(0xFF0000));
        let below = t.screen.tiles.get(t.screen.row(24)[7].tile).expect("the background");
        assert_eq!(below.pixels[0], crate::sixel::solid(0));
        assert_eq!(t.screen.row(10)[8].tile, 0);
        // The same with no raster size: only the band.
        let mut t = term();
        t.feed(b"\x1b[3;1H\x1bP0;0q#1;2;100;0;0!64~\x1b\\AFTER");
        assert_eq!((t.screen.cursor(), t.screen.row(3)[0].tile), ((5, 2), 0));
    }

    #[test]
    fn waiting_for_a_sound_holds_the_text() {
        let mut t = term();
        // A 100 ms tone, then wait for it before showing "after".
        t.feed(b"\x1b_SyncTERM:A;Synth;S=1;W=SIN;F=440;T=100\x1b\\\x1b_SyncTERM:A;Queue;C=2;S=1\x1b\\");
        settle(&mut t);
        assert!(matches!(t.take_events()[..], [TermEvent::Audio(crate::audio::AudioOp::Queue { channel: 2, .. })]));
        t.feed(b"before\x1b_SyncTERM:A;Wait;C=2\x1b\\after");
        t.feed(b" more");
        assert_eq!(line(&t, 0), "before");
        let at = t.next_poll().expect("a time to read again");
        t.poll(at);
        assert_eq!(line(&t, 0), "beforeafter more");
        // Its state is asked for and reported when it ends.
        t.feed(b"\x1b[=7;2n\x1b_SyncTERM:A;Update;C=2\x1b\\");
        t.poll(at + std::time::Duration::from_secs(1));
        let replies = String::from_utf8(t.take_replies()).unwrap();
        assert!(replies.ends_with("\x1b[=7;2;0n"), "{replies:?}");
        t.feed(b"\x1b_SyncTERM:Q;libsndfileFormat;0x20;100\x1b\\");
        assert_eq!(t.take_replies(), b"\x1b[=7;101;32;100;1n");
    }

    /// Synchronet's font library reads the result of a selection and gives
    /// up on anything but 0, so it has to be the truth.
    #[test]
    fn a_font_selection_is_reported_as_it_went() {
        let mut t = term();
        let report = |t: &mut Terminal| {
            t.feed(b"\x1b[=1n");
            String::from_utf8(t.take_replies()).unwrap()
        };
        assert_eq!(report(&mut t), "\x1b[=1;43;99;0;0;0;0n");
        t.feed(b"\x1b[1;42 D");
        assert_eq!(report(&mut t), "\x1b[=1;43;0;0;42;0;0n");
        // 60 does not exist and 43 is not loaded: refused, the fonts stay.
        t.feed(b"\x1b[0;60 D");
        assert_eq!(report(&mut t), "\x1b[=1;43;1;0;42;0;0n");
        t.feed(b"\x1b[0;43 D");
        assert_eq!(report(&mut t), "\x1b[=1;43;1;0;42;0;0n");
        // Loaded into 43, as the library does by default, it is taken.
        let font = data_encoding::BASE64.encode(&[0u8; 4096]);
        t.feed(format!("\x1bPCTerm:Font:43:{font}\x1b\\\x1b[0;43 D").as_bytes());
        assert_eq!(report(&mut t), "\x1b[=1;43;0;43;42;0;0n");
        t.feed(b"\x1bc");
        assert_eq!(report(&mut t), "\x1b[=1;43;99;0;0;0;0n");
    }

    #[test]
    fn loadable_fonts() {
        use data_encoding::BASE64;
        let mut t = term();
        // An 8x16 font of solid glyphs, by DCS, into slot 43; then chosen.
        let font = vec![0xFFu8; 4096];
        let dcs = format!("\x1bPCTerm:Font:43:{}\x1b\\\x1b[0;43 D", BASE64.encode(&font));
        t.feed(dcs.as_bytes());
        let f = t.screen.look.loaded_font(43).expect("loaded");
        assert_eq!((f.height, f.data.len()), (16, 4096));
        assert_eq!(t.screen.look.fonts[0], 43);
        // The older way: CSI = slot ; size { and the bytes (8x8 here).
        let mut old = b"\x1b[=44;2{".to_vec();
        old.extend(vec![0x18u8; 2048]);
        old.extend(b"ok");
        t.feed(&old);
        assert_eq!(t.screen.look.loaded_font(44).unwrap().height, 8);
        assert!(line(&t, 0).ends_with("ok"), "the font's bytes aren't text: {:?}", line(&t, 0));
        // Built-in slots can't be replaced; a reset keeps loaded fonts.
        t.feed(format!("\x1bPCTerm:Font:5:{}\x1b\\\x1bc", BASE64.encode(&font)).as_bytes());
        assert!(t.screen.look.loaded_font(5).is_none());
        assert!(t.screen.look.loaded_font(43).is_some());
        // The same font twice is kept once.
        t.feed(dcs.as_bytes());
        t.feed(dcs.replace(":43:", ":45:").as_bytes());
        let (a, b) = (t.screen.look.loaded_font(43).unwrap(), t.screen.look.loaded_font(45).unwrap());
        assert!(std::ptr::eq(a.data, b.data));
    }

    /// A font selection is for what is written after it: a board can draw
    /// its logo in CP437, a line of Russian in CP866 and go back, and
    /// every line keeps its font on screen, in the scrollback and copied
    /// (as SyncTERM keeps a font in each cell).
    #[test]
    fn text_keeps_the_font_it_was_written_in() {
        let mut t = Terminal::new(80, 3, 10);
        let font = |t: &Terminal, x: usize, y: usize| t.screen.look.font_for(&t.screen.row(y)[x]);
        t.feed(b"gone\r\n");
        t.feed(b"\xc9\xcd\xbb\r\n\x1b[0;5 D");
        t.feed(&[0x8F, 0xE0, 0xA8, 0xA2, 0xA5, 0xE2]);
        t.feed(b"\r\n\x1b[0;0 D\xc9\xcd\xbb");
        assert_eq!((font(&t, 0, 0), font(&t, 0, 1), font(&t, 0, 2)), (0, 5, 0));
        let rows: Vec<&[Cell]> = (0..3).map(|y| t.screen.row(y)).collect();
        let box_ = "\u{2554}\u{2550}\u{2557}";
        let text = format!("{box_}\n\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}\n{box_}\n");
        assert_eq!(crate::export::text_in(&rows, t.text_codepage()), text);
        // What has scrolled away since keeps its font too.
        t.feed(b"\r\nlive\r\n\r\n\r\n\x1b[0;42 D");
        let sb = |i: usize| t.screen.look.font_for(&t.screen.scrollback_line(t.screen.scrollback_len() - i)[0]);
        assert_eq!((sb(1), sb(2), sb(3)), (0, 0, 5));
        // Bright text in slot 1's font stays in it when the mode goes off.
        t.feed(b"\x1b[1;40 D\x1b[?31h\x1b[1mB\x1b[?31l");
        assert_eq!(font(&t, 0, 2), 40);
        // A whole screen's font set by its system still turns it all (a
        // C64's case): cells are given theirs only when a BBS switches.
        let mut c64 = Terminal::new(40, 25, 0);
        c64.feed(b"A");
        c64.screen.look.fonts[0] = 33;
        assert_eq!(c64.screen.look.font_for(&c64.screen.row(0)[0]), 33);
    }

    /// An accent sent after its letter (decomposed text) takes no cell: the
    /// letter shows accented where the PC has the letter, plain where not,
    /// and the rest of the row stays in its columns.
    #[test]
    fn accents_combine_with_their_letter() {
        let mut t = term();
        t.encoding = Encoding::Utf8;
        t.feed("e\u{301}Xa\u{308}n\u{303}q\u{301}\u{302}|".as_bytes());
        assert_eq!(line(&t, 0), "\u{e9}X\u{e4}\u{f1}q|");
        assert_eq!(t.screen.cursor(), (6, 0));
        // At the end of a row too, and after a wide character nothing moves.
        t.feed("\x1b[1;80He\u{301}\u{4e2d}\u{301}*".as_bytes());
        assert_eq!((t.screen.row(0)[79].ch, line(&t, 1)), (0x82, "? *".to_string()));
    }

    #[test]
    fn typing_in_the_bbs_code_page() {
        let mut t = term();
        assert_eq!(t.encode_text("é"), [0x82]);
        // The BBS picks CP866 (font 25) for its screen.
        t.feed(b"\x1b[0;25 D");
        assert_eq!(t.encode_text("Да"), [0x84, 0xA0]);
        assert_eq!(t.paste("Ж\r"), [0x86, b'\r']);
        // An Amiga font (Topaz) is ISO-8859-1, typing and copying.
        t.feed(b"\x1b[0;42 D");
        assert_eq!(t.encode_text("\u{e9}"), [0xE9]);
        assert_eq!(t.codepage().map(|cp| cp.decode(0xE9)), Some('\u{e9}'));
        // UTF-8 sessions stay UTF-8.
        t.encoding = Encoding::Utf8;
        assert!(t.codepage().is_none());
    }

    #[test]
    fn text_from_the_web_pastes_as_text() {
        let text = "\u{201C}It\u{2019}s\u{201D} \u{2026}";
        assert_eq!(term().paste(text), b"\"It's\" ...");
        // CP1251 has the quotes; a C64 has none of them.
        let mut t = term();
        t.screen.look.fonts[0] = 1;
        assert_eq!(t.paste(text), b"\x93It\x92s\x94 \x85");
        assert!(Encoding::Petscii.encode_text(text).ends_with(b" ..."));
        assert_eq!(Encoding::Utf8.encode_text(text), text.as_bytes());
    }

    #[test]
    fn bracketed_paste() {
        let mut t = term();
        assert_eq!(t.paste("hi\r"), b"hi\r");
        t.feed(b"\x1b[?2004h");
        assert_eq!(t.paste("a\x1b[201~b"), b"\x1b[200~a[201~b\x1b[201~");
        t.feed(b"\x1bc");
        assert!(!t.bracketed_paste);
    }

    #[test]
    fn mouse_modes() {
        let mut t = term();
        t.feed(b"\x1b[?1003h\x1b[?1006h");
        assert!(t.mouse.tracking());
        t.feed(b"\x1b[=2n");
        assert_eq!(t.take_replies(), b"\x1b[=2;7;25;1003;1006n");
        t.feed(b"\x1b[?1003l\x1b[?1006l");
        assert!(!t.mouse.tracking());
    }

    /// OSC 8: the BBS makes text a link; only to the web, and an erased
    /// cell is no link. CTerm's report says it is understood.
    #[test]
    fn links_the_bbs_makes() {
        let mut t = term();
        t.feed(b"\x1b]8;;https://badterm.com/\x1b\\here\x1b[0m too\x1b]8;;\x1b\\ not ");
        t.feed(b"\x1b]8;id=a;javascript:alert(1)\x07bad\x1b]8;;\x07 \x1b]8;;HTTP://X.ORG/\x07x");
        let links: Vec<Option<&str>> = t.screen.row(0)[..18].iter().map(|c| t.screen.link(c.link)).collect();
        let web = Some("https://badterm.com/");
        assert_eq!(links[..8], [web; 8], "on and on through a change of colors");
        assert!(links[8..17].iter().all(Option::is_none), "{links:?}");
        assert_eq!(links[17], Some("HTTP://X.ORG/"));
        // The same address again is the same link.
        let first = t.screen.row(0)[0].link;
        t.feed(b"\r\n\x1b]8;;https://badterm.com/\x07again\x1b]8;;\x07");
        assert_eq!(t.screen.row(1)[0].link, first);
        t.feed(b"\x1b]8;;https://badterm.com/\x07\x1b[2J");
        assert!(t.screen.row(0).iter().all(|c| c.link == 0));
        t.feed(b"\x1b[=6n");
        assert_eq!(t.take_replies(), b"\x1b[=6;1n");
        // A link costs a cell nothing (the font it keeps, four bytes).
        assert_eq!(std::mem::size_of::<Cell>(), 28);
    }

    /// DECRQM, as Synchronet asks at every connect.
    #[test]
    fn the_bbs_asks_whether_a_mode_is_set() {
        let mut t = term();
        let mut asked = |what: &[u8]| {
            t.feed(what);
            String::from_utf8(t.take_replies()).unwrap()
        };
        assert_eq!(asked(b"\x1b[?1000$p"), "\x1b[?1000;2$y");
        assert_eq!(asked(b"\x1b[?1000h\x1b[?1000$p"), "\x1b[?1000;1$y");
        assert_eq!(asked(b"\x1b[?2004$p"), "\x1b[?2004;2$y");
        assert_eq!(asked(b"\x1b[?2004h\x1b[?2004$p"), "\x1b[?2004;1$y");
        assert_eq!(asked(b"\x1b[?7$p\x1b[?1049$p"), "\x1b[?7;1$y\x1b[?1049;0$y");
        // Origin mode, as CTerm answers it (and its report of the modes set).
        assert_eq!(asked(b"\x1b[?6$p\x1b[?6h\x1b[?6$p"), "\x1b[?6;2$y\x1b[?6;1$y");
        assert_eq!(asked(b"\x1b[=2n"), "\x1b[=2;6;7;25;2004;1000n");
        // DECBKM: set at the start, as CTerm has it (cterm_dec.c), and not in
        // the report of the modes set, as there.
        assert_eq!(asked(b"\x1b[?67$p\x1b[?67l\x1b[?67$p"), "\x1b[?67;1$y\x1b[?67;2$y");
        assert_eq!(asked(b"\x1b[=2n"), "\x1b[=2;6;7;25;2004;1000n");
        // Kept and put back by CTSMS and CTRMS; set again by a reset.
        assert_eq!(asked(b"\x1b[?67s\x1b[?67h\x1b[?67u\x1b[?67$p"), "\x1b[?67;2$y");
        assert_eq!(asked(b"\x1b[?s\x1b[?67h\x1b[?u\x1b[?67$p"), "\x1b[?67;2$y");
        assert_eq!(asked(b"\x1bc\x1b[?67$p"), "\x1b[?67;1$y");
    }

    /// DoorWay mode (BANSI's, in CTerm since SyncTERM 0.9.1): a NUL puts the
    /// next byte on the screen, ESC and all; asked after with DECRQM; off
    /// again with `CSI = 255 l` or a reset.
    #[test]
    fn doorway_mode() {
        let mut t = term();
        t.feed(b"\x1b[=255$p");
        assert_eq!(t.take_replies(), b"\x1b[=255;2$y");
        t.feed(b"a\x00\x1bb");
        assert_eq!(line(&t, 0), "a", "a NUL is nothing, and ESC b a sequence, until it is asked for");
        t.feed(b"\x1b[=255h\x1b[=255$p\r\n\x00\x1b\x00\x18\x00\x00X");
        assert!(t.keys.doorway());
        assert_eq!(t.take_replies(), b"\x1b[=255;1$y");
        let row: Vec<u8> = t.screen.row(1)[..4].iter().map(|c| c.ch).collect();
        assert_eq!(row, [0x1B, 0x18, 0x00, b'X']);
        // Split between two reads, as a network delivers it.
        t.feed(b"\x00");
        t.feed(b"\x07Y");
        assert_eq!(t.screen.row(1)[4].ch, 0x07);
        assert_eq!(t.screen.row(1)[5].ch, b'Y');
        t.feed(b"\x1b[=255l\x1b[=255$p");
        assert_eq!(t.take_replies(), b"\x1b[=255;2$y");
        t.feed(b"\x1b[=255h\x1bc");
        assert!(!t.keys.doorway());
    }

    #[test]
    fn a_game_turns_key_reports_on_and_off() {
        let mut t = term();
        // A front end that can't tell a key coming up (none has said it can) promises nothing, and stays off.
        t.feed(b"\x1b[<0c\x1b[=1h\x1b[=2h\x1b[=1$p");
        assert_eq!(t.take_replies(), b"\x1b[<0;1;2;3;4;5;6;7c\x1b[=1;0$y");
        assert!(!t.keys.on() && !t.keys.quiet());

        t.keys.available = true;
        t.feed(b"\x1b[<0c\x1b[=1$p\x1b[=3$p");
        assert_eq!(t.take_replies(), b"\x1b[<0;1;2;3;4;5;6;7;8c\x1b[=1;2$y\x1b[=3;0$y");
        // A key down as the game starts is told at once.
        let enter = crate::kitty::KeyEvent { key: crate::kitty::key::ENTER, ..Default::default() };
        assert!(t.keys.press(28, &enter).0.is_empty());
        t.feed(b"\x1b[=1hgame");
        assert_eq!(t.take_replies(), b"\x1b[=28K");
        assert_eq!(line(&t, 0), "game", "and nothing of it is printed");
        t.feed(b"\x1b[=1$p\x1b[=1l");
        assert_eq!(t.take_replies(), b"\x1b[=1;1$y");
        assert!(!t.keys.on());
        // A reset turns them off too.
        t.feed(b"\x1b[=1;2h");
        assert!(t.keys.on() && t.keys.quiet());
        t.feed(b"\x1bc");
        assert!(!t.keys.on() && !t.keys.quiet() && t.keys.available);
    }

    #[test]
    fn the_kitty_protocol_is_asked_for_and_given_back() {
        // As a program looks for it: the question, and Device Attributes after it, which every terminal answers.
        let mut t = term();
        t.feed(b"\x1b[?u\x1b[c");
        assert_eq!(t.take_replies(), CTERM_DA, "not there until the front end says so");
        t.keys.available = true;
        t.feed(b"\x1b[?u\x1b[c");
        assert_eq!(t.take_replies(), [b"\x1b[?0u".as_slice(), CTERM_DA].concat());
        t.feed(b"\x1b[>11u\x1b[?u\x1b[=4;2u\x1b[?u\x1b[<u\x1b[?u");
        assert_eq!(t.take_replies(), b"\x1b[?11u\x1b[?15u\x1b[?0u");
        // Saving and restoring the cursor is another thing.
        t.feed(b"\x1b[5;7H\x1b[s\x1b[>1u\x1b[H\x1b[u");
        assert_eq!((t.screen.cursor(), t.keys.kitty()), ((6, 4), 1));
        t.feed(b"\x1bc");
        assert_eq!(t.keys.kitty(), 0);
    }

    #[test]
    fn reset_returns_to_the_entrys_ice_setting() {
        let mut t = Terminal::new(80, 25, 0);
        t.screen.base_ice = true;
        t.feed(b"\x1b[?33l");
        assert!(!t.screen.ice_colors);
        t.feed(b"\x1bc");
        assert!(t.screen.ice_colors);
    }
}
