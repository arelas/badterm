//! BadTerm in a web page.
//!
//! This is the desktop app's terminal (badterm-core), renderer and mixer,
//! compiled to WebAssembly: [`Web`] is one call, and `js/` gives it what a
//! browser has in place of a window, a sound card and a socket. The page
//! side is described in README.md.
//!
//! The renderer, mixer and key encoding are the app's own source files,
//! included here by path, so the two can't drift apart.

#[allow(dead_code)]
#[path = "../../badterm/src/crt.rs"]
mod crt;
#[allow(dead_code)]
#[path = "../../badterm/src/keys.rs"]
mod keys;
#[allow(dead_code)]
#[path = "../../badterm/src/render.rs"]
mod render;
#[allow(dead_code)]
#[path = "../../badterm/src/selection.rs"]
mod selection;
mod sound;

mod ffi;
mod web;

pub use web::{Event, MouseKind, Options, Web};
