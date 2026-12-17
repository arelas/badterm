//! Dialing out with a real modem on a serial port (or anything that acts
//! like one: a USB modem, a WiFi modem, tcpser).
//!
//! The connection thread opens the port, sends the init string and waits
//! for OK, dials the entry's number with the dial command, and waits for
//! the modem's verdict: CONNECT, or BUSY, NO CARRIER, NO DIALTONE, NO
//! ANSWER. What the modem says shows on the terminal as it goes, as it
//! would have in a terminal program of the day. Once connected, the line is
//! passed through untouched until the carrier drops (DCD goes low, or,
//! where the port does not report DCD, the modem says NO CARRIER on a line
//! of its own and then nothing more). Hanging up drops DTR, then tries
//! `+++` and `ATH0`; hanging up while it dials stops the dial.
//!
//! What is sent goes out on a thread of its own, a little at a time, and
//! waits for the modem as long as it holds the line (RTS/CTS): a slow modem
//! does not end the call, and does not freeze the window.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serialport::SerialPort;

use crate::transport::{Cmd, Emitter, HIGH_WATER_MODEM, NetEvent, Queue, Stop, Writer, WriterKind};

/// How long the modem has to answer the init string.
const INIT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a call may take to connect (S7 is often 50 seconds).
const DIAL_TIMEOUT: Duration = Duration::from_secs(70);
/// The pause around `+++` that tells the modem it is a command.
const GUARD_TIME: Duration = Duration::from_millis(1100);
/// How long a read waits, so the thread notices a hang-up.
const POLL: Duration = Duration::from_millis(100);
/// Written in pieces this big: a cancel waits behind one at most.
const WRITE_PIECE: usize = 512;
/// NO CARRIER ends a call only when nothing follows it for this long: a
/// tagline that quotes it goes on.
const NO_CARRIER_QUIET: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowControl {
    /// RTS/CTS, as most modems want.
    #[default]
    Hardware,
    /// XON/XOFF.
    Software,
    None,
}

impl FlowControl {
    pub const ALL: [FlowControl; 3] = [FlowControl::Hardware, FlowControl::Software, FlowControl::None];

    pub fn name(self) -> &'static str {
        match self {
            FlowControl::Hardware => "RTS/CTS",
            FlowControl::Software => "XON/XOFF",
            FlowControl::None => "None",
        }
    }

    fn serial(self) -> serialport::FlowControl {
        match self {
            FlowControl::Hardware => serialport::FlowControl::Hardware,
            FlowControl::Software => serialport::FlowControl::Software,
            FlowControl::None => serialport::FlowControl::None,
        }
    }
}

/// The modem, as set up in the settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModemConfig {
    /// The serial port: `/dev/ttyUSB0`, `/dev/cu.usbmodem1101`, `COM3`...
    pub device: String,
    /// The speed between the computer and the modem.
    pub speed: u32,
    pub flow: FlowControl,
    /// Sent first, before dialing.
    pub init: String,
    /// Put before the number: `ATDT` for tone, `ATDP` for pulse.
    pub dial: String,
}

impl Default for ModemConfig {
    fn default() -> Self {
        ModemConfig {
            device: String::new(),
            speed: 115_200,
            flow: FlowControl::Hardware,
            init: "ATZ".into(),
            dial: "ATDT".into(),
        }
    }
}

/// The speeds offered for the serial port.
pub const SPEEDS: [u32; 8] = [1200, 2400, 9600, 19_200, 38_400, 57_600, 115_200, 230_400];

/// The serial ports the system lists (where it can).
pub fn ports() -> Vec<String> {
    serialport::available_ports().map(|ps| ps.into_iter().map(|p| p.port_name).collect()).unwrap_or_default()
}

/// What the modem answered a dial with.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Connect,
    Failed(&'static str),
}

