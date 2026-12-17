//! Interoperability with lrzsz, the `sz`/`rz` most Unix BBSes run, and its
//! XMODEM and YMODEM programs (`sx`/`rx`, `sb`/`rb`).
//!
//! A fake telnet BBS bridges its socket to a real `sz` or `rz` process, so
//! these exercise everything between the wire and the saved file: telnet
//! escaping, transfer detection, the zmodem2 state machines and the cleanup
//! of ZMODEM's trailer from the screen.
//!
//! The binaries are looked up in `$BADTERM_LRZSZ_DIR`, then on `PATH`.
//! Without them the tests are skipped, unless `BADTERM_REQUIRE_LRZSZ` is
//! set (as in CI), which makes a missing lrzsz a failure.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use badterm_core::dialer::Protocol;
use badterm_core::session::{NetEvent, Session, SessionEvent};
use badterm_core::transfer::{Outcome, XyProtocol};

mod common;
use common::bbs::{Line, listen, noise, relay, serve};
use common::*;

fn lrzsz(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("BADTERM_LRZSZ_DIR").map(PathBuf::from).into_iter().collect();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Some(p) = dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()) {
        return Some(p);
    }
    if std::env::var_os("BADTERM_REQUIRE_LRZSZ").is_some() {
        panic!("{name} not found; install lrzsz or set BADTERM_LRZSZ_DIR");
    }
    eprintln!("skipping: {name} (lrzsz) not found");
    None
}

/// A telnet BBS, ENiGMA's kind (BINARY both ways at once), that writes
/// `before`, runs `program` with its stdio bridged to the call, then writes
/// `after`. Its telnet side is its own (see `common::bbs`), not BadTerm's.
/// Returns the program's exit code.
fn bbs(
    listener: TcpListener,
    program: Command,
    before: &'static [u8],
    after: &'static [u8],
) -> thread::JoinHandle<Option<i32>> {
    serve(listener, program, Line::Binary, before, after, Duration::from_secs(30))
}

fn finished(events: &[SessionEvent]) -> Option<&Outcome> {
    events.iter().find_map(|e| match e {
        SessionEvent::TransferFinished(o) => Some(o),
        _ => None,
    })
}

fn screen_text(session: &Session) -> Vec<String> {
    (0..6).map(|y| row(session, y)).collect()
}

fn connect(port: u16, name: &str) -> (Session, mpsc::Receiver<NetEvent>, PathBuf) {
    let cfg = config(name);
    let downloads = cfg.download_dir.clone();
    let (s, rx) = dial(telnet_entry(port), cfg);
    (s, rx, downloads)
}

#[test]
fn download_batch_from_sz() {
    let Some(sz) = lrzsz("sz") else { return };
    let src = temp_dir("lrz-src");
    let (big, big_data) = test_file(&src, "BIGFILE.ZIP", 1_500_000);
    let (small, small_data) = test_file(&src, "readme 1st.txt", 3_000);
    let mut cmd = Command::new(sz);
    cmd.arg(&big).arg(&small);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"Sending 2 files\r\n", b"\r\nBack at the menu");
    let (mut session, rx, downloads) = connect(port, "lrz-dl");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |s, ev| {
        finished(ev).is_some() && s.transfer().is_none() && (0..6).any(|y| row(s, y).contains("menu"))
    });

    assert_eq!(server.join().unwrap(), Some(0), "sz failed");
    let saved = [downloads.join("BIGFILE.ZIP"), downloads.join("readme 1st.txt")];
    assert_eq!(finished(&events), Some(&Outcome::Completed(saved.to_vec())));
    assert_eq!(std::fs::read(&saved[0]).unwrap(), big_data);
    assert_eq!(std::fs::read(&saved[1]).unwrap(), small_data);

    // Only BBS text on screen: sz's "rz\r" prompt is overwritten in place,
    // and no ZMODEM header or "OO" trailer shows up.
    let text = screen_text(&session);
    assert_eq!(text[0], "Sending 2 files");
    assert!(text.iter().any(|l| l == "Back at the menu"), "{text:?}");
    for l in &text {
        assert!(!l.contains("**") && !l.contains("OO") && !l.contains("B00"), "protocol bytes on screen: {text:?}");
    }
}

