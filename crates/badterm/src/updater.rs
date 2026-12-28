//! Updating BadTerm from within: which of the release's packages this one
//! came from, and putting a newer one in its place. The files come from
//! [`badterm_core::update`], checked against the release's checksums; on
//! Windows and macOS they must be signed by whoever signed the BadTerm
//! that is running, too.
//!
//! A program of one's own (the AppImage, a tarball's or zip's, BadTerm.app)
//! is swapped for the new one while it runs. A Linux package is installed
//! by the system's package manager, which asks for a password. On Windows
//! the installer runs once BadTerm has closed, and starts it again.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use badterm_core::update;

const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// The longest a program the install runs (hdiutil, codesign, tar...) is
/// waited for. Each takes seconds.
const LIMIT: Duration = Duration::from_secs(120);
/// The package manager waits for a password too.
const PASSWORD_LIMIT: Duration = Duration::from_secs(600);
/// An install still going this long after it began is stuck, whatever
/// stopped it: the line says so, and what to do. Well past the most the
/// limits allow (a Mac's seven programs, two minutes each).
const STUCK: Duration = Duration::from_secs(1200);

/// How this BadTerm was installed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum Install {
    /// An AppImage: that file.
    AppImage(PathBuf),
    /// The program from a .tar.gz or .zip, wherever it was put.
    Program(PathBuf),
    Deb,
    Rpm,
    /// Windows's installer, for one user or for all.
    Setup {
        all_users: bool,
    },
    /// BadTerm.app.
    App(PathBuf),
}

/// What is left to do once an update is in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// It is there the next time BadTerm starts: this starts it.
    Start(Vec<String>),
    /// This installs it once BadTerm has closed, and starts it.
    #[cfg_attr(not(windows), allow(dead_code))]
    Install(Vec<String>),
}

/// Where an update is at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Available,
    /// So many percent of it are here.
    Getting(u8),
    /// Putting it in place: `what` it is doing now, and `since` when.
    Installing {
        what: &'static str,
        since: Instant,
    },
    Ready(Next),
    Failed(String),
}

