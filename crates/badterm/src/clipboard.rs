//! The clipboard: the one of the desktop the window is on, opened once and
//! kept for as long as BadTerm runs.
//!
//! On Linux copied text stays with the program it was copied in, which is
//! asked for it at each paste: a program that closes its clipboard has copied
//! nothing. And a window on Wayland has to use Wayland's clipboard. Going
//! through X11 from there (which is all arboard does) works on some desktops;
//! KDE's, Sway's and others refuse it to a program that has no X11 window in
//! front.

/// Which clipboard: the usual one, or what is selected, which the middle
/// button pastes on Linux. Elsewhere both are the usual one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Clipboard,
    Selected,
}

/// Whether the desktop keeps what is selected as well.
pub const HAS_SELECTED: bool = cfg!(all(unix, not(target_os = "macos")));

/// A system's clipboard, or a test's.
pub trait Board {
    /// The text on it; empty when there is none.
    fn get(&mut self, which: Which) -> Result<String, String>;
    fn set(&mut self, which: Which, text: String) -> Result<(), String>;
}

type Open = Box<dyn Fn() -> Result<Box<dyn Board>, String>>;

pub struct Clip {
    open: Open,
    board: Option<Box<dyn Board>>,
}

impl Default for Clip {
    /// Opened when it is first used.
    fn default() -> Clip {
        Clip::new(Box::new(|| Desktop::open().map(|d| Box::new(d) as Box<dyn Board>)))
    }
}

impl Clip {
    pub fn new(open: Open) -> Clip {
        Clip { open, board: None }
    }

    /// The clipboard that goes with this window.
    pub fn of_window(window: &winit::window::Window) -> Clip {
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
            if let Ok(RawDisplayHandle::Wayland(d)) = window.display_handle().map(|h| h.as_raw()) {
                // SAFETY: the display is the window's, and App drops the
                // clipboard before it (see `App::exiting` and the order of
                // App's fields).
                let board = unsafe { wayland::Wayland::new(d.display.as_ptr()) };
                return Clip { board: Some(Box::new(board)), ..Clip::default() };
            }
        }
        let _ = window;
        Clip::default()
    }

    fn board(&mut self) -> Result<&mut dyn Board, String> {
        if self.board.is_none() {
            self.board = Some((self.open)()?);
        }
        Ok(self.board.as_mut().expect("just opened").as_mut())
    }

    /// The text on a clipboard; empty when there is none.
    pub fn get(&mut self, which: Which) -> Result<String, String> {
        self.board()?.get(which)
    }

    /// Put text (with `\n` between its lines) on the clipboard; with `all`,
    /// where the middle button pastes from too.
    pub fn set(&mut self, text: &str, all: bool) -> Result<(), String> {
        let text = line_ends(text, cfg!(windows));
        let board = self.board()?;
        if all && HAS_SELECTED {
            // (Not every desktop has one: the clipboard is what counts.)
            let _ = board.set(Which::Selected, text.clone());
        }
        board.set(Which::Clipboard, text)
    }
}

/// Lines as the system's own programs end them: an old Windows program shows
/// those that end in a line feed alone as one.
fn line_ends(text: &str, windows: bool) -> String {
    if windows { text.replace('\n', "\r\n") } else { text.to_string() }
}

/// The clipboard of Windows, macOS and X11.
struct Desktop(arboard::Clipboard);

