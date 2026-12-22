//! The thread that takes in what a BBS sends draws the window too, and a disk
//! can take longer than a frame: so a BBS's cache, its sounds, and what its
//! RIP screens are made of never have it look for a file there. The system
//! itself is asked to say if it does.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use badterm_core::ansi::{Encoding, TermEvent, Terminal};
use badterm_core::audio::AudioOp;
use data_encoding::BASE64;

/// How often something in [`FOLDER`] was asked for, and by which call last.
static CAUGHT: AtomicUsize = AtomicUsize::new(0);
static LAST: AtomicI64 = AtomicI64::new(0);
static FOLDER: OnceLock<Vec<u8>> = OnceLock::new();

/// Every way to a file by its name: first those that begin with the name...
const BY_NAME: [libc::c_long; 13] = [
    libc::SYS_open,
    libc::SYS_creat,
    libc::SYS_stat,
    libc::SYS_lstat,
    libc::SYS_access,
    libc::SYS_mkdir,
    libc::SYS_rename,
    libc::SYS_unlink,
    libc::SYS_rmdir,
    libc::SYS_link,
    libc::SYS_readlink,
    libc::SYS_truncate,
    libc::SYS_chmod,
];
/// ...then those that begin with the folder it is in.
const IN_FOLDER: [libc::c_long; 14] = [
    libc::SYS_openat,
    libc::SYS_openat2,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_mkdirat,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_unlinkat,
    libc::SYS_linkat,
    libc::SYS_readlinkat,
    libc::SYS_fchmodat,
    libc::SYS_utimensat,
];

/// One of them was called: have it fail, and note it if it was for the cache.
/// (The C library looks for files of the system's own, for its memory.)
extern "C" fn caught(_: libc::c_int, _: *mut libc::siginfo_t, context: *mut libc::c_void) {
    // SAFETY: the system gives the thread's own registers as they were at the
    // call: its number is where its result goes, and the name ends in a NUL.
    unsafe {
        let registers = &mut (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs;
        let call = registers[libc::REG_RAX as usize];
        let at = if BY_NAME.contains(&call) { libc::REG_RDI } else { libc::REG_RSI };
        let name = registers[at as usize] as *const u8;
        let folder = FOLDER.get().map_or(&[][..], |f| f);
        if !name.is_null() && folder.iter().enumerate().all(|(i, &b)| b == *name.add(i)) {
            LAST.store(call, Relaxed);
            CAUGHT.fetch_add(1, Relaxed);
        }
        registers[libc::REG_RAX as usize] = -i64::from(libc::EPERM);
    }
}

/// From now on this thread (and those it starts, but no other) is caught
/// whenever it asks for a file by name.
fn catch_file_calls(folder: &std::path::Path) {
    FOLDER.set(folder.as_os_str().as_encoded_bytes().to_vec()).unwrap();
    let op = |code: u32, jt, jf, k| libc::sock_filter { code: code as u16, jt, jf, k };
    let calls = [&BY_NAME[..], &IN_FOLDER].concat();
    let n = calls.len();
    // The call's number; if it is one of them, to the last line.
    let mut filter = vec![op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0)];
    filter.extend(
        calls
            .iter()
            .enumerate()
            .map(|(i, &nr)| op(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, (n - i) as u8, 0, nr as u32)),
    );
    filter.push(op(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW));
    filter.push(op(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_TRAP));
    let program = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_mut_ptr() };
    // SAFETY: the structures are what the calls take, and outlive them; the
    // handler only stores numbers.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = caught as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        assert_eq!(libc::sigaction(libc::SIGSYS, &action, std::ptr::null_mut()), 0);
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        let set = libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program as *const libc::sock_fprog);
        assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
    }
}

fn wav(frames: usize) -> Vec<u8> {
    let data = vec![200u8; frames];
    let mut w = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    w.extend(8000u32.to_le_bytes());
    w.extend(8000u32.to_le_bytes());
    w.extend([1, 0, 8, 0]);
    w.extend(b"data");
    w.extend((frames as u32).to_le_bytes());
    w.extend(data);
    w
}

