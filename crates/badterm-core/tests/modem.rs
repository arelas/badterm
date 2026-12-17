//! Dialing out through a modem: a fake Hayes modem on the other side of a
//! pseudo-terminal answers the init string and the dial, connects, passes
//! data, and drops the carrier.
//!
//! Linux only: macOS pseudo-terminals refuse the serial port settings
//! (`ENOTTY`, "Not a typewriter") that real serial ports and Linux
//! pseudo-terminals take, and Windows has none.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use badterm_core::dialer::{Entry, Protocol};
use badterm_core::modem::{FlowControl, ModemConfig};
use badterm_core::session::{ConnectOptions, NetEvent, spawn_connection};
use serialport::{SerialPort, TTYPort};

/// A modem that answers each command line with `answer(line)`, then, once
/// connected, sends `banner`, echoes what it gets in capitals until "bye",
/// and hangs up.
fn fake_modem(
    mut port: TTYPort,
    answer: fn(&str) -> &'static str,
    banner: &'static [u8],
) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        port.set_timeout(Duration::from_secs(10)).unwrap();
        let mut commands = Vec::new();
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            if port.read(&mut byte).unwrap_or(0) == 0 {
                return commands;
            }
            // Echo, as modems do.
            port.write_all(&byte).unwrap();
            if byte[0] != b'\r' {
                line.push(byte[0]);
                continue;
            }
            let cmd = String::from_utf8_lossy(&line).trim().to_string();
            line.clear();
            commands.push(cmd.clone());
            let reply = answer(&cmd);
            port.write_all(format!("\r\n{reply}\r\n").as_bytes()).unwrap();
            if reply.starts_with("CONNECT") {
                break;
            }
            if reply != "OK" {
                // Stay on the line until the reply has been read.
                thread::sleep(Duration::from_millis(500));
                return commands;
            }
        }
        port.write_all(banner).unwrap();
        let mut got = Vec::new();
        while !got.ends_with(b"bye") {
            let mut buf = [0u8; 64];
            let n = port.read(&mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
            port.write_all(&buf[..n].to_ascii_uppercase()).unwrap();
        }
        thread::sleep(Duration::from_millis(200));
        port.write_all(b"\r\nNO CARRIER\r\n").unwrap();
        thread::sleep(Duration::from_millis(500));
        commands
    })
}

fn dial(device: String, number: &str) -> mpsc::Receiver<NetEvent> {
    dial_with(device, number, Arc::default())
}

/// [`dial`], with the flag that hangs the call up.
fn dial_with(device: String, number: &str, cancel: Arc<AtomicBool>) -> mpsc::Receiver<NetEvent> {
    let entry = Entry { protocol: Protocol::Modem, host: number.into(), port: 0, ..Entry::default() };
    let opts = ConnectOptions {
        cols: 80,
        rows: 25,
        known_hosts: std::env::temp_dir().join("badterm-modem-known_hosts"),
        ssh_agent: false,
        ssh_key_dir: None,
        modem: ModemConfig { device, speed: 115_200, flow: FlowControl::None, ..ModemConfig::default() },
        cancel,
    };
    let (tx, rx) = mpsc::channel();
    spawn_connection(&entry, &opts, move |ev| {
        let _ = tx.send(ev);
    });
    rx
}

fn next(rx: &mpsc::Receiver<NetEvent>) -> NetEvent {
    rx.recv_timeout(Duration::from_secs(20)).expect("an event from the modem thread")
}

#[test]
fn dials_connects_and_notices_the_carrier_drop() {
    let (master, slave) = TTYPort::pair().unwrap();
    let modem = fake_modem(
        master,
        |cmd| match cmd {
            "ATZ" => "OK",
            "ATDT555-1234" => "CONNECT 33600",
            _ => "ERROR",
        },
        b"Welcome to the BBS\r\n",
    );
    let rx = dial(slave.name().unwrap(), "555-1234");
    let mut shown = Vec::new();
    let mut writer = loop {
        match next(&rx) {
            NetEvent::Data(d) => shown.extend(d),
            NetEvent::Connected(w) => break w,
            NetEvent::Notice(_) => {}
            other => panic!("before connecting: {other:?}"),
        }
    };
    // The dialing showed on the terminal, as it would have.
    let text = String::from_utf8_lossy(&shown).into_owned();
    assert!(text.contains("ATDT555-1234") && text.contains("CONNECT 33600"), "{text:?}");
    writer.write_all(b"hello bye").unwrap();
    let mut after = Vec::new();
    let closed = loop {
        match next(&rx) {
            NetEvent::Data(d) => after.extend(d),
            NetEvent::Closed(why) => break why,
            other => panic!("while connected: {other:?}"),
        }
    };
    // The banner may come with the CONNECT, or after it.
    shown.extend(after);
    let text = String::from_utf8_lossy(&shown).into_owned();
    assert!(text.contains("Welcome to the BBS") && text.contains("HELLO BYE"), "{text:?}");
    assert_eq!(closed, None, "the carrier dropped: a normal end");
    assert_eq!(modem.join().unwrap(), ["ATZ", "ATDT555-1234"]);
    drop(slave);
}

