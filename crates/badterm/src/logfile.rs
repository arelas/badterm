//! BadTerm's log: what went wrong, in a file a user can find and send.
//!
//! A program started from a menu, Finder or Explorer has no terminal to
//! write to, so what it says on stderr is said to nobody. The log keeps the
//! same lines (at info and above, warnings and above from the libraries) in
//! two files of 256 KB in the data folder; and a crash says where it is.
//! Nothing typed and no password is ever logged.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

/// How big a file grows before it is the old one.
const MAX: u64 = 256 * 1024;
/// Where to report a crash.
pub const ISSUES: &str = "https://git.badcluster.dev/arelas/badterm/issues";

/// The log's file, by its folder.
pub fn file_in(dir: &Path) -> PathBuf {
    dir.join("badterm.log")
}

/// The one before it.
fn old_in(dir: &Path) -> PathBuf {
    dir.join("badterm.1.log")
}

/// Open the log to add to it: a file of the user's own, as the dialing
/// directory is (where it says which BBSes were called, and when).
fn open(path: &Path) -> std::io::Result<File> {
    let mut how = OpenOptions::new();
    how.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    how.open(path)
}

struct Written {
    file: Option<File>,
    size: u64,
}

pub struct Logger {
    /// What goes to stderr, as `RUST_LOG` says.
    stderr: env_logger::Logger,
    dir: PathBuf,
    written: Mutex<Written>,
}

/// Whether a line is for the file.
fn kept(m: &Metadata) -> bool {
    let ours = m.target().starts_with("badterm");
    m.level() <= if ours { Level::Info } else { Level::Warn }
}

impl Logger {
    pub fn new(dir: &Path, stderr: env_logger::Logger) -> Logger {
        let mut size = std::fs::metadata(file_in(dir)).map_or(0, |m| m.len());
        // Each run starts a file of its own if the last one is big.
        if size > MAX / 2 {
            let _ = std::fs::rename(file_in(dir), old_in(dir));
            size = 0;
        }
        let file = std::fs::create_dir_all(dir)
            .and_then(|()| open(&file_in(dir)))
            .map_err(|e| eprintln!("badterm: no log file in {}: {e}", dir.display()))
            .ok();
        // (One an older BadTerm made open to the others is closed.)
        badterm_core::files::make_private(&file_in(dir));
        Logger { stderr, dir: dir.to_path_buf(), written: Mutex::new(Written { file, size }) }
    }

    /// Log to stderr and to the file from now on.
    pub fn install(self) {
        let level = self.stderr.filter().max(LevelFilter::Info);
        if log::set_boxed_logger(Box::new(self)).is_ok() {
            log::set_max_level(level);
        }
    }

    fn write(&self, line: &str) {
        let Ok(mut w) = self.written.lock() else { return };
        if w.size > MAX {
            w.file = None;
            let _ = std::fs::rename(file_in(&self.dir), old_in(&self.dir));
            w.file = open(&file_in(&self.dir)).ok();
            w.size = 0;
        }
        if let Some(f) = &mut w.file
            && f.write_all(line.as_bytes()).is_ok()
        {
            w.size += line.len() as u64;
        }
    }
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        kept(m) || self.stderr.enabled(m)
    }

    fn log(&self, r: &Record) {
        if self.stderr.matches(r) {
            self.stderr.log(r);
        }
        if kept(r.metadata()) {
            let when = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            self.write(&format!("{when} {:<5} {}: {}\n", r.level(), r.target(), r.args()));
        }
    }

    fn flush(&self) {
        if let Ok(mut w) = self.written.lock()
            && let Some(f) = &mut w.file
        {
            let _ = f.flush();
        }
    }
}

/// The last `n` lines of the log, the old file's too if need be.
pub fn last_lines(dir: &Path, n: usize) -> Vec<String> {
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    let (old, new) = (read(old_in(dir)), read(file_in(dir)));
    let lines: Vec<&str> = old.lines().chain(new.lines()).collect();
    lines[lines.len().saturating_sub(n)..].iter().map(|l| l.to_string()).collect()
}