#[test]
fn the_drawing_thread_never_touches_the_files_of_a_bbs() {
    let dir = std::env::temp_dir().join(format!("badterm-nodisk-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("door")).unwrap();
    std::fs::write(dir.join("door/held.wav"), wav(800)).unwrap();
    std::fs::write(dir.join("a.ppm"), b"P6 1 1 255 \xff\0\0").unwrap();
    std::fs::write(dir.join("a.pbm"), b"P4 1 1 \x80").unwrap();
    std::fs::write(dir.join("a.fnt"), vec![0u8; 4096]).unwrap();
    std::fs::write(dir.join("a.jxl"), b"no picture").unwrap();
    // RIP's: an icon of 8x2, one to be found among the downloads, and a scene
    // with both.
    let icon = [&[7u8, 0, 1, 0][..], &[0xFF; 8]].concat();
    std::fs::create_dir_all(dir.join("RIP")).unwrap();
    std::fs::create_dir_all(dir.join("downloads")).unwrap();
    std::fs::write(dir.join("RIP/ICON.ICN"), &icon).unwrap();
    std::fs::write(dir.join("downloads/other.icn"), &icon).unwrap();
    std::fs::write(dir.join("RIP/SCENE.RIP"), b"!|1I0A0000000ICON|1I0K0000000OTHER\r\n").unwrap();
    std::fs::write(dir.join("RIP/variables.ini"), "NAME=Ann\n").unwrap();
    // (A thread of its own: once caught, a thread stays so.)
    let folder = dir.clone();
    let drawn = std::thread::spawn(move || drawing_thread(&folder)).join();
    // (The call is over, and its last files are still being written.)
    badterm_core::syncterm::finish(Duration::from_secs(10));
    std::fs::remove_dir_all(&dir).unwrap();
    drawn.unwrap();
}

fn drawing_thread(dir: &std::path::Path) {
    let mut t = Terminal::new(80, 25, 100);
    t.syncterm.cache_dir = Some(dir.to_path_buf());
    t.syncterm.open(|| {});
    let mut rip = Terminal::new(80, 43, 0);
    rip.encoding = Encoding::Rip;
    rip.start_emulation();
    rip.syncterm.cache_dir = Some(dir.to_path_buf());
    rip.download_dir = Some(dir.join("downloads"));
    rip.fonts_dir = Some(dir.join("fonts"));
    rip.syncterm.open(|| {});
    catch_file_calls(dir);

    rip.feed(b"!|1I000000000ICON|1R00000000SCENE.RIP\r\n!|1B000000003K000F0F08070000000000\r\n");
    rip.feed(b"!|1U000A0F0L0000ICON.ICN<><>x|1C00000701|1W0NEW.ICN|1I0U0000000NEW|Y010001|T no such font\r\n");
    rip.feed(b"!|1F020000NEW.ICN|1D00100TOWN,20:?Where?York\r\n!|1\x1b0000$NAME$\r\n");
    rip.feed(b"!|1M00000010101100000to $TOWN$\r\n!|9\x1b06010000<>\r\n");

    let say = |t: &mut Terminal, what: &str| t.feed(format!("\x1b_SyncTERM:{what}\x1b\\").as_bytes());
    say(&mut t, "C;L;*");
    let new = wav(1600);
    say(&mut t, &format!("C;S;new.wav;{}", BASE64.encode(&new)));
    say(&mut t, &format!("C;Append;door/part.wav;0;{};{}", new.len(), BASE64.encode(&new[..900])));
    say(&mut t, &format!("C;Append;door/part.wav;900;{};{}", new.len(), BASE64.encode(&new[900..])));
    let sounds = ["A;Load;S=1;door/held.wav", "A;Load;S=1;new.wav", "A;Load;S=1;door/part.wav", "A;Load;S=1;missing"];
    let made = [format!("A;LoadBlob;S=1;{}", BASE64.encode(&new)), "A;Synth;S=1;W=SIN;F=440;T=50".to_string()];
    for load in sounds.map(String::from).into_iter().chain(made) {
        say(&mut t, &load);
        say(&mut t, "A;Queue;S=1;C=2");
    }
    say(&mut t, "C;L;door/*");
    t.feed(b"\x1b[=7;2n");
    for draw in
        ["C;DrawPPM;a.ppm", "C;LoadPPM;B=0;a.ppm", "C;LoadPBM;a.pbm", "P;Paste;B=0;MFILE=a.pbm", "C;SetFont;43;a.fnt"]
    {
        say(&mut t, draw);
    }
    say(&mut t, "C;DrawJXL;a.jxl");
    say(&mut t, "A;Flush;C=2");
    t.feed(b"the end");

    let (mut plays, mut replies, begun) = (0, Vec::new(), Instant::now());
    // (Of the six, the missing one has nothing to play.)
    while plays < 5 || t.showing() || replies.windows(7).filter(|w| w == b"\x1b[=7;2;").count() < 1 {
        t.poll(Instant::now());
        replies.extend(t.take_replies());
        let queued = |e: &TermEvent| matches!(e, TermEvent::Audio(AudioOp::Queue { .. }));
        plays += t.take_events().iter().filter(|e| queued(e)).count();
        assert!(begun.elapsed() < Duration::from_secs(20), "{plays} sounds, {}", String::from_utf8_lossy(&replies));
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut said = Vec::new();
    while rip.showing() || !said.ends_with(b"Ann") {
        rip.poll(Instant::now());
        said.extend(rip.take_replies());
        assert!(begun.elapsed() < Duration::from_secs(20), "{}", String::from_utf8_lossy(&said));
        std::thread::sleep(Duration::from_millis(1));
    }
    rip.rip_answer(Some("Leeds".into()));
    let clicked = rip.rip_press(5, 5);
    let drawn: Vec<u8> = [0, 10, 20, 30, 6400].map(|at| rip.rip().unwrap().pixels()[at]).to_vec();
    let transfer = rip.take_rip_block().is_some();
    drop(rip);
    let row: String = badterm_core::screen::Screen::row_text(t.screen.row(0));
    drop(t);
    let (times, last) = (CAUGHT.load(Relaxed), LAST.load(Relaxed));
    assert_eq!(times, 0, "it went to the cache itself (system call {last})");

    // And it would have been caught.
    assert!(std::fs::metadata("/").is_err());
    assert_eq!(CAUGHT.load(Relaxed), 0);
    assert!(std::fs::metadata(dir).is_err() && std::fs::read(dir.join("a.ppm")).is_err());
    assert_eq!(CAUGHT.load(Relaxed), 2);

    assert_eq!(row, "the end");
    assert_eq!((drawn, transfer), (vec![15; 5], true));
    assert_eq!(String::from_utf8_lossy(&said), "1.12\r\nAnn");
    assert_eq!(clicked, Some(b"to Leeds".to_vec()));
    assert!(String::from_utf8_lossy(&replies).contains("held.wav\t"));
}