impl Desktop {
    fn open() -> Result<Desktop, String> {
        arboard::Clipboard::new().map(Desktop).map_err(|e| e.to_string())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn kind(which: Which) -> arboard::LinuxClipboardKind {
    match which {
        Which::Clipboard => arboard::LinuxClipboardKind::Clipboard,
        Which::Selected => arboard::LinuxClipboardKind::Primary,
    }
}

impl Board for Desktop {
    fn get(&mut self, which: Which) -> Result<String, String> {
        #[cfg(all(unix, not(target_os = "macos")))]
        let got = arboard::GetExtLinux::clipboard(self.0.get(), kind(which)).text();
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let got = {
            let _ = which;
            self.0.get_text()
        };
        match got {
            Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
            other => other.map_err(|e| e.to_string()),
        }
    }

    fn set(&mut self, which: Which, text: String) -> Result<(), String> {
        #[cfg(all(unix, not(target_os = "macos")))]
        let done = arboard::SetExtLinux::clipboard(self.0.set(), kind(which)).text(text);
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let done = {
            let _ = which;
            self.0.set_text(text)
        };
        done.map_err(|e| e.to_string())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod wayland {
    use std::ffi::c_void;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    use super::{Board, Which};

    /// How long a program has to hand over what was copied in it. One that
    /// hangs must not take BadTerm with it.
    const PATIENCE: Duration = Duration::from_secs(2);

    enum Ask {
        Get(u64, Which),
        Set(Which, String),
    }

    /// The clipboard of the window's own Wayland connection, on a thread of
    /// its own.
    pub struct Wayland {
        ask: Option<Sender<Ask>>,
        told: Receiver<(u64, std::io::Result<String>)>,
        /// How many times it was asked, so that a late answer is not taken
        /// for the next one.
        asked: u64,
    }

    impl Wayland {
        /// # Safety
        ///
        /// `display` must be a `wl_display`, and stay one for as long as this
        /// lives.
        pub unsafe fn new(display: *mut c_void) -> Wayland {
            let (ask, asks) = channel();
            let (tell, told) = channel();
            // SAFETY: as this function's own.
            let board = unsafe { smithay_clipboard::Clipboard::new(display) };
            let run = move || {
                for a in asks {
                    match a {
                        Ask::Get(n, Which::Clipboard) => _ = tell.send((n, board.load())),
                        Ask::Get(n, Which::Selected) => _ = tell.send((n, board.load_primary())),
                        Ask::Set(Which::Clipboard, text) => board.store(text),
                        Ask::Set(Which::Selected, text) => board.store_primary(text),
                    }
                }
                // In this order: `tell` closing says the display is let go.
                drop(board);
                drop(tell);
            };
            if let Err(e) = std::thread::Builder::new().name("clipboard".into()).spawn(run) {
                log::warn!("no clipboard: {e}");
            }
            Wayland { ask: Some(ask), told, asked: 0 }
        }

        fn ask(&self, a: Ask) -> Result<(), String> {
            self.ask.as_ref().and_then(|s| s.send(a).ok()).ok_or_else(|| "the clipboard has closed".to_string())
        }
    }

    impl Board for Wayland {
        fn get(&mut self, which: Which) -> Result<String, String> {
            self.asked += 1;
            self.ask(Ask::Get(self.asked, which))?;
            loop {
                match self.told.recv_timeout(PATIENCE) {
                    Ok((n, text)) if n == self.asked => {
                        // (Nothing copied, or a picture: smithay-clipboard
                        // has no kinds of error to tell them by.)
                        return Ok(text.unwrap_or_else(|e| {
                            log::info!("reading the clipboard: {e}");
                            String::new()
                        }));
                    }
                    Ok(_) => {}
                    Err(_) => return Err("the program it was copied in does not answer".into()),
                }
            }
        }

        fn set(&mut self, which: Which, text: String) -> Result<(), String> {
            self.ask(Ask::Set(which, text))
        }
    }

    impl Drop for Wayland {
        /// Wait until the thread is done with the display (but not for a
        /// program that hangs).
        fn drop(&mut self) {
            self.ask = None;
            while self.told.recv_timeout(PATIENCE).is_ok() {}
        }
    }
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    /// A clipboard that says what was done with it.
    #[derive(Clone, Default)]
    pub struct Fake {
        pub opened: Rc<RefCell<u32>>,
        pub clipboard: Rc<RefCell<String>>,
        pub selected: Rc<RefCell<String>>,
    }

    impl Fake {
        pub fn clip(&self) -> Clip {
            let fake = self.clone();
            Clip::new(Box::new(move || {
                *fake.opened.borrow_mut() += 1;
                Ok(Box::new(fake.clone()))
            }))
        }
    }

    impl Board for Fake {
        fn get(&mut self, which: Which) -> Result<String, String> {
            Ok(if which == Which::Selected { &self.selected } else { &self.clipboard }.borrow().clone())
        }
        fn set(&mut self, which: Which, text: String) -> Result<(), String> {
            *if which == Which::Selected { &self.selected } else { &self.clipboard }.borrow_mut() = text;
            Ok(())
        }
    }

    /// One clipboard, however often it is used: on X11 what was copied goes
    /// when it is closed.
    #[test]
    fn it_is_opened_once_and_kept() {
        let fake = Fake::default();
        let mut clip = fake.clip();
        assert_eq!(*fake.opened.borrow(), 0);
        clip.set("one", true).unwrap();
        clip.set("two", false).unwrap();
        assert_eq!(clip.get(Which::Clipboard).unwrap(), "two");
        assert_eq!(*fake.opened.borrow(), 1);
        assert_eq!(*fake.selected.borrow(), if HAS_SELECTED { "one" } else { "" });
    }

    #[test]
    fn lines_end_as_the_system_ends_them() {
        assert_eq!(line_ends("a\nb", true), "a\r\nb");
        assert_eq!(line_ends("a\nb", false), "a\nb");
    }

    /// The window is a Wayland one wherever there is Wayland, and so must the
    /// clipboard be; and nowhere else may one be opened and dropped.
    #[test]
    fn nothing_goes_round_it() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src];
        let name = ["arboard", "::"].concat();
        while let Some(dir) = dirs.pop() {
            for f in std::fs::read_dir(dir).unwrap().flatten() {
                let path = f.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("clipboard.rs") {
                    assert!(!std::fs::read_to_string(&path).unwrap().contains(&name), "{}", path.display());
                }
            }
        }
    }
}
