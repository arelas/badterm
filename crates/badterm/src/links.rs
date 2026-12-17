//! Opening a web address in the user's browser.

use crate::selection::can_open;

/// Open an address with the system's browser. It is handed over as one
/// argument and never through a shell, and only if it is one of the web's:
/// what is on the screen is the BBS's to say.
pub fn open(url: &str) -> Result<(), String> {
    if !can_open(url) {
        return Err("not a web address".into());
    }
    start(url)
}

#[cfg(windows)]
fn start(url: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, url) = (wide("open"), wide(url));
    let none = std::ptr::null();
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call;
    // the owner window, the arguments and the folder may be null.
    let done = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), url.as_ptr(), none, none, SW_SHOWNORMAL) };
    // "If the function succeeds, it returns a value greater than 32."
    if done as isize > 32 { Ok(()) } else { Err("no browser to open it with".into()) }
}

#[cfg(not(windows))]
fn start(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let mut child = Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{opener}: {e}"))?;
    // It is waited for, so that it does not stay behind as a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}
