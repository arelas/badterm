//! Settings: the settings screen, folders, themes, bezels and the update
//! check, and putting changes into effect.

use super::*;

impl App {
    /// Where BadTerm puts things, or starts looking, when the settings
    /// don't say (`Folders` order).
    pub(super) fn default_folder(&self, i: usize) -> PathBuf {
        match i {
            Folders::DOWNLOADS => self.paths.downloads.clone(),
            Folders::CAPTURES => self.paths.captures.clone(),
            Folders::UPLOADS => std::env::home_dir().unwrap_or_else(|| PathBuf::from(".")),
            // Saved screens and the art picker go with the downloads.
            _ => self.folder(Folders::DOWNLOADS),
        }
    }

    /// A folder for calling this entry: its own downloads or uploads
    /// folder, if it has one, or [`App::folder`].
    pub(super) fn entry_folder(&self, e: &Entry, i: usize) -> PathBuf {
        let own = match i {
            Folders::DOWNLOADS => e.download_dir.trim(),
            Folders::UPLOADS => e.upload_dir.trim(),
            _ => "",
        };
        if own.is_empty() { self.folder(i) } else { ui::expand_home(own) }
    }

    /// The font and screen mode the settings give new entries, on an entry
    /// that has the usual ones.
    pub(super) fn new_entry_defaults(&self, e: &mut Entry) {
        if e.font == 0 {
            e.font = self.settings.entry_font;
        }
        if (e.cols, e.rows) == (80, 25) {
            (e.cols, e.rows) = self.settings.entry_screen;
        }
    }

    /// A folder: the one chosen in the settings, or the default.
    pub(super) fn folder(&self, i: usize) -> PathBuf {
        self.settings.folders.get(i).cloned().unwrap_or_else(|| self.default_folder(i))
    }

    pub(super) fn open_settings(&mut self) {
        let defaults = (0..Folders::NAMES.len()).map(|i| self.default_folder(i)).collect();
        let (themes, faults) = theme::load_themes(&self.paths.themes);
        self.settings_ui.open(themes, bezel::names(&self.paths.bezels), defaults);
        self.settings_ui.theme_faults = faults;
        self.settings_open = true;
        self.help_open = false;
    }

    /// Copy a theme file into the themes folder and use it.
    pub(super) fn import_theme(&mut self, path: &std::path::Path) -> Result<(String, PathBuf)> {
        let path = ui::expand_home(&path.to_string_lossy());
        let file = ThemeFile::load(&path)?;
        if theme::is_builtin(&file.name) {
            anyhow::bail!("\"{}\" is the name of a built-in scheme", file.name);
        }
        let dest = self.paths.themes.join(theme::file_name(&file.name));
        file.save(&dest)?;
        self.settings.colors = file.colors;
        self.settings_ui.set_themes(theme::user_themes(&self.paths.themes));
        self.apply_settings();
        Ok((file.name, dest))
    }

    /// Load the bezel the settings name, if it changed.
    pub(super) fn load_bezel(&mut self) {
        if self.settings.bezel == self.bezel_name {
            return;
        }
        self.bezel_name = self.settings.bezel.clone();
        self.bezel_frame = None;
        self.bezel = None;
        if self.bezel_name.is_empty() {
            return;
        }
        match Bezel::find(&self.bezel_name, &self.paths.bezels) {
            Ok(b) => self.bezel = Some(b),
            Err(e) => self.notify(format!("Bezel: {e:#}")),
        }
    }