impl Install {
    /// How the running BadTerm was installed, if it can be updated. Not one
    /// built here, one from some other package, or one that only an
    /// administrator looks after (the MSI).
    pub fn find() -> Option<Install> {
        // The releases are for these.
        let released = cfg!(any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "macos", target_arch = "aarch64"),
            all(windows, target_arch = "x86_64")
        ));
        if !released {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let exe = exe.canonicalize().unwrap_or(exe);
        // Another window has put a new version where this one was: Linux
        // then says the file is " (deleted)". Its place is the same.
        #[cfg(target_os = "linux")]
        let exe = {
            use std::os::unix::ffi::OsStrExt;
            let bytes = exe.as_os_str().as_bytes();
            PathBuf::from(OsStr::from_bytes(bytes.strip_suffix(b" (deleted)").unwrap_or(bytes)))
        };
        #[cfg(target_os = "linux")]
        return find_linux(&exe, std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR"));
        #[cfg(target_os = "macos")]
        return find_mac(&exe);
        #[cfg(windows)]
        return find_windows(&exe);
        #[allow(unreachable_code)]
        None
    }

    /// The release's file for it.
    pub fn file(&self, version: &str) -> String {
        let kind = match self {
            Install::AppImage(_) => "linux-x64.AppImage",
            Install::Program(_) if cfg!(windows) => "windows-x64.zip",
            Install::Program(_) => "linux-x64.tar.gz",
            Install::Deb => "linux-x64.deb",
            Install::Rpm => "linux-x64.rpm",
            Install::Setup { .. } => "windows-x64-setup.exe",
            Install::App(_) => "macos-arm64.dmg",
        };
        format!("badterm-v{version}-{kind}")
    }

    /// Get the release `version` into the folder `dir` and put it in place.
    /// Blocks; `tell` hears where it is at.
    pub fn update(&self, version: &str, dir: &Path, tell: &dyn Fn(State)) -> Result<Next> {
        // Nothing of an earlier try.
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        let name = self.file(version);
        let file = dir.join(&name);
        let last = std::cell::Cell::new(None);
        update::download(version, &name, &file, CURRENT, &|done, of| {
            let percent = (done * 100 / of.max(1)) as u8;
            if last.replace(Some(percent)) != Some(percent) {
                tell(State::Getting(percent));
            }
        })?;
        // Each step is said, and logged with how long it has been.
        let since = Instant::now();
        let step = |what: &'static str| {
            log::info!("updating to {version}: {what} ({:.1} s)", since.elapsed().as_secs_f64());
            tell(State::Installing { what, since });
        };
        step("starting");
        let next = self.put(&file, dir, version, &step)?;
        log::info!("updating to {version}: done ({:.1} s)", since.elapsed().as_secs_f64());
        // The installer is still needed.
        if matches!(next, Next::Start(_)) {
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(next)
    }

    /// Put the package `file` in place; `dir` is there to work in, and
    /// `step` hears what it is doing.
    fn put(&self, file: &Path, dir: &Path, version: &str, step: &dyn Fn(&'static str)) -> Result<Next> {
        // A new one tried first where a program can need more of the
        // system than the one before (a newer glibc).
        let trial = cfg!(target_os = "linux").then_some(version);
        match self {
            Install::AppImage(old) => {
                step("putting it in place");
                swap_file(file, old, trial)?;
                Ok(Next::Start(vec![path(old)]))
            }
            Install::Program(old) => {
                // Both have the program in a folder of the package's name;
                // Windows has had a tar that reads zips since 2018.
                let tar = if cfg!(windows) { system32("tar.exe") } else { "tar".into() };
                step("unpacking it");
                run(Command::new(tar).arg("-xf").arg(file).arg("-C").arg(dir))?;
                let name = if cfg!(windows) { "badterm.exe" } else { "badterm" };
                let new = std::fs::read_dir(dir)?
                    .filter_map(|e| Some(e.ok()?.path().join(name)))
                    .find(|p| p.is_file())
                    .ok_or_else(|| anyhow!("no {name} in the package"))?;
                if cfg!(windows) {
                    step("checking its signature");
                }
                same_signer(&new, old)?;
                step("putting it in place");
                swap_file(&new, old, trial)?;
                Ok(Next::Start(vec![path(old)]))
            }
            Install::Deb | Install::Rpm => {
                let tools: &[&[&str]] = match self {
                    Install::Deb => &[&["apt-get", "install", "-y"], &["dpkg", "-i"]],
                    _ => &[
                        &["dnf", "install", "-y"],
                        &["zypper", "--non-interactive", "install", "--allow-unsigned-rpm"],
                        &["rpm", "-U"],
                    ],
                };
                let tool = tools.iter().find(|t| on_path(t[0])).ok_or_else(|| anyhow!("no package manager found"))?;
                step("asking for permission");
                let out = output(Command::new("pkexec").args(*tool).arg(file), PASSWORD_LIMIT)?;
                match out.status.code() {
                    Some(0) => Ok(Next::Start(vec!["/usr/bin/badterm".into()])),
                    Some(126 | 127) => bail!("no permission was given"),
                    _ => bail!("{}: {}", tool[0], last_line(&out.stderr)),
                }
            }
            Install::Setup { all_users } => {
                step("checking its signature");
                same_signer(file, &std::env::current_exe()?)?;
                let who = if *all_users { "/ALLUSERS" } else { "/CURRENTUSER" };
                let quiet = ["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", who, "/RELAUNCH=1"];
                Ok(Next::Install(std::iter::once(path(file)).chain(quiet.map(String::from)).collect()))
            }
            Install::App(old) => {
                swap_app(file, old, dir, step)?;
                Ok(Next::Start(vec!["/usr/bin/open".into(), "-n".into(), path(old)]))
            }
        }
    }
}

impl Next {
    /// Do it. BadTerm is closing.
    pub fn go(&self) {
        let (Next::Start(args) | Next::Install(args)) = self;
        log::info!("starting {}", args[0]);
        let mut command = Command::new(&args[0]);
        command.args(&args[1..]);
        // Should Setup fail, or the administrator's permission be refused,
        // BadTerm comes back as it was: it has closed for nothing otherwise.
        #[cfg(windows)]
        if let (Next::Install(_), Ok(exe)) = (self, std::env::current_exe()) {
            use std::os::windows::process::CommandExt;
            command = Command::new(system32("cmd.exe"));
            hidden(command.raw_arg(relaunch_after(args, &exe)));
        }
        #[cfg(target_os = "linux")]
        leave_old_appimage(&mut command);
        if let Err(e) = command.spawn() {
            log::error!("starting {}: {e}", args[0]);
        }
    }
}

/// An AppImage's runtime gives the program the folder it is mounted on as
/// fd 1023, and the mount, with the runtime that serves it, lasts while that
/// is open. The new BadTerm would have the old one's from this one, and keep
/// the old AppImage mounted for as long as it ran: it starts without it.
#[cfg(target_os = "linux")]
fn leave_old_appimage(command: &mut Command) {
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    const MOUNT_FD: i32 = 1023;
    let Some(dir) = std::env::var_os("APPDIR").and_then(|d| std::fs::canonicalize(d).ok()) else { return };
    let held = std::fs::read_link(format!("/proc/self/fd/{MOUNT_FD}"));
    if !held.is_ok_and(|p| p.starts_with(&dir)) {
        return;
    }
    // SAFETY: in the new process before it runs, this closes a descriptor
    // that is open there (it is here, and the new one has the same), which
    // nothing in it uses; close is safe to call there.
    unsafe {
        command.pre_exec(|| {
            drop(std::os::fd::OwnedFd::from_raw_fd(MOUNT_FD));
            Ok(())
        });
    }
}

/// `cmd`'s arguments to run the installer and, if it fails, `exe` again.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn relaunch_after(args: &[String], exe: &Path) -> String {
    let quoted = |s: &str| if s.contains(' ') { format!("\"{s}\"") } else { s.to_string() };
    let setup: Vec<String> = args.iter().map(|a| quoted(a)).collect();
    format!("/d /s /c \"{} || start \"\" \"{}\"\"", setup.join(" "), exe.display())
}

/// The folder in `dir` this BadTerm gets updates into. Another one that is
/// running has its own.
pub fn work_dir(dir: &Path) -> PathBuf {
    dir.join(std::process::id().to_string())
}

/// Held while BadTerm runs: whether others are running is known by them.
pub struct Running {
    _held: Option<std::fs::File>,
}

/// Say that this BadTerm runs, for as long as the value is kept.
pub fn running(dir: &Path) -> Running {
    let path = dir.join(format!("{}.running", std::process::id()));
    let file = badterm_core::files::make_private_dir(dir).and_then(|()| std::fs::File::create(&path));
    Running { _held: file.ok().filter(|f| f.try_lock().is_ok()) }
}

