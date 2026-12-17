//! Display preferences kept between runs, in `settings.toml` next to the
//! dialing directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
pub use badterm_core::dialer::{BellMode, Music};
use badterm_core::files;
pub use badterm_core::modem::ModemConfig;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use badterm_core::Encoding;

use crate::crt::{CrtMode, Curvature, Glow, Scanlines};
use crate::ui::metal::Art;
use crate::ui::theme::Theme;

/// The shape the text area is shown at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aspect {
    /// As each system's own screen showed it (see [`Aspect::machine_ratio`]).
    #[default]
    Machine,
    /// Square pixels: 640x400 is 16:10.
    Square,
    /// As on a CRT.
    #[serde(rename = "4:3")]
    FourThree,
    #[serde(rename = "16:10")]
    SixteenTen,
    #[serde(rename = "16:9")]
    SixteenNine,
}

impl Aspect {
    pub const ALL: [Aspect; 5] =
        [Aspect::Machine, Aspect::Square, Aspect::FourThree, Aspect::SixteenTen, Aspect::SixteenNine];

    pub fn name(self) -> &'static str {
        match self {
            Aspect::Machine => "As the machine showed it",
            Aspect::Square => "Square pixels",
            Aspect::FourThree => "4:3, as on a CRT",
            Aspect::SixteenTen => "16:10",
            Aspect::SixteenNine => "16:9",
        }
    }

    /// The shape of the text area on the system's own screen, as SyncTERM
    /// shows each mode (`conio/vidmodes.c`): a C128's 640x200 and a 40-column
    /// screen are 4:3, not 3.2 or taller than wide; a teletext page is
    /// 1.28. None (square pixels) for the PC's 80x25, 80x28, 80x50 and
    /// 132x37, as art viewers show them and BadTerm always has.
    pub fn machine_ratio(encoding: Encoding, cols: usize, rows: usize) -> Option<f64> {
        match encoding {
            Encoding::Petscii => Some(6.0 / 5.0),
            Encoding::Viewdata | Encoding::Mode7 => Some(3077.0 / 2400.0),
            Encoding::C128 | Encoding::Atascii | Encoding::Rip | Encoding::Igs | Encoding::Skypix => Some(4.0 / 3.0),
            _ => match (cols, rows) {
                (80, 25 | 28 | 50) | (132, 37) => None,
                (132, 52) => Some(5.0 / 4.0),
                _ => Some(4.0 / 3.0),
            },
        }
    }

    /// Width over height to force, or None for square pixels (and for
    /// [`Aspect::Machine`], which depends on the screen).
    pub fn ratio(self) -> Option<f64> {
        match self {
            Aspect::Machine | Aspect::Square => None,
            Aspect::FourThree => Some(4.0 / 3.0),
            Aspect::SixteenTen => Some(16.0 / 10.0),
            Aspect::SixteenNine => Some(16.0 / 9.0),
        }
    }

    pub fn next(self) -> Aspect {
        let i = Aspect::ALL.iter().position(|&a| a == self).unwrap_or(0);
        Aspect::ALL[(i + 1) % Aspect::ALL.len()]
    }
}

/// Settings files from before the choice of shapes said `aspect = true`.
fn aspect_or_bool<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Aspect, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Old(bool),
        New(Aspect),
    }
    Ok(match Either::deserialize(d)? {
        Either::Old(true) => Aspect::FourThree,
        Either::Old(false) => Aspect::Square,
        Either::New(a) => a,
    })
}

/// How the screen is fitted to the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScaleMode {
    /// Whole-number steps in a window, as large as fits when full screen
    /// or maximized.
    Auto,
    /// Always whole-number steps, so every pixel is exact.
    Integer,
    /// As large as fits, keeping the shape; a window is kept in that
    /// shape too, so there are no borders.
    #[default]
    Fit,
    /// The whole window, whatever its shape.
    Stretch,
}