#[test]
fn upload_batch_to_rz() {
    let Some(rz) = lrzsz("rz") else { return };
    let inbox = temp_dir("lrz-inbox");
    let local = temp_dir("lrz-local");
    let (a, a_data) = test_file(&local, "art.ans", 250_000);
    let (b, b_data) = test_file(&local, "notes.txt", 10);
    let mut cmd = Command::new(rz);
    cmd.current_dir(&inbox);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"Start your upload now\r\n", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, "lrz-ul");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| ev.contains(&SessionEvent::UploadRequested));
    session.start_upload(vec![a.clone(), b.clone()]).unwrap();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());

    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![a, b])));
    assert_eq!(server.join().unwrap(), Some(0), "rz failed");
    assert_eq!(std::fs::read(inbox.join("art.ans")).unwrap(), a_data);
    assert_eq!(std::fs::read(inbox.join("notes.txt")).unwrap(), b_data);
}

/// A ZMODEM upload started before anything on the BBS is receiving (Alt-U
/// at its prompt) starts the BBS's rz, as `sz` does: "rz" and Enter go
/// ahead of the ZRQINIT. The BBS here runs rz when it reads that.
#[test]
fn a_zmodem_upload_starts_the_bbss_rz() {
    let Some(rz) = lrzsz("rz") else { return };
    let inbox = temp_dir("lrz-startrz-inbox");
    let local = temp_dir("lrz-startrz-local");
    let (a, a_data) = test_file(&local, "started.txt", 5_000);
    // Three bytes, exactly: whatever follows is rz's.
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(r#"c=$(dd bs=1 count=3 2>/dev/null); [ "$c" = "$(printf 'rz\r')" ] && exec "$0""#)
        .arg(rz)
        .current_dir(&inbox);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"Command: ", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, "lrz-startrz");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |s, _| row(s, 0) == "Command:");
    session.start_upload(vec![a.clone()]).unwrap();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());

    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![a])));
    assert_eq!(server.join().unwrap(), Some(0), "rz did not start, or failed");
    assert_eq!(std::fs::read(inbox.join("started.txt")).unwrap(), a_data);
}

/// Drive a session from its events alone, as the window does between its
/// ticks: `tick` every so often (or never), and the line's
/// [`NetEvent::Sent`] passed on only if `sent`. Until `done`, or 30 s.
fn drive(
    session: &mut Session,
    rx: &mpsc::Receiver<NetEvent>,
    events: &mut Vec<SessionEvent>,
    tick: Option<Duration>,
    sent: bool,
    mut done: impl FnMut(&[SessionEvent]) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut next_tick = Instant::now();
    while Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(5))
            && (sent || !matches!(ev, NetEvent::Sent))
        {
            session.handle(ev);
        }
        if let Some(every) = tick
            && Instant::now() >= next_tick
        {
            session.tick();
            next_tick = Instant::now() + every;
        }
        events.extend(session.take_events());
        if done(events) {
            return true;
        }
    }
    false
}

/// A ZMODEM upload far bigger than what the line holds at a time (256 KB
/// on a network call) to `rz`: `sent` and `tick` as in [`drive`].
fn big_upload_to_rz(name: &str, tick: Option<Duration>, sent: bool) {
    let Some(rz) = lrzsz("rz") else { return };
    let inbox = temp_dir(&format!("{name}-inbox"));
    let local = temp_dir(&format!("{name}-local"));
    let (big, big_data) = test_file(&local, "big.bin", 3_000_000);
    let mut cmd = Command::new(rz);
    cmd.current_dir(&inbox);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, name);
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| ev.contains(&SessionEvent::UploadRequested));
    session.start_upload(vec![big.clone()]).unwrap();
    let started = Instant::now();
    let ended = drive(&mut session, &rx, &mut events, tick, sent, |ev| finished(ev).is_some());
    let shown = session.transfer().map(|t| t.progress().file_bytes);
    assert!(ended, "the upload stopped at {shown:?} of 3,000,000 bytes after {:?}", started.elapsed());
    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![big])));
    assert_eq!(server.join().unwrap(), Some(0), "rz failed");
    assert_eq!(std::fs::read(inbox.join("big.bin")).unwrap(), big_data);
    let _ = std::fs::remove_dir_all(&local);
    let _ = std::fs::remove_dir_all(&inbox);
}

