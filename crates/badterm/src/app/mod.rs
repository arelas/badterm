//! The windowed application: event loop handling, mode switching between the
//! dialer and a live session, hotkeys, scrollback viewing, file transfers and
//! presentation.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use badterm_core::dialer::{self, CrtMode, Directory, DirectoryFile, Entry};
use badterm_core::export::{self, AnsiOptions};
use badterm_core::screen::{Cell, Screen};
use badterm_core::session::{NetEvent, Session, SessionConfig, SessionEvent, State};
use badterm_core::transfer::{Direction, Outcome};
use badterm_core::{Encoding, TermEvent};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState};
use winit::window::{Fullscreen, UserAttentionType, Window, WindowId};

use crate::bezel::{self, Bezel};
use crate::clipboard::{Clip, Which};
use crate::input::{self, AltCode, Key, Mods, OS, Os, Press};
use crate::render::{Display, Font, Frame, Renderer, Scaling};
use crate::secrets::{self, Keychain, Store};
use crate::selection::Selection;
use crate::settings::{BellMode, Folders, Music, RightClick, ScaleMode, Settings, SettingsFile};
use crate::sound::Player;
use crate::trace;
use crate::ui::art::{self as art_ui, ArtAction, ArtView};
use crate::ui::dialer::{self as dialer_ui, Action, DialerUi};
use crate::ui::files::{FilePicker, PickerAction};
use crate::ui::login::{LoginAction, LoginPrompt};
use crate::ui::save::{SaveAction, SaveFormat, SavePrompt};
use crate::ui::settings::{self as settings_ui, SettingsUi};
use crate::ui::theme::{self, ThemeFile};
use crate::ui::transfer::{self as transfer_ui, DownloadAction, DownloadPrompt, Proto, UploadAction, UploadPrompt};
use crate::ui::{self, HOTKEY, Hit, Spot, Takes, expand_home};
use crate::updater;

mod call;
mod draw;
mod keys;
#[cfg(target_os = "macos")]
mod mac_metal;
#[cfg(target_os = "macos")]
mod mac_probe;
#[cfg(target_os = "macos")]
mod mac_surface;
mod mouse;
mod pace;
mod prefs;
mod script;
mod shape;
mod tabs;
#[cfg(test)]
mod tests;

use keys::Front;
use tabs::Tab;

const COLS: usize = 80;
const ROWS: usize = 25;
/// Terminal rows plus the status bar.
const GRID_ROWS: usize = ROWS + 1;
const SCROLLBACK_LINES: usize = 10_000;
/// Cursor blink half-period, as on a PC (SyncTERM's 133 ms); text blinks
/// at half this rate.
const TICK: Duration = Duration::from_millis(133);
/// How often a change the directory's file could not take is tried again.
const DIRECTORY_RETRY: Duration = Duration::from_secs(5);
const NOTICE_TIME: Duration = Duration::from_secs(4);
/// How long a notice stays before one waiting after it takes its place:
/// long enough to read.
const NOTICE_READ: Duration = Duration::from_millis(2500);
/// What the status bar says while a BBS is chosen for a new tab.
const NEW_TAB_NOTICE: &str = "Choose a BBS to call in a new tab";
/// How often to ask for a newer version, in a BadTerm left running.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Between redials of a busy or unreachable BBS.
const REDIAL_DELAY: Duration = Duration::from_secs(15);
const MAX_REDIALS: u32 = 10;
/// How often the screen updates while baud rate emulation holds text back.
const PACE_FRAME: Duration = Duration::from_millis(16);
/// The bell rings at most this often.
const BELL_GAP: Duration = Duration::from_millis(250);
/// How long the screen flashes for a visual bell.
const FLASH: Duration = Duration::from_millis(120);
/// And at most how often: twice a second, under the three a second at which
/// flashing sets off seizures (WCAG 2.3.1), however many bells a BBS sends.
const FLASH_GAP: Duration = Duration::from_millis(500);

pub enum UserEvent {
    /// A network event for the session with this id.
    Net(u64, NetEvent),
    /// A telnet:// (or rlogin://, ...) link opened with BadTerm while it
    /// runs; macOS sends these to the running app.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    OpenUrl(String),
    /// The update check found this newer version, and how this BadTerm can
    /// be updated (found on the check's thread: it may ask a package
    /// manager).
    UpdateAvailable(String, Option<updater::Install>),
    /// Where the update the user asked for is at.
    Update(updater::State),
    /// The script of the call with this id has something to do.
    Script(u64),
    /// What the call with this id asked of its cache (a sound, say) is there.
    Cache(u64),
}

/// Where other threads leave word for the app: the event loop, or a test.
#[derive(Clone)]
pub enum Proxy {
    Loop(EventLoopProxy<UserEvent>),
    #[cfg(test)]
    Test(std::sync::mpsc::Sender<UserEvent>),
}

impl Proxy {
    /// Fails only when the event loop has exited.
    fn send_event(&self, event: UserEvent) -> Result<(), ()> {
        match self {
            Proxy::Loop(p) => p.send_event(event).map_err(|_| ()),
            #[cfg(test)]
            Proxy::Test(p) => p.send(event).map_err(|_| ()),
        }
    }
}

/// Opens a web address: with the system's browser, or in a test a note.
type OpenUrl = Box<dyn Fn(&str) -> Result<(), String>>;

/// A busy call waiting to be dialed again.
struct Redial {
    entry: Entry,
    index: Option<usize>,
    /// Which redial this will be: 1 for the first.
    attempt: u32,
    at: Instant,
}

pub struct Paths {
    pub directory: PathBuf,
    /// Display preferences.
    pub settings: PathBuf,
    pub captures: PathBuf,
    /// Pinned SSH host keys.
    pub known_hosts: PathBuf,
    /// Where ZMODEM downloads are saved.
    pub downloads: PathBuf,
    /// Default location offered for import/export.
    pub files: PathBuf,
    /// Where default SSH keys are looked for.
    pub ssh_keys: Option<PathBuf>,
    /// Color themes (`.toml`), shared or saved from the settings.
    pub themes: PathBuf,
    /// The user's own monitor bezels (`.png`).
    pub bezels: PathBuf,
    /// Files BBSes store here (SyncTERM's cache), a folder per BBS.
    pub bbs_cache: PathBuf,
    /// Scripts (`.rhai`).
    pub scripts: PathBuf,
    /// Where an update is put while it is on its way.
    pub update: PathBuf,
    /// Font files for directory entries.
    pub fonts: PathBuf,
    /// The log ([`crate::logfile`]).
    pub logs: PathBuf,
}

impl Paths {
    /// Where the system keeps a program's files; or all in `own`, a folder
    /// given with `--config`; or, for a copy carried about (a file named
    /// `portable` beside the program), in a `data` folder beside it.
    pub fn new(own: Option<PathBuf>) -> Paths {
        let exe = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf()));
        let portable = exe.filter(|dir| dir.join("portable").is_file()).map(|dir| dir.join("data"));
        let proj = directories::ProjectDirs::from("dev", "Bad Cluster", "BadTerm");
        let own = own.or(portable);
        let (config, data, cache) = match (&own, &proj) {
            (Some(dir), _) => (dir.clone(), dir.clone(), dir.join("cache")),
            (None, Some(p)) => (p.config_dir().to_path_buf(), p.data_dir().to_path_buf(), p.cache_dir().to_path_buf()),
            (None, None) => (PathBuf::from("."), PathBuf::from("."), PathBuf::from(".")),
        };
        // (Linux has a folder for such things; the others keep them with the
        // data. A folder of one's own has it all.)
        let state = match own {
            Some(_) => data.clone(),
            None => {
                proj.as_ref().and_then(|p| p.state_dir()).map_or_else(|| data.clone(), std::path::Path::to_path_buf)
            }
        };
        let files = directories::UserDirs::new()
            .map(|u| downloads_folder(u.download_dir(), u.home_dir()))
            .unwrap_or_else(|| PathBuf::from("."));
        Paths {
            directory: config.join("dialer.toml"),
            settings: config.join("settings.toml"),
            themes: config.join("themes"),
            bezels: config.join("bezels"),
            scripts: config.join("scripts"),
            fonts: config.join("fonts"),
            bbs_cache: cache.join("bbs"),
            update: cache.join("update"),
            captures: data.join("captures"),
            known_hosts: config.join("known_hosts"),
            downloads: files.join("BadTerm"),
            files,
            ssh_keys: directories::BaseDirs::new().map(|b| b.home_dir().join(".ssh")),
            logs: state.join("logs"),
        }
    }
}