impl ScaleMode {
    pub const ALL: [ScaleMode; 4] = [ScaleMode::Auto, ScaleMode::Integer, ScaleMode::Fit, ScaleMode::Stretch];

    pub fn name(self) -> &'static str {
        match self {
            ScaleMode::Auto => "Auto",
            ScaleMode::Integer => "Whole numbers",
            ScaleMode::Fit => "Fit, keep shape",
            ScaleMode::Stretch => "Stretch to fill",
        }
    }
}

/// What the right mouse button does over a BBS's screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RightClick {
    /// Pastes, as in SyncTERM and Windows's own console.
    #[default]
    Paste,
    Nothing,
}

/// The folders the user has chosen, in [`Folders::NAMES`] order; `None`
/// is BadTerm's default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folders {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloads: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captures: Option<PathBuf>,
    /// Where Alt-S saves the scrollback or screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saves: Option<PathBuf>,
    /// Where the upload picker starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploads: Option<PathBuf>,
    /// Where the ANSI viewer's picker starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art: Option<PathBuf>,
}

impl Folders {
    pub const NAMES: [&str; 5] = ["Downloads", "Captures", "Saved screens", "Uploads start in", "ANSI art starts in"];
    pub const DOWNLOADS: usize = 0;
    pub const CAPTURES: usize = 1;
    pub const SAVES: usize = 2;
    pub const UPLOADS: usize = 3;
    pub const ART: usize = 4;

    fn slot(&mut self, i: usize) -> &mut Option<PathBuf> {
        match i {
            0 => &mut self.downloads,
            1 => &mut self.captures,
            2 => &mut self.saves,
            3 => &mut self.uploads,
            _ => &mut self.art,
        }
    }

    pub fn get(&self, i: usize) -> Option<&PathBuf> {
        [&self.downloads, &self.captures, &self.saves, &self.uploads, &self.art][i].as_ref()
    }

    pub fn set(&mut self, i: usize, path: Option<PathBuf>) {
        *self.slot(i) = path;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Phosphor mode: the CRT look (Alt-P).
    pub crt: CrtMode,
    /// How much phosphor mode's bright text glows.
    pub glow: Glow,
    /// How strong phosphor mode's scanlines are.
    pub scanlines: Scanlines,
    /// How curved phosphor mode's glass is.
    pub curvature: Curvature,
    /// 9-pixel-wide character cells, as on a VGA (Alt-W).
    pub nine_dot: bool,
    /// The shape the screen is shown at (Alt-A).
    #[serde(deserialize_with = "aspect_or_bool")]
    pub aspect: Aspect,
    /// How the screen is scaled to the window.
    pub scaling: ScaleMode,
    pub music: Music,
    /// How loud BadTerm is, in percent.
    pub volume: u8,
    /// What the bell (Ctrl-G) does; a directory entry can choose its own.
    pub bell: BellMode,
    /// Whether text and the cursor blink.
    pub blinking: bool,
    pub right_click: RightClick,
    /// Call a busy or unreachable BBS again, a few times.
    pub redial: bool,
    /// After a call to a BBS that is not in the dialing directory, ask
    /// whether to add it.
    pub offer_to_save: bool,
    /// The colors of BadTerm's own screens.
    pub colors: Theme,
    /// The monitor bezel drawn around the screen, by name; empty for none.
    pub bezel: String,
    /// Keyboard macros, Alt-1 to Alt-0 (see [`crate::macros`]).
    pub macros: Vec<String>,
    /// Where files go and where pickers start; unset ones are the defaults.
    pub folders: Folders,
    /// How BadTerm's own screens are drawn.
    pub art: Art,
    /// Show the splash screen at start.
    pub splash: bool,
    /// Ask the project's server for a newer version, as BadTerm starts and
    /// once a day. On unless turned off.
    pub check_updates: bool,
    /// The modem, for directory entries that dial out with one.
    pub modem: ModemConfig,
    /// The font and screen mode (columns, rows) a new directory entry
    /// starts with.
    pub entry_font: u8,
    pub entry_screen: (u16, u16),
    /// Hotkeys moved from their usual keys (see [`crate::hotkeys`]).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hotkeys: BTreeMap<String, String>,
    /// The window as it was last left, to open it the same way.
    pub window: WindowState,
}

/// The window's size (in logical pixels, so it's the same on a screen of
/// another scale), where it was (its top left, in the desktop's pixels;
/// not on Wayland, which places windows itself) and whether it was
/// maximized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    pub maximized: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            // Crisp pixels; phosphor mode (Alt-P) is there to turn on, as a
            // color CRT with a light glow, medium scanlines and flat glass.
            crt: CrtMode::Off,
            glow: Glow::Light,
            scanlines: Scanlines::Medium,
            curvature: Curvature::Off,
            nine_dot: false,
            aspect: Aspect::Machine,
            scaling: ScaleMode::Fit,
            music: Music::On,
            volume: 100,
            bell: BellMode::default(),
            blinking: true,
            right_click: RightClick::Paste,
            redial: true,
            offer_to_save: true,
            colors: Theme::default(),
            bezel: String::new(),
            macros: vec![String::new(); crate::macros::COUNT],
            folders: Folders::default(),
            art: Art::Alive,
            splash: true,
            check_updates: true,
            modem: ModemConfig::default(),
            entry_font: 0,
            entry_screen: (80, 25),
            hotkeys: BTreeMap::new(),
            window: WindowState::default(),
        }
    }
}