/// The line tells the upload when it has room again: a big upload streams
/// to the end on the line's events alone, without waiting for a tick.
#[test]
fn a_big_upload_streams_on_the_lines_events() {
    big_upload_to_rz("lrz-big-ev", None, true);
}

/// And should the line drain before the upload asks, the window's next
/// tick (every 267 ms) goes on with it.
#[test]
fn a_big_upload_goes_on_at_the_next_tick() {
    big_upload_to_rz("lrz-big-tick", Some(Duration::from_millis(267)), false);
}

#[test]
fn cancelling_a_download_stops_sz() {
    let Some(sz) = lrzsz("sz") else { return };
    let src = temp_dir("lrz-cancel-src");
    let (big, _) = test_file(&src, "HUGE.ISO", 30_000_000);
    let mut cmd = Command::new(sz);
    cmd.arg(&big);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nTransfer aborted");
    let (mut session, rx, _) = connect(port, "lrz-cancel");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |s, _| s.transfer().is_some_and(|t| t.progress().file_bytes > 0));
    session.cancel_transfer();
    events.extend(session.take_events());
    assert_eq!(finished(&events), Some(&Outcome::Cancelled));

    // sz must notice the cancel and give up rather than run to completion.
    let started = Instant::now();
    pump_until(&mut session, &rx, &mut events, |_, _| server.is_finished());
    assert_ne!(server.join().unwrap(), Some(0), "sz should exit with an error after a cancel");
    assert!(started.elapsed() < Duration::from_secs(15));
    let _ = std::fs::remove_dir_all(&src);
}

/// Call a raw BBS on `port` that sends `file` with `sz` and drops the line
/// after `cut` bytes (None: the whole file); returns the outcome and where
/// a download resumed.
fn call_for(
    bbs_at: &TcpListener,
    sz: &std::path::Path,
    file: &std::path::Path,
    cut: Option<usize>,
    cfg: badterm_core::SessionConfig,
) -> (Option<Outcome>, Option<u64>) {
    let port = bbs_at.local_addr().unwrap().port();
    let listener = bbs_at.try_clone().unwrap();
    let mut cmd = Command::new(sz);
    cmd.arg(file);
    let server = match cut {
        Some(n) => common::bbs::serve_cut(listener, cmd, n),
        None => {
            let h = serve(listener, cmd, Line::Raw, b"", b"", Duration::from_secs(20));
            thread::spawn(move || {
                let _ = h.join();
            })
        }
    };
    let (mut session, rx) = dial(badterm_core::Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, cfg);
    let mut events = Vec::new();
    let mut resumed = None;
    pump_until(&mut session, &rx, &mut events, |s, ev| {
        if let Some(t) = s.transfer() {
            resumed = resumed.or(t.progress().resumed_at);
        }
        finished(ev).is_some()
    });
    session.hang_up();
    server.join().unwrap();
    (finished(&events).cloned(), resumed)
}

#[test]
fn an_interrupted_download_resumes() {
    let Some(sz) = lrzsz("sz") else { return };
    let src = temp_dir("lrz-resume-src");
    let (file, data) = test_file(&src, "PART2.ZIP", 400_000);
    let cfg = config("lrz-resume");
    let downloads = cfg.download_dir.clone();
    let (bbs_at, _) = listen();
    // The line drops part of the way through.
    let (outcome, _) = call_for(&bbs_at, &sz, &file, Some(150_000), cfg.clone());
    assert!(matches!(outcome, Some(Outcome::Failed(_))), "{outcome:?}");
    let have = std::fs::metadata(downloads.join("PART2.ZIP.part")).unwrap().len();
    assert!(have > 50_000, "{have}");
    // Called again, the same BBS sends the same file: it carries on.
    let (outcome, resumed) = call_for(&bbs_at, &sz, &file, None, cfg);
    let saved = downloads.join("PART2.ZIP");
    assert_eq!(outcome, Some(Outcome::Completed(vec![saved.clone()])));
    assert_eq!(resumed, Some(have));
    assert_eq!(std::fs::read(&saved).unwrap(), data);
    assert!(!downloads.join("PART2.ZIP.part").exists());
    assert!(!downloads.join("PART2.ZIP.part.info").exists());
}