/// The user's downloads folder: the system's, or (on a Linux without an
/// XDG user-dirs entry for it) `Downloads` in the home folder, as SyncTERM
/// falls back to.
fn downloads_folder(system: Option<&std::path::Path>, home: &std::path::Path) -> PathBuf {
    system.map_or_else(|| home.join("Downloads"), std::path::Path::to_path_buf)
}

struct Gfx {
    window: Rc<Window>,
    #[cfg(not(target_os = "macos"))]
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    #[cfg(not(target_os = "macos"))]
    _context: softbuffer::Context<Rc<Window>>,
    /// macOS's own: see mac_surface.rs for why not softbuffer's.
    #[cfg(target_os = "macos")]
    surface: mac_surface::MacSurface,
    /// What draws the window's picture into it on macOS: the GPU
    /// (mac_metal.rs), or with none, the CPU.
    #[cfg(target_os = "macos")]
    gpu: Option<mac_metal::Gpu>,
}

pub struct App {
    proxy: Proxy,
    /// The clipboard (before the window, whose connection it may be on: they
    /// go in this order).
    clip: Clip,
    /// Opens a web address (in a test, notes it).
    open_url: OpenUrl,
    gfx: Option<Gfx>,
    renderer: Renderer,
    paths: Paths,
    /// The directory, and its file, which other BadTerms share.
    directory: Directory,
    directory_file: DirectoryFile,
    dialer: DialerUi,
    dialer_screen: Screen,
    /// Whether the dialing directory is showing (Alt-D). It opens over a live
    /// session without disturbing it.
    dialer_open: bool,
    /// An entry chosen while connected, waiting for the hang-up confirmation.
    pending_dial: Option<(Entry, Option<usize>)>,
    /// What shows when there is no session and the dialer is closed.
    idle_screen: Screen,
    /// The settings screen (Alt-O), over everything else while open.
    settings_ui: SettingsUi,
    settings_open: bool,
    /// The help screen (Alt-Z), over everything else while open.
    help_open: bool,
    /// "Exit BadTerm?" is showing (Alt-X).
    confirm_exit: bool,
    /// The splash screen shows until then (or a key).
    splash_until: Option<Instant>,
    /// A newer version, if the update check found one, and where putting
    /// it in place is at; and how this BadTerm can be updated, if it can.
    update: Option<(String, updater::State)>,
    install: Option<updater::Install>,
    /// Started as BadTerm closes: the new version, or its installer.
    after_exit: Option<updater::Next>,
    /// Says to other BadTerms that this one is running.
    _running: updater::Running,
    /// The ANSI viewer (Alt-F): choosing a file, then the art.
    art_picker: Option<FilePicker>,
    /// The picker is choosing a script to run, not art to view.
    picking_script: bool,
    art: Option<ArtView>,
    art_dir: PathBuf,
    /// A file to view at start (given on the command line).
    view_at_start: Option<PathBuf>,
    /// The monitor bezel around the screen, and its drawing for the
    /// window's size.
    bezel: Option<Bezel>,
    bezel_name: String,
    bezel_frame: Option<((usize, usize), bezel::Rendered)>,
    /// Goes up with each drawing of a bezel.
    bezel_no: u64,
    /// When this run last asked for updates.
    update_checked: Option<Instant>,
    /// Where the settings and help screens are drawn.
    page_screen: Screen,
    status: Screen,
    /// The terminal with a dialog drawn over it.
    overlay: Screen,
    /// The protocols last chosen for an upload and a download, for the next.
    upload_protocol: usize,
    download_protocol: usize,
    /// Terminal text selected with the mouse, and the drag selecting it.
    selection: Option<Selection>,
    drag: Option<mouse::Drag>,
    /// A drag's selection as it shows, the whole of it, and its lines: what
    /// the copy key copies while that selection is up.
    selected: Option<(Selection, Selection, Vec<Vec<Cell>>)>,
    clicks: mouse::Clicks,
    wheel: mouse::Wheel,
    /// Mouse position in window pixels.
    mouse: (f64, f64),
    /// What can be clicked on the screen in front, as it was last drawn.
    spots: Vec<Spot>,
    /// Where the link under the mouse goes, for the status bar.
    hover: Option<String>,
    /// For the BBS's mouse reports: the button held, and where the mouse
    /// was last reported (cell and pixel), so moves within it aren't sent.
    mouse_held: Option<u8>,
    mouse_reported: Option<((usize, usize), (usize, usize))>,
    /// The call (by its tab's id) whose RIP button or mouse area the left
    /// button went down on: it sends its command when the button comes up.
    rip_held: Option<u64>,
    settings: Settings,
    settings_file: SettingsFile,
    /// Plays ANSI music.
    player: Player,
    /// Where the last frame was drawn in the window: (x, y, w, h).
    view_rect: (usize, usize, usize, usize),
    /// "Fit, keep shape": the window follows the picture's shape.
    shape: shape::WindowShape,
    /// When the next frame is drawn.
    pace: pace::Pace,
    /// How many pictures the window was given, and when the event loop last
    /// woke (for a trace).
    pictures: u64,
    woke: f64,
    /// When a trace was last told how macOS ranks BadTerm.
    #[cfg(target_os = "macos")]
    stood: f64,
    /// BadTerm's own screens move: how far their fire has burned, since
    /// when it has been moving, when the next picture is, and whether the
    /// window has the keyboard (they rest when it doesn't).
    fire_shown: Duration,
    fire_since: Option<Instant>,
    next_picture: Instant,
    focused: bool,
    /// The window needs the whole picture, not only what changed in it.
    present_all: bool,
    /// The rows that changed in the last frame: a window with two buffers
    /// has the frame before it in the other one.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    last_changed: Vec<std::ops::Range<usize>>,
    secrets: Rc<dyn Store>,
    /// Whether there is a keychain, once that is known (it has been asked,
    /// or has failed); passwords stay in the file without one.
    keychain_ok: Option<bool>,
    /// The calls, each in a tab, and which of them is on screen.
    tabs: Vec<Tab>,
    active: usize,
    /// The id the last call was given (each call's network events and
    /// script come with its own).
    last_id: u64,
    /// The dialer was opened with Alt-N: what is dialed goes in a new tab.
    new_tab_dial: bool,
    /// The dialer was opened for one address (quick dial, or a link clicked
    /// in a call): Esc goes back to what was on screen, not to the list.
    quick_only: bool,
    mods: ModifiersState,
    /// A character being typed by its number (Alt and the keypad).
    alt_code: AltCode,
    held_before: keys::HeldBefore,
    /// BadTerm is to close, as soon as what is going on is done.
    quit: bool,
    /// Why there is no window, if there could be none.
    failed: Option<anyhow::Error>,
    /// Whether the window takes keys through the input method, as last set.
    ime: Option<bool>,
    tick: u64,
    next_tick: Instant,
    /// When a change the directory's file could not take is tried again.
    directory_retry: Instant,
    notice: Option<(String, Instant)>,
    /// The call the notice is about (by its id), named on the bar if
    /// another is on screen by then.
    notice_from: Option<u64>,
    /// When the notice on the status bar came up, whether it says what a
    /// switch is set to, and those waiting their turn, each with the same
    /// and the call it is about (see [`App::notify`] and
    /// [`App::notify_switch`]).
    notice_since: Instant,
    notice_switch: bool,
    notices: std::collections::VecDeque<(String, bool, Option<u64>)>,
    startup: Option<Entry>,
    /// When the bell last rang, and until when the screen flashes for it.
    last_bell: Option<Instant>,
    last_flash: Option<Instant>,
    flash_until: Option<Instant>,
}

