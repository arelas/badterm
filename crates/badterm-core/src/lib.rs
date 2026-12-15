//! Front-end independent core of the BadTerm BBS client: CP437 handling,
//! ANSI-BBS terminal emulation, the telnet protocol, the dialing directory and
//! connection sessions
//! (telnet, raw TCP, SSH, RLogin and modems) with file transfers.
//!
//! Without the default `net` feature there are no connections of its own
//! (nor scripts, nor the update check): a front end carries the bytes
//! itself (see [`link::Writer::sink`]). That is how BadTerm runs in a web
//! page, where the carrier is a WebSocket.

pub mod amigafont;
pub mod ansi;
pub mod atascii;
pub mod audio;
pub mod autologin;
pub mod avatar;
pub mod codepage;
pub mod cp437;
pub mod dialer;
pub mod export;
pub mod fontfile;
pub mod iff;
pub mod igs;
pub mod igs_sound;
pub mod kermit;
pub mod link;
#[cfg(feature = "net")]
pub mod modem;
pub mod mouse;
pub mod music;
pub mod palette;
pub mod petscii;
pub mod rip;
pub mod ripvars;
pub mod sauce;
pub mod screen;
#[cfg(feature = "net")]
pub mod script;
pub mod session;
pub mod sixel;
pub mod skypix;
pub mod syncterm;
pub mod telnet;
#[cfg(feature = "net")]
pub mod tls;
pub mod transfer;
#[cfg(feature = "net")]
pub mod transport;
#[cfg(feature = "net")]
pub mod update;
pub mod viewdata;
pub mod xmodem;

pub use ansi::{Encoding, TermEvent, Terminal};
pub use dialer::{Directory, Entry, Protocol};
pub use screen::{Cell, Color, Screen};
pub use session::{AuthPrompt, NetEvent, PromptKind, Session, SessionConfig, SessionEvent};