impl Settings {
    /// How a call's sound is set: `music` is the call's own choice, or the
    /// settings'.
    pub fn sound_for(music: Music, term: &mut badterm_core::Terminal) {
        term.music_on_csi_m = music == Music::All;
        term.audio_delay = crate::sound::DELAY;
        term.play_music(music != Music::Off);
    }

    /// The settings a file's table says, as far as this BadTerm can read
    /// them; the rest are the defaults.
    fn from_table(table: &Table) -> Settings {
        Value::Table(files::readable::<Settings>(table)).try_into().unwrap_or_default()
    }

    fn to_table(&self) -> Table {
        // (Nothing in the settings is beyond TOML.)
        Table::try_from(self).unwrap_or_default()
    }
}

/// What kind of settings file this is, for BadTerms to come.
const VERSION: i64 = 1;

/// `settings.toml`, which every BadTerm that is running shares. A save
/// writes what was changed in this one, setting by setting, into the file as
/// it is by then: what another window changed stays, and so does what this
/// version cannot read (a newer one's settings, or a value it does not
/// know), unless it is changed here.
pub struct SettingsFile {
    path: PathBuf,
    /// The settings as they were last read or saved here.
    base: Table,
    /// The settings the file had then: one gone since was taken out by
    /// another window, and is not put back.
    had: Vec<String>,
    /// Something to tell the user about the file, once.
    problem: Option<String>,
}

impl SettingsFile {
    /// Read the settings. A file that is not there, or cannot be read, gives
    /// the defaults; one that is damaged gives what can be read of it, and
    /// is kept as it was beside it.
    pub fn open(path: &Path) -> (SettingsFile, Settings) {
        files::make_private(path);
        files::clear_leftovers(path);
        let mut file = SettingsFile { path: path.to_path_buf(), base: Table::new(), had: Vec::new(), problem: None };
        let table = match file.read() {
            Ok(t) => t,
            Err(e) => {
                file.problem = Some(format!("Could not read the settings: {e:#}. The defaults are used for now."));
                Table::new()
            }
        };
        let mut settings = Settings::from_table(&table);
        file.base = settings.to_table();
        // A file from 0.4.17 or before (no version) gets the update check,
        // once: it was off for nearly everybody, as that was the default, and
        // BadTerm can now update itself. Saved, it is a change like any other.
        if !table.is_empty() && !table.contains_key("version") {
            settings.check_updates = true;
        }
        (file, settings)
    }