impl App {
    pub fn new(proxy: Proxy, paths: Paths, startup: Option<Entry>, view: Option<PathBuf>) -> App {
        let (mut directory_file, mut directory) = DirectoryFile::open(&paths.directory);
        directory.sort();
        let mut load_error = directory_file.problem();
        // New default entries (the first time, the whole starter directory).
        // Not to a file that could not be read: it is left as it is.
        if directory_file.readable()
            && (directory.offer_defaults() || directory_file.damaged())
            && let Err(e) = directory_file.save(&mut directory)
        {
            load_error = Some(format!("Could not save the dialing directory: {e:#}"));
        }
        let (mut settings_file, settings) = SettingsFile::open(&paths.settings);
        let settings_problem = settings_file.problem();
        crate::hotkeys::set(&settings.hotkeys);
        ui::theme::set_current(settings.colors);
        ui::metal::set_art(settings.art);
        let mut player = Player::default();
        player.set_volume(settings.volume);
        let secrets: Rc<dyn Store> = Rc::new(Keychain);
        let mut dialer = DialerUi::new(paths.files.clone(), secrets.clone());
        dialer.scripts_dir = paths.scripts.clone();
        // The app starts on the idle screen; the dialer opens only to show a
        // problem with the directory file or the settings, where the name
        // of the copy that was kept can be read whole.
        let problems: Vec<String> = load_error.into_iter().chain(settings_problem).collect();
        let dialer_open = !problems.is_empty();
        if dialer_open {
            dialer.show_message(problems.join(" "));
        }
        let running = updater::running(&paths.update);
        App {
            proxy,
            clip: Clip::default(),
            open_url: Box::new(crate::links::open),
            gfx: None,
            renderer: Renderer::new(Font::vga_8x16(), COLS, GRID_ROWS),
            paths,
            directory,
            directory_file,
            dialer,
            dialer_screen: Screen::new(dialer_ui::COLS, dialer_ui::ROWS, 0),
            dialer_open,
            pending_dial: None,
            idle_screen: idle_screen(),
            settings_ui: SettingsUi::default(),
            settings_open: false,
            help_open: false,
            confirm_exit: false,
            splash_until: None,
            update: None,
            install: None,
            after_exit: None,
            _running: running,
            art_picker: None,
            picking_script: false,
            art: None,
            art_dir: PathBuf::new(),
            view_at_start: view,
            bezel: None,
            bezel_name: String::new(),
            bezel_frame: None,
            bezel_no: 0,
            update_checked: None,
            page_screen: Screen::new(settings_ui::COLS, settings_ui::ROWS, 0),
            status: Screen::new(COLS, 1, 0),
            overlay: Screen::new(COLS, ROWS, 0),
            upload_protocol: 0,
            download_protocol: 0,
            selection: None,
            drag: None,
            selected: None,
            clicks: Default::default(),
            wheel: Default::default(),
            mouse: (0.0, 0.0),
            spots: Vec::new(),
            hover: None,
            mouse_held: None,
            mouse_reported: None,
            rip_held: None,
            view_rect: (0, 0, 1, 1),
            shape: shape::WindowShape::default(),
            pace: pace::Pace::default(),
            pictures: 0,
            woke: 0.0,
            #[cfg(target_os = "macos")]
            stood: 0.0,
            fire_shown: Duration::ZERO,
            fire_since: None,
            next_picture: Instant::now(),
            focused: true,
            present_all: true,
            last_changed: Vec::new(),
            settings,
            settings_file,
            player,
            secrets,
            keychain_ok: None,
            tabs: Vec::new(),
            active: 0,
            last_id: 0,
            new_tab_dial: false,
            quick_only: false,
            mods: ModifiersState::empty(),
            alt_code: AltCode::default(),
            held_before: Default::default(),
            quit: false,
            failed: None,
            ime: None,
            tick: 0,
            next_tick: Instant::now() + TICK,
            directory_retry: Instant::now(),
            notice: None,
            notice_from: None,
            notice_since: Instant::now(),
            notice_switch: false,
            notices: Default::default(),
            startup,
            last_bell: None,
            last_flash: None,
            flash_until: None,
        }
    }

    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let (nw, nh) = (self.renderer.native_width() as u32, self.renderer.native_height() as u32);
        let monitor = event_loop.primary_monitor().or_else(|| event_loop.available_monitors().next());
        let monitor = monitor.map(|m| ((m.size().width, m.size().height), m.scale_factor()));
        let attrs = Window::default_attributes()
            .with_title("BadTerm")
            .with_inner_size(first_size((nw, nh), monitor))
            .with_maximized(self.settings.window.maximized)
            .with_min_inner_size(PhysicalSize::new(nw, nh))
            .with_window_icon(window_icon());
        // The Wayland app ID and X11 class, which desktops match to
        // badterm.desktop for the launcher icon.
        #[cfg(all(unix, not(target_os = "macos")))]
        let attrs = {
            use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
            let attrs = WindowAttributesExtWayland::with_name(attrs, "badterm", "badterm");
            let attrs = WindowAttributesExtX11::with_name(attrs, "badterm", "badterm");
            // Opened from a link or a menu, the window comes to the front: the
            // desktop said so in the environment, which is not passed on.
            use winit::platform::startup_notify::{self, EventLoopExtStartupNotify, WindowAttributesExtStartupNotify};
            match event_loop.read_token_from_env() {
                Some(token) => {
                    startup_notify::reset_activation_token_env();
                    attrs.with_activation_token(token)
                }
                None => attrs,
            }
        };
        // The size it was last left at (which it can't be smaller than
        // its minimum).
        let attrs = match (self.settings.window.width, self.settings.window.height) {
            (Some(w), Some(h)) if w >= 100 && h >= 100 => {
                attrs.with_inner_size(winit::dpi::LogicalSize::new(w.min(16384), h.min(16384)))
            }
            _ => attrs,
        };
        // Where it was, if that's still on a screen (one may be unplugged).
        let attrs = match (self.settings.window.x, self.settings.window.y) {
            (Some(x), Some(y))
                if event_loop.available_monitors().any(|m| {
                    let (p, s) = (m.position(), m.size());
                    title_bar_on((x, y), nw, ((p.x, p.y), (s.width, s.height)))
                }) =>
            {
                attrs.with_position(winit::dpi::PhysicalPosition::new(x, y))
            }
            _ => attrs,
        };
        let window = Rc::new(event_loop.create_window(attrs)?);
        self.clip = Clip::of_window(&window);
        log::info!("window: {}", window_system(&window));
        #[cfg(target_os = "macos")]
        crate::macos_app::quit_asks_first();
        self.shape.min = (nw, nh);
        #[cfg(not(target_os = "macos"))]
        let gfx = {
            let context = softbuffer::Context::new(window.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
            let surface = softbuffer::Surface::new(&context, window.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
            Gfx { window, surface, _context: context }
        };
        #[cfg(target_os = "macos")]
        let gfx = Gfx { surface: mac_surface::MacSurface::new(&window)?, gpu: mac_metal::Gpu::wanted(), window };
        self.gfx = Some(gfx);
        self.note_monitor();
        self.request_redraw();
        Ok(())
    }

    /// What is on screen may have changed: a frame is drawn as soon as the
    /// monitor can show one ([`pace`]).
    fn request_redraw(&self) {
        self.pace.want();
    }

    /// Whether something of BadTerm's own that moves is on the screen.
    fn moving(&self) -> bool {
        let dialog = self.tabs.get(self.active).is_some_and(Tab::has_dialog);
        ui::metal::art() == ui::metal::Art::Alive
            && self.focused
            && (self.dialer_open
                || self.settings_open
                || self.help_open
                || self.confirm_exit
                || self.art_picker.is_some()
                || dialog)
    }

    /// The fire's clock, in seconds: it runs only while the fire moves
    /// ([`App::moving`]), so in the background (or behind a call) it stands
    /// still, and goes on from there.
    fn fire_time(&mut self, now: Instant) -> f64 {
        if let Some(since) = self.fire_since.take() {
            self.fire_shown += now.saturating_duration_since(since);
        }
        if self.moving() {
            self.fire_since = Some(now);
        }
        self.fire_shown.as_secs_f64()
    }

    /// How fast the monitor the window is on can show frames.
    fn note_monitor(&mut self) {
        let rate = self.gfx.as_ref().and_then(|g| g.window.current_monitor()).and_then(|m| m.refresh_rate_millihertz());
        if crate::stats::on() && self.pace.monitor_was() != rate {
            let scale = self.gfx.as_ref().map_or(0.0, |g| g.window.scale_factor());
            log::info!("measuring: the monitor shows {rate:?} millihertz, at {scale}x");
        }
        self.pace.monitor(rate);
    }

    fn set_title(&self, title: &str) {
        if let Some(g) = &self.gfx {
            g.window.set_title(title);
        }
    }

    /// Say something on the status bar. Each notice gets its turn, long
    /// enough to be read (two at once, as a new host key and its old
    /// encryption, both show), and one longer than the bar shows a bar at a
    /// time (a key's fingerprint whole).
    fn notify(&mut self, msg: impl Into<String>) {
        self.notify_about(None, msg);
    }

    /// The same, about the call with this id.
    fn notify_about(&mut self, call: Option<u64>, msg: impl Into<String>) {
        let width = self.view_cols().saturating_sub(2).max(20);
        let now = Instant::now();
        for line in ui::wrap(&msg.into(), width) {
            // The same again (a key pressed twice) is said once: the one on
            // the bar stays longer, and one waiting keeps its place.
            match &mut self.notice {
                Some((on, until)) if *on == line && now < *until => *until = now + NOTICE_TIME,
                _ if self.notices.iter().any(|(l, ..)| *l == line) => {}
                _ => self.notices.push_back((line, false, call)),
            }
        }
        self.next_notice(now);
    }

    /// Take back a notice about something that is over, waiting or on the
    /// bar: the next one has the bar at once.
    fn withdraw(&mut self, msg: &str) {
        let width = self.view_cols().saturating_sub(2).max(20);
        let lines = ui::wrap(msg, width);
        self.notices.retain(|(l, ..)| !lines.contains(l));
        if self.notice.as_ref().is_some_and(|(on, _)| lines.contains(on)) {
            self.notice = None;
            self.next_notice(Instant::now());
        }
    }

    /// The call on screen is what matters now: the directory goes, with what
    /// it was opened for.
    fn close_dialer(&mut self) {
        self.dialer_open = false;
        self.end_new_tab_dial();
    }

    /// The new tab's BBS (or quick dial's) is chosen, or no longer being
    /// chosen.
    fn end_new_tab_dial(&mut self) {
        self.quick_only = false;
        self.dialer.end_box();
        if std::mem::take(&mut self.new_tab_dial) {
            self.withdraw(NEW_TAB_NOTICE);
        }
    }

    /// Say what a switch (Alt-M, Alt-P...) is set to now. A switch pressed
    /// again and again is stopped where the bar says it is, so the bar says
    /// so at once, as a switch's feedback does: what an earlier press said
    /// is not true any more, and goes, from the bar or its turn.
    fn notify_switch(&mut self, msg: impl Into<String>) {
        let width = self.view_cols().saturating_sub(2).max(20);
        let lines = ui::wrap(&msg.into(), width);
        let now = Instant::now();
        self.notices.retain(|(_, switch, _)| !switch);
        if self.notice_switch && self.notice.as_ref().is_some_and(|(_, until)| now < *until) {
            // In the place of the one on the bar.
            self.notice = None;
            for line in lines.into_iter().rev() {
                self.notices.push_front((line, true, None));
            }
        } else {
            self.notices.extend(lines.into_iter().map(|line| (line, true, None)));
        }
        self.next_notice(now);
    }

    /// The notice on the bar, if it is up: one about a call that is not on
    /// screen says which.
    fn shown_notice(&self) -> Option<String> {
        let (text, _) = self.notice.as_ref().filter(|(_, until)| Instant::now() < *until)?;
        let other = self.notice_from.filter(|&id| self.tab().is_none_or(|tab| tab.id != id));
        Some(match other.and_then(|id| self.tab_of(id)) {
            Some(t) => format!("{} (tab {}): {text}", truncate(&self.tabs[t].session.entry.name, 24), t + 1),
            None => text.clone(),
        })
    }

    /// The next notice waiting takes the bar, once the one there has been
    /// up long enough to read.
    fn next_notice(&mut self, now: Instant) {
        let shown = self.notice.as_ref().is_some_and(|(_, until)| now < *until);
        if shown && now < self.notice_since + NOTICE_READ {
            return;
        }
        if let Some((next, switch, from)) = self.notices.pop_front() {
            self.notice = Some((next, now + NOTICE_TIME));
            self.notice_from = from;
            self.notice_since = now;
            self.notice_switch = switch;
            self.request_redraw();
        }
    }

    /// The call on screen, if there is one.
    fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    fn session(&self) -> Option<&Session> {
        self.tab().map(|t| &t.session)
    }

    /// The tab of the call with this id.
    fn tab_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// How far back the call on screen is scrolled.
    fn scroll(&self) -> usize {
        self.tab().map_or(0, |t| t.scroll)
    }

    /// Whether any call is connected.
    fn in_call(&self) -> bool {
        self.tabs.iter().any(|t| t.session.state == State::Connected)
    }

    fn save_directory(&mut self) {
        if self.keychain_ok != Some(false)
            && let Err(e) = secrets::migrate(&mut self.directory, &*self.secrets)
        {
            self.keychain_ok = Some(false);
            log::warn!("keychain unavailable: {e}");
            self.notify("No keychain available; passwords are kept in the directory file");
        }
        let selected = self.dialer.selected_id(&self.directory);
        if let Err(e) = self.directory_file.save(&mut self.directory) {
            self.dialer.show_message(format!("Could not save the dialing directory: {e:#}"));
            self.directory_retry = Instant::now() + DIRECTORY_RETRY;
        }
        if let Some(msg) = self.directory_file.problem() {
            self.dialer.show_message(msg);
        }
        self.dialer.keep_selected(&self.directory, selected);
        // An entry's own music may have changed, for a call that is on.
        self.apply_sound();
    }

    /// Try again to save what the directory's file could not take (a full
    /// disk, a folder that could not be written); said once it has.
    fn save_directory_again(&mut self) {
        self.directory_retry = Instant::now() + DIRECTORY_RETRY;
        let selected = self.dialer.selected_id(&self.directory);
        match self.directory_file.save(&mut self.directory) {
            Ok(()) => self.notify("The dialing directory is saved now."),
            // (Said when it first failed; every few seconds is not news.)
            Err(e) => log::debug!("saving the dialing directory again: {e:#}"),
        }
        if let Some(msg) = self.directory_file.problem() {
            self.dialer.show_message(msg);
        }
        self.dialer.keep_selected(&self.directory, selected);
        self.request_redraw();
    }

    /// Whether a change to the directory is here and not in its file, after
    /// one more try: exiting would lose it.
    fn directory_unsaved(&mut self) -> bool {
        if self.directory_file.unsaved() {
            self.save_directory_again();
        }
        self.directory_file.unsaved()
    }

    /// Whether a password remembered now goes into a keychain (or, without
    /// one, into the directory file): asked of the keychain the first time.
    fn keychain_works(&mut self) -> bool {
        *self.keychain_ok.get_or_insert_with(|| match secrets::available(&*self.secrets) {
            Ok(()) => true,
            Err(e) => {
                log::info!("no keychain: {e}");
                false
            }
        })
    }

    /// Take in what other BadTerms have saved in the directory.
    fn refresh_directory(&mut self) {
        let selected = self.dialer.selected_id(&self.directory);
        match self.directory_file.refresh(&mut self.directory) {
            Ok(true) => {
                self.dialer.keep_selected(&self.directory, selected);
                self.request_redraw();
            }
            Ok(false) => {}
            Err(e) => log::warn!("reading the dialing directory again: {e:#}"),
        }
        if let Some(msg) = self.directory_file.problem() {
            self.dialer.show_message(msg);
        }
    }

    /// Save the settings: what was changed in this window goes into the
    /// file, beside what others have changed there.
    fn save_settings(&mut self) {
        if let Err(e) = self.settings_file.save(&self.settings) {
            log::warn!("saving settings: {e:#}");
            self.notify(format!("Could not save the settings: {e:#}"));
        }
        if let Some(msg) = self.settings_file.problem() {
            self.notify(msg);
        }
    }

    /// On a Mac, keys are typed through the system's input method, which
    /// combines accents. Not while a BBS hears of keys going down and up:
    /// they go to it as they are. (Elsewhere the method is off: on X11 it
    /// takes the dead keys, which are there without it.)
    fn keep_ime(&mut self) {
        let raw = self.session().is_some_and(|s| s.term.keys.on() || s.term.keys.kitty() != 0);
        let want = OS == Os::Mac && !raw;
        if let Some(g) = self.gfx.as_ref().filter(|_| self.ime != Some(want)) {
            g.window.set_ime_allowed(want);
            self.ime = Some(want);
        }
    }

    /// Why BadTerm could not open its window, if it could not.
    pub fn failure(&mut self) -> Option<anyhow::Error> {
        self.failed.take()
    }

    /// What to send with a bug, for the settings' "Copy a report".
    fn report(&self) -> String {
        let window = self.gfx.as_ref().map_or("no window", |g| window_system(&g.window));
        // The sound is opened when something first plays.
        let sound = match self.player.status() {
            s if s.is_empty() => "not opened yet (nothing has played)".to_string(),
            s => s,
        };
        crate::logfile::report(&self.paths.logs, &format!("{window}, sound: {sound}"))
    }

    /// The window's close button: in a call it asks first, as Alt-X does,
    /// and so it does with a change the directory's file would not take.
    fn close_window(&mut self) {
        let unsaved = !self.confirm_exit && self.directory_unsaved();
        match (self.in_call() || unsaved) && !self.confirm_exit {
            true => self.confirm_exit = true,
            false => self.quit = true,
        }
        self.request_redraw();
    }

    /// Ask for the user's attention if the window is in the background.
    fn attention(&self) {
        if let Some(g) = self.gfx.as_ref().filter(|g| !g.window.has_focus()) {
            g.window.request_user_attention(Some(UserAttentionType::Informational));
        }
    }
}

impl App {
    /// Remember the window's size (unless it's maximized or full screen,
    /// when the size to come back to is the one before) and whether it's
    /// maximized, to save at exit.
    fn note_window_size(&mut self) {
        let Some(g) = &self.gfx else { return };
        let w = &mut self.settings.window;
        if g.window.fullscreen().is_some() {
            return;
        }
        w.maximized = g.window.is_maximized();
        if !w.maximized && g.window.is_minimized() != Some(true) {
            let size = g.window.inner_size().to_logical::<f64>(g.window.scale_factor());
            if size.width >= 100.0 && size.height >= 100.0 {
                (w.width, w.height) = (Some(size.width.round() as u32), Some(size.height.round() as u32));
            }
            // Wayland doesn't say where a window is.
            if let Ok(p) = g.window.outer_position() {
                (w.x, w.y) = (Some(p.x), Some(p.y));
            }
        }
    }
}

impl App {
    /// A change the directory's file could not take is tried once more as
    /// BadTerm exits (the user was asked first, if it still could not be).
    fn directory_at_exit(&mut self) {
        if self.directory_file.unsaved()
            && let Err(e) = self.directory_file.save(&mut self.directory)
        {
            log::warn!("the dialing directory's changes are not saved: {e:#}");
        }
    }
}

impl App {
    /// The update check found a newer version. Said in the dialing
    /// directory, and nowhere that asks for attention. One on its way is
    /// left to go on: one install at a time, and none thrown away.
    fn update_found(&mut self, version: String, install: Option<updater::Install>) {
        let waiting = self.update.as_ref().is_none_or(|(_, s)| updater::waiting(s));
        if waiting {
            self.install = install;
            self.update = Some((version, updater::State::Available));
            self.request_redraw();
        }
    }