/// The result codes a dial can end with, and what they mean.
const RESULTS: [(&str, Option<&str>); 8] = [
    ("CONNECT", None),
    ("BUSY", Some("the line is busy (BUSY)")),
    ("NO CARRIER", Some("no answer from a modem (NO CARRIER)")),
    ("NO DIALTONE", Some("no dial tone (NO DIALTONE)")),
    ("NO DIAL TONE", Some("no dial tone (NO DIAL TONE)")),
    ("NO ANSWER", Some("no answer (NO ANSWER)")),
    ("DELAYED", Some("the modem refuses to dial again so soon (DELAYED)")),
    ("ERROR", Some("the modem did not take the dial command (ERROR)")),
];

/// The result code in what the modem has said so far: the first whole line
/// that starts with one, past the echo of the dial command and any
/// progress lines (RINGING, CARRIER, PROTOCOL). What follows a CONNECT is
/// the BBS's, even when it comes in the same read: a board's first line can
/// say NO CARRIER as a joke, and the call is still up. SyncTERM decides on
/// the first line after the echo too (modem.c, `modem_connect`).
fn verdict(said: &str) -> Option<Verdict> {
    let mut lines: Vec<&str> = said.split(['\r', '\n']).collect();
    // The last piece is not a whole line yet.
    lines.pop();
    lines.into_iter().find_map(|line| {
        let line = line.trim();
        RESULTS.iter().find(|(code, _)| line.starts_with(code)).map(|(_, why)| match why {
            None => Verdict::Connect,
            Some(why) => Verdict::Failed(why),
        })
    })
}

/// Dial `number` on the modem in a background thread, reporting through
/// `sink` like the network transports. Setting `cancel` (the call is hung
/// up) stops a dial in progress.
pub fn spawn_modem<F>(number: String, config: ModemConfig, cancel: Arc<AtomicBool>, sink: F)
where
    F: Fn(NetEvent) + Send + 'static,
{
    thread::spawn(move || {
        let emitter = Emitter::new(sink);
        let failure = run(&number, &config, &cancel, &emitter).err();
        emitter.emit(NetEvent::Closed(failure));
    });
}

fn run(number: &str, config: &ModemConfig, cancel: &AtomicBool, emitter: &Emitter) -> Result<(), String> {
    let device = config.device.trim();
    if device.is_empty() {
        return Err("choose the modem's serial port first: Settings (Alt-O), the Modem tab".into());
    }
    if number.trim().is_empty() {
        return Err("the entry has no phone number: put it in \"Address\"".into());
    }
    let mut port = serialport::new(device, config.speed)
        .flow_control(config.flow.serial())
        .timeout(POLL)
        .open()
        .map_err(|e| format!("opening the modem on {device}: {e}"))?;
    let _ = port.write_data_terminal_ready(true);
    let _ = port.write_request_to_send(true);

    let mut said = String::new();
    if !config.init.trim().is_empty() {
        send(&mut port, &format!("{}\r", config.init.trim()))?;
        let answer = wait(&mut port, emitter, cancel, INIT_TIMEOUT, &mut said, |s| {
            s.lines().any(|l| matches!(l.trim(), "OK" | "ERROR"))
        })?;
        if !answer {
            return Err(format!("the modem on {device} did not answer \"{}\"", config.init.trim()));
        }
        if said.lines().any(|l| l.trim() == "ERROR") {
            return Err(format!("the modem did not take the init string \"{}\" (ERROR)", config.init.trim()));
        }
    }
    emitter.emit(NetEvent::Notice(format!("Dialing {number}...")));
    said.clear();
    send(&mut port, &format!("{}{}\r", config.dial.trim(), number.trim()))?;
    let answered = wait(&mut port, emitter, cancel, DIAL_TIMEOUT, &mut said, |s| verdict(s).is_some())?;
    match verdict(&said) {
        Some(Verdict::Connect) => {}
        Some(Verdict::Failed(why)) => return Err(format!("connecting to {number}: {why}")),
        None if !answered => {
            // Stop the dial before giving up on it.
            let _ = port.write_all(b"\r");
            return Err(format!("connecting to {number}: no answer in {} seconds", DIAL_TIMEOUT.as_secs()));
        }
        None => unreachable!("waited for a verdict"),
    }

    let stop = Arc::new(AtomicBool::new(false));
    let writer = port.try_clone().map_err(|e| format!("using the modem: {e}"))?;
    let queue = Queue::new(HIGH_WATER_MODEM, emitter.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    let (q, flag) = (queue.clone(), stop.clone());
    thread::spawn(move || serial_writer(writer, rx, q, flag));
    emitter.emit(NetEvent::Connected(Writer::new(WriterKind::Thread(tx, Stop::Flag(stop.clone())), queue.clone())));
    let ended = pass_through(&mut port, emitter, &queue, &stop);
    match queue.take_error() {
        Some(why) => Err(why),
        None => ended,
    }
}

fn send(port: &mut Box<dyn SerialPort>, text: &str) -> Result<(), String> {
    port.write_all(text.as_bytes()).map_err(|e| format!("talking to the modem: {e}"))
}

/// Read what the modem says, showing it, until `done` says so (true) or
/// the time is up (false). Hanging up meanwhile stops the modem (a CR
/// ends a dial) and drops DTR.
fn wait(
    port: &mut Box<dyn SerialPort>,
    emitter: &Emitter,
    cancel: &AtomicBool,
    limit: Duration,
    said: &mut String,
    done: impl Fn(&str) -> bool,
) -> Result<bool, String> {
    let deadline = Instant::now() + limit;
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            let _ = port.write_all(b"\r");
            let _ = port.write_data_terminal_ready(false);
            return Err("hung up".into());
        }
        match port.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                emitter.emit(NetEvent::Data(buf[..n].to_vec()));
                said.push_str(&String::from_utf8_lossy(&buf[..n]));
                if done(said) {
                    return Ok(true);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("reading from the modem: {e}")),
        }
    }
    Ok(false)
}

