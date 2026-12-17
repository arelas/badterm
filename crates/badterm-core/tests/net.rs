//! Calls as real BBSes answer them, on loopback: SSH servers with old
//! encryption or three tries, telnet's first requests, a BBS that hangs up
//! with keys unread, and an upload to a BBS that reads slowly.

use std::borrow::Cow;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use badterm_core::Entry;
use badterm_core::dialer::Protocol;
use badterm_core::session::{NetEvent, PromptKind, Session, SessionEvent, State};
use badterm_core::telnet::{DO, IAC, SB, SE, WILL, opt};
use badterm_core::transfer::Outcome;
use russh::keys::PrivateKey;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{self, Auth, Msg, Server as _, Session as ServerSession, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet, Preferred, cipher, kex, mac};

mod common;
use common::bbs::{collect, listen};
use common::*;

/// An SSH BBS that takes the password "secret" and, like Synchronet and
/// ENiGMA, hangs up at the third failed login, keys included.
#[derive(Clone, Default)]
struct Bbs {
    failed: usize,
    keys_seen: Arc<AtomicUsize>,
    /// After its welcome, this many bytes as fast as SSH takes them, then
    /// "THE END" at the top of the screen.
    flood: usize,
}

impl server::Server for Bbs {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}

impl Bbs {
    fn refuse(&mut self) -> Result<Auth, russh::Error> {
        self.failed += 1;
        if self.failed >= 3 {
            return Err(russh::Error::Disconnect);
        }
        let m = [MethodKind::PublicKey, MethodKind::Password];
        Ok(Auth::Reject { proceed_with_methods: Some(MethodSet::from(&m[..])), partial_success: false })
    }
}

impl server::Handler for Bbs {
    type Error = russh::Error;
    async fn auth_none(&mut self, _: &str) -> Result<Auth, Self::Error> {
        let m = [MethodKind::PublicKey, MethodKind::Password];
        Ok(Auth::Reject { proceed_with_methods: Some(MethodSet::from(&m[..])), partial_success: false })
    }
    async fn auth_password(&mut self, _: &str, p: &str) -> Result<Auth, Self::Error> {
        if p == "secret" { Ok(Auth::Accept) } else { self.refuse() }
    }
    async fn auth_publickey_offered(&mut self, _: &str, _: server::PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        self.keys_seen.fetch_add(1, SeqCst);
        self.refuse()
    }
    async fn auth_publickey(&mut self, _: &str, _: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        self.refuse()
    }
    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut ServerSession,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn shell_request(&mut self, ch: ChannelId, s: &mut ServerSession) -> Result<(), Self::Error> {
        s.channel_success(ch)?;
        s.data(ch, b"Welcome\r\n".to_vec())?;
        if self.flood > 0 {
            let handle = s.handle();
            let flood = self.flood;
            tokio::spawn(async move {
                for _ in 0..flood.div_ceil(32 * 1024) {
                    if handle.data(ch, vec![b'x'; 32 * 1024]).await.is_err() {
                        return;
                    }
                }
                let _ = handle.data(ch, b"\x1b[2J\x1b[HTHE END".to_vec()).await;
            });
        }
        Ok(())
    }
}

fn start(bbs: Bbs, preferred: Preferred) -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    l.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let cfg = Arc::new(server::Config {
                keys: vec![PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]))],
                auth_rejection_time: Duration::from_millis(10),
                auth_rejection_time_initial: Some(Duration::ZERO),
                preferred,
                ..Default::default()
            });
            let l = tokio::net::TcpListener::from_std(l).unwrap();
            let mut b = bbs;
            let _ = b.run_on_socket(cfg, &l).await;
        });
    });
    port
}

fn ssh(port: u16) -> Entry {
    Entry {
        host: "127.0.0.1".into(),
        port,
        protocol: Protocol::Ssh,
        username: "sysop".into(),
        password: "secret".into(),
        ..Entry::default()
    }
}

/// Run the session until `done` or `ms` pass; whether `done` came true.
fn run_for(
    s: &mut Session,
    rx: &mpsc::Receiver<NetEvent>,
    ev: &mut Vec<SessionEvent>,
    ms: u64,
    mut done: impl FnMut(&Session, &[SessionEvent]) -> bool,
) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(10)) {
            s.handle(e);
        }
        s.tick();
        ev.extend(s.take_events());
        if done(s, ev) {
            return true;
        }
    }
    false
}