    /// What there is to tell the user about the file, once.
    pub fn problem(&mut self) -> Option<String> {
        self.problem.take()
    }

    /// The file's table now; an empty one if it isn't there. One that could
    /// not all be read is kept aside first.
    fn read(&mut self) -> Result<Table> {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.had.clear();
                return Ok(Table::new());
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        let (table, whole) = files::read_toml(&String::from_utf8_lossy(&bytes));
        // (Letters that are not UTF-8 are read as U+FFFD: kept too.)
        if !whole || std::str::from_utf8(&bytes).is_err() {
            let kept = match files::set_aside(&self.path, &bytes) {
                Ok(to) => format!("it is kept as {}", to.display()),
                Err(e) => format!("it could not be kept: {e}"),
            };
            log::warn!("{} was damaged; {kept}", self.path.display());
            let what = if whole { "has letters in it that are not UTF-8" } else { "was damaged" };
            self.problem = Some(format!("The settings file {what}: what could be read of it is used, and {kept}."));
        }
        self.had = table.keys().cloned().collect();
        Ok(table)
    }

    /// Save what was changed in `settings` since they were last read or
    /// saved here. A file that cannot be read is not written over.
    pub fn save(&mut self, settings: &Settings) -> Result<()> {
        let _turn = files::lock(&self.path);
        let had = std::mem::take(&mut self.had);
        let mut table = self.read()?;
        let before = table.clone();
        let now = settings.to_table();
        files::put_changes(&mut table, &self.base, &now);
        // Settings the file has never had are written out, so that it says
        // them all; and so are those every BadTerm since 1.0 writes that the
        // file has lost: a BadTerm 0.4 still open, which has no such setting,
        // wrote its own over them.
        let always = Settings::default().to_table();
        for (key, value) in &now {
            if !table.contains_key(key) && (!had.contains(key) || always.contains_key(key)) {
                table.insert(key.clone(), value.clone());
            }
        }
        if !table.contains_key("version") {
            table = Table::from_iter([("version".to_string(), Value::Integer(VERSION))].into_iter().chain(table));
        }
        if table != before || !self.path.exists() {
            let text = files::toml_text(table.clone())?;
            files::write_private(&self.path, text.as_bytes())
                .with_context(|| format!("writing {}", self.path.display()))?;
        }
        self.had = table.keys().cloned().collect();
        self.base = now;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let mut colors = Theme::default();
        colors.selected.fg = 14;
        let s = Settings {
            crt: CrtMode::Amber,
            glow: Glow::Strong,
            scanlines: Scanlines::Strong,
            curvature: Curvature::Off,
            nine_dot: true,
            aspect: Aspect::SixteenNine,
            scaling: ScaleMode::Stretch,
            music: Music::All,
            volume: 40,
            bell: BellMode::Visual,
            blinking: false,
            right_click: RightClick::Nothing,
            redial: false,
            offer_to_save: false,
            colors,
            bezel: "Beige".into(),
            macros: vec!["{user}^M".into(); 10],
            folders: Folders { downloads: Some("/tmp/dl".into()), ..Folders::default() },
            art: Art::Plain,
            splash: false,
            check_updates: false,
            modem: ModemConfig { device: "/dev/ttyUSB0".into(), init: "AT&F".into(), ..ModemConfig::default() },
            entry_font: 36,
            entry_screen: (80, 50),
            hotkeys: [("D".to_string(), "Y".to_string())].into(),
            window: WindowState { width: Some(1280), height: Some(800), x: Some(-1900), y: Some(40), maximized: true },
        };
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
        assert!(text.contains("crt = \"amber\""), "{text}");
        assert_eq!(toml::from_str::<Settings>("").unwrap(), Settings::default());
    }