/// A `.part` left by one BBS's FILE.ZIP is not the start of another BBS's
/// FILE.ZIP, nor of a newer one: that download starts over.
#[test]
fn a_part_of_another_file_is_not_resumed() {
    let Some(sz) = lrzsz("sz") else { return };
    let src = temp_dir("lrz-other-src");
    let cfg = config("lrz-other");
    let downloads = cfg.download_dir.clone();
    std::fs::create_dir_all(src.join("one")).unwrap();
    std::fs::create_dir_all(src.join("two")).unwrap();
    let first = src.join("one/FILE.ZIP");
    std::fs::write(&first, vec![b'A'; 100_000]).unwrap();
    let second = src.join("two/FILE.ZIP");
    std::fs::write(&second, vec![b'B'; 100_000]).unwrap();
    // Two BBSes: two ports.
    let (one, two) = (listen().0, listen().0);
    let (outcome, _) = call_for(&one, &sz, &first, Some(40_000), cfg.clone());
    assert!(matches!(outcome, Some(Outcome::Failed(_))), "{outcome:?}");
    assert!(downloads.join("FILE.ZIP.part").exists());
    // The other BBS, the same name and size.
    let (outcome, resumed) = call_for(&two, &sz, &second, None, cfg);
    assert!(matches!(outcome, Some(Outcome::Completed(_))), "{outcome:?}");
    assert_eq!(resumed, None);
    assert_eq!(std::fs::read(downloads.join("FILE.ZIP")).unwrap(), vec![b'B'; 100_000]);
}

// XMODEM and YMODEM, against lrzsz's sx/sb (send) and rx/rb (receive).

#[test]
fn download_ymodem_batch_from_sb() {
    let Some(sb) = lrzsz("sb") else { return };
    let src = temp_dir("lrz-sb-src");
    let (big, big_data) = test_file(&src, "GAME.ZIP", 300_000);
    let (small, small_data) = test_file(&src, "file_id.diz", 333);
    let mut cmd = Command::new(sb);
    cmd.arg(&big).arg(&small);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nBack at the menu");
    let (mut session, rx, downloads) = connect(port, "lrz-sb");
    session.start_xy_download(XyProtocol::Ymodem, None).unwrap();
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());

    let saved = [downloads.join("GAME.ZIP"), downloads.join("file_id.diz")];
    assert_eq!(finished(&events), Some(&Outcome::Completed(saved.to_vec())));
    assert_eq!(server.join().unwrap(), Some(0), "sb failed");
    assert_eq!(std::fs::read(&saved[0]).unwrap(), big_data);
    assert_eq!(std::fs::read(&saved[1]).unwrap(), small_data);
}

#[test]
fn download_xmodem_from_sx() {
    let Some(sx) = lrzsz("sx") else { return };
    let src = temp_dir("lrz-sx-src");
    // 1K blocks with CRC, then the original 128-byte blocks with a checksum.
    for (proto, args) in [(XyProtocol::Xmodem1k, &["-k"][..]), (XyProtocol::Xmodem, &[][..])] {
        let (file, data) = test_file(&src, "DOOR.EXE", 20_000);
        let mut cmd = Command::new(&sx);
        cmd.args(args).arg(&file);
        let (listener, port) = listen();
        let server = bbs(listener, cmd, b"", b"");
        let (mut session, rx, downloads) = connect(port, &format!("lrz-sx-{}", proto.name()));
        session.start_xy_download(proto, Some("door.exe".into())).unwrap();
        let mut events = Vec::new();
        pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
        let saved = downloads.join("door.exe");
        assert_eq!(finished(&events), Some(&Outcome::Completed(vec![saved.clone()])), "{}", proto.name());
        assert_eq!(server.join().unwrap(), Some(0), "sx failed ({})", proto.name());
        // XMODEM pads the last block; BadTerm cuts the padding. This data
        // doesn't end in SUB, so the file comes back exactly.
        assert_eq!(std::fs::read(&saved).unwrap(), data, "{}", proto.name());
    }
}