    /// Ask in the background for a newer version, as BadTerm starts and
    /// once a day after that, unless the user has turned it off. Failures
    /// are only logged.
    pub(super) fn check_for_updates(&mut self) {
        let lately = self.update_checked.is_some_and(|at| at.elapsed() < UPDATE_CHECK_EVERY);
        // One already found may be on its way: that one, then. One only
        // found may have a newer one by the next day.
        let busy = self.update.as_ref().is_some_and(|(_, s)| !updater::waiting(s));
        if !self.settings.check_updates || lately || busy {
            return;
        }
        self.update_checked = Some(Instant::now());
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let current = env!("CARGO_PKG_VERSION");
            let install = updater::Install::find();
            let file = |v: &str| install.as_ref().map(|i| i.file(v));
            match badterm_core::update::latest(current, &file) {
                Ok(r) if badterm_core::update::is_newer(&r.version, current) => {
                    let _ = proxy.send_event(UserEvent::UpdateAvailable(r.version, install));
                }
                Ok(_) => log::info!("BadTerm is up to date"),
                Err(e) => log::warn!("checking for updates: {e:#}"),
            }
        });
    }

    /// U in the dialing directory: get the newer version, or once it is
    /// there, close BadTerm and start it.
    pub(super) fn update_key(&mut self) {
        let Some((version, state)) = &mut self.update else { return };
        match state {
            updater::State::Available | updater::State::Failed(_) => {
                let Some(install) = self.install.clone() else { return };
                // Windows's installer would close them, unasked, in a call
                // or not.
                if matches!(install, updater::Install::Setup { .. })
                    && !updater::others_running(&self.paths.update).is_empty()
                {
                    *state = updater::State::Failed("close the other BadTerm windows first".into());
                    return;
                }
                *state = updater::State::Getting(0);
                let (version, dir, proxy) =
                    (version.clone(), updater::work_dir(&self.paths.update), self.proxy.clone());
                std::thread::spawn(move || {
                    let tell = |state| {
                        let _ = proxy.send_event(UserEvent::Update(state));
                    };
                    // A fault in it is said too, not left at "Installing".
                    let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        updater::awake(|| install.update(&version, &dir, &tell))
                    }));
                    match tried {
                        Ok(Ok(next)) => tell(updater::State::Ready(next)),
                        Ok(Err(e)) => {
                            log::warn!("updating to {version}: {e:#}");
                            tell(updater::State::Failed(format!("{e}")));
                        }
                        Err(_) => {
                            log::error!("updating to {version}: a fault in the updater");
                            tell(updater::State::Failed("a fault in the updater".into()));
                        }
                    }
                });
            }
            updater::State::Ready(next) => {
                self.after_exit = Some(next.clone());
                // A call is never hung up unasked, nor a change that could
                // not be saved lost.
                match self.in_call() || self.directory_unsaved() {
                    true => self.confirm_exit = true,
                    false => self.quit = true,
                }
            }
            updater::State::Getting(_) | updater::State::Installing { .. } => {}
        }
    }

    /// Put changed settings into effect, and save them.
    pub(super) fn apply_settings(&mut self) {
        // The pickers start in the chosen folders again.
        for t in &mut self.tabs {
            t.upload_dir = PathBuf::new();
        }
        self.art_dir = PathBuf::new();
        self.check_for_updates();
        self.load_bezel();
        crate::hotkeys::set(&self.settings.hotkeys);
        ui::theme::set_current(self.settings.colors);
        ui::metal::set_art(self.settings.art);
        self.idle_screen = idle_screen();
        self.apply_sound();
        self.save_settings();
    }

    /// The sound settings, put into effect in every call.
    pub(super) fn apply_sound(&mut self) {
        // A new volume is heard as it is chosen.
        if self.player.set_volume(self.settings.volume) {
            self.player.bell();
        }
        for t in 0..self.tabs.len() {
            let music = self.music(t);
            let tab = &mut self.tabs[t];
            if music == Music::Off {
                self.player.stop(tab.id);
            }
            Settings::sound_for(music, &mut tab.session.term);
        }
    }

    /// A switch in the settings was changed: saved, and the bar says what
    /// it is now.
    pub(super) fn settings_changed(&mut self, msg: impl Into<String>) {
        self.save_settings();
        self.notify_switch(msg);
    }

    pub(super) fn open_art_picker(&mut self) {
        if self.art_dir.as_os_str().is_empty() {
            let art = self.folder(Folders::ART);
            self.art_dir = if art.is_dir() { art } else { std::env::home_dir().unwrap_or_else(|| PathBuf::from(".")) };
        }
        self.art_picker = Some(FilePicker::new(self.art_dir.clone(), false, art_ui::EXTENSIONS));
        self.picking_script = false;
        self.help_open = false;
        self.settings_open = false;
    }

    /// Show a file in the ANSI viewer.
    pub(super) fn view_art(&mut self, path: &std::path::Path) {
        match ArtView::open(path, 0) {
            Ok(v) => {
                if let Some(dir) = path.parent() {
                    self.art_dir = dir.to_path_buf();
                }
                self.art = Some(v);
            }
            Err(e) => self.notify(format!("{e:#}")),
        }
    }
}