/// Where the port does not report DCD, the modem's own word for the end
/// of a call: NO CARRIER on a line of its own, after a line break.
fn says_no_carrier(tail: &[u8]) -> bool {
    let text = String::from_utf8_lossy(tail);
    let text = text.trim_end_matches(['\r', '\n']);
    text.ends_with("NO CARRIER")
        && {
            let before = text[..text.len() - "NO CARRIER".len()].trim_end_matches(' ');
            before.ends_with(['\r', '\n'])
        }
        && tail.ends_with(b"\n")
}

/// The call itself: everything the modem passes on, until the carrier
/// drops or the user hangs up.
fn pass_through(
    port: &mut Box<dyn SerialPort>,
    emitter: &Emitter,
    queue: &Queue,
    stop: &AtomicBool,
) -> Result<(), String> {
    // Ports that report DCD show the carrier's end; others only say so in
    // words.
    let mut carrier_seen = port.read_carrier_detect().unwrap_or(false);
    let mut tail: Vec<u8> = Vec::new();
    // When the modem said NO CARRIER on a line of its own.
    let mut no_carrier: Option<Instant> = None;
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        if stop.load(Ordering::Relaxed) {
            hang_up(port);
            return Ok(());
        }
        if no_carrier.is_some_and(|t| t.elapsed() >= NO_CARRIER_QUIET) {
            return Ok(());
        }
        // No further ahead of the terminal than the limit.
        if queue.inbound.full() {
            queue.inbound.wait(Some(stop));
            continue;
        }
        match port.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                queue.inbound.read(n);
                emitter.emit(NetEvent::Data(buf[..n].to_vec()));
                if !carrier_seen {
                    tail.extend_from_slice(&buf[..n]);
                    tail.drain(..tail.len().saturating_sub(32));
                    no_carrier = says_no_carrier(&tail).then(Instant::now);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::Interrupted => {}
            // It said NO CARRIER, and went: the call is over.
            Err(_) if no_carrier.is_some() => return Ok(()),
            Err(e) => return Err(format!("the modem: {e}")),
        }
        match port.read_carrier_detect() {
            Ok(true) => carrier_seen = true,
            Ok(false) if carrier_seen => return Ok(()),
            _ => {}
        }
    }
}