#[test]
fn upload_ymodem_batch_to_rb() {
    let Some(rb) = lrzsz("rb") else { return };
    let inbox = temp_dir("lrz-rb-inbox");
    let local = temp_dir("lrz-rb-local");
    let (a, a_data) = test_file(&local, "upload.zip", 200_000);
    let (b, b_data) = test_file(&local, "note.txt", 5);
    let mut cmd = Command::new(rb);
    cmd.current_dir(&inbox);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, "lrz-rb");
    session.start_xy_upload(XyProtocol::Ymodem, vec![a.clone(), b.clone()]).unwrap();
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());

    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![a, b])));
    assert_eq!(server.join().unwrap(), Some(0), "rb failed");
    assert_eq!(std::fs::read(inbox.join("upload.zip")).unwrap(), a_data);
    assert_eq!(std::fs::read(inbox.join("note.txt")).unwrap(), b_data);
}

/// The BBS's receiver is started first, as the upload picker says, and
/// asks ('C') while the files are being chosen: the upload starts on that
/// ask, not on the next one ten seconds later.
#[test]
fn a_ymodem_upload_starts_on_the_ask_already_sent() {
    let Some(rb) = lrzsz("rb") else { return };
    let inbox = temp_dir("lrz-rb-asked-inbox");
    let local = temp_dir("lrz-rb-asked-local");
    let (a, a_data) = test_file(&local, "asked.zip", 20_000);
    let mut cmd = Command::new(rb);
    cmd.current_dir(&inbox);

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"Command: rb\r\n", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, "lrz-rb-asked");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |s, _| row(s, 1) == "C");
    // The user takes a moment to choose.
    thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    session.start_xy_upload(XyProtocol::Ymodem, vec![a.clone()]).unwrap();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
    let took = started.elapsed();

    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![a])));
    assert!(took < Duration::from_secs(5), "the upload waited for the receiver's next ask: {took:?}");
    assert_eq!(server.join().unwrap(), Some(0), "rb failed");
    assert_eq!(std::fs::read(inbox.join("asked.zip")).unwrap(), a_data);
}

/// The same for XMODEM's checksum receiver, whose ask is a NAK.
#[test]
fn an_xmodem_upload_starts_on_the_nak_already_sent() {
    let Some(rx_bin) = lrzsz("rx") else { return };
    let inbox = temp_dir("lrz-rx-asked-inbox");
    let local = temp_dir("lrz-rx-asked-local");
    let (a, a_data) = test_file(&local, "asked.txt", 3_000);
    let mut cmd = Command::new(rx_bin);
    cmd.arg(inbox.join("asked.txt"));

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"Command: rx\r\n", b"");
    let (mut session, rx, _) = connect(port, "lrz-rx-asked");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |s, _| row(s, 0) == "Command: rx");
    // rx asks at once; a NAK shows nothing.
    let asked = Instant::now() + Duration::from_secs(1);
    pump_until(&mut session, &rx, &mut events, |_, _| Instant::now() > asked);
    let started = Instant::now();
    session.start_xy_upload(XyProtocol::Xmodem, vec![a.clone()]).unwrap();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
    let took = started.elapsed();

    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![a])));
    assert!(took < Duration::from_secs(5), "the upload waited for the receiver's next ask: {took:?}");
    assert_eq!(server.join().unwrap(), Some(0), "rx failed");
    let got = std::fs::read(inbox.join("asked.txt")).unwrap();
    assert_eq!(&got[..a_data.len()], &a_data[..]);
}

#[test]
fn upload_xmodem_to_rx() {
    let Some(rx_bin) = lrzsz("rx") else { return };
    let inbox = temp_dir("lrz-rx-inbox");
    let local = temp_dir("lrz-rx-local");
    let (a, a_data) = test_file(&local, "art.ans", 10_000);
    let mut cmd = Command::new(rx_bin);
    cmd.arg("-c").arg(inbox.join("art.ans"));

    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"");
    let (mut session, rx, _) = connect(port, "lrz-rx");
    session.start_xy_upload(XyProtocol::Xmodem1k, vec![a.clone()]).unwrap();
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());

    assert_eq!(finished(&events), Some(&Outcome::Completed(vec![a])));
    assert_eq!(server.join().unwrap(), Some(0), "rx failed");
    // XMODEM's receiver keeps the padding of the last block.
    let got = std::fs::read(inbox.join("art.ans")).unwrap();
    assert_eq!(&got[..a_data.len()], &a_data[..]);
    assert!(got[a_data.len()..].iter().all(|&b| b == 0x1A), "{} bytes of padding", got.len() - a_data.len());
}