/// The ids of the other BadTerms running, by their marks in `dir`; a mark
/// nobody holds any more is cleared away.
pub fn others_running(dir: &Path) -> Vec<String> {
    let me = std::process::id().to_string();
    let mut others = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_suffix(".running").filter(|p| *p != me) else { continue };
        match std::fs::File::open(e.path()).map(|f| f.try_lock()) {
            Ok(Err(std::fs::TryLockError::WouldBlock)) => others.push(pid.to_string()),
            _ => {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    others
}

/// Clear up after updates of days gone by, as BadTerm starts. A folder of a
/// BadTerm still running (an installer waiting for it to close) stays.
pub fn clean_up(dir: &Path) {
    let alive = others_running(dir);
    let old = |e: &std::fs::DirEntry| {
        let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        let theirs = alive.iter().any(|pid| e.file_name() == pid.as_str());
        !theirs && e.path().is_dir() && age.is_some_and(|a| a > std::time::Duration::from_secs(24 * 60 * 60))
    };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(old) {
        let _ = std::fs::remove_dir_all(e.path());
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(beside(&exe, "old"));
    }
}

/// `badterm` as `.badterm.old`, in the same folder: so on the same disk,
/// where a rename is all or nothing.
fn beside(file: &Path, what: &str) -> PathBuf {
    let name = file.file_name().unwrap_or(OsStr::new("badterm")).to_string_lossy();
    file.with_file_name(format!(".{name}.{what}"))
}

/// Put the program `new` where `old` is, with its permissions; with a
/// `version`, only once it has run and said it is that one. Should anything
/// fail, `old` is still there.
fn swap_file(new: &Path, old: &Path, version: Option<&str>) -> Result<()> {
    // (Two BadTerms updating at once each have their own.)
    let part = beside(old, &format!("new-{}", std::process::id()));
    let copied = std::fs::copy(new, &part)
        .and_then(|_| std::fs::set_permissions(&part, std::fs::metadata(old)?.permissions()))
        .and_then(|_| std::fs::File::options().append(true).open(&part)?.sync_all())
        .with_context(|| format!("writing beside {}", old.display()));
    let tried = copied.and_then(|_| version.map_or(Ok(()), |v| trial(&part, v)));
    let swapped = tried.and_then(|_| swap(&part, old));
    if swapped.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    swapped
}

/// Run a new program before it takes the old one's place: one that cannot
/// start here (it wants a newer system, say) would leave nothing that could
/// update it again.
fn trial(program: &Path, version: &str) -> Result<()> {
    let start = || {
        hidden(Command::new(program).arg("--version"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    };
    // Just written: another thread's program starting at that moment can
    // hold it open for writing ("text file busy") for an instant.
    let mut child = start();
    for _ in 0..10 {
        match &child {
            Err(e) if e.raw_os_error() == Some(26) && cfg!(unix) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
                child = start();
            }
            _ => break,
        }
    }
    let mut child = child.context("trying the new version")?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if std::time::Instant::now() > until => {
                let _ = child.kill();
                bail!("the new version did not start");
            }
            None => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    };
    let mut said = String::new();
    if let Some(mut out) = child.stdout.take() {
        std::io::Read::read_to_string(&mut out, &mut said)?;
    }
    if !status.success() || said.trim() != format!("badterm {version}") {
        bail!("the new version does not start on this computer");
    }
    Ok(())
}

/// Put `new` where `old` is. A running program can be moved away on every
/// system, though on Windows not removed: [`clean_up`] does that.
fn swap(new: &Path, old: &Path) -> Result<()> {
    if !cfg!(windows) && old.is_file() {
        return std::fs::rename(new, old).with_context(|| format!("replacing {}", old.display()));
    }
    let away = beside(old, "old");
    let remove = |p: &Path| if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
    let _ = remove(&away);
    std::fs::rename(old, &away).with_context(|| format!("moving {} away", old.display()))?;
    if let Err(e) = std::fs::rename(new, old) {
        std::fs::rename(&away, old).context("putting the old one back")?;
        return Err(e).with_context(|| format!("replacing {}", old.display()));
    }
    let _ = remove(&away);
    Ok(())
}

/// Put the BadTerm.app from a disk image where `old` is.
fn swap_app(image: &Path, old: &Path, dir: &Path, step: &dyn Fn(&'static str)) -> Result<()> {
    let mount = dir.join("image");
    std::fs::create_dir_all(&mount)?;
    let part = beside(old, "new");
    let _ = std::fs::remove_dir_all(&part);
    let detach = || run(Command::new("/usr/bin/hdiutil").args(["detach", "-force", "-quiet"]).arg(&mount));
    // A try before stopped while it was opening can have left it open.
    if mount.join("BadTerm.app").exists() {
        let _ = detach();
    }
    step("opening its disk image");
    let copied = run(Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"])
        .arg(&mount)
        .arg(image))
    .and_then(|_| {
        step("checking its signature");
        same_signer(&mount.join("BadTerm.app"), old)
    })
    .and_then(|_| {
        step("copying it");
        run(Command::new("/usr/bin/ditto").arg(mount.join("BadTerm.app")).arg(&part))
    })
    // What was copied, not only what it was copied from.
    .and_then(|_| {
        step("checking the copy");
        same_signer(&part, old)
    });
    // Put away even when it was not all there in time.
    step("putting its disk image away");
    if let Err(e) = detach() {
        log::warn!("putting the disk image away: {e:#}");
    }
    let swapped = copied.and_then(|_| {
        step("putting it in place");
        swap(&part, old)
    });
    if swapped.is_err() {
        let _ = std::fs::remove_dir_all(&part);
    }
    swapped
}

/// Check that `new` is signed, and by whoever signed `old`. (A BadTerm
/// built at home is not signed, and then cannot ask for it.)
#[cfg(windows)]
fn same_signer(new: &Path, old: &Path) -> Result<()> {
    const CHECK: &str = "$o = Get-AuthenticodeSignature -LiteralPath $env:BADTERM_OLD; \
        $n = Get-AuthenticodeSignature -LiteralPath $env:BADTERM_NEW; \
        if ($o.Status -eq 'Valid' -and \
            ($n.Status -ne 'Valid' -or $n.SignerCertificate.Subject -ne $o.SignerCertificate.Subject)) { exit 3 }";
    let out = output(
        hidden(&mut Command::new(system32("WindowsPowerShell\\v1.0\\powershell.exe")))
            .args(["-NoProfile", "-NonInteractive", "-Command", CHECK])
            .env("BADTERM_OLD", old)
            .env("BADTERM_NEW", new)
            // Another PowerShell's modules, if one started BadTerm.
            .env_remove("PSModulePath"),
        LIMIT,
    )?;
    match out.status.code() {
        Some(0) if out.stderr.is_empty() && out.complete => Ok(()),
        Some(3) => bail!("the new version is not signed by BadTerm's maker"),
        _ => bail!("the signature could not be checked: {}", last_line(&out.stderr)),
    }
}

#[cfg(target_os = "macos")]
fn same_signer(new: &Path, old: &Path) -> Result<()> {
    let out = output(Command::new("/usr/bin/codesign").args(["-dv", "--verbose=2"]).arg(old), LIMIT)?;
    // Without all of it, the team it names could be missed, and the check
    // below be made without it.
    if !out.complete {
        bail!("codesign's answer was cut off");
    }
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    let team = text.lines().find_map(|l| l.strip_prefix("TeamIdentifier=")).filter(|t| *t != "not set");
    let mut check = Command::new("/usr/bin/codesign");
    check.args(["--verify", "--strict"]);
    if let Some(team) = team.filter(|t| t.chars().all(|c| c.is_ascii_alphanumeric())) {
        check.arg(format!("-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\""));
    }
    // (One that took too long says so, and is not called unsigned.)
    if !output(check.arg(new), LIMIT)?.status.success() {
        bail!("the new version is not signed by BadTerm's maker");
    }
    Ok(())
}

/// Nothing is signed on Linux: the checksums are what there is.
#[cfg(not(any(windows, target_os = "macos")))]
fn same_signer(_: &Path, _: &Path) -> Result<()> {
    Ok(())
}

#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn find_linux(exe: &Path, appimage: Option<std::ffi::OsString>, appdir: Option<std::ffi::OsString>) -> Option<Install> {
    // Both are there for anything an AppImage starts: it must be this one.
    if let (Some(image), Some(dir)) = (appimage, appdir)
        && exe.starts_with(Path::new(&dir).canonicalize().unwrap_or(dir.into()))
    {
        let image = PathBuf::from(image);
        return (image.is_file() && can_write_beside(&image)).then_some(Install::AppImage(image));
    }
    if exe == Path::new("/usr/bin/badterm") {
        let owns = |tool: &str, flag: &str| {
            let out = Command::new(tool).arg(flag).arg(exe).output();
            out.is_ok_and(|o| o.status.success() && o.stdout.starts_with(b"badterm"))
        };
        // Fedora Atomic and its kin: /usr cannot be written, packages are
        // layered by the system's own tool.
        let atomic = Path::new("/run/ostree-booted").exists();
        return match on_path("pkexec") {
            true if owns("dpkg", "-S") => Some(Install::Deb),
            true if !atomic && owns("rpm", "-qf") => Some(Install::Rpm),
            _ => None,
        };
    }
    find_program(exe)
}

/// A program put wherever the user wanted, if it isn't one just built.
fn find_program(exe: &Path) -> Option<Install> {
    let built = exe.components().any(|c| c.as_os_str() == "target" || c.as_os_str() == ".cargo");
    (!built && can_write_beside(exe)).then(|| Install::Program(exe.to_path_buf()))
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn find_mac(exe: &Path) -> Option<Install> {
    // BadTerm.app/Contents/MacOS/badterm; not on its disk image, nor run
    // from where macOS puts an app it has not been told to trust.
    let app = exe.ancestors().nth(3).filter(|a| a.extension() == Some(OsStr::new("app")))?;
    let elsewhere = app.starts_with("/Volumes") || app.components().any(|c| c.as_os_str() == "AppTranslocation");
    (!elsewhere && can_write_beside(app)).then(|| Install::App(app.to_path_buf()))
}

#[cfg_attr(not(any(test, windows)), allow(dead_code))]
fn find_windows(exe: &Path) -> Option<Install> {
    let under = |var: &str| std::env::var_os(var).is_some_and(|d| !d.is_empty() && exe_starts_with(exe, Path::new(&d)));
    let all_users = under("ProgramFiles") || under("ProgramFiles(x86)");
    // Inno Setup's uninstaller is beside what it installed.
    if exe.with_file_name("unins000.exe").is_file() {
        return Some(Install::Setup { all_users });
    }
    if all_users { None } else { find_program(exe) }
}

/// `exe` in the folder `dir`, however either is written: a canonical path
/// starts with `\\?\`, and case says nothing.
fn exe_starts_with(exe: &Path, dir: &Path) -> bool {
    let plain = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase();
    Path::new(&plain(exe)).starts_with(plain(dir))
}

/// Whether files can be made in the folder `file` is in.
fn can_write_beside(file: &Path) -> bool {
    let probe = beside(file, "probe");
    let can = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    can
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
        || ["/usr/bin", "/usr/sbin", "/bin", "/sbin"].iter().any(|d| Path::new(d).join(tool).is_file())
}

/// A program of Windows's own, and not one that is first on the path.
fn system32(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join("System32").join(name)
}

/// Keep a console program's window from showing.
fn hidden(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        c.creation_flags(0x0800_0000);
    }
    c
}

fn run(c: &mut Command) -> Result<()> {
    run_within(c, LIMIT)
}

fn run_within(c: &mut Command, limit: Duration) -> Result<()> {
    let out = output(c, limit)?;
    if !out.status.success() {
        bail!("{}: {}", name_of(c), last_line(&out.stderr));
    }
    Ok(())
}

fn name_of(c: &Command) -> String {
    Path::new(c.get_program()).file_stem().unwrap_or_default().to_string_lossy().to_string()
}

/// How a program ended, and what it said on its standard error.
struct Output {
    status: ExitStatus,
    stderr: Vec<u8>,
    /// All it said: no helper it left was still holding the pipe. (Only
    /// a signature's check needs all of it.)
    #[cfg_attr(not(any(test, windows, target_os = "macos")), allow(dead_code))]
    complete: bool,
}

/// Run a program to its end, or stop it at `limit`. A helper it leaves
/// running with its output (as a disk image's can) does not hold this up:
/// what was said by the time the program ended is what it said.
fn output(c: &mut Command, limit: Duration) -> Result<Output> {
    let what = name_of(c);
    let mut child = hidden(c)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {what}"))?;
    let said = Arc::new(Mutex::new((Vec::new(), false)));
    if let Some(mut pipe) = child.stderr.take() {
        let said = said.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut buf) {
                said.lock().unwrap_or_else(|e| e.into_inner()).0.extend_from_slice(&buf[..n]);
            }
            said.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        });
    }
    let until = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().with_context(|| format!("waiting for {what}"))? {
            break status;
        }
        if Instant::now() >= until {
            // One that cannot be stopped (pkexec's package manager runs as
            // root) is waited for: what it did is what happened.
            if child.kill().is_err() {
                log::warn!("{what} ran past {} and cannot be stopped: waiting for it", spoken(limit));
                break child.wait().with_context(|| format!("waiting for {what}"))?;
            }
            // Stopped, it is gone at once, unless the system holds it.
            let gone = Instant::now() + Duration::from_secs(2);
            while child.try_wait().ok().flatten().is_none() && Instant::now() < gone {
                std::thread::sleep(Duration::from_millis(20));
            }
            bail!("{what} did not finish in {}", spoken(limit));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // The last of what it wrote, unless something it left holds the pipe.
    let ends = Instant::now() + Duration::from_secs(1);
    while !said.lock().unwrap_or_else(|e| e.into_inner()).1 && Instant::now() < ends {
        std::thread::sleep(Duration::from_millis(5));
    }
    let said = said.lock().unwrap_or_else(|e| e.into_inner());
    Ok(Output { status, stderr: said.0.clone(), complete: said.1 })
}