/// What to send with a bug: the version, the system, and the log's last
/// lines.
pub fn report(dir: &Path, window: &str) -> String {
    let mut out = format!(
        "BadTerm {} on {} ({}), {window}\n\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    // A line of a damaged file, as BadTerm 1.1 and older quoted it under a
    // TOML error (`28 | password = "..."`), stays out.
    let quoted = |l: &str| l.trim_start().split_once(" | ").is_some_and(|(n, _)| n.parse::<u32>().is_ok());
    for line in last_lines(dir, 60).into_iter().filter(|l| !quoted(l)) {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// After a crash, where the user can see it: the message and where the log
/// is, as the program says it on stderr, and in a box where there is no
/// terminal (Windows, and a Mac's app started from Finder).
pub fn on_panic(dir: PathBuf, has_console: bool) {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        usual(info);
        let trace = std::backtrace::Backtrace::force_capture();
        log::error!("{info}\n{trace}");
        log::logger().flush();
        // A thread of its own that ends (the sound, a transfer) is not the
        // end of BadTerm.
        if std::thread::current().name() != Some("main") {
            return;
        }
        let payload = info.payload();
        let what = payload.downcast_ref::<&str>().copied().or(payload.downcast_ref::<String>().map(String::as_str));
        let what = what.unwrap_or("a fault");
        crate::console::report_error(
            &format!(
                "BadTerm stopped: {what}\n\nWhat happened is in {}. Please send it to {ISSUES}",
                file_in(&dir).display()
            ),
            has_console,
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("badterm-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The program run again as a child that crashes on purpose.
    #[test]
    fn a_crash_is_written_down() {
        if let Ok(dir) = std::env::var("BADTERM_CRASH_INTO") {
            let dir = PathBuf::from(dir);
            Logger::new(&dir, env_logger::Builder::new().build()).install();
            log::info!("started");
            on_panic(dir, true);
            panic!("on purpose");
        }
        let dir = scratch("crash");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["logfile::tests::a_crash_is_written_down", "--exact", "--nocapture"])
            .env("BADTERM_CRASH_INTO", &dir)
            .output()
            .unwrap();
        assert!(!out.status.success());
        let log = std::fs::read_to_string(file_in(&dir)).unwrap();
        assert!(log.contains("INFO  badterm::logfile::tests: started"), "{log}");
        assert!(log.contains("on purpose") && log.contains("logfile.rs"), "{log}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_files_of_a_size() {
        let dir = scratch("size");
        let logger = Logger::new(&dir, env_logger::Builder::new().build());
        let line = format!("{}\n", "x".repeat(1023));
        for _ in 0..600 {
            logger.write(&line);
        }
        let size = |p: PathBuf| std::fs::metadata(p).map_or(0, |m| m.len());
        assert!(size(file_in(&dir)) <= MAX + 1024 && size(old_in(&dir)) <= MAX + 1024);
        assert!(size(file_in(&dir)) + size(old_in(&dir)) > MAX);
        assert_eq!(last_lines(&dir, 3).len(), 3);
        assert!(report(&dir, "X11").starts_with(&format!("BadTerm {}", env!("CARGO_PKG_VERSION"))));
        // A library's chatter is not kept; its warnings are.
        let chatter = |level, target| kept(&Metadata::builder().level(level).target(target).build());
        assert!(
            chatter(Level::Info, "badterm::app") && chatter(Level::Warn, "winit") && !chatter(Level::Info, "winit")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The log is the user's own, as the dialing directory is; and a line
    /// an older BadTerm quoted from a damaged file stays out of a report.
    #[test]
    fn the_log_is_private_and_a_report_quotes_no_file() {
        let dir = scratch("private");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            file_in(&dir),
            "2026-12-17 10:00:00 WARN  badterm_core::files: reading line by line: TOML parse error at line 28, column 1\n   \
             |\n28 | password = \"hunter2\"\n   | ^^^^^^^^\nduplicate key\n2026-12-17 10:00:01 INFO  badterm: started\n",
        )
        .unwrap();
        let logger = Logger::new(&dir, env_logger::Builder::new().build());
        logger.write("a line\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file_in(&dir)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let r = report(&dir, "X11");
        assert!(!r.contains("hunter2"), "{r}");
        assert!(r.contains("duplicate key") && r.contains("started") && r.contains("a line"), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
