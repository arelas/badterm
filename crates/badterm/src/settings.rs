//! Display preferences kept between runs, in `settings.toml` next to the
//! dialing directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use badterm_core::dialer::BellMode;
pub use badterm_core::modem::ModemConfig;
use serde::{Deserialize, Serialize};

use badterm_core::Encoding;

use crate::crt::{CrtMode, Curvature, Glow, Scanlines};
use crate::ui::metal::Art;
use crate::ui::theme::Theme;

/// Which sound to play (Alt-M): ANSI music, and SyncTERM's audio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Music {
    Off,
    /// Music started by `ESC [ N` or `ESC [ |`.
    #[default]
    On,
    /// Also `ESC [ M` without a parameter, which otherwise deletes a line.
    All,
}

impl Music {
    pub fn next(self) -> Music {
        match self {
            Music::Off => Music::On,
            Music::On => Music::All,
            Music::All => Music::Off,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Music::Off => "BBS sound and music off",
            Music::On => "BBS sound and music on",
            Music::All => "BBS sound and music on, including ESC[M",
        }
    }
}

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
    /// Call a busy or unreachable BBS again, a few times.
    pub redial: bool,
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
            redial: true,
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
    /// How a call's sound is set.
    pub fn sound_for(&self, term: &mut badterm_core::Terminal) {
        term.music_on_csi_m = self.music == Music::All;
        term.audio_delay = crate::sound::DELAY;
        term.play_music(self.music != Music::Off);
    }

    /// Load the settings; a missing or unreadable file gives the defaults.
    pub fn load(path: &Path) -> Settings {
        match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).unwrap_or_else(|e| {
                log::warn!("ignoring {}: {e}", path.display());
                Settings::default()
            }),
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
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
            redial: false,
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

    #[test]
    fn defaults() {
        let s = Settings::default();
        assert_eq!((s.crt, s.scanlines, s.curvature), (CrtMode::Off, Scanlines::Medium, Curvature::Off));
        assert_eq!((s.nine_dot, s.aspect, s.scaling, s.bezel.as_str()), (false, Aspect::Machine, ScaleMode::Fit, ""));
        // A settings file without them gets the same.
        assert_eq!(toml::from_str::<Settings>("music = \"on\"").unwrap(), s);
    }
}