/// "2 minutes", "40 seconds".
fn spoken(d: Duration) -> String {
    match d.as_secs() {
        s if s >= 120 => format!("{} minutes", s / 60),
        0 | 1 => "1 second".to_string(),
        s => format!("{s} seconds"),
    }
}

/// What a program had to say last, for a message of one line.
fn last_line(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it failed").to_string()
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Work the user asked for and is waiting on (the update, from U on): on a
/// Mac, not slowed down as an app behind others is (App Nap), in front or
/// not.
pub fn awake<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "macos")]
    {
        crate::macos_app::while_user_waits("Updating BadTerm", work)
    }
    #[cfg(not(target_os = "macos"))]
    {
        work()
    }
}

/// The line about a newer version, for the dialing directory: one, quiet,
/// and only there. And whether U does something.
/// Whether an update found is only waiting for the user: a newer one found
/// later can take its place.
pub fn waiting(state: &State) -> bool {
    matches!(state, State::Available | State::Failed(_))
}

pub fn line(version: &str, state: &State, can: bool) -> (String, bool) {
    line_at(version, state, can, Instant::now())
}

/// The line as it is at `now`.
fn line_at(version: &str, state: &State, can: bool, now: Instant) -> (String, bool) {
    match state {
        State::Available if can => (format!("BadTerm {version} is available: U updates"), true),
        State::Available => (format!("BadTerm {version} is available at {}", update::DOWNLOAD_PAGE), false),
        State::Getting(percent) => (format!("Getting BadTerm {version}: {percent}%"), false),
        State::Installing { what, since } => match now.saturating_duration_since(*since) {
            // Said in full in 78 columns, the longest step's name and all.
            gone if gone >= STUCK => (format!("Update to {version} stuck {what}: quit and reopen BadTerm"), false),
            gone if gone.as_secs() >= 3 => {
                (format!("Installing BadTerm {version}: {what}, {} s", gone.as_secs()), false)
            }
            _ => (format!("Installing BadTerm {version}: {what}"), false),
        },
        State::Ready(Next::Start(_)) => {
            (format!("BadTerm {version} is installed, for the next time you start it: U restarts now"), true)
        }
        State::Ready(Next::Install(_)) => {
            (format!("BadTerm {version} is ready: U closes BadTerm, installs it and starts it again"), true)
        }
        State::Failed(why) => (format!("BadTerm was not updated ({why}): U tries again"), true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An updated AppImage starts without the old one's mount (fd 1023, by
    /// which the AppImage runtime keeps it mounted), so the old one goes when
    /// the old BadTerm has closed. Run again as a child with 1023 open on a
    /// folder, as the runtime leaves it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_new_appimage_leaves_the_old_mount() {
        if std::env::var_os("BADTERM_MOUNT_FD").is_some() {
            let sees = |leave: bool| {
                let mut c = Command::new("/bin/sh");
                c.args(["-c", "if [ -e /proc/self/fd/1023 ]; then echo open; else echo closed; fi"]);
                if leave {
                    leave_old_appimage(&mut c);
                }
                String::from_utf8(c.output().unwrap().stdout).unwrap()
            };
            assert_eq!((sees(false), sees(true)), ("open\n".into(), "closed\n".into()));
            return;
        }
        let dir = std::env::temp_dir().join(format!("badterm-appdir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let child = "exec 1023<\"$APPDIR\"; exec \"$0\" updater::tests::the_new_appimage_leaves_the_old_mount --exact";
        let out = Command::new("bash")
            .args(["-c", child])
            .arg(std::env::current_exe().unwrap())
            .env("APPDIR", &dir)
            .env("BADTERM_MOUNT_FD", "1")
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
    }

    /// Another BadTerm open: U on Windows says so rather than have the
    /// installer close it, and its waiting installer is not cleared away.
    #[test]
    fn other_badterms_are_known_and_their_files_kept() {
        let dir = Dir::new("running");
        let _me = running(&dir.0);
        assert!(others_running(&dir.0).is_empty());
        // One that is running (here, a lock held), and one that has gone.
        let theirs = std::fs::File::create(dir.0.join("4242.running")).unwrap();
        theirs.lock().unwrap();
        dir.file("4343.running", "");
        assert_eq!(others_running(&dir.0), ["4242"]);
        assert!(!dir.0.join("4343.running").exists());
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 60 * 60);
        for folder in ["4242", "4343"] {
            let f = dir.file(&format!("{folder}/badterm-setup.exe"), "x");
            folder_handle(f.parent().unwrap()).set_modified(long_ago).unwrap();
        }
        clean_up(&dir.0);
        assert!(dir.0.join("4242/badterm-setup.exe").exists() && !dir.0.join("4343").exists());
        drop(theirs);
        // (A process another test is starting can hold a copy of the lock
        // for a moment, until it runs its program: give it that moment.)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !others_running(&dir.0).is_empty() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(others_running(&dir.0).is_empty());
    }

    /// Windows: Setup, and BadTerm again if it fails or is refused.
    #[test]
    fn a_failed_install_starts_badterm_again() {
        let args = ["C:\\Users\\Jo Doe\\update\\1\\badterm-v1.0.1-windows-x64-setup.exe", "/SILENT", "/RELAUNCH=1"];
        let line = relaunch_after(&args.map(String::from), Path::new("C:\\Program Files\\BadTerm\\badterm.exe"));
        assert_eq!(
            line,
            "/d /s /c \"\"C:\\Users\\Jo Doe\\update\\1\\badterm-v1.0.1-windows-x64-setup.exe\" /SILENT /RELAUNCH=1 || \
             start \"\" \"C:\\Program Files\\BadTerm\\badterm.exe\"\""
        );
    }

    /// A folder opened so that its time can be set: Windows opens a folder
    /// only when asked with "backup semantics".
    fn folder_handle(folder: &Path) -> std::fs::File {
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            std::fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(folder)
        };
        #[cfg(not(windows))]
        let file = std::fs::File::open(folder);
        file.unwrap()
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("badterm-updater-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d.canonicalize().unwrap())
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        }

        /// What is in a folder of it, by name.
        fn list(&self, sub: &str) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.0.join(sub))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_program_is_swapped_whole_or_left_alone() {
        let d = Dir::new("swap");
        let (old, new) = (d.file("bin/badterm", "old"), d.file("new", "new"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o751)).unwrap();
            swap_file(&new, &old, None).unwrap();
            assert_eq!(std::fs::metadata(&old).unwrap().permissions().mode() & 0o777, 0o751);
        }
        #[cfg(not(unix))]
        swap_file(&new, &old, None).unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "new");
        assert_eq!(d.list("bin"), ["badterm"], "nothing left beside it");
        // What cannot be read changes nothing.
        assert!(swap_file(&d.0.join("missing"), &old, None).is_err());
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "new");
        assert_eq!(d.list("bin"), ["badterm"]);
        // Nor does a second half that fails (here, nothing to move in).
        let app = d.0.join("Apps/BadTerm.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        assert!(swap(&d.0.join("missing"), &app).is_err());
        assert!(app.join("Contents").is_dir());
        assert_eq!(d.list("Apps"), ["BadTerm.app"]);
    }

    /// A new version that does not start, or says it is another, is not
    /// put in place.
    #[test]
    #[cfg(unix)]
    fn a_new_version_must_run_first() {
        use std::os::unix::fs::PermissionsExt;
        let d = Dir::new("trial");
        let old = d.file("bin/badterm", "#!/bin/sh\necho badterm 1.0.0\n");
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (script, ok) in [
            ("#!/bin/sh\necho badterm 1.0.1\n", true),
            ("#!/bin/sh\nexit 1\n", false),
            ("#!/bin/sh\necho badterm 1.0.2\n", false),
            ("not a program", false),
        ] {
            let new = d.file("new", script);
            let before = std::fs::read_to_string(&old).unwrap();
            assert_eq!(swap_file(&new, &old, Some("1.0.1")).is_ok(), ok, "{script}");
            let want = if ok { script.to_string() } else { before };
            assert_eq!(std::fs::read_to_string(&old).unwrap(), want);
            assert_eq!(d.list("bin"), ["badterm"], "nothing left beside it");
        }
    }

    /// The package of this system's plain program, made as CI makes it.
    #[test]
    #[cfg(any(target_os = "linux", windows))]
    fn the_plain_program_comes_out_of_its_package() {
        let d = Dir::new("package");
        let exe = if cfg!(windows) { "badterm.exe" } else { "badterm" };
        let name = "badterm-v9.8.7-x64";
        // On Linux it is run before it is put in place: a program, then.
        let new = if cfg!(windows) { "the new one" } else { "#!/bin/sh\necho badterm 9.8.7\n" };
        let program = d.file(&format!("dist/{name}/{exe}"), new);
        #[cfg(unix)]
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        #[cfg(not(unix))]
        let _ = program;
        d.file(&format!("dist/{name}/README.md"), "words");
        let file = d.0.join(if cfg!(windows) { "p.zip" } else { "p.tar.gz" });
        let tar = if cfg!(windows) { system32("tar.exe") } else { "tar".into() };
        // -a: the kind of file its name says.
        run(Command::new(tar).arg("-acf").arg(&file).arg("-C").arg(d.0.join("dist")).arg(name)).unwrap();
        let old = d.file(&format!("bin/{exe}"), "the old one");
        #[cfg(unix)]
        std::fs::set_permissions(&old, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let work = d.0.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let heard = std::cell::RefCell::new(Vec::new());
        let step = |what: &'static str| heard.borrow_mut().push(what);
        let next = Install::Program(old.clone()).put(&file, &work, "9.8.7", &step).unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), new);
        assert_eq!(next, Next::Start(vec![path(&old)]));
        let signed: &[&str] = if cfg!(windows) { &["checking its signature"] } else { &[] };
        assert_eq!(*heard.borrow(), [&["unpacking it"], signed, &["putting it in place"]].concat());
        // One with no program in it changes nothing.
        let work = d.0.join("work2");
        std::fs::create_dir_all(&work).unwrap();
        assert!(Install::Program(old.clone()).put(&old, &work, "9.8.7", &|_| {}).is_err());
        assert_eq!(std::fs::read_to_string(&old).unwrap(), new);
    }

    /// A disk image like a release's, and an app to replace with it.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_app_comes_out_of_its_disk_image() {
        let d = Dir::new("image");
        let app = |at: &str, says: &str| {
            let plist = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key>\
                <string>badterm</string><key>CFBundleIdentifier</key><string>dev.badcluster.test</string></dict></plist>";
            d.file(&format!("{at}/BadTerm.app/Contents/Info.plist"), plist);
            let exe = d.file(&format!("{at}/BadTerm.app/Contents/MacOS/badterm"), &format!("#!/bin/sh\necho {says}\n"));
            run(Command::new("/bin/chmod").arg("755").arg(&exe)).unwrap();
            let app = d.0.join(at).join("BadTerm.app");
            run(Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(&app)).unwrap();
            app
        };
        let (_, old) = (app("image", "new"), app("Applications", "old"));
        let file = d.0.join("b.dmg");
        let make = ["create", "-quiet", "-volname", "BadTerm test", "-format", "UDZO", "-srcfolder"];
        run(Command::new("/usr/bin/hdiutil").args(make).arg(d.0.join("image")).arg(&file)).unwrap();
        let work = d.0.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let exe = old.join("Contents/MacOS/badterm");
        assert_eq!(find_mac(&exe), Some(Install::App(old.clone())));
        let heard = std::cell::RefCell::new(Vec::new());
        let step = |what: &'static str| heard.borrow_mut().push(what);
        Install::App(old.clone()).put(&file, &work, "9.8.7", &step).unwrap();
        let steps = ["opening its disk image", "checking its signature", "copying it", "checking the copy"];
        let last = ["putting its disk image away", "putting it in place"];
        assert_eq!(*heard.borrow(), [&steps[..], &last[..]].concat());
        assert_eq!(Command::new(&exe).output().unwrap().stdout, b"new\n");
        assert_eq!(d.list("Applications"), ["BadTerm.app"]);
        assert!(d.list("work/image").is_empty(), "the image is put away");
        // One changed after it was signed is refused.
        d.file("image/BadTerm.app/Contents/MacOS/badterm", "#!/bin/sh\necho bad\n");
        std::fs::remove_file(&file).unwrap();
        run(Command::new("/usr/bin/hdiutil").args(make).arg(d.0.join("image")).arg(&file)).unwrap();
        assert!(Install::App(old.clone()).put(&file, &work, "9.8.7", &|_| {}).is_err());
        assert_eq!(Command::new(&exe).output().unwrap().stdout, b"new\n");
    }

    #[test]
    fn finds_how_it_was_installed() {
        let d = Dir::new("find");
        // An AppImage, and a program started from somebody else's.
        let (image, inner) = (d.file("BadTerm.AppImage", ""), d.file("mnt/usr/bin/badterm", ""));
        let env = |p: &Path| Some(p.as_os_str().to_owned());
        let mnt = d.0.join("mnt");
        assert_eq!(find_linux(&inner, env(&image), env(&mnt)), Some(Install::AppImage(image.clone())));
        let own = d.file("bin/badterm", "");
        assert_eq!(find_linux(&own, env(&image), env(&mnt)), Some(Install::Program(own.clone())));
        // One just built, or cargo's, is its builder's to update.
        for built in ["x/target/release/badterm", "y/.cargo/bin/badterm"] {
            let built = d.file(built, "");
            assert_eq!(find_linux(&built, None, None), None);
        }
        assert_eq!(find_linux(Path::new("/nonexistent/badterm"), None, None), None);
        // Windows's installer, and its zip.
        let zip = d.file("zip/badterm.exe", "");
        assert_eq!(find_windows(&zip), Some(Install::Program(zip.clone())));
        d.file("inno/unins000.exe", "");
        let inno = d.file("inno/badterm.exe", "");
        assert_eq!(find_windows(&inno), Some(Install::Setup { all_users: false }));
        assert!(exe_starts_with(Path::new(r"\\?\C:/Program Files/BadTerm/badterm.exe"), Path::new("c:/program files")));
        assert!(!exe_starts_with(Path::new("C:/Program Filesystem/x"), Path::new("C:/Program Files")));
        // macOS: in a folder, and from its disk image.
        let app = d.file("Apps/BadTerm.app/Contents/MacOS/badterm", "");
        assert_eq!(find_mac(&app), Some(Install::App(d.0.join("Apps/BadTerm.app"))));
        assert_eq!(find_mac(Path::new("/Volumes/BadTerm/BadTerm.app/Contents/MacOS/badterm")), None);
        assert_eq!(find_mac(&own), None);
    }

    #[test]
    fn says_it_in_one_line() {
        let next = vec!["x".to_string()];
        for (state, can, has_key) in [
            (State::Available, true, true),
            (State::Available, false, false),
            (State::Getting(100), true, false),
            (State::Installing { what: "checking its signature", since: Instant::now() }, true, false),
            (State::Ready(Next::Start(next.clone())), true, true),
            (State::Ready(Next::Install(next)), true, true),
        ] {
            let (text, key) = line("0.10.12", &state, can);
            assert_eq!(key, has_key, "{text}");
            assert_eq!(text.contains(": U "), key, "{text}");
            assert!(text.chars().count() <= 78, "{text}");
        }
        assert!(line("0.5.0", &State::Available, false).0.contains("badterm.com"));
        // Installing says what it is doing, and from the third second on
        // for how long: it never stands still. Stuck, it says what to do.
        // (Counted forward from now: going back from it can pass the time
        // Windows was started.)
        let since = Instant::now();
        let at = |what, secs| {
            line_at("10.12.10", &State::Installing { what, since }, true, since + Duration::from_secs(secs))
        };
        let signature = |version, secs| {
            let installing = State::Installing { what: "checking its signature", since };
            line_at(version, &installing, true, since + Duration::from_secs(secs)).0
        };
        assert_eq!(signature("1.2.10", 0), "Installing BadTerm 1.2.10: checking its signature");
        assert_eq!(signature("1.2.10", 14), "Installing BadTerm 1.2.10: checking its signature, 14 s");
        assert_ne!(signature("1.2.10", 14), signature("1.2.10", 15));
        for secs in [599, STUCK.as_secs() - 1, STUCK.as_secs(), 86_400] {
            // The longest step's name.
            let (text, key) = at("putting its disk image away", secs);
            assert!(text.chars().count() <= 78, "{text}");
            assert!(!key, "{text}");
            assert_eq!(text.ends_with(": quit and reopen BadTerm"), secs >= STUCK.as_secs(), "{text}");
        }
        assert_eq!(
            signature("1.2.10", STUCK.as_secs()),
            "Update to 1.2.10 stuck checking its signature: quit and reopen BadTerm"
        );
        assert_eq!(last_line(b"one\ntwo\n\n"), "two");
        assert_eq!(last_line(b""), "it failed");
    }

    /// The Mac's "Installing" that stood still: a program the install runs
    /// is waited for until it ends, not until every helper it left running
    /// lets go of its output (hdiutil's can keep the image's open).
    #[test]
    #[cfg(unix)]
    fn a_helper_left_running_does_not_hold_it_up() {
        let start = Instant::now();
        run(Command::new("/bin/sh").args(["-c", "sleep 8 & exit 0"])).unwrap();
        assert!(start.elapsed() < Duration::from_secs(4), "waited {:?} for the helper", start.elapsed());
        // What it said before it failed is still what it said.
        let start = Instant::now();
        let e = run(Command::new("/bin/sh").args(["-c", "echo the image is busy >&2; sleep 8 & exit 3"])).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(4), "waited {:?} for the helper", start.elapsed());
        assert_eq!(e.to_string(), "sh: the image is busy");
        // What it said is then marked as maybe not all of it, so that a
        // signature's check does not go by it.
        let out = output(Command::new("/bin/sh").args(["-c", "echo TeamIdentifier=X >&2; sleep 8 & exit 0"]), LIMIT);
        assert!(!out.unwrap().complete);
        let out = output(Command::new("/bin/sh").args(["-c", "echo TeamIdentifier=X >&2"]), LIMIT).unwrap();
        assert!(out.complete);
        assert_eq!(out.stderr, b"TeamIdentifier=X\n");
    }

    /// One that never ends is stopped, and the update fails, saying which.
    #[test]
    #[cfg(unix)]
    fn a_program_that_never_ends_is_stopped() {
        let start = Instant::now();
        let e =
            run_within(Command::new("/bin/sh").args(["-c", "exec sleep 30"]), Duration::from_millis(300)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(4), "it ran {:?}", start.elapsed());
        assert_eq!(e.to_string(), "sh did not finish in 1 second");
        // Stopped, it may still leave a helper holding what it says: that
        // does not hold the update up either.
        let start = Instant::now();
        let e =
            run_within(Command::new("/bin/sh").args(["-c", "sleep 30 & exec sleep 30"]), Duration::from_millis(300))
                .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(4), "it ran {:?}", start.elapsed());
        assert_eq!(e.to_string(), "sh did not finish in 1 second");
        assert_eq!(spoken(LIMIT), "2 minutes");
        assert_eq!(spoken(PASSWORD_LIMIT), "10 minutes");
    }

    #[test]
    fn asks_for_the_release_s_own_files() {
        // As CI names them.
        let names: Vec<String> = [
            Install::AppImage("x".into()),
            Install::Deb,
            Install::Rpm,
            Install::Setup { all_users: true },
            Install::App("x".into()),
        ]
        .iter()
        .map(|i| i.file("0.4.18"))
        .collect();
        assert_eq!(
            names,
            [
                "badterm-v0.4.18-linux-x64.AppImage",
                "badterm-v0.4.18-linux-x64.deb",
                "badterm-v0.4.18-linux-x64.rpm",
                "badterm-v0.4.18-windows-x64-setup.exe",
                "badterm-v0.4.18-macos-arm64.dmg"
            ]
        );
    }
}
