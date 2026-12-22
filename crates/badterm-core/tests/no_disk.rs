//! The thread that takes in what a BBS sends draws the window too, and a disk
//! can take longer than a frame: so a BBS's cache and its sounds never have
//! it touch one. The system itself is asked to say if it does.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use badterm_core::ansi::{TermEvent, Terminal};
use badterm_core::audio::AudioOp;
use data_encoding::BASE64;

static CAUGHT: AtomicUsize = AtomicUsize::new(0);
static LAST: AtomicI32 = AtomicI32::new(0);

/// Every way to a file by its name, and a folder's list.
const FILE_CALLS: [libc::c_long; 32] = [
    libc::SYS_open,
    libc::SYS_openat,
    libc::SYS_openat2,
    libc::SYS_creat,
    libc::SYS_stat,
    libc::SYS_lstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_access,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_getdents,
    libc::SYS_getdents64,
    libc::SYS_mkdir,
    libc::SYS_mkdirat,
    libc::SYS_rename,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_unlink,
    libc::SYS_unlinkat,
    libc::SYS_rmdir,
    libc::SYS_link,
    libc::SYS_linkat,
    libc::SYS_symlink,
    libc::SYS_symlinkat,
    libc::SYS_readlink,
    libc::SYS_readlinkat,
    libc::SYS_truncate,
    libc::SYS_chmod,
    libc::SYS_fchmodat,
    libc::SYS_utimensat,
    libc::SYS_fsync,
];

/// One of them was called: note it, and have it fail.
extern "C" fn caught(_: libc::c_int, _: *mut libc::siginfo_t, context: *mut libc::c_void) {
    // SAFETY: the system gives the thread's own registers as they were, and
    // the call's number is where its result goes.
    let result = unsafe { &mut (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs[libc::REG_RAX as usize] };
    LAST.store(*result as i32, Relaxed);
    *result = -i64::from(libc::EPERM);
    CAUGHT.fetch_add(1, Relaxed);
}

/// From now on this thread (and those it starts, but no other) is caught at
/// each of [`FILE_CALLS`].
fn catch_file_calls() {
    let op = |code: u32, jt, jf, k| libc::sock_filter { code: code as u16, jt, jf, k };
    let n = FILE_CALLS.len();
    // The call's number; if it is one of them, to the last line.
    let mut filter = vec![op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0)];
    filter.extend(
        FILE_CALLS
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
fn the_drawing_thread_never_touches_the_disk() {
    let dir = std::env::temp_dir().join(format!("badterm-nodisk-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("door")).unwrap();
    std::fs::write(dir.join("door/held.wav"), wav(800)).unwrap();
    std::fs::write(dir.join("a.ppm"), b"P6 1 1 255 \xff\0\0").unwrap();
    std::fs::write(dir.join("a.pbm"), b"P4 1 1 \x80").unwrap();
    std::fs::write(dir.join("a.fnt"), vec![0u8; 4096]).unwrap();
    std::fs::write(dir.join("a.jxl"), b"no picture").unwrap();
    // (A thread of its own: once caught, a thread stays so.)
    let folder = dir.clone();
    let drawn = std::thread::spawn(move || drawing_thread(&folder)).join();
    std::fs::remove_dir_all(&dir).unwrap();
    drawn.unwrap();
}

fn drawing_thread(dir: &std::path::Path) {
    let mut t = Terminal::new(80, 25, 100);
    t.syncterm.cache_dir = Some(dir.to_path_buf());
    t.syncterm.open(|| {});
    catch_file_calls();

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
    let row: String = badterm_core::screen::Screen::row_text(t.screen.row(0));
    drop(t);
    let (times, last) = (CAUGHT.load(Relaxed), LAST.load(Relaxed));
    assert_eq!(times, 0, "it called the system for a file (call {last})");

    // And it would have been caught.
    assert!(std::fs::metadata(dir).is_err());
    assert_eq!(CAUGHT.load(Relaxed), 1);

    assert_eq!(row, "the end");
    assert!(String::from_utf8_lossy(&replies).contains("held.wav\t"));
}