/// A fast line over SSH (a shell printing a big file): the call reads no
/// further ahead of what the terminal has taken than a limit, and SSH's own
/// window holds the server back; all of it still comes, once taken.
#[test]
fn a_fast_ssh_line_is_read_no_further_ahead_than_is_taken() {
    let port = start(Bbs { flood: 4_000_000, ..Bbs::default() }, Preferred::default());
    let (mut s, rx) = dial(ssh(port), config("net-ssh-flood"));
    let mut ev = Vec::new();
    assert!(run_for(&mut s, &rx, &mut ev, 8000, |s, _| row(s, 0) == "Welcome"), "{:?}", s.error);
    // Nothing is taken for a second.
    thread::sleep(Duration::from_secs(1));
    let waiting: Vec<NetEvent> = rx.try_iter().collect();
    let ahead: usize = waiting.iter().map(|e| if let NetEvent::Data(d) = e { d.len() } else { 0 }).sum();
    assert!(ahead > 0 && ahead <= 512 * 1024, "{ahead} bytes read and not taken");
    for e in waiting {
        s.handle(e);
    }
    assert!(run_for(&mut s, &rx, &mut ev, 20_000, |s, _| row(s, 0) == "THE END"));
    s.hang_up();
}

/// Three keys in the key folder and the right password stored: the
/// password must still get its turn before the BBS's third failure.
#[test]
fn keys_never_use_up_the_tries() {
    for agent in [false, true] {
        let bbs = Bbs::default();
        let keys = bbs.keys_seen.clone();
        let port = start(bbs, Preferred::default());
        let mut cfg = config(&format!("net-keys-{agent}"));
        let dir = cfg.known_hosts.with_file_name("dot-ssh");
        std::fs::create_dir_all(&dir).unwrap();
        for (i, name) in ["id_ed25519", "id_ecdsa", "id_rsa"].iter().enumerate() {
            PrivateKey::from(Ed25519Keypair::from_seed(&[40 + i as u8; 32]))
                .write_openssh_file(dir.join(name), LineEnding::LF)
                .unwrap();
        }
        cfg.ssh_key_dir = Some(dir);
        let (mut s, rx) = dial(Entry { ssh_agent: agent, ..ssh(port) }, cfg);
        let mut ev = Vec::new();
        run_for(&mut s, &rx, &mut ev, 8000, |s, _| s.state == State::Closed || row(s, 0) == "Welcome");
        assert_eq!(row(&s, 0), "Welcome", "asking for keys: {agent}; {:?}", s.error);
        // Keys only where the entry asks, and two at most.
        assert_eq!(keys.load(SeqCst), if agent { 2 } else { 0 });
        s.hang_up();
    }
}

/// Servers with nothing newer than CBC ciphers (Mystic's cryptlib) or
/// SHA-1 key exchange: they connect, and say so; a modern one stays modern.
#[test]
fn old_ssh_servers() {
    let old = Preferred {
        kex: Cow::Borrowed(&[kex::DH_G14_SHA1]),
        cipher: Cow::Borrowed(&[cipher::AES_128_CBC]),
        mac: Cow::Borrowed(&[mac::HMAC_SHA1]),
        ..Preferred::default()
    };
    let cbc_only =
        Preferred { cipher: Cow::Borrowed(&[cipher::AES_128_CBC, cipher::AES_256_CBC]), ..Preferred::default() };
    for (what, p, told) in [
        ("group14-sha1, aes128-cbc, hmac-sha1", old, Some("aes128-cbc")),
        ("only CBC", cbc_only, Some("aes256-cbc")),
        ("today's", Preferred::default(), None),
    ] {
        let port = start(Bbs::default(), p);
        let (mut s, rx) = dial(ssh(port), config("net-old"));
        let mut ev = Vec::new();
        run_for(&mut s, &rx, &mut ev, 8000, |s, _| s.state == State::Closed || row(s, 0) == "Welcome");
        assert_eq!(row(&s, 0), "Welcome", "{what}: {:?}", s.error);
        let notice = ev.iter().find_map(|e| match e {
            SessionEvent::Notice(n) if n.starts_with("Old encryption") => Some(n.clone()),
            _ => None,
        });
        match told {
            Some(name) => assert!(notice.as_deref().is_some_and(|n| n.contains(name)), "{what}: {notice:?}"),
            None => assert_eq!(notice, None, "{what}"),
        }
        s.hang_up();
    }
}