// As real BBSes put it on the wire: CR NUL inside files, BINARY agreed or
// never mentioned, and ZedZap's 8K subpackets.

/// Download `data` as FILE.ZIP from `program` (given the file's path) on a
/// BBS speaking `line`; returns what was saved, if the download finished.
fn download_from(
    label: &str,
    program: &str,
    args: &[&str],
    data: &[u8],
    line: Line,
    xy: Option<XyProtocol>,
) -> Option<Vec<u8>> {
    let tool = lrzsz(program)?;
    let src = temp_dir(&format!("{label}-src"));
    let file = src.join("FILE.ZIP");
    std::fs::write(&file, data).unwrap();
    let mut cmd = Command::new(tool);
    cmd.args(args).arg(&file);
    let (listener, port) = listen();
    let server = serve(listener, cmd, line, b"", b"\r\nMain menu:", Duration::from_secs(20));
    let cfg = config(label);
    let downloads = cfg.download_dir.clone();
    let protocol = if line == Line::Raw { Protocol::Raw } else { Protocol::Telnet };
    let (mut session, rx) = dial(badterm_core::Entry { protocol, ..telnet_entry(port) }, cfg);
    let mut events = Vec::new();
    if let Some(p) = xy {
        session.start_xy_download(p, Some("FILE.ZIP".into())).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && finished(&events).is_none() {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(10)) {
            session.handle(ev);
        }
        session.tick();
        events.extend(session.take_events());
    }
    let outcome = finished(&events).cloned();
    session.hang_up();
    let _ = server.join();
    match outcome {
        Some(Outcome::Completed(_)) => std::fs::read(downloads.join("FILE.ZIP")).ok(),
        other => {
            eprintln!("{label}: {other:?}");
            None
        }
    }
}

#[test]
fn telnet_binary_downloads_keep_cr_nul() {
    if lrzsz("sz").is_none() {
        return;
    }
    let data = noise(300_000, true);
    assert!(data.windows(2).filter(|w| *w == [b'\r', 0]).count() >= 10);
    // ENiGMA's kind of BBS (BINARY agreed), and one that negotiates nothing.
    for line in [Line::Binary, Line::Silent] {
        let got = download_from(&format!("crnul-{line:?}"), "sz", &["-b"], &data, line, None);
        assert!(got.as_deref() == Some(&data[..]), "ZMODEM over {line:?} telnet: the file did not come down whole");
    }
    // YMODEM too, where lrzsz comes with sb (Homebrew's has only sz and rz).
    if lrzsz("sb").is_some() {
        let got = download_from("crnul-ymodem", "sb", &["-k"], &data, Line::Binary, Some(XyProtocol::Ymodem));
        assert!(got.as_deref() == Some(&data[..]), "YMODEM over telnet: the file did not come down whole");
    }
}

#[test]
fn zedzap_downloads() {
    if lrzsz("sz").is_none() {
        return;
    }
    let data = noise(400_000, false);
    // ENiGMA's own `sz --zmodem --try-8k --binary`, and 4K.
    for (label, try_big) in [("zedzap-8k", "--try-8k"), ("zedzap-4k", "--try-4k")] {
        let got = download_from(label, "sz", &[try_big, "--binary"], &data, Line::Binary, None);
        assert!(got.as_deref() == Some(&data[..]), "{label}: the file did not come down whole");
    }
}