/// Drop DTR (most modems hang up at once), then, if the carrier is still
/// up or cannot be told, escape to command mode and hang up.
fn hang_up(port: &mut Box<dyn SerialPort>) {
    let _ = port.write_data_terminal_ready(false);
    thread::sleep(Duration::from_millis(500));
    if matches!(port.read_carrier_detect(), Ok(false)) {
        return;
    }
    let _ = port.write_data_terminal_ready(true);
    thread::sleep(GUARD_TIME);
    let _ = port.write_all(b"+++");
    thread::sleep(GUARD_TIME);
    let _ = port.write_all(b"ATH0\r");
    thread::sleep(Duration::from_millis(200));
}

/// The writing side of a modem call, on a thread of its own: a little at
/// a time, and while the modem holds the line (a write that times out),
/// again, until the call ends.
fn serial_writer(
    mut port: Box<dyn SerialPort>,
    rx: std::sync::mpsc::Receiver<Cmd>,
    queue: Arc<Queue>,
    stop: Arc<AtomicBool>,
) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Data(batch, data) => {
                let sent =
                    queue.send_pieces(batch, &data, WRITE_PIECE, |piece| write_waiting(&mut *port, piece, &stop));
                if let Err(e) = sent {
                    queue.failed(format!("the modem: {e}"));
                    stop.store(true, Ordering::Relaxed);
                    return;
                }
            }
            Cmd::Close => return,
        }
    }
}

/// Write all of `data`, waiting while the port takes nothing (a time-out
/// is the modem holding CTS, or a full buffer at a low speed), until the
/// call ends.
fn write_waiting(port: &mut dyn Write, mut data: &[u8], stop: &AtomicBool) -> io::Result<()> {
    while !data.is_empty() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match port.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_codes() {
        assert_eq!(verdict("ATDT5551234\r\r\nCONNECT 33600\r\n"), Some(Verdict::Connect));
        assert_eq!(verdict("ATDT5551234\r\r\nBUSY\r\n"), Some(Verdict::Failed("the line is busy (BUSY)")));
        // Not until the line is whole.
        assert_eq!(verdict("ATDT5551234\r\r\nCONNE"), None);
        assert_eq!(verdict("ATDT5551234\r\r\n"), None);
        assert!(matches!(verdict("\r\nNO DIALTONE\r\n"), Some(Verdict::Failed(_))));
    }

    /// The board's first bytes in the same read as CONNECT are the call's:
    /// a line of them that starts with a result word does not undo it.
    #[test]
    fn the_first_result_decides() {
        let said = "ATDT555TAG\r\r\nCONNECT 33600/ARQ/V34/LAPM/V42BIS\r\n\x1b[2J\r\nNO CARRIER\r\n...just kidding\r\n";
        assert_eq!(verdict(said), Some(Verdict::Connect));
        assert_eq!(verdict("ATDT1\r\r\nCONNECT 2400\r\nBUSY? Never.\r\n"), Some(Verdict::Connect));
        // A modem's progress lines come before it.
        let said = "ATDT1\r\r\nRINGING\r\nCARRIER 28800\r\nPROTOCOL: LAP-M\r\nCONNECT 115200\r\n";
        assert_eq!(verdict(said), Some(Verdict::Connect));
    }

    #[test]
    fn no_carrier_only_on_a_line_of_its_own() {
        assert!(says_no_carrier(b"bye\r\n\r\nNO CARRIER\r\n"));
        assert!(says_no_carrier(b"\r\nNO CARRIER\r\n"));
        // A tagline, and one still being typed.
        assert!(!says_no_carrier(b"I was disconne#@!NO CARRIER\r\n"));
        assert!(!says_no_carrier(b"he said NO CARRIER and left\r\n"));
        assert!(!says_no_carrier(b"\r\nNO CARRIER"));
    }

    /// A port that takes nothing twice (the modem holding the line), then
    /// takes all: everything is written.
    #[test]
    fn a_held_line_is_waited_for() {
        struct Held(u32, Vec<u8>);
        impl Write for Held {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                if self.0 > 0 {
                    self.0 -= 1;
                    return Err(io::ErrorKind::TimedOut.into());
                }
                self.1.extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut port = Held(2, Vec::new());
        write_waiting(&mut port, b"hello", &AtomicBool::new(false)).unwrap();
        assert_eq!(port.1, b"hello");
    }
}