/// BadTerm asks for its telnet options first, as SyncTERM does, and a C64
/// entry calls itself PETSCII.
#[test]
fn first_requests_and_terminal_name() {
    let (l, port) = listen();
    let bbs = thread::spawn(move || {
        let (mut sock, _) = l.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(800))).unwrap();
        let mut b = [0u8; 200];
        let n = sock.read(&mut b).unwrap_or(0);
        let first = b[..n].to_vec();
        sock.write_all(&[IAC, DO, opt::TTYPE, IAC, SB, opt::TTYPE, 1, IAC, SE]).unwrap();
        (first, collect(&mut sock, Duration::from_millis(800)))
    });
    let e = Entry { encoding: badterm_core::Encoding::Petscii, ..telnet_entry(port) };
    let (mut s, rx) = dial(e, config("net-first"));
    let mut ev = Vec::new();
    run_for(&mut s, &rx, &mut ev, 2000, |_, _| bbs.is_finished());
    let (first, then) = bbs.join().unwrap();
    assert_eq!(
        first,
        [IAC, WILL, opt::SGA, IAC, DO, opt::SGA, IAC, WILL, opt::BINARY, IAC, DO, opt::BINARY, IAC, DO, opt::ECHO]
    );
    let mut ttype = vec![IAC, SB, opt::TTYPE, 0];
    ttype.extend_from_slice(b"PETSCII");
    assert!(then.windows(ttype.len()).any(|w| w == ttype), "{then:?}");
    s.hang_up();
}

/// A BBS that says goodbye and closes with typed keys unread sends a reset:
/// the call ended, it did not fail.
#[test]
fn a_reset_at_the_end_is_not_a_failure() {
    let (l, port) = listen();
    thread::spawn(move || {
        let (mut sock, _) = l.accept().unwrap();
        sock.write_all(b"Goodbye!\r\n").unwrap();
        thread::sleep(Duration::from_millis(400));
        drop(sock);
    });
    let (mut s, rx) = dial(Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, config("net-rst"));
    let mut ev = Vec::new();
    run_for(&mut s, &rx, &mut ev, 200, |_, _| false);
    s.send(b"g\r");
    assert!(run_for(&mut s, &rx, &mut ev, 3000, |s, _| s.state == State::Closed));
    assert_eq!(s.error, None);
    assert_eq!(row(&s, 0), "Goodbye!");
}

/// A ZMODEM hex header: its type and four bytes (a position, or flags).
fn zhex(kind: u8, arg: u32) -> Vec<u8> {
    let mut raw = vec![kind];
    raw.extend(arg.to_le_bytes());
    let crc = badterm_core::xmodem::crc16(&raw);
    raw.extend(crc.to_be_bytes());
    let mut out = b"**\x18B".to_vec();
    for b in raw {
        out.extend(format!("{b:02x}").bytes());
    }
    out.extend_from_slice(b"\r\x8a\x11");
    out
}