/// Synchronet's SEXYZ, as ENiGMA runs it by default (`sexyz -telnet -8 sz`),
/// when it is installed.
#[test]
fn sexyz_downloads() {
    let Some(sexyz) =
        std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("sexyz")).find(|p| p.is_file()))
    else {
        eprintln!("skipping: sexyz not found");
        return;
    };
    let data = noise(300_000, true);
    for (label, args) in [("sexyz-telnet-8k", &["-telnet", "-8", "sz"][..]), ("sexyz-telnet", &["-telnet", "sz"][..])] {
        let src = temp_dir(&format!("{label}-src"));
        std::fs::write(src.join("FILE.ZIP"), &data).unwrap();
        let mut cmd = Command::new(&sexyz);
        cmd.args(args).arg(src.join("FILE.ZIP"));
        let (listener, port) = listen();
        let server = relay(listener, cmd, true, Duration::from_secs(25));
        let cfg = config(label);
        let downloads = cfg.download_dir.clone();
        let (mut session, rx) = dial(telnet_entry(port), cfg);
        let mut events = Vec::new();
        pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
        assert!(matches!(finished(&events), Some(Outcome::Completed(_))), "{label}: {:?}", finished(&events));
        assert!(std::fs::read(downloads.join("FILE.ZIP")).ok() == Some(data.clone()), "{label}: not whole");
        session.hang_up();
        assert_eq!(server.join().unwrap(), Some(0), "{label}: sexyz failed");
    }
}

/// Download `FILE.ZIP`, dated 1994 on the BBS, by `program`; returns the
/// date of the file saved.
fn download_dated(label: &str, program: &str, args: &[&str], xy: Option<XyProtocol>) -> Option<std::time::SystemTime> {
    let tool = lrzsz(program)?;
    let src = temp_dir(&format!("{label}-src"));
    let file = src.join("FILE.ZIP");
    std::fs::write(&file, noise(20_000, false)).unwrap();
    let old = std::time::UNIX_EPOCH + Duration::from_secs(760_000_000);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(old).unwrap();
    let mut cmd = Command::new(tool);
    cmd.args(args).arg(&file);
    let (listener, port) = listen();
    let server = serve(listener, cmd, Line::Raw, b"", b"", Duration::from_secs(20));
    let cfg = config(label);
    let downloads = cfg.download_dir.clone();
    let (mut session, rx) = dial(badterm_core::Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, cfg);
    if let Some(p) = xy {
        session.start_xy_download(p, None).unwrap();
    }
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
    assert!(matches!(finished(&events), Some(Outcome::Completed(_))), "{label}: {:?}", finished(&events));
    session.hang_up();
    let _ = server.join();
    std::fs::metadata(downloads.join("FILE.ZIP")).unwrap().modified().ok()
}

#[test]
fn downloads_keep_their_dates() {
    let old = std::time::UNIX_EPOCH + Duration::from_secs(760_000_000);
    for (label, program, args, xy) in
        [("date-zmodem", "sz", &["-b"][..], None), ("date-ymodem", "sb", &["-k"][..], Some(XyProtocol::Ymodem))]
    {
        if let Some(date) = download_dated(label, program, args, xy) {
            assert_eq!(date, old, "{label}");
        }
    }
}

/// `rz --protect` keeps a file it has: BadTerm says so, rather than that it
/// was uploaded.
#[test]
fn an_upload_the_bbs_refuses_is_not_reported_as_sent() {
    let Some(rz) = lrzsz("rz") else { return };
    let inbox = temp_dir("lrz-refuse-inbox");
    let local = temp_dir("lrz-refuse-local");
    let (a, _) = test_file(&local, "a.txt", 20_000);
    let (b, b_data) = test_file(&local, "b.txt", 3_000);
    std::fs::write(inbox.join("a.txt"), b"the BBS's own").unwrap();
    let mut cmd = Command::new(rz);
    cmd.arg("--protect").current_dir(&inbox);
    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, "lrz-refuse");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| ev.contains(&SessionEvent::UploadRequested));
    session.start_upload(vec![a.clone(), b.clone()]).unwrap();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
    assert_eq!(finished(&events), Some(&Outcome::Refused { sent: vec![b], refused: vec![a] }));
    let _ = server.join();
    assert_eq!(std::fs::read(inbox.join("a.txt")).unwrap(), b"the BBS's own");
    assert_eq!(std::fs::read(inbox.join("b.txt")).unwrap(), b_data);
}