    /// The machines' own shapes; a PC's 80x25 stays square.
    #[test]
    fn machine_shapes() {
        let ratio = |e, c, r| Aspect::machine_ratio(e, c, r);
        assert_eq!(ratio(Encoding::Cp437, 80, 25), None);
        assert_eq!(ratio(Encoding::Utf8, 80, 50), None);
        assert_eq!(ratio(Encoding::Cp437, 40, 25), Some(4.0 / 3.0));
        assert_eq!(ratio(Encoding::Cp437, 80, 43), Some(4.0 / 3.0));
        assert_eq!(ratio(Encoding::C128, 80, 25), Some(4.0 / 3.0));
        assert_eq!(ratio(Encoding::Petscii, 40, 25), Some(1.2));
        assert!(ratio(Encoding::Viewdata, 40, 24).is_some_and(|r| r > 1.0));
        // A settings file that says square keeps it.
        let s: Settings = toml::from_str("aspect = \"square\"").unwrap();
        assert_eq!(s.aspect, Aspect::Square);
        let s: Settings = toml::from_str("aspect = \"machine\"").unwrap();
        assert_eq!(s.aspect, Aspect::Machine);
    }

    #[test]
    fn old_aspect_setting_still_reads() {
        let s: Settings = toml::from_str("aspect = true").unwrap();
        assert_eq!(s.aspect, Aspect::FourThree);
        let s: Settings = toml::from_str("aspect = false\nscaling = \"stretch\"").unwrap();
        assert_eq!((s.aspect, s.scaling), (Aspect::Square, ScaleMode::Stretch));
        let s: Settings = toml::from_str("aspect = \"16:9\"").unwrap();
        assert_eq!(s.aspect, Aspect::SixteenNine);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("badterm-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.toml")
    }

    fn set_aside(path: &Path) -> Vec<Vec<u8>> {
        let dir = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten();
        dir.filter(|e| e.file_name().to_string_lossy().contains(".bad-"))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect()
    }

    /// Settings nobody would have by chance.
    fn chosen() -> Settings {
        Settings {
            crt: CrtMode::Green,
            volume: 40,
            check_updates: false,
            macros: vec!["{user}^M".into(); 10],
            folders: Folders { downloads: Some("/tmp/dl".into()), ..Folders::default() },
            modem: ModemConfig { device: "/dev/ttyUSB0".into(), init: "AT&F".into(), ..ModemConfig::default() },
            entry_screen: (80, 50),
            hotkeys: [("D".to_string(), "Y".to_string())].into(),
            window: WindowState { width: Some(1280), height: Some(800), ..WindowState::default() },
            ..Settings::default()
        }
    }