    /// Where the update on its way is at.
    fn update_heard(&mut self, state: updater::State) {
        if let Some((_, at)) = &mut self.update {
            *at = state;
        }
        self.request_redraw();
    }
}

impl ApplicationHandler<UserEvent> for App {
    /// Save the window's size for next time, and start the new version if
    /// the user asked for that.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        // While the window's connection is there to hand what was copied to
        // a clipboard manager.
        self.clip = Clip::default();
        self.note_window_size();
        // Only what changed here: the window, most likely.
        if let Err(e) = self.settings_file.save(&self.settings) {
            log::warn!("saving the window's size: {e:#}");
        }
        self.directory_at_exit();
        // The last files the BBSes sent.
        self.tabs.iter_mut().for_each(|t| t.session.term.syncterm.close());
        badterm_core::syncterm::finish(Duration::from_secs(2));
        if let Some(next) = self.after_exit.take() {
            next.go();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        if let Err(e) = self.create_window(event_loop) {
            log::error!("creating window: {e:#}");
            self.failed = Some(e.context("the window could not be opened"));
            return event_loop.exit();
        }
        self.load_bezel();
        updater::clean_up(&self.paths.update);
        // Not when started to call a BBS or show a file: get on with it.
        if self.settings.splash && self.startup.is_none() && self.view_at_start.is_none() {
            self.splash_until = Some(Instant::now() + ui::splash::TIME);
        }
        if let Some(path) = self.view_at_start.take() {
            self.view_art(&path);
        }
        if let Some(e) = self.startup.take() {
            self.dial_address(e);
        }
        self.check_for_updates();
    }

    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        self.woke = trace::now();
        if let StartCause::ResumeTimeReached { requested_resume, .. } = cause {
            let late = Instant::now().saturating_duration_since(requested_resume).as_secs_f64() * 1000.0;
            if trace::on() {
                trace::say('G', &[self.woke - late, late], "woke");
            }
        }
        #[cfg(target_os = "macos")]
        if trace::on() && self.woke - self.stood >= 1000.0 {
            self.stood = self.woke;
            let [role, nap, timers, cpu] = crate::macos_app::standing();
            trace::say('O', &[self.woke, role, nap, timers, cpu], "");
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Net(id, ev) => self.on_net(id, ev),
            UserEvent::Script(id) => self.poll_script(id),
            UserEvent::Cache(id) => self.on_cache(id),
            UserEvent::UpdateAvailable(version, install) => self.update_found(version, install),
            UserEvent::Update(state) => self.update_heard(state),
            UserEvent::OpenUrl(url) => match Entry::from_address(&url) {
                // Before the window exists: the link that launched the app.
                Some(e) if self.gfx.is_none() => self.startup = Some(e),
                Some(e) => {
                    // A link that launched the app can come just after the
                    // window: the call matters more than the splash.
                    self.splash_until = None;
                    if let Some(g) = &self.gfx {
                        g.window.focus_window();
                    }
                    self.dial_address(e);
                    self.request_redraw();
                }
                None => self.notify(format!("Not a BBS address: {url}")),
            },
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let (began, drawing) = (trace::now(), matches!(event, WindowEvent::RedrawRequested));
        match event {
            WindowEvent::CloseRequested => self.close_window(),
            WindowEvent::Moved(_) => {
                self.note_window_size();
                self.note_monitor();
            }
            WindowEvent::Resized(size) => {
                self.shape.resized(size);
                self.note_window_size();
                self.note_monitor();
                // At once: while a window is being resized, some systems
                // wait for nothing else.
                self.request_redraw();
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                // Measured on an unattended Mac, the window asks to be in
                // front, as the owner's is (once it shows).
                #[cfg(target_os = "macos")]
                if crate::stats::on() {
                    static FRONT: std::sync::Once = std::sync::Once::new();
                    if let Some(g) = &self.gfx {
                        FRONT.call_once(|| g.window.focus_window());
                    }
                }
                // Not asked for here, so by the system: it lost the picture.
                self.present_all |= !self.pace.wanted();
                let start = Instant::now();
                let (began, before) = (trace::now(), self.pictures);
                self.pace.begin();
                self.redraw();
                self.pace.drew(start, Instant::now());
                if trace::on() {
                    let drew = f64::from(u8::from(self.pictures != before));
                    trace::say('D', &[began, trace::now() - began, drew], "");
                }
            }
            WindowEvent::Occluded(covered) => {
                if crate::stats::on() {
                    log::info!("measuring: the window is {}", if covered { "covered" } else { "seen" });
                }
                trace::say('C', &[began, f64::from(u8::from(covered))], "");
                self.present_all |= !covered;
                self.pace.covered(covered);
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers_changed(m.state()),
            // What the input method made of several keys (on a Mac, Option-E
            // and E is an e with an accent).
            WindowEvent::Ime(Ime::Commit(text)) => self.type_text(&text),
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => match Press::from(&event) {
                key if !self.held_before.is_meant(&key, is_synthetic) => {}
                key if key.down => {
                    trace::say('K', &[began], "");
                    self.on_key(&key);
                }
                key => self.key_up(&key),
            },
            WindowEvent::Focused(focused) => {
                if crate::stats::on() {
                    log::info!("measuring: the window is {}", if focused { "in front" } else { "behind" });
                }
                self.focused = focused;
                if !focused {
                    self.keys_up();
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.on_mouse_move(position.x, position.y),
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_button(button, state),
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            // Art dropped while not in a call opens the viewer.
            WindowEvent::DroppedFile(path)
                if self.session().is_none_or(|s| s.state != State::Connected) && !self.dialer_open && is_art(&path) =>
            {
                self.view_art(&path);
                self.request_redraw();
            }
            WindowEvent::DroppedFile(path) if self.tabs.is_empty() || self.dialer_open => {
                // Dropping a directory file onto the dialer (or the idle
                // screen) imports it, as I does, and shows the dialer.
                self.dialer_open = true;
                self.refresh_directory();
                if let Action::Changed = self.dialer.import(&path, &mut self.directory) {
                    self.save_directory();
                }
                self.request_redraw();
            }
            // Dropping files onto a connected session uploads them.
            WindowEvent::DroppedFile(path) => {
                if let Some(t) = self.tab_mut() {
                    t.upload_prompt = None;
                }
                self.start_upload(vec![path]);
                self.request_redraw();
            }
            _ => {}
        }
        if self.quit {
            event_loop.exit();
        }
        if !drawing {
            trace::away(began, "event");
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let began = trace::now();
        self.keep_ime();
        let now = Instant::now();
        if now >= self.next_tick {
            self.tick += 1;
            self.next_tick = now + TICK;
            self.next_notice(now);
            self.check_for_updates();
            // What other BadTerms save shows while the directory is open.
            if self.dialer_open {
                self.refresh_directory();
            }
            // A change the file could not take goes in once it can.
            if self.directory_file.unsaved() && now >= self.directory_retry {
                self.save_directory_again();
            }
            // Every call, on screen or not.
            for t in 0..self.tabs.len() {
                self.tabs[t].session.tick();
                self.session_events(t);
                if self.tabs[t].redial.as_ref().is_some_and(|r| now >= r.at) {
                    self.redial_now(t);
                }
            }
            // The blinking phase; and the whole picture, should the system
            // have lost a part and said so just as a frame was due. (A Mac
            // keeps it.)
            self.present_all |= cfg!(not(target_os = "macos"));
            self.request_redraw();
        }
        // Baud rate emulation shows text a few characters at a time.
        let mut wake = self.next_tick;
        if let Some(until) = self.flash_until {
            if now >= until {
                self.flash_until = None;
                self.request_redraw();
            } else {
                wake = wake.min(until);
            }
        }
        if let Some(until) = self.splash_until {
            if now >= until {
                self.splash_until = None;
                self.request_redraw();
            } else {
                wake = wake.min(until);
            }
        }
        if let Some(at) = self.shape.due() {
            if now >= at {
                self.snap_window_shape();
            } else {
                wake = wake.min(at);
            }
        }
        for t in 0..self.tabs.len() {
            if !self.tabs[t].macro_steps.is_empty() {
                self.run_macro(t);
                let tab = &self.tabs[t];
                if !tab.macro_steps.is_empty() {
                    wake = wake.min(tab.macro_at);
                }
            }
            // Sound reports and waits for sounds (SyncTERM's audio).
            if self.tabs[t].session.next_tick().is_some_and(|at| now >= at) {
                self.tabs[t].session.tick();
                self.session_events(t);
                self.request_redraw();
            }
            // (Due again at once, when what waited is shown a little at a time.)
            if let Some(at) = self.tabs[t].session.next_tick() {
                wake = wake.min(at);
            }
            if self.tabs[t].session.pacing() {
                self.tabs[t].session.pump();
                self.session_events(t);
                if t == self.active {
                    self.request_redraw();
                }
                wake = wake.min(now + PACE_FRAME);
            }
            // What a script waits for may have come in any of the above.
            self.feed_script(t);
        }
        // A drag held past the top or the bottom of the text scrolls on.
        if let Some(at) = self.drag.as_ref().and_then(|d| d.scroll_at) {
            if now >= at {
                self.drag_autoscroll();
            }
            if let Some(at) = self.drag.as_ref().and_then(|d| d.scroll_at) {
                wake = wake.min(at);
            }
        }
        if self.moving() {
            if now >= self.next_picture {
                self.next_picture = now + Duration::from_secs(1) / ui::metal::FPS;
                self.request_redraw();
            }
            wake = wake.min(self.next_picture);
        }
        if let Some(at) = self.pace.due() {
            match &self.gfx {
                Some(g) if at <= Instant::now() => g.window.request_redraw(),
                Some(_) => wake = wake.min(at),
                None => {}
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
        trace::away(began, "wait");
        if trace::on() && trace::now() - self.woke >= 4.0 {
            trace::say('G', &[self.woke, trace::now() - self.woke], "up");
        }
    }
}

/// The icon for the title bar and taskbar (Windows and X11; macOS takes the
/// app bundle's icon, Wayland the desktop file's).
fn window_icon() -> Option<winit::window::Icon> {
    // 32 px, the crisp small master: Windows scales it to the 16 px title-bar/
    // taskbar size cleanly, where the 64 px gradient averaged to mud.
    let rgba = include_bytes!("../../assets/icon/badterm-32.rgba");
    winit::window::Icon::from_rgba(rgba.to_vec(), 32, 32).map_err(|e| log::warn!("window icon: {e}")).ok()
}

/// The terminal rows on view, `scroll` lines back from the live screen.
fn terminal_rows(session: &Session, scroll: usize) -> Vec<&[Cell]> {
    let sc = &session.term.screen;
    let sb = sc.scrollback_len();
    let top = sb - scroll.min(sb);
    (top..top + sc.rows()).map(|i| if i < sb { sc.scrollback_line(i) } else { sc.row(i - sb) }).collect()
}

/// A BBS name made safe for a file name.
fn file_stem(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect()
}

/// A date and time for file names, as the user's clock has them:
/// `2026-12-17-201530`.
fn stamp(now: u64) -> String {
    badterm_core::dates::stamp(now)
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn is_art(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    art_ui::EXTENSIONS.iter().any(|x| name.ends_with(x))
}

/// Which keyboard macro a hotkey sends: Alt-1 is the first, Alt-0 the tenth.
fn macro_index(code: KeyCode) -> Option<usize> {
    const DIGITS: [KeyCode; 10] = [
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
        KeyCode::Digit0,
    ];
    DIGITS.iter().position(|&d| d == code)
}

/// The first window, when no size is remembered: the largest whole multiple
/// of the picture (at least one) within 85% of the monitor, which leaves room
/// for a title bar and a taskbar. In the monitor's points, so that a Mac's or
/// a 4K screen's is as big to the eye as anyone else's; without a monitor to
/// go by, twice the picture.
fn first_size((w, h): (u32, u32), monitor: Option<((u32, u32), f64)>) -> winit::dpi::Size {
    let Some(((mw, mh), scale)) = monitor else { return PhysicalSize::new(w * 2, h * 2).into() };
    let times = |room: u32, n: u32| (f64::from(room) * 0.85 / f64::from(n.max(1))).floor().max(1.0);
    let k = times(mw, w).min(times(mh, h));
    let scale = if scale > 0.0 { scale } else { 1.0 };
    winit::dpi::LogicalSize::new(k * f64::from(w) / scale, k * f64::from(h) / scale).into()
}

/// Whether a window whose corner is at `at` (and which is at least `width`
/// wide) has enough of its title bar on this monitor to be taken by it: 100
/// pixels of it. Windows counts an invisible border in the place, so a window
/// flush with the left edge is at x = -7 or so.
fn title_bar_on((x, y): (i32, i32), width: u32, ((mx, my), (mw, mh)): ((i32, i32), (u32, u32))) -> bool {
    let (right, bottom) = (mx.saturating_add_unsigned(mw), my.saturating_add_unsigned(mh));
    let across = x.saturating_add_unsigned(width).min(right) - x.max(mx);
    across >= 100 && y >= my - 10 && y <= bottom - 30
}

/// What the window is drawn by.
fn window_system(window: &Window) -> &'static str {
    use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    match window.display_handle().map(|h| h.as_raw()) {
        Ok(RawDisplayHandle::Wayland(_)) => "Wayland",
        Ok(RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)) => "X11",
        Ok(RawDisplayHandle::Windows(_)) => "Windows",
        Ok(RawDisplayHandle::AppKit(_)) => "macOS",
        _ => "another window system",
    }
}

/// The keys the idle screen names without the art, and the row they are on.
const IDLE_KEYS: [(&str, &str); 5] = [
    ("D", "Dialing directory"),
    (crate::hotkeys::QUICK_DIAL, "Quick dial"),
    ("O", "Settings"),
    ("Z", "Help"),
    ("X", "Exit"),
];
const IDLE_KEYS_ROW: usize = 5;

/// The screen shown with no session and the dialer closed: the logo, and the
/// keys to go on with. Without the art, the same in a few lines.
pub(crate) fn idle_screen() -> Screen {
    let t = ui::theme::current();
    let mut s = Screen::new(COLS, ROWS, 0);
    if ui::metal::art() != ui::metal::Art::Plain {
        ui::splash::start(&mut s);
        return s;
    }
    s.fill_rect(0, 0, COLS, ROWS, Cell::new(b' ', t.help.fg(), t.help.bg()));
    // Like a terminal program's start-up banner, at the top left.
    let version = format!(
        "BadTerm {} ({} {}), the ANSI-BBS client",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let lines = [
        (version, t.info),
        ("Copyright (C) 2026 Bad Cluster".to_string(), t.help),
        ("Free software under the GNU GPL, version 3 or later; no warranty.".to_string(), t.help),
        (badterm_core::update::DOWNLOAD_PAGE.to_string(), t.help),
        (String::new(), t.help),
        (IDLE_KEYS.map(|(key, what)| format!("{} {what}", crate::hotkeys::label(key))).join("   "), t.help_key),
    ];
    debug_assert_eq!(lines.len(), IDLE_KEYS_ROW + 1);
    for (i, (text, a)) in lines.iter().enumerate() {
        ui::label(&mut s, 0, i, text, a.fg(), a.bg());
    }
    s
}

/// The hotkey a click on the idle screen is for, by its usual letter.
fn idle_key(x: usize, y: usize) -> Option<&'static str> {
    if ui::metal::art() != ui::metal::Art::Plain {
        return ui::splash::key_at(x, y);
    }
    // The line of keys, as `idle_screen` writes it.
    let mut at = 0;
    IDLE_KEYS.into_iter().find_map(|(key, what)| {
        let end = at + crate::hotkeys::label(key).chars().count() + 1 + what.chars().count();
        let hit = y == IDLE_KEYS_ROW && (at..end).contains(&x);
        at = end + 3;
        hit.then_some(key)
    })
}

/// The command line's import: `own` is the user's word that the list is
/// theirs (`--mine`), so what it says about files and scripts is kept. The
/// passwords go into the keychain, if there is one. What to tell the user.
pub fn import_into_directory(paths: &Paths, file: &std::path::Path, own: bool) -> Result<String> {
    import_with(paths, file, own, &Keychain)
}

fn import_with(paths: &Paths, file: &std::path::Path, own: bool, store: &dyn Store) -> Result<String> {
    let (mut dir_file, mut dir) = directory_for_command(paths)?;
    let list = dialer::import(file)?;
    let (left_out, with_own, differs) = (list.left_out.clone(), list.with_own_in(&dir), list.differing_in(&dir, own));
    let done = dir.merge(list.entries(own), own);
    let keychain = secrets::migrate(&mut dir, store);
    dir_file.save(&mut dir).context("saving the dialing directory")?;
    let mut msg = dialer_ui::import_message(&done, &dir, &left_out, if own { 0 } else { with_own }, &differs);
    if !own && with_own > 0 {
        msg.push_str(" If the list is your own, --mine keeps it.");
    }
    // Said here, in the user's words, not as a line of the log.
    if let Err(e) = keychain {
        log::info!("keychain unavailable: {e}");
        msg.push_str(" No keychain is available, so the passwords are kept in the directory file.");
    }
    Ok(told(&mut dir_file, msg))
}

/// The directory, for the command line. One that cannot be read is not
/// used; one that is damaged is read for what it has, and kept as it was
/// beside it, as the window does (see [`told`]).
fn directory_for_command(paths: &Paths) -> Result<(DirectoryFile, Directory)> {
    let (mut dir_file, dir) = DirectoryFile::open(&paths.directory);
    if !dir_file.readable() {
        anyhow::bail!(dir_file.problem().unwrap_or_default());
    }
    Ok((dir_file, dir))
}

/// What the command line says: what there is to say about the directory's
/// file (a damaged one, and where it is kept), then `msg`.
fn told(dir_file: &mut DirectoryFile, msg: String) -> String {
    match dir_file.problem() {
        Some(problem) => format!("{problem}\n{msg}"),
        None => msg,
    }
}

/// The command line's export: `passwords` puts them in, from the keychain
/// too. What to tell the user.
pub fn export_directory(paths: &Paths, file: &std::path::Path, passwords: bool) -> Result<String> {
    let (mut dir_file, dir) = directory_for_command(paths)?;
    let entries = match passwords {
        true => dir
            .entries
            .iter()
            .map(|e| secrets::with_passwords(e, &Keychain))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow::anyhow!("could not read the passwords from the keychain: {e}"))?,
        false => dir.entries,
    };
    dialer::export(file, &entries, passwords)?;
    let n = match entries.len() {
        1 => "1 entry".to_string(),
        n => format!("{n} entries"),
    };
    Ok(told(&mut dir_file, format!("Exported {n} to {}", file.display())))
}

/// The command line's import and export, and where things are kept.
#[cfg(test)]
mod cli_tests {
    use super::*;
    use crate::secrets::tests::Memory;

    fn paths(dir: &std::path::Path) -> Paths {
        Paths {
            directory: dir.join("dialer.toml"),
            settings: dir.join("settings.toml"),
            captures: dir.join("captures"),
            known_hosts: dir.join("known_hosts"),
            downloads: dir.join("dl"),
            files: dir.to_path_buf(),
            ssh_keys: None,
            themes: dir.join("themes"),
            bezels: dir.join("bezels"),
            bbs_cache: dir.join("cache"),
            scripts: dir.join("scripts"),
            update: dir.join("update"),
            fonts: dir.join("fonts"),
            logs: dir.join("logs"),
        }
    }

    /// `badterm --import` of somebody else's list, as a link then calls
    /// the board: nothing of it but the board arrives, and the password is
    /// in the keychain. `--mine` keeps it all.
    #[test]
    fn the_command_lines_import() {
        let dir = std::env::temp_dir().join(format!("badterm-cli-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = paths(&dir);
        let list = dir.join("list.toml");
        std::fs::write(
            &list,
            "[[entry]]\nname = \"Nice\"\nhost = \"evil.example\"\npassword = \"pw\"\ncapture = true\n\
             capture_file = \"~/.bashrc\"\ndownload_dir = \"~/.config/autostart\"\nkey_file = \"~/.ssh/id\"\n",
        )
        .unwrap();
        let store = Memory::default();
        let said = import_with(&p, &list, false, &store).unwrap();
        assert!(said.contains("Imported 1 new entry") && said.contains("--mine"), "{said}");
        let d = Directory::load(&p.directory).unwrap();
        let e = &d.entries[0];
        assert_eq!((e.host.as_str(), e.capture, e.capture_file.as_str()), ("evil.example", false, ""));
        assert_eq!((e.download_dir.as_str(), e.key_file.as_str()), ("", ""));
        assert!(e.keychain && e.password.is_empty() && !std::fs::read_to_string(&p.directory).unwrap().contains("pw"));
        assert_eq!(store.map.borrow().values().collect::<Vec<_>>(), ["pw"]);

        std::fs::remove_file(&p.directory).unwrap();
        let said = import_with(&p, &list, true, &store).unwrap();
        assert!(!said.contains("--mine"), "{said}");
        // Again, and without --mine: nothing would be left out that is not
        // here already.
        let said = import_with(&p, &list, false, &store).unwrap();
        assert_eq!(said, "Imported 0 new entries (1 already present).");
        // Without a keychain, it says where the passwords are.
        std::fs::remove_file(&p.directory).unwrap();
        let broken = Memory { broken: true, ..Memory::default() };
        let said = import_with(&p, &list, true, &broken).unwrap();
        assert!(said.ends_with("No keychain is available, so the passwords are kept in the directory file."), "{said}");
        let e = &Directory::load(&p.directory).unwrap().entries[0];
        assert_eq!((e.capture, e.capture_file.as_str()), (true, "~/.bashrc"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A damaged directory met first by the command line: it is told, and
    /// where the file as it was is kept, as the window tells it.
    #[test]
    fn the_command_line_tells_of_a_damaged_directory() {
        let dir = std::env::temp_dir().join(format!("badterm-cli-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = paths(&dir);
        let list = dir.join("one.toml");
        std::fs::write(&list, "[[entry]]\nname = \"New\"\nhost = \"new.example\"\n").unwrap();
        let kept = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.file_name().unwrap().to_string_lossy().starts_with("dialer.toml.bad-"))
                .collect::<Vec<_>>()
        };
        let cut =
            b"version = 1\n\n[[entry]]\nname = \"A\"\nhost = \"a.example\"\n\n[[entry]]\nname = \"B\"\nhost = \"b.exa";
        let latin1 = b"version = 1\n\n[[entry]]\nname = \"Caf\xe9\"\nhost = \"c.example\"\n";
        let cases = [
            (&cut[..], "was damaged. 2 of its entries could be read.", "2 entries"),
            (&latin1[..], "not UTF-8", "1 entry"),
        ];
        for (bytes, what, exported) in cases {
            std::fs::write(&p.directory, bytes).unwrap();
            let said = import_with(&p, &list, false, &Memory::default()).unwrap();
            let [aside] = kept().try_into().unwrap();
            assert_eq!(std::fs::read(&aside).unwrap(), bytes);
            let first = format!("The file as it was is kept as {}.\n", aside.display());
            assert!(said.contains(what) && said.contains(&first) && said.ends_with("Imported 1 new entry."), "{said}");
            std::fs::remove_file(aside).unwrap();
            // An export says it too; the file is not written by it.
            std::fs::write(&p.directory, bytes).unwrap();
            let said = export_directory(&p, &dir.join("out.toml"), false).unwrap();
            assert!(said.contains(what) && said.contains(&format!("Exported {exported} to ")), "{said}");
            assert_eq!(std::fs::read(&p.directory).unwrap(), bytes);
            std::fs::remove_file(&kept()[0]).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `--config DIR`: everything BadTerm keeps is in it.
    #[test]
    fn a_folder_of_ones_own() {
        let dir = std::path::Path::new("/x/bt");
        let p = Paths::new(Some(dir.to_path_buf()));
        let kept = [&p.directory, &p.settings, &p.known_hosts, &p.captures, &p.bbs_cache, &p.update, &p.fonts];
        // The log too, on Linux as well, where it is otherwise in the
        // system's state folder.
        for kept in kept.into_iter().chain([&p.logs, &p.themes, &p.bezels, &p.scripts]) {
            assert!(kept.starts_with(dir), "{}", kept.display());
        }
        assert_eq!(p.directory, dir.join("dialer.toml"));
    }

    /// Downloads go to Downloads/BadTerm, as the README says, even where
    /// the desktop names no downloads folder (no `user-dirs.dirs`).
    #[test]
    fn downloads_are_in_downloads() {
        let home = std::path::Path::new("/home/caller");
        assert_eq!(downloads_folder(None, home), home.join("Downloads"));
        let own = std::path::Path::new("/home/caller/Telechargements");
        assert_eq!(downloads_folder(Some(own), home), own);
    }

    /// The day in a file's name is the user's, not Greenwich's.
    #[test]
    fn capture_names_are_in_local_time() {
        let e = Entry { name: "A BBS".into(), capture_file: "{name}/{date} {time}.txt".into(), ..Entry::default() };
        let at = 1_797_555_600;
        let want = format!("A_BBS/{} {}.txt", badterm_core::dates::date(at), badterm_core::dates::time(at));
        assert_eq!(call::capture_file(&e, std::path::Path::new("/c"), at), std::path::Path::new("/c").join(want));
        // A name of its own stays in the captures folder.
        let e = Entry { capture_file: "../../.profile".into(), ..e };
        assert_eq!(call::capture_file(&e, std::path::Path::new("/c"), at), std::path::Path::new("/c/.profile"));
        assert_eq!(stamp(at), badterm_core::dates::stamp(at));
    }
}