/// A YMODEM download whose line drops is not left under the file's own
/// name, where it would pass for the whole file.
#[test]
fn a_dropped_ymodem_download_stays_a_part() {
    let Some(sb) = lrzsz("sb") else { return };
    let src = temp_dir("lrz-drop-src");
    std::fs::write(src.join("GAME.ZIP"), noise(3_000_000, false)).unwrap();
    let (listener, port) = listen();
    let mut cmd = Command::new(sb);
    cmd.arg("-k").arg(src.join("GAME.ZIP"));
    let server = common::bbs::serve_cut(listener, cmd, 60_000);
    let cfg = config("lrz-drop");
    let downloads = cfg.download_dir.clone();
    let (mut session, rx) = dial(badterm_core::Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, cfg);
    session.start_xy_download(XyProtocol::Ymodem, None).unwrap();
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
    assert!(matches!(finished(&events), Some(Outcome::Failed(_))));
    server.join().unwrap();
    assert!(!downloads.join("GAME.ZIP").exists(), "a cut-off download under the file's own name");
    assert!(downloads.join("GAME.ZIP.part").exists());
}

/// Files that cannot be saved here (the download folder cannot be made:
/// a file has its name) are skipped, as SyncTERM skips them, and `sz` goes
/// on to the end of its batch: the BBS is back at its menu, not stuck in
/// `sz` waiting for an answer it threw away.
#[test]
fn a_download_that_cannot_be_saved_is_skipped_and_sz_ends() {
    let Some(sz) = lrzsz("sz") else { return };
    let src = temp_dir("lrz-nosave-src");
    let (one, _) = test_file(&src, "mid.bin", 60_000);
    let (two, _) = test_file(&src, "small.txt", 3_000);
    let mut cmd = Command::new(sz);
    cmd.arg(&one).arg(&two);
    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nBack at the menu");
    let (mut session, rx, downloads) = connect(port, "lrz-nosave");
    std::fs::create_dir_all(downloads.parent().unwrap()).unwrap();
    std::fs::write(&downloads, b"not a folder").unwrap();
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |s, ev| {
        finished(ev).is_some() && (0..6).any(|y| row(s, y).contains("menu"))
    });
    let Some(Outcome::Skipped { done, skipped }) = finished(&events) else { panic!("{events:?}") };
    assert!(done.is_empty());
    let names: Vec<&str> = skipped.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["mid.bin", "small.txt"]);
    assert_eq!(server.join().unwrap(), Some(0), "sz did not end its batch");
    for l in screen_text(&session) {
        assert!(!l.contains("mid.bin") && !l.contains("**"), "the ZFILE shown as text: {l:?}");
    }
}

/// A file in an upload batch that cannot be read is passed over, and the
/// rest go, as with SyncTERM. (Unix: a file made unreadable by its mode.)
#[cfg(unix)]
#[test]
fn an_unreadable_file_in_an_upload_batch_is_passed_over() {
    use std::os::unix::fs::PermissionsExt;
    let Some(rz) = lrzsz("rz") else { return };
    let inbox = temp_dir("lrz-unread-inbox");
    let local = temp_dir("lrz-unread-local");
    let (a, a_data) = test_file(&local, "a.txt", 4_000);
    let (b, _) = test_file(&local, "b.txt", 5_000);
    let (c, c_data) = test_file(&local, "c.txt", 6_000);
    std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&b).is_ok() {
        eprintln!("skipping: b.txt is readable by this user (root?)");
        return;
    }
    let mut cmd = Command::new(rz);
    cmd.current_dir(&inbox);
    let (listener, port) = listen();
    let server = bbs(listener, cmd, b"", b"\r\nThanks!");
    let (mut session, rx, _) = connect(port, "lrz-unread");
    let mut events = Vec::new();
    pump_until(&mut session, &rx, &mut events, |_, ev| ev.contains(&SessionEvent::UploadRequested));
    session.start_upload(vec![a.clone(), b.clone(), c.clone()]).unwrap();
    pump_until(&mut session, &rx, &mut events, |_, ev| finished(ev).is_some());
    let Some(Outcome::Skipped { done, skipped }) = finished(&events) else { panic!("{events:?}") };
    assert_eq!(done, &vec![a, c]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].0, "b.txt");
    assert_eq!(server.join().unwrap(), Some(0), "rz failed");
    assert_eq!(std::fs::read(inbox.join("a.txt")).unwrap(), a_data);
    assert_eq!(std::fs::read(inbox.join("c.txt")).unwrap(), c_data);
    assert!(!inbox.join("b.txt").exists());
}
