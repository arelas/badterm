//! A BBS's side of a call, written apart from BadTerm's own telnet code, so
//! the two cannot share a mistake: IAC doubled and nothing else done to
//! what the BBS's program sends, telnet commands taken out of what comes
//! back and nothing else (CR NUL left alone), as ENiGMA and SEXYZ do.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const IAC: u8 = 255;

/// How the BBS speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// Raw TCP: bytes as they are.
    Raw,
    /// Telnet that asks for BINARY both ways at once, as ENiGMA does in its
    /// banner and Synchronet around every transfer.
    Binary,
    /// Telnet that never negotiates anything: it asks for nothing and
    /// answers nothing, and sends files as they are.
    Silent,
}

/// Double IAC; nothing else.
pub fn encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    for &b in data {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out
}

/// Takes telnet commands out of what the caller sends, and undoubles IAC.
/// CR NUL is left as it is: a BBS in binary mode passes it on. With
/// `answer`, it agrees to the caller's requests (WILL with DO, DO with
/// WILL) the first time. It keeps every command it saw.
#[derive(Default)]
pub struct Untel {
    pub answer: bool,
    state: u8,
    cmd: u8,
    /// Each (command, option) the caller sent, in order.
    pub seen: Vec<(u8, u8)>,
}

impl Untel {
    pub fn decode(&mut self, input: &[u8], reply: &mut Vec<u8>) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        for &c in input {
            self.state = match (self.state, c) {
                (0, IAC) => 1,
                (0, _) => {
                    out.push(c);
                    0
                }
                (1, IAC) => {
                    out.push(IAC);
                    0
                }
                (1, 251..=254) => {
                    self.cmd = c;
                    2
                }
                (1, 250) => 3,
                (1, _) => 0,
                (2, o) => {
                    if self.answer && !self.seen.contains(&(self.cmd, o)) {
                        // WILL -> DO, DO -> WILL; a refusal needs no answer.
                        match self.cmd {
                            251 => reply.extend_from_slice(&[IAC, 253, o]),
                            253 => reply.extend_from_slice(&[IAC, 251, o]),
                            _ => {}
                        }
                    }
                    self.seen.push((self.cmd, o));
                    0
                }
                (3, IAC) => 4,
                (3, _) => 3,
                (4, 240) => 0,
                _ => 3,
            };
        }
        out
    }
}

/// What the BBS sends first on `line`.
pub fn greeting(line: Line) -> &'static [u8] {
    match line {
        // WILL ECHO, WILL SGA, DO BINARY, WILL BINARY (ENiGMA's banner).
        Line::Binary => &[IAC, 251, 1, IAC, 251, 3, IAC, 253, 0, IAC, 251, 0],
        Line::Raw | Line::Silent => &[],
    }
}

/// Run `program` on the BBS's side of the first call to `listener`: its
/// output telnet-encoded to the caller, the caller's input decoded into it.
/// `before` goes first, `after` once it has exited. Returns its exit code,
/// None if it had to be stopped after `limit`.
pub fn serve(
    listener: TcpListener,
    mut program: Command,
    line: Line,
    before: &'static [u8],
    after: &'static [u8],
    limit: Duration,
) -> thread::JoinHandle<Option<i32>> {
    thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        sock.write_all(greeting(line)).unwrap();
        sock.write_all(before).unwrap();
        let mut child: Child =
            program.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut out = child.stdout.take().unwrap();
        let to = Arc::new(Mutex::new(sock.try_clone().unwrap()));
        let to_down = to.clone();
        let down = thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = out.read(&mut buf) {
                let data = if line == Line::Raw { buf[..n].to_vec() } else { encode(&buf[..n]) };
                if n == 0 || to_down.lock().unwrap().write_all(&data).is_err() {
                    break;
                }
            }
        });
        let mut input = child.stdin.take().unwrap();
        let mut from = sock.try_clone().unwrap();
        thread::spawn(move || {
            let mut untel = Untel { answer: line == Line::Binary, ..Untel::default() };
            let mut buf = [0u8; 8192];
            while let Ok(n) = from.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let data = if line == Line::Raw {
                    buf[..n].to_vec()
                } else {
                    let mut reply = Vec::new();
                    let data = untel.decode(&buf[..n], &mut reply);
                    if !reply.is_empty() && to.lock().unwrap().write_all(&reply).is_err() {
                        break;
                    }
                    data
                };
                if input.write_all(&data).is_err() {
                    break;
                }
            }
        });
        let code = wait(&mut child, limit);
        let _ = down.join();
        let _ = sock.write_all(after);
        thread::sleep(Duration::from_millis(300));
        let _ = sock.shutdown(Shutdown::Both);
        code
    })
}

