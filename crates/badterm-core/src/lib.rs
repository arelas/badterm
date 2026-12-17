//! Front-end independent core of the BadTerm BBS client: CP437 handling,
//! ANSI-BBS terminal emulation, the telnet protocol, the dialing directory and
//! connection sessions
//! (telnet, raw TCP, SSH, RLogin and modems) with file transfers.

pub mod amigafont;
pub mod ansi;
pub mod atascii;
pub mod audio;
pub mod autologin;
pub mod avatar;
pub mod codepage;
pub mod cp437;
pub mod dates;
pub mod dialer;
pub mod export;
pub mod files;
pub mod fontfile;
pub mod iff;
pub mod igs;
pub mod igs_sound;
pub mod kermit;
pub mod keyreport;
pub mod kitty;
pub mod modem;
pub mod mouse;
pub mod music;
pub mod palette;
pub mod petscii;
pub mod rip;
pub mod ripvars;
pub mod sauce;
pub mod screen;
pub mod script;
pub mod session;
pub mod sixel;
pub mod skypix;
pub mod syncterm;
pub mod telnet;
pub mod tls;
pub mod transfer;
pub mod transport;
pub mod unicode;
pub mod update;
pub mod viewdata;
pub mod xmodem;

pub use ansi::{Encoding, TermEvent, Terminal};
pub use dialer::{Directory, Entry, Protocol};
pub use screen::{Cell, Color, Screen};
pub use session::{AuthPrompt, NetEvent, PromptKind, Session, SessionConfig, SessionEvent};