/// An upload to a BBS that reads about 1 MB a second: nothing BadTerm
/// does for it may hold the window (each call returns at once), its
/// progress stays near the line, and Esc reaches the BBS long before the
/// rest of the file would have. (Not within a second: what the BBS's own
/// system has taken in, a megabyte or so here, is between, and only
/// BadTerm's side, its queue and the send buffer it asks of the system,
/// is BadTerm's to bound.
/// 1.0.0 met a second only because its uploads stopped after 256 KB.)
#[test]
fn an_upload_to_a_slow_bbs_does_not_hold_the_window() {
    let dir = temp_dir("net-slow");
    std::fs::write(dir.join("BIG.ISO"), common::bbs::noise(16 << 20, false)).unwrap();
    let (l, port) = listen();
    let bbs = thread::spawn(move || {
        let (mut sock, _) = l.accept().unwrap();
        sock.write_all(&zhex(1, 0x2300_0000)).unwrap();
        let mut b = vec![0u8; 100_000];
        let _ = sock.read(&mut b).unwrap();
        thread::sleep(Duration::from_millis(100));
        sock.write_all(&zhex(9, 0)).unwrap();
        // 1 MB/s, until the cancel shows up.
        let (mut total, mut cans, mut cancel_at) = (0, 0, None);
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        while cancel_at.is_none() {
            match sock.read(&mut b) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total += n;
                    for &c in &b[..n] {
                        cans = if c == 0x18 { cans + 1 } else { 0 };
                        if cans >= 5 {
                            cancel_at = Some(Instant::now());
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        (total, cancel_at)
    });
    let (mut s, rx) = dial(Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, config("net-slowc"));
    let mut ev = Vec::new();
    assert!(run_for(&mut s, &rx, &mut ev, 3000, |_, e| e.contains(&SessionEvent::UploadRequested)));
    let mut longest = Duration::ZERO;
    let t = Instant::now();
    s.start_upload(vec![dir.join("BIG.ISO")]).unwrap();
    longest = longest.max(t.elapsed());
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(10)) {
            let t = Instant::now();
            s.handle(e);
            longest = longest.max(t.elapsed());
        }
        let t = Instant::now();
        s.tick();
        longest = longest.max(t.elapsed());
    }
    assert!(longest < Duration::from_millis(100), "the window was held for {longest:?}");
    let progress = s.transfer().unwrap().progress().file_bytes;
    assert!(progress < 6 << 20, "progress says {progress} after 3 s at 1 MB/s");
    let cancelled = Instant::now();
    s.cancel_transfer();
    assert!(cancelled.elapsed() < Duration::from_millis(100));
    assert!(matches!(s.take_events().last(), Some(SessionEvent::TransferFinished(Outcome::Cancelled))));
    let (_, cancel_at) = bbs.join().unwrap();
    let took = cancel_at.expect("the BBS never saw the cancel").duration_since(cancelled);
    // The rest of the file would take twelve seconds more.
    assert!(took < Duration::from_secs(4), "the cancel reached the BBS after {took:?}");
    s.hang_up();
}

/// The user name is asked for, for an SSH entry without one.
#[test]
fn the_ssh_user_is_asked_for() {
    let port = start(Bbs::default(), Preferred::default());
    let (mut s, rx) = dial(Entry { username: String::new(), ..ssh(port) }, config("net-user"));
    let mut ev = Vec::new();
    assert!(run_for(&mut s, &rx, &mut ev, 5000, |s, _| s.auth_prompt().is_some()));
    assert_eq!(s.auth_prompt().unwrap().kind, PromptKind::User);
    s.answer_prompt(Some("new".into()));
    assert!(run_for(&mut s, &rx, &mut ev, 5000, |s, _| row(s, 0) == "Welcome"));
}

/// A BBS that sends each step after its pause, and returns what it got.
fn scripted(steps: Vec<(u64, Vec<u8>)>, linger_ms: u64) -> (u16, thread::JoinHandle<Vec<u8>>) {
    let (l, port) = listen();
    let h = thread::spawn(move || {
        let (mut sock, _) = l.accept().unwrap();
        let mut reader = sock.try_clone().unwrap();
        let got = thread::spawn(move || collect(&mut reader, Duration::from_secs(60)));
        for (ms, data) in steps {
            thread::sleep(Duration::from_millis(ms));
            let _ = sock.write_all(&data);
        }
        thread::sleep(Duration::from_millis(linger_ms));
        let _ = sock.shutdown(std::net::Shutdown::Both);
        got.join().unwrap()
    });
    (port, h)
}

/// Ten CANs, ten backspaces and the BBS's menu: how `sz`, `rz` and SEXYZ
/// give up.
fn bbs_cancel(text: &[u8]) -> Vec<u8> {
    let mut v = vec![0x18; 10];
    v.extend([8; 10]);
    v.extend_from_slice(text);
    v
}

fn screen(s: &Session) -> Vec<String> {
    (0..25).map(|y| row(s, y)).filter(|l| !l.trim().is_empty()).collect()
}

/// The BBS cancels a ZMODEM transfer, either way: it ends, and the menu
/// after the cancel is shown.
#[test]
fn the_bbs_cancels_a_transfer() {
    for upload in [false, true] {
        let start = if upload { zhex(1, 0x2300_0000) } else { zhex(0, 0) };
        let (port, bbs) = scripted(vec![(50, start), (900, bbs_cancel(b"\r\nMain menu:"))], 800);
        let entry = Entry { protocol: Protocol::Raw, ..telnet_entry(port) };
        let (mut s, rx) = dial(entry, config(&format!("net-can-{upload}")));
        let mut ev = Vec::new();
        run_for(&mut s, &rx, &mut ev, 500, |_, _| false);
        if upload {
            let d = temp_dir("net-can-file");
            std::fs::write(d.join("x.bin"), common::bbs::noise(50_000, false)).unwrap();
            s.start_upload(vec![d.join("x.bin")]).unwrap();
        }
        run_for(&mut s, &rx, &mut ev, 2000, |s, _| {
            s.transfer().is_none() && screen(s).iter().any(|l| l.contains("menu"))
        });
        assert!(s.transfer().is_none(), "upload: {upload}: still in the transfer");
        let outcome = ev.iter().find_map(|e| match e {
            SessionEvent::TransferFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(outcome, Some(Outcome::Failed("cancelled by the BBS".into())), "upload: {upload}");
        assert_eq!(screen(&s), ["Main menu:"], "upload: {upload}");
        s.hang_up();
        let _ = bbs.join();
    }
}

/// The BBS stops waiting for an upload while the picker is open: the
/// picker goes, the BBS's words are shown, and nothing is sent to its menu.
#[test]
fn the_bbs_stops_waiting_for_an_upload() {
    let steps = vec![
        (50, [b"Ready\r\n".as_slice(), &zhex(1, 0x2300_0000)].concat()),
        (300, bbs_cancel(b"\r\nTimed out. Main menu:")),
    ];
    let (port, bbs) = scripted(steps, 1500);
    let (mut s, rx) = dial(Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, config("net-wait"));
    let mut ev = Vec::new();
    assert!(run_for(&mut s, &rx, &mut ev, 2000, |_, e| e.contains(&SessionEvent::UploadWithdrawn)));
    assert!(!s.upload_requested());
    run_for(&mut s, &rx, &mut ev, 300, |_, _| false);
    assert_eq!(screen(&s), ["Ready", "Timed out. Main menu:"]);
    s.hang_up();
    assert!(!bbs.join().unwrap().contains(&0x18), "CANs were sent to the menu");
}

/// Dialing again is for a BBS that refused or was busy, not for one that
/// cannot be called this way (no common cipher), nor for one whose
/// who's-online list says "busy" before the caller logs off.
#[test]
fn redial_only_where_it_can_help() {
    let refused = listen().1;
    let (mut s, rx) = dial(telnet_entry(refused), config("net-redial-refused"));
    let mut ev = Vec::new();
    assert!(run_for(&mut s, &rx, &mut ev, 5000, |s, _| s.state == State::Closed));
    assert!(s.should_redial(), "{:?}", s.error);

    // 1024-bit Diffie-Hellman only, which BadTerm does not offer.
    let group1 = Preferred { kex: Cow::Borrowed(&[kex::DH_G1_SHA1]), ..Preferred::default() };
    let port = start(Bbs::default(), group1);
    let (mut s, rx) = dial(ssh(port), config("net-redial-cipher"));
    assert!(run_for(&mut s, &rx, &mut ev, 5000, |s, _| s.state == State::Closed));
    assert!(s.error.is_some());
    assert!(!s.should_redial(), "{:?}", s.error);

    let (port, bbs) =
        scripted(vec![(50, b"Who's online: Node 1 Busy in a door\r\n\r\n\r\n\r\n\r\nGoodbye!\r\n".to_vec())], 100);
    let (mut s, rx) = dial(Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, config("net-redial-who"));
    assert!(run_for(&mut s, &rx, &mut ev, 5000, |s, _| s.state == State::Closed));
    assert!(!s.should_redial());
    let _ = bbs.join();

    let (port, bbs) = scripted(vec![(50, b"All nodes are busy, try again later.\r\n".to_vec())], 100);
    let (mut s, rx) = dial(Entry { protocol: Protocol::Raw, ..telnet_entry(port) }, config("net-redial-busy"));
    assert!(run_for(&mut s, &rx, &mut ev, 5000, |s, _| s.state == State::Closed));
    assert!(s.should_redial());
    let _ = bbs.join();
}