/// Like [`serve`] on a raw line, but the line drops once `cut` bytes of
/// the program's output have gone: a call lost in the middle of a download.
pub fn serve_cut(listener: TcpListener, mut program: Command, cut: usize) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        let mut child: Child =
            program.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let (mut out, mut input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let mut from = sock.try_clone().unwrap();
        thread::spawn(move || {
            let mut b = [0u8; 4096];
            while let Ok(n) = from.read(&mut b) {
                if n == 0 || input.write_all(&b[..n]).is_err() {
                    break;
                }
            }
        });
        let mut to = sock.try_clone().unwrap();
        let (mut sent, mut b) = (0, [0u8; 4096]);
        while sent < cut {
            let n = out.read(&mut b[..(cut - sent).min(4096)]).unwrap_or(0);
            if n == 0 || to.write_all(&b[..n]).is_err() {
                break;
            }
            sent += n;
        }
        let _ = sock.shutdown(Shutdown::Both);
        let _ = child.kill();
        let _ = child.wait();
    })
}

/// A program's exit code, or None after killing it at `limit`.
pub fn wait(child: &mut Child, limit: Duration) -> Option<i32> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Bytes both ways as they are, for a program that does its own telnet
/// (SEXYZ's `-telnet`): the BBS first asks for BINARY both ways, as
/// ENiGMA does, and waits a moment for the answer.
pub fn relay(
    listener: TcpListener,
    mut program: Command,
    telnet: bool,
    limit: Duration,
) -> thread::JoinHandle<Option<i32>> {
    thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        if telnet {
            sock.write_all(greeting(Line::Binary)).unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
            let mut b = [0u8; 256];
            let _ = sock.read(&mut b);
            sock.set_read_timeout(None).unwrap();
        }
        let mut child = program.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut to = sock.try_clone().unwrap();
        let down = thread::spawn(move || {
            let mut b = [0u8; 8192];
            while let Ok(n) = out.read(&mut b) {
                if n == 0 || to.write_all(&b[..n]).is_err() {
                    break;
                }
            }
        });
        let mut input = child.stdin.take().unwrap();
        let mut from = sock.try_clone().unwrap();
        thread::spawn(move || {
            let mut b = [0u8; 8192];
            while let Ok(n) = from.read(&mut b) {
                if n == 0 || input.write_all(&b[..n]).is_err() {
                    break;
                }
            }
        });
        let code = wait(&mut child, limit);
        let _ = down.join();
        thread::sleep(Duration::from_millis(300));
        let _ = sock.shutdown(Shutdown::Both);
        code
    })
}

/// Pseudo-random bytes with no CR NUL in them (`with_cr_nul` puts some
/// in, one every 20,000 bytes or so).
pub fn noise(n: usize, with_cr_nul: bool) -> Vec<u8> {
    let mut x = 0x1234_5678_9ABC_DEF1u64;
    let mut v: Vec<u8> = (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 31) as u8
        })
        .collect();
    for i in 1..v.len() {
        if v[i - 1] == b'\r' && v[i] == 0 {
            v[i] = 1;
        }
    }
    if with_cr_nul {
        let mut i = 1000;
        while i + 1 < v.len() {
            v[i] = b'\r';
            v[i + 1] = 0;
            i += 20_011;
        }
    }
    v
}

/// The listener a pretend BBS answers on, and its port.
pub fn listen() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

/// What the caller sent, collected until the line closes or `limit`.
pub fn collect(sock: &mut TcpStream, limit: Duration) -> Vec<u8> {
    let deadline = Instant::now() + limit;
    sock.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let mut got = Vec::new();
    let mut b = [0u8; 4096];
    while Instant::now() < deadline {
        match sock.read(&mut b) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&b[..n]),
            Err(_) => {}
        }
    }
    got
}