    /// Open, move the window, close: what happens at every exit.
    /// Settings from 0.4.17 get the update check once; later ones keep what
    /// they say.
    #[test]
    fn the_update_check_comes_on_once() {
        let dir = std::env::temp_dir().join(format!("badterm-settings-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "check_updates = false\nsplash = false\n").unwrap();
        let (mut file, mut s) = SettingsFile::open(&path);
        assert!(s.check_updates && !s.splash);
        file.save(&s).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("version = 1") && text.contains("check_updates = true"), "{text}");
        s.check_updates = false;
        file.save(&s).unwrap();
        assert!(!SettingsFile::open(&path).1.check_updates, "turned off again, it stays off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn open_and_close(path: &Path) -> Settings {
        let (mut file, mut s) = SettingsFile::open(path);
        s.window.width = Some(1000);
        file.save(&s).unwrap();
        s
    }

    /// One value a later version might write, of a setting this one has,
    /// and one setting it has not: they cost themselves and no more.
    #[test]
    fn a_value_from_a_newer_badterm_costs_only_itself() {
        let path = scratch("newer");
        // (As this version writes it, with its version first.)
        let text = format!("version = 1\n{}", files::toml_text(chosen().to_table()).unwrap());
        let text = text.replace("scaling = \"fit\"", "scaling = \"pixel-perfect\"") + "\nfuture = \"x\"\n";
        std::fs::write(&path, &text).unwrap();
        open_and_close(&path);
        let (_, s) = SettingsFile::open(&path);
        assert_eq!(s, Settings { window: WindowState { width: Some(1000), ..chosen().window }, ..chosen() });
        let now = std::fs::read_to_string(&path).unwrap();
        assert!(now.contains("scaling = \"pixel-perfect\"") && now.contains("future = \"x\""), "{now}");
        assert!(set_aside(&path).is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Each setting in turn with a value that cannot be read: the others
    /// are all there after a load, a save and a load, and so is that one.
    #[test]
    fn one_unreadable_value_per_key() {
        let path = scratch("each");
        let table = chosen().to_table();
        for key in table.keys() {
            let mut bad = table.clone();
            bad.insert(key.clone(), Value::String("\u{1f47d}".into()));
            bad.insert("version".into(), Value::Integer(VERSION));
            std::fs::write(&path, files::toml_text(bad).unwrap()).unwrap();
            let s = open_and_close(&path);
            let back = SettingsFile::open(&path).1.to_table();
            for (k, v) in &table {
                let want = if k == "window" { &s.to_table()[k] } else { v };
                if k != key {
                    assert_eq!(&back[k], want, "{key} unreadable: {k}");
                }
            }
            // Kept, unless it was changed here: the window's size is, at each
            // exit.
            let now: Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            if key != "window" {
                assert_eq!(now[key.as_str()].as_str(), Some("\u{1f47d}"), "{key}");
            }
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The file cut short at every byte (a full disk, a power cut): every
    /// setting whole before the cut is still there after a load, a save
    /// and a load, and the file as it was is kept beside it.
    #[test]
    fn every_cut_of_a_saved_file() {
        let path = scratch("cut");
        // (As this version writes it, with its version first.)
        let text = format!("version = 1\n{}", files::toml_text(chosen().to_table()).unwrap());
        let table = chosen().to_table();
        // Where each setting starts: its line at the top, or its table's
        // first header. It ends where the next one starts.
        let mut starts: Vec<(usize, String)> = Vec::new();
        let (mut at, mut in_tables) = (0, false);
        for line in text.split_inclusive('\n') {
            let name = match line.strip_prefix('[') {
                Some(header) => {
                    in_tables = true;
                    header.split(['.', ']']).next()
                }
                None if !in_tables && !line.starts_with([' ', ']']) => line.split_once(" = ").map(|(k, _)| k),
                None => None,
            };
            if let Some(name) = name.filter(|n| *n != "version" && !starts.iter().any(|(_, s)| s == n)) {
                starts.push((at, name.to_string()));
            }
            at += line.len();
        }
        assert_eq!(starts.len(), table.len(), "{starts:?}");
        let end_of = |k: &str| {
            let start = starts.iter().find(|(_, n)| n == k).unwrap().0;
            starts.iter().map(|(s, _)| *s).filter(|&s| s > start).min().unwrap_or(text.len())
        };
        for cut in 0..text.len() {
            std::fs::write(&path, &text[..cut]).unwrap();
            let s = open_and_close(&path);
            let back = SettingsFile::open(&path).1;
            assert_eq!(back, s, "{cut}: what was read is what was saved");
            let back = back.to_table();
            for (k, v) in &table {
                if k != "window" && end_of(k) <= cut {
                    assert_eq!(&back[k], v, "{cut}: {k}");
                }
            }
            let whole = text[..cut].parse::<Table>().is_ok();
            assert!(whole || set_aside(&path) == [text.as_bytes()[..cut].to_vec()], "{cut}: kept");
            // (The next cut's own copy is the one looked for.)
            for e in std::fs::read_dir(path.parent().unwrap()).unwrap().flatten() {
                if e.file_name().to_string_lossy().contains(".bad-") {
                    std::fs::remove_file(e.path()).unwrap();
                }
            }
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A folder's name in Latin-1, as an older editor saves a hand edit:
    /// read as it can be, and the file as it was kept.
    #[test]
    fn a_file_not_in_utf8_is_kept() {
        let path = scratch("latin1");
        let bytes = b"volume = 40\n\n[folders]\ndownloads = \"/home/me/T\xe9l\xe9chargements\"\n".to_vec();
        std::fs::write(&path, &bytes).unwrap();
        let (mut file, s) = SettingsFile::open(&path);
        assert_eq!(s.volume, 40);
        assert!(file.problem().unwrap().contains(".bad-"));
        file.save(&s).unwrap();
        assert_eq!(set_aside(&path), [bytes]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_file_that_is_no_settings_is_kept() {
        let path = scratch("html");
        std::fs::write(&path, "<html>\n").unwrap();
        let (mut file, s) = SettingsFile::open(&path);
        assert_eq!(s, Settings::default());
        assert!(file.problem().unwrap().contains(".bad-"));
        file.save(&chosen()).unwrap();
        assert_eq!(set_aside(&path), [b"<html>\n".to_vec()]);
        assert_eq!(SettingsFile::open(&path).1, chosen());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Two BadTerms: what each changes is in the file afterwards.
    #[test]
    fn two_windows_keep_each_others_settings() {
        let path = scratch("two");
        let (mut fa, mut a) = SettingsFile::open(&path);
        let (mut fb, mut b) = SettingsFile::open(&path);
        a.crt = CrtMode::Amber;
        a.macros[0] = "hello".into();
        fa.save(&a).unwrap();
        b.window.width = Some(700);
        b.hotkeys.insert("D".into(), "Y".into());
        fb.save(&b).unwrap();
        a.volume = 10;
        fa.save(&a).unwrap();
        let (_, now) = SettingsFile::open(&path);
        assert_eq!((now.crt, now.macros[0].as_str(), now.volume), (CrtMode::Amber, "hello", 10));
        assert_eq!((now.window.width, now.hotkeys.len()), (Some(700), 1));
        // A setting the other removed is not put back.
        b.hotkeys.clear();
        fb.save(&b).unwrap();
        a.volume = 20;
        fa.save(&a).unwrap();
        assert!(SettingsFile::open(&path).1.hotkeys.is_empty());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("version = 1\n"), "{text}");
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o077,
            0
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A BadTerm 0.4 still open beside this one writes its own settings,
    /// without those it does not have: the choices made here stand.
    #[test]
    fn an_old_badterm_window_beside_this_one() {
        let path = scratch("old-window");
        let (mut file, mut s) = SettingsFile::open(&path);
        (s.right_click, s.blinking, s.offer_to_save) = (RightClick::Nothing, false, false);
        file.save(&s).unwrap();
        let by_04: String = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|l| !["right_click", "blinking", "offer_to_save"].iter().any(|k| l.starts_with(k)))
            .map(|l| if l.starts_with("volume") { "volume = 33\n".to_string() } else { format!("{l}\n") })
            .collect();
        std::fs::write(&path, by_04).unwrap();
        s.crt = CrtMode::Green;
        file.save(&s).unwrap();
        let now = SettingsFile::open(&path).1;
        assert_eq!((now.right_click, now.blinking, now.offer_to_save), (RightClick::Nothing, false, false));
        assert_eq!((now.crt, now.volume), (CrtMode::Green, 33));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn defaults() {
        let s = Settings::default();
        assert_eq!((s.crt, s.scanlines, s.curvature), (CrtMode::Off, Scanlines::Medium, Curvature::Off));
        assert_eq!((s.nine_dot, s.aspect, s.scaling, s.bezel.as_str()), (false, Aspect::Machine, ScaleMode::Fit, ""));
        // A settings file without them gets the same.
        assert_eq!(toml::from_str::<Settings>("music = \"on\"").unwrap(), s);
    }
}
