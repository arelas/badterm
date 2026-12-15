//! What js/engine.js calls. Plain C functions over one [`Web`], so the
//! module needs no generated glue:
//!
//! - bytes going in are written at `bt_input(len)` first, then the function
//!   that takes them is called with the same `len`;
//! - bytes coming out are at `bt_result()`, as many as the function said,
//!   until the next call.

use std::cell::RefCell;

use badterm_core::audio;

use crate::web::{MouseKind, Options, Web};

#[derive(Default)]
struct State {
    web: Option<Web>,
    input: Vec<u8>,
    result: Vec<u8>,
    sound: Vec<f32>,
    pcm: Vec<i16>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(f)
}

/// Run `f` on the call, if there is one, with the first `len` input bytes.
fn web<R: Default>(len: usize, f: impl FnOnce(&mut Web, &[u8]) -> R) -> R {
    state(|s| {
        let input = std::mem::take(&mut s.input);
        let r = s.web.as_mut().map(|w| f(w, &input[..len.min(input.len())])).unwrap_or_default();
        s.input = input;
        r
    })
}

/// Keep `bytes` for the page to read, and say how many there are.
fn give(bytes: Vec<u8>) -> usize {
    state(|s| {
        s.result = bytes;
        s.result.len()
    })
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[cfg(target_family = "wasm")]
unsafe extern "C" {
    /// The linker's: runs the C library's start-up code.
    fn __wasm_call_ctors();
}

/// Called once, before anything else. (Without it the linker would take
/// every function here for a whole program, and run the C library's
/// start-up and shut-down around each call.)
#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub extern "C" fn _initialize() {
    // SAFETY: called once, first, as the linker's contract asks.
    unsafe { __wasm_call_ctors() }
}

/// Room for `len` bytes of input.
#[unsafe(no_mangle)]
pub extern "C" fn bt_input(len: usize) -> *mut u8 {
    state(|s| {
        // (A large one is let go of again by the next small one.)
        if s.input.len() < len || s.input.len() > len.max(1 << 16) * 4 {
            s.input = vec![0; len.max(1 << 16)];
        }
        s.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_result() -> *const u8 {
    state(|s| s.result.as_ptr())
}

/// A new call, with [`Options`] as JSON. 0 if they don't parse.
#[unsafe(no_mangle)]
pub extern "C" fn bt_new(len: usize) -> u32 {
    state(|s| match serde_json::from_slice::<Options>(&s.input[..len.min(s.input.len())]) {
        Ok(o) => {
            s.web = Some(Web::new(&o));
            1
        }
        Err(e) => {
            eprintln!("options: {e}");
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_connected() {
    web(0, |w, _| w.connected());
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_receive(len: usize) {
    web(len, |w, b| w.receive(b));
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_closed() {
    web(0, |w, _| w.closed());
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_hang_up() {
    web(0, |w, _| w.hang_up());
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_show(len: usize) {
    web(len, |w, b| w.show(b));
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_poll() {
    web(0, |w, _| w.poll());
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_next_due() -> u32 {
    web(0, |w, _| w.next_due())
}

/// What to send the BBS.
#[unsafe(no_mangle)]
pub extern "C" fn bt_output() -> usize {
    give(web(0, |w, _| w.take_output()))
}

/// The events since the last call, as a JSON array (nothing for none).
#[unsafe(no_mangle)]
pub extern "C" fn bt_events() -> usize {
    let events = web(0, |w, _| w.take_events());
    give(if events.is_empty() { Vec::new() } else { serde_json::to_vec(&events).unwrap_or_default() })
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_draw() -> u32 {
    web(0, |w, _| w.draw() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_pixels() -> *const u32 {
    state(|s| s.web.as_ref().map_or(std::ptr::null(), |w| w.pixels().as_ptr()))
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_width() -> usize {
    web(0, |w, _| w.size().0)
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_height() -> usize {
    web(0, |w, _| w.size().1)
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_screen_text() -> usize {
    give(web(0, |w, _| w.text().into_bytes()))
}

/// A key by its DOM name; `mods` is 1 for Shift, 2 for Ctrl, 4 for Alt.
#[unsafe(no_mangle)]
pub extern "C" fn bt_key(len: usize, mods: u32) -> u32 {
    web(len, |w, b| w.key(&text(b), mods as u8) as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_type(len: usize) {
    web(len, |w, b| w.type_text(&text(b)));
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_paste(len: usize) {
    web(len, |w, b| w.paste(&text(b)));
}

/// `kind`: 0 down, 1 up, 2 move, 3 wheel up, 4 wheel down.
#[unsafe(no_mangle)]
pub extern "C" fn bt_mouse(kind: u32, button: u32, x: f64, y: f64, mods: u32) {
    let kind = match kind {
        0 => MouseKind::Down,
        1 => MouseKind::Up,
        2 => MouseKind::Move,
        3 => MouseKind::WheelUp,
        _ => MouseKind::WheelDown,
    };
    web(0, |w, _| w.mouse(kind, button.min(2) as u8, x, y, mods as u8));
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_tracking() -> u32 {
    web(0, |w, _| w.tracking() as u32)
}

/// Upload these files: a JSON array of paths.
#[unsafe(no_mangle)]
pub extern "C" fn bt_upload(len: usize) {
    web(len, |w, b| w.upload(serde_json::from_slice(b).unwrap_or_default()));
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_decline_upload() {
    web(0, |w, _| w.decline_upload());
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_cancel_transfer() {
    web(0, |w, _| w.cancel_transfer());
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_audible() -> u32 {
    web(0, |w, _| w.audible() as u32)
}

/// `frames` frames of sound: interleaved stereo floats, valid until the
/// next call.
#[unsafe(no_mangle)]
pub extern "C" fn bt_mix(frames: u32) -> *const f32 {
    let sound = web(0, |w, _| w.mix(frames));
    state(|s| {
        s.sound = sound;
        s.sound.as_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_skip(ms: u32) {
    web(0, |w, _| w.skip(ms));
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_music(on: u32) {
    web(0, |w, _| w.set_music(on != 0));
}

/// A sound file to decode elsewhere: its number, and the file in the
/// result (its length from [`bt_result_len`]). 0 when there is none.
#[unsafe(no_mangle)]
pub extern "C" fn bt_undecoded() -> u32 {
    match web(0, |w, _| w.take_undecoded()) {
        Some((id, data)) => {
            give(data);
            id
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_result_len() -> usize {
    state(|s| s.result.len())
}

/// The frames of sound `id`: 16-bit, interleaved stereo.
#[unsafe(no_mangle)]
pub extern "C" fn bt_decoded(id: u32, len: usize) {
    web(len, |w, b| w.decoded(id, b.as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect()));
    // (A song is tens of megabytes: not kept twice.)
    state(|s| s.input = Vec::new());
}

/// In the decoding worker (which has no call): decode the input. The
/// number of samples, at [`bt_pcm`].
#[unsafe(no_mangle)]
pub extern "C" fn bt_decode(len: usize) -> usize {
    state(|s| {
        s.pcm = audio::decode_whole(&s.input[..len.min(s.input.len())]).unwrap_or_default();
        s.pcm.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn bt_pcm() -> *const i16 {
    state(|s| s.pcm.as_ptr())
}