#[test]
fn a_busy_line_is_reported_for_redialing() {
    let (master, slave) = TTYPort::pair().unwrap();
    let modem = fake_modem(master, |cmd| if cmd == "ATZ" { "OK" } else { "BUSY" }, b"");
    let rx = dial(slave.name().unwrap(), "5551234");
    let why = loop {
        match next(&rx) {
            NetEvent::Closed(why) => break why,
            NetEvent::Connected(_) => panic!("a busy line connected"),
            _ => {}
        }
    };
    // "connecting to" is what makes a session worth redialing.
    assert_eq!(why.as_deref(), Some("connecting to 5551234: the line is busy (BUSY)"));
    modem.join().unwrap();
    drop(slave);
}

/// A modem that answers ATZ and CONNECTs, then sends `after`, takes
/// nothing for `hold`, and then collects what it gets for a second. It
/// hands back its end of the line, still up.
fn connecting_modem(mut port: TTYPort, after: &'static [u8], hold: Duration) -> thread::JoinHandle<(Vec<u8>, TTYPort)> {
    thread::spawn(move || {
        port.set_timeout(Duration::from_secs(5)).unwrap();
        let mut b = [0u8; 64];
        for reply in ["\r\nOK\r\n", "\r\nCONNECT 2400\r\n"] {
            let mut said = Vec::new();
            while !said.ends_with(b"\r") {
                let n = port.read(&mut b).unwrap_or(0);
                if n == 0 {
                    return (said, port);
                }
                said.extend_from_slice(&b[..n]);
            }
            port.write_all(reply.as_bytes()).unwrap();
        }
        port.write_all(after).unwrap();
        thread::sleep(hold);
        let mut got = Vec::new();
        port.set_timeout(Duration::from_millis(1000)).unwrap();
        let mut big = [0u8; 4096];
        while let Ok(n) = port.read(&mut big) {
            if n == 0 {
                break;
            }
            got.extend_from_slice(&big[..n]);
        }
        (got, port)
    })
}

/// A modem that holds the line (takes nothing) for two seconds while 20 KB
/// are sent: the call stays up and every byte arrives.
#[test]
fn a_modem_that_holds_the_line_keeps_the_call() {
    let (master, slave) = TTYPort::pair().unwrap();
    let modem = connecting_modem(master, b"", Duration::from_secs(2));
    let rx = dial(slave.name().unwrap(), "5551234");
    let mut writer = loop {
        match next(&rx) {
            NetEvent::Connected(w) => break w,
            NetEvent::Closed(why) => panic!("closed: {why:?}"),
            _ => {}
        }
    };
    let sent: Vec<u8> = (0..20_480u32).map(|i| (i % 251) as u8).collect();
    for piece in sent.chunks(1024) {
        writer.write_all(piece).unwrap();
    }
    let (got, line) = modem.join().unwrap();
    assert_eq!(got.len(), sent.len());
    assert!(got == sent);
    // Still up: nothing but data and notices came.
    while let Ok(ev) = rx.try_recv() {
        assert!(!matches!(ev, NetEvent::Closed(_)), "{ev:?}");
    }
    writer.shutdown();
    drop((line, slave));
}

/// NO CARRIER in a tagline is not the modem's word.
#[test]
fn no_carrier_in_a_tagline_does_not_end_the_call() {
    let (master, slave) = TTYPort::pair().unwrap();
    let joke = b"... I was disconne#@!NO CARRIER\r\n * Origin: a tagline\r\nMain menu: ";
    // The modem stays on the line well past the time watched.
    let modem = connecting_modem(master, joke, Duration::from_millis(4000));
    let rx = dial(slave.name().unwrap(), "5551234");
    let started = Instant::now();
    let mut writer = None;
    while started.elapsed() < Duration::from_millis(2500) {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(NetEvent::Connected(w)) => writer = Some(w),
            Ok(NetEvent::Closed(why)) => panic!("the call ended: {why:?}"),
            _ => {}
        }
    }
    writer.expect("connected").shutdown();
    let _ = modem.join();
    drop(slave);
}

/// Hanging up while the modem dials stops it: a CR ends the dial, and the
/// port is let go.
#[test]
fn hanging_up_while_dialling_stops_the_modem() {
    let (mut master, slave) = TTYPort::pair().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let rx = dial_with(slave.name().unwrap(), "5551234", cancel.clone());
    master.set_timeout(Duration::from_secs(5)).unwrap();
    let mut said = Vec::new();
    let mut b = [0u8; 64];
    while !said.ends_with(b"ATZ\r") {
        let n = master.read(&mut b).unwrap();
        said.extend_from_slice(&b[..n]);
    }
    master.write_all(b"\r\nOK\r\n").unwrap();
    said.clear();
    while !said.ends_with(b"5551234\r") {
        let n = master.read(&mut b).unwrap();
        said.extend_from_slice(&b[..n]);
    }
    // The phone rings; the caller hangs up.
    thread::sleep(Duration::from_millis(300));
    cancel.store(true, Ordering::Relaxed);
    let hung_up = Instant::now();
    master.set_timeout(Duration::from_millis(500)).unwrap();
    let n = master.read(&mut b).unwrap_or(0);
    assert_eq!(&b[..n], b"\r", "the modem was told nothing");
    assert!(hung_up.elapsed() < Duration::from_millis(300));
    let closed = loop {
        if let NetEvent::Closed(why) = rx.recv_timeout(Duration::from_secs(1)).expect("the dialling thread ended") {
            break why;
        }
    };
    assert!(closed.is_some());
    drop(slave);
}
