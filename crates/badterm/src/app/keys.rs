//! The keyboard: BadTerm's hotkeys, and keys for whichever screen or
//! dialog is in front.

use super::call::Slot;
use super::*;
use crate::hotkeys::{Hotkey, label as hk};
use crate::input::{Code, OS, Os};
use crate::keycodes::Told;
use badterm_core::kitty::Encoded;

/// The font files in the fonts folder, by name, in order.
fn font_files(dir: &std::path::Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = read
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            let ext = n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
            badterm_core::fontfile::EXTENSIONS.contains(&ext.as_str())
        })
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// What the keys and the mouse go to: the frontmost thing on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Front {
    /// "Exit BadTerm?"
    Exit,
    Help,
    Settings,
    /// Choosing art to view, or a script.
    Picker,
    Art,
    Dialer,
    /// A question of the call on screen, or a file on its way in it.
    Login,
    Save,
    Upload,
    Download,
    Transfer,
    /// Why a call failed, with what can be done about it.
    Failure,
    /// The BBS's screen.
    Terminal,
    /// No call, and nothing else open.
    Idle,
}

/// The keys that were held as the window got the keyboard. X11 and Windows
/// tell a window of those: the 2 of Win-2, which brought it up, is not for
/// the BBS, nor are its repeats while it is still held (X11 does not mark the
/// first as one). That it comes up is.
#[derive(Default)]
pub(super) struct HeldBefore(Vec<winit::keyboard::PhysicalKey>);

impl HeldBefore {
    /// Whether what the window system says of a key is for anybody.
    pub(super) fn is_meant(&mut self, press: &Press, synthetic: bool) -> bool {
        let held = self.0.iter().position(|&k| k == press.physical);
        match (press.down, synthetic, held) {
            (true, true, None) => self.0.push(press.physical),
            (true, _, Some(_)) => {}
            (_, _, Some(i)) => {
                self.0.swap_remove(i);
                return true;
            }
            _ => return true,
        }
        false
    }
}

impl App {
    pub(super) fn front(&self) -> Front {
        if self.confirm_exit {
            return Front::Exit;
        } else if self.help_open {
            return Front::Help;
        } else if self.settings_open {
            return Front::Settings;
        } else if self.art_picker.is_some() {
            return Front::Picker;
        } else if self.art.is_some() {
            return Front::Art;
        } else if self.dialer_open {
            return Front::Dialer;
        }
        match self.tab() {
            None => Front::Idle,
            Some(t) if t.login.is_some() => Front::Login,
            Some(t) if t.save_prompt.is_some() => Front::Save,
            Some(t) if t.upload_prompt.is_some() => Front::Upload,
            Some(t) if t.download_prompt.is_some() => Front::Download,
            Some(t) if t.session.transfer().is_some() => Front::Transfer,
            Some(t) if t.failure_shown() => Front::Failure,
            Some(_) => Front::Terminal,
        }
    }

    pub(super) fn on_key(&mut self, press: &Press) {
        // Any key closes the splash screen (and does nothing else).
        if self.splash_until.take().is_some() {
            return self.request_redraw();
        }
        let mods = Mods::from(self.mods);
        // A character by its number: Alt, and digits on the keypad.
        if OS != Os::Mac && mods.hotkey() && press.code().is_some_and(|c| self.alt_code.press(c)) {
            return;
        }
        // (A modifier, or Num Lock, goes down between the digits now and
        // then: it is no other key.)
        let between = [
            KeyCode::AltLeft,
            KeyCode::AltRight,
            KeyCode::ShiftLeft,
            KeyCode::ShiftRight,
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::NumLock,
        ];
        if !press.code().is_some_and(|c| between.contains(&c)) {
            self.alt_code = Default::default();
        }
        if let Some(code) = crate::hotkeys::pressed(press) {
            // Full screen, as a Mac has it.
            if OS == Os::Mac && mods.logo && mods.ctrl && code == KeyCode::KeyF {
                self.hotkey(KeyCode::Enter);
                return self.request_redraw();
            }
            if mods.hotkey() && self.hotkey(code) || self.edit_key(code, mods) {
                return self.request_redraw();
            }
        }
        if self.typing() && self.key_down(press, mods) {
            return self.request_redraw();
        }
        if let Some(text) = input::typed(press, mods) {
            return self.type_text(text);
        }
        let Some(key) = input::translate(press, mods) else { return };
        // A letter with Alt (or Cmd) that is no hotkey does nothing: typed
        // without it, it would choose something on a menu. In DoorWay mode
        // it is the letter key's scan code, as SyncTERM sends it.
        if matches!(key, Key::Char(_)) && (mods.logo || OS != Os::Mac && mods.alt) {
            if !mods.logo && OS != Os::Mac && self.front() == Front::Terminal {
                self.doorway_alt(press);
            }
            return;
        }
        self.front_key(key, mods);
    }

    /// Quick dial, and copy and paste as other programs' windows have them:
    /// Ctrl-Shift-C and V (Ctrl alone is the BBS's, but for quick dial's I);
    /// in a text field, Ctrl-V and Shift-Ins.
    fn edit_key(&mut self, code: KeyCode, mods: Mods) -> bool {
        let field = self.takes() != Takes::Nothing;
        let only = |ctrl, shift| (mods.ctrl, mods.shift, mods.alt, mods.logo) == (ctrl, shift, false, false);
        match code {
            KeyCode::KeyI if only(true, false) => return self.quick_dial(),
            KeyCode::KeyC if only(true, true) && OS != Os::Mac => self.copy_again(),
            KeyCode::KeyV if only(true, true) && OS != Os::Mac || only(true, false) && field => {
                self.paste(Which::Clipboard);
            }
            KeyCode::Insert if only(false, true) && field => self.paste(Which::Clipboard),
            _ => return false,
        }
        true
    }

    /// Quick dial (Ctrl-I): the box for an address to call at once, from the
    /// start screen, the directory or a call. False if the key is somebody
    /// else's: a box of BadTerm's that is being typed in, a BBS (a game,
    /// mostly) that asked to hear of the keys themselves, where Ctrl is held
    /// to fire and I steers, or an Atari's, where Tab is another character.
    pub(super) fn quick_dial(&mut self) -> bool {
        let front = self.front();
        let over = matches!(
            front,
            Front::Idle | Front::Terminal | Front::Failure | Front::Transfer | Front::Help | Front::Dialer
        );
        let theirs = |t: &Tab| {
            let term = &t.session.term;
            term.keys.on() || term.keys.kitty() != 0 || term.encoding == Encoding::Atascii
        };
        // (Help can be on top of the art or a list of files, which stay.)
        let under_help = self.art.is_some() || self.art_picker.is_some();
        if !over || under_help || self.typing() && self.tab().is_some_and(theirs) {
            return false;
        }
        if self.dialer_open && !self.dialer.can_quick_dial() {
            return front == Front::Dialer;
        }
        self.help_open = false;
        self.settings_open = false;
        self.quick_only |= !self.dialer_open;
        self.dialer_open = true;
        self.pending_dial = None;
        self.dialer.quick_dial();
        true
    }

    /// Characters typed, or made by the system from several keys.
    pub(super) fn type_text(&mut self, text: &str) {
        let mods = Mods::from(self.mods).typing();
        for c in text.chars().filter(|c| !c.is_control()) {
            self.front_key(Key::Char(c), mods);
        }
    }

    /// Alt came up after a number on the keypad: the character it names.
    pub(super) fn modifiers_changed(&mut self, now: ModifiersState) {
        let alt_up = self.mods.alt_key() && !now.alt_key();
        self.mods = now;
        if !alt_up {
            return;
        }
        match self.alt_code.take() {
            None => {}
            Some(Code::Char(c)) => self.type_text(&c.to_string()),
            Some(Code::Byte(b)) => {
                // The BBS's own code page has it, whatever that is.
                let utf8 = self.session().is_some_and(|s| s.term.encoding == Encoding::Utf8);
                if self.typing() && !utf8 {
                    self.selection = None;
                    if let Some(tab) = self.tab_mut() {
                        tab.session.term.interrupt();
                        tab.session.send(&[b]);
                    }
                    self.request_redraw();
                } else {
                    self.type_text(&badterm_core::cp437::to_unicode(b).to_string());
                }
            }
        }
    }

    /// A key, to whatever is in front.
    pub(super) fn front_key(&mut self, key: Key, mods: Mods) {
        self.selection = None;
        match self.front() {
            Front::Exit => match key {
                Key::Char('y' | 'Y') | Key::Enter => self.quit = true,
                Key::Char('n' | 'N') | Key::Escape => {
                    self.confirm_exit = false;
                    // Nor was the new version wanted just yet.
                    self.after_exit = None;
                }
                _ => {}
            },
            Front::Help => self.help_open = false,
            Front::Settings => self.settings_key(key, mods),
            Front::Picker => self.art_picker_key(key, mods),
            Front::Art => match self.art.as_mut().map(|v| v.handle_key(key)) {
                Some(ArtAction::Close) => self.art = None,
                Some(ArtAction::Open) => self.open_art_picker(),
                Some(ArtAction::None) | None => {}
            },
            Front::Dialer => self.dialer_key(key, mods),
            // The call on screen, or the question it is asking.
            Front::Login => self.login_key(key, mods),
            Front::Save => self.save_key(key, mods),
            Front::Upload => self.prompt_key(key, mods),
            Front::Download => self.download_key(key, mods),
            Front::Failure => self.failure_key(key),
            Front::Transfer => {
                // Esc, or Ctrl-X and Ctrl-C, as BBS prompts and SyncTERM have it.
                let cancel = key == Key::Escape
                    || mods.ctrl && matches!(key, Key::Char('x' | 'X' | 'c' | 'C' | '\u{18}' | '\u{3}'));
                if cancel && let Some(tab) = self.tab_mut() {
                    tab.session.cancel_transfer();
                    self.session_events(self.active);
                }
            }
            Front::Terminal => self.terminal_key(key, mods),
            // Only the hotkeys do anything.
            Front::Idle => {}
        }
        self.request_redraw();
    }

    /// What has the text cursor, for a paste.
    pub(super) fn takes(&self) -> Takes {
        let tab = self.tab();
        match self.front() {
            Front::Settings => Some(self.settings_ui.takes()),
            Front::Picker => self.art_picker.as_ref().map(FilePicker::takes),
            Front::Dialer => Some(self.dialer.takes()),
            Front::Login => tab.and_then(|t| t.login.as_ref()).map(LoginPrompt::takes),
            Front::Save => tab.and_then(|t| t.save_prompt.as_ref()).map(|p| p.picker.takes()),
            Front::Upload => tab.and_then(|t| t.upload_prompt.as_ref()).map(|p| p.picker.takes()),
            Front::Download => tab.and_then(|t| t.download_prompt.as_ref()).map(DownloadPrompt::takes),
            _ => None,
        }
        .unwrap_or(Takes::Nothing)
    }

    /// Whether keys go to the BBS on screen: nothing of BadTerm's own is in
    /// front, and the call is up and not scrolled back.
    pub(super) fn typing(&self) -> bool {
        self.front() == Front::Terminal
            && self.tab().is_some_and(|t| t.scroll == 0 && t.session.state == State::Connected)
    }

    /// Whether something other than a key can be sent to the BBS on screen
    /// (a paste, a macro, the login): not past a question of BadTerm's, nor
    /// into a file on its way, where it would end up in the wrong place. If
    /// not, the status bar says why. The screen returns from the scrollback.
    pub(super) fn can_send(&mut self) -> bool {
        let up = self.session().is_some_and(|s| s.state == State::Connected);
        match self.front() {
            Front::Terminal if up => {
                if let Some(t) = self.tab_mut() {
                    t.scroll = 0;
                }
                true
            }
            Front::Terminal | Front::Idle => {
                self.notify("Not connected");
                false
            }
            Front::Transfer => {
                self.notify("Not while a file is on its way");
                false
            }
            _ => false,
        }
    }

    /// Note a key going down, and send what the BBS asked to hear of it.
    /// True when that is all there is to send; otherwise the key types as
    /// ever.
    fn key_down(&mut self, event: &Press, mods: Mods) -> bool {
        // Scrolling back and pasting stay BadTerm's own.
        if mods.shift && matches!(input::translate(event, mods), Some(Key::PageUp | Key::Insert)) {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let session = &mut tab.session;
        let told = Told::new(event, mods, &session.term.keys);
        let (mut bytes, encoded) = session.term.keys.press(told.code, &told.event());
        let all = encoded != Encoded::Usual;
        if let Encoded::Bytes(b) = encoded {
            bytes.extend(b);
        }
        if !bytes.is_empty() {
            session.term.interrupt();
            session.send(&bytes);
        }
        if all && !told.is_modifier() {
            self.selection = None;
        }
        all
    }

    /// A key came up. The call it went down in hears of it, whatever is in
    /// front now.
    pub(super) fn key_up(&mut self, event: &Press) {
        let mods = Mods::from(self.mods);
        for tab in &mut self.tabs {
            let told = Told::new(event, mods, &tab.session.term.keys);
            let bytes = tab.session.term.keys.release(told.code, &told.event());
            tab.session.send(&bytes);
        }
    }

    /// The window lost the keyboard: a key held as it went is up, to every
    /// call, or a game would go on turning.
    pub(super) fn keys_up(&mut self) {
        self.alt_code = Default::default();
        for tab in &mut self.tabs {
            let bytes = tab.session.term.keys.release_all();
            tab.session.send(&bytes);
        }
    }

    pub(super) fn dialer_key(&mut self, key: Key, mods: Mods) {
        // Ins during a call to a BBS that isn't listed: that one.
        let mut template = self.call_to_keep().unwrap_or_default();
        self.new_entry_defaults(&mut template);
        self.dialer.new_entry = template;
        self.dialer.global_macros = self.settings.macros.clone();
        self.dialer.font_files = font_files(&self.paths.fonts);
        let action = self.dialer.handle_key(key, mods, &mut self.directory);
        self.dialer_action(action);
        // The box is answered: back to what it came in front of, there or
        // outside the directory.
        if self.dialer_open && self.dialer.is_listing() {
            match self.quick_only {
                true => self.dialer_action(Action::Close),
                false => self.dialer.end_box(),
            }
        }
    }

    pub(super) fn dialer_action(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Connect(i) => {
                let e = self.directory.entries[i].clone();
                self.dial(e, Some(i));
            }
            Action::QuickDial(e) => self.dial_address(*e),
            Action::Changed => self.save_directory(),
            Action::HangUpAndDial => {
                if let Some((e, i)) = self.pending_dial.take() {
                    self.open_call(e, i, Slot::Replace(self.active));
                }
            }
            Action::NewTab => {
                if let Some((e, i)) = self.pending_dial.take() {
                    self.open_call(e, i, Slot::New);
                }
            }
            Action::Settings => self.open_settings(),
            Action::Update => self.update_key(),
            Action::Close => {
                self.dialer_open = false;
                self.pending_dial = None;
                self.end_new_tab_dial();
            }
        }
    }

    /// Do what the hotkey usually on this letter does.
    pub(super) fn hotkey_usually(&mut self, usual: &str) {
        if usual == crate::hotkeys::QUICK_DIAL {
            self.quick_dial();
            self.request_redraw();
        }
        if let Some(code) = crate::hotkeys::code(usual) {
            self.action(code);
            self.request_redraw();
        }
    }

    /// Client hotkeys (Alt, or Cmd on macOS). Returns true if handled.
    pub(super) fn hotkey(&mut self, code: KeyCode) -> bool {
        // Keys the user moved act as the ones they usually are.
        let code = match crate::hotkeys::translate(code, self.mods.shift_key()) {
            Some(Hotkey::Key(code)) => code,
            Some(Hotkey::Copy) => {
                self.copy_again();
                return true;
            }
            Some(Hotkey::Minimize) => {
                if let Some(g) = &self.gfx {
                    g.window.set_minimized(true);
                }
                return true;
            }
            Some(Hotkey::Close) => {
                self.close_window();
                return true;
            }
            None => return false,
        };
        self.action(code)
    }

    /// What a hotkey does, by the key it usually is on.
    fn action(&mut self, code: KeyCode) -> bool {
        // While "Exit BadTerm?" shows, only Alt-X (yes) does anything.
        if self.confirm_exit && code != KeyCode::KeyX {
            return true;
        }
        match code {
            KeyCode::Enter | KeyCode::NumpadEnter => {
                if let Some(g) = &self.gfx {
                    let fs = g.window.fullscreen().is_none().then_some(Fullscreen::Borderless(None));
                    g.window.set_fullscreen(fs);
                }
                return true;
            }
            // Asks first; Alt-X again (or Y) is yes. (A change the directory's
            // file would not take is tried again: the question says if it
            // still cannot be saved.)
            KeyCode::KeyX => {
                if !self.confirm_exit {
                    self.directory_unsaved();
                }
                self.quit |= self.confirm_exit;
                self.confirm_exit = true;
                return true;
            }
            // The stored login: the user name, then the password.
            KeyCode::KeyL => {
                if !self.can_send() {
                    return true;
                }
                let msg = match self.tab_mut().map(|t| &mut t.session) {
                    None => None,
                    Some(s) if !s.has_login() => Some("This entry has no user name or password"),
                    // The session reports what it sent.
                    Some(s) if s.login_by_protocol() => {
                        (!s.send_login()).then_some("The user name and password went with the call's own login")
                    }
                    Some(s) => (!s.send_login()).then_some("The user name and password were sent"),
                };
                if let Some(m) = msg {
                    self.notify(m);
                }
                self.session_events(self.active);
                return true;
            }
            // Display settings, from anywhere.
            KeyCode::KeyP => {
                // A system with its own phosphor mode keeps the change.
                if let Some(mode) = self.own_crt_mode() {
                    let next = mode.next();
                    if let Some(t) = self.tab_mut() {
                        t.session.entry.crt = Some(next);
                    }
                    if let Some(e) = self.entry_mut(self.active) {
                        e.crt = Some(next);
                        self.save_directory();
                    }
                    let name = self.session().map_or("", |s| s.entry.name.as_str());
                    self.notify_switch(format!("Phosphor mode for {name}: {}", next.name()));
                } else {
                    self.settings.crt = self.settings.crt.next();
                    let msg = format!("Phosphor mode: {}", self.settings.crt.name());
                    self.settings_changed(msg);
                }
                return true;
            }
            KeyCode::KeyA => {
                self.settings.aspect = self.settings.aspect.next();
                let msg = format!("Shape: {}", self.settings.aspect.name());
                self.settings_changed(msg);
                return true;
            }
            KeyCode::KeyM => {
                if self.next_own_music() {
                    return true;
                }
                self.settings.music = self.settings.music.next();
                self.apply_sound();
                let msg = self.settings.music.name();
                self.settings_changed(msg);
                return true;
            }
            KeyCode::KeyW => {
                self.settings.nine_dot = !self.settings.nine_dot;
                let msg = if self.settings.nine_dot { "9-dot characters, as on a VGA" } else { "8-dot characters" };
                self.settings_changed(msg);
                return true;
            }
            // The dialing directory, from anywhere; the session (if any)
            // stays connected behind it.
            KeyCode::KeyD => {
                // (From quick dial's box, the list behind it.)
                self.dialer_open = !self.dialer_open || self.quick_only;
                self.pending_dial = None;
                self.end_new_tab_dial();
                self.settings_open = false;
                self.help_open = false;
                return true;
            }
            // The dialing directory, to call a BBS in a tab of its own; the
            // calls open stay connected.
            KeyCode::KeyN => {
                if self.dialer_open && self.pending_dial.is_some() && self.tabs.len() < tabs::MAX_TABS {
                    // "In a new tab, or hang up and dial it?": in a new tab.
                    self.dialer_action(Action::NewTab);
                } else if self.tabs.len() >= tabs::MAX_TABS {
                    self.notify(format!("{} calls are open, the most there can be", tabs::MAX_TABS));
                } else {
                    self.dialer_open = true;
                    self.new_tab_dial = true;
                    self.pending_dial = None;
                    self.settings_open = false;
                    self.help_open = false;
                    self.notify(NEW_TAB_NOTICE);
                }
                return true;
            }
            // A script: choose one to run, or stop the one running.
            KeyCode::KeyJ => {
                if self.tab().is_some_and(|t| t.script.is_some()) {
                    self.stop_script(self.active, Some("stopped"));
                } else if self.art_picker.is_some() && self.picking_script {
                    self.art_picker = None;
                } else if self.session().is_some_and(|s| s.state == State::Connected) {
                    self.art = None;
                    self.open_script_picker();
                } else {
                    self.notify("Scripts run during a call");
                }
                return true;
            }
            // The ANSI viewer, from anywhere.
            KeyCode::KeyF => {
                if self.art.is_some() || self.art_picker.is_some() {
                    self.art = None;
                    self.art_picker = None;
                } else {
                    self.open_art_picker();
                }
                return true;
            }
            KeyCode::KeyO => {
                if self.settings_open {
                    self.settings_open = false;
                } else {
                    self.open_settings();
                }
                return true;
            }
            // Into a text field of BadTerm's own as well.
            KeyCode::KeyV => {
                self.paste(Which::Clipboard);
                return true;
            }
            // Help, as in Telix.
            KeyCode::KeyZ => {
                self.help_open = !self.help_open;
                return true;
            }
            _ => {}
        }
        // Session hotkeys act on what is on screen, so they are swallowed
        // while the dialer (or settings, or help) covers the session.
        if self.dialer_open || self.settings_open || self.help_open || self.art.is_some() || self.art_picker.is_some() {
            return true;
        }
        if let Some(i) = macro_index(code) {
            self.start_macro(i);
            return true;
        }
        // The next call (Shift: the one before).
        if code == KeyCode::KeyT {
            match self.tabs.len() {
                0 => self.notify("Not connected"),
                1 => self.notify(format!("This is the only call: {} calls another in a new tab", hk("N"))),
                n => {
                    let t = tabs::cycle(self.active, n, self.mods.shift_key());
                    self.show_tab(t);
                    let name = self.tabs[t].session.entry.name.clone();
                    self.notify_switch(format!("Tab {} of {n}: {name}", t + 1));
                }
            }
            return true;
        }
        let t = self.active;
        let Some(session) = self.tabs.get_mut(t).map(|tab| &mut tab.session) else { return false };
        match code {
            KeyCode::KeyH => self.hang_up(),
            // Call again: now, if a redial is waiting, or after a hang-up.
            KeyCode::KeyR if session.state == State::Closed => {
                if self.tabs[t].redial.is_none() {
                    let entry = self.tabs[t].session.entry.clone();
                    let index = self.entry_index(t);
                    self.tabs[t].redial = Some(Redial { entry, index, attempt: 0, at: Instant::now() });
                }
                self.redial_now(t);
            }
            KeyCode::KeyB => {
                let tab = &mut self.tabs[t];
                let sc = &tab.session.term.screen;
                let page = sc.rows().min(sc.scrollback_len());
                tab.scroll = tab.scroll.max(1).max(page);
            }
            // A teletext page's concealed text (Viewdata, Mode 7).
            KeyCode::KeyK => {
                match session.term.toggle_reveal() {
                    Some(true) => self.notify_switch("Concealed text shown"),
                    Some(false) => self.notify_switch("Concealed text hidden"),
                    None => self.notify(format!(
                        "{} reveals concealed text on Viewdata and Mode 7 pages",
                        crate::hotkeys::label("K")
                    )),
                }
                self.request_redraw();
            }
            KeyCode::KeyI => {
                let s = &mut session.term.screen;
                s.ice_colors = !s.ice_colors;
                let on = s.ice_colors;
                let mut msg = if on { "iCE colors on" } else { "iCE colors off (blinking)" }.to_string();
                // A BBS with its own setting keeps the change.
                if session.entry.ice.is_some() {
                    session.entry.ice = Some(on);
                    session.term.screen.base_ice = on;
                    if let Some(e) = self.entry_mut(t) {
                        e.ice = Some(on);
                        msg = format!("{msg} for {}", e.name);
                        self.save_directory();
                    }
                }
                self.notify_switch(msg);
            }
            KeyCode::KeyE => {
                let t = &mut session.term;
                // Between the PC's two; a C64 or Atari system stays as it is.
                t.encoding = match t.encoding {
                    Encoding::Cp437 => Encoding::Utf8,
                    Encoding::Utf8 => Encoding::Cp437,
                    e => e,
                };
                let msg = format!("Encoding: {}", t.encoding.name());
                self.notify_switch(msg);
            }
            KeyCode::KeyC => self.toggle_capture(t),
            KeyCode::KeyS => {
                let now = dialer::now();
                let name = format!("{}-{}.ans", file_stem(&session.entry.name), stamp(now));
                let path = self.folder(Folders::SAVES).join(name);
                let tab = &mut self.tabs[t];
                tab.upload_prompt = None;
                tab.save_prompt = Some(SavePrompt::new(&path));
            }
            // During an upload, the prompt adds files to the batch.
            KeyCode::KeyU
                if session.state == State::Connected
                    && session.transfer().is_none_or(|t| t.progress().direction == Direction::Upload) =>
            {
                let requested = session.upload_requested();
                self.open_upload(t, requested);
            }
            KeyCode::KeyG if session.state == State::Connected && session.transfer().is_none() => {
                let prompt = DownloadPrompt::new(self.download_protocol);
                let tab = &mut self.tabs[t];
                tab.upload_prompt = None;
                tab.download_prompt = Some(prompt);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn login_key(&mut self, key: Key, mods: Mods) {
        let t = self.active;
        let Some(tab) = self.tabs.get_mut(t) else { return };
        let Some(login) = tab.login.as_mut() else { return };
        if login.rip {
            let answer = match login.handle_key(key, mods) {
                LoginAction::None => return,
                LoginAction::Answer(a) => Some(a),
                LoginAction::Cancel => None,
            };
            tab.login = None;
            tab.session.answer_rip(answer);
            return self.session_events(t);
        }
        let answer = match login.handle_key(key, mods) {
            LoginAction::None => return,
            LoginAction::Answer(a) => {
                // A later question (say, a one-time code) leaves the
                // password's choice alone.
                if login.can_remember {
                    tab.remember = login.remember.then(|| a.clone());
                }
                Some(a)
            }
            LoginAction::Cancel => None,
        };
        tab.login = None;
        tab.session.answer_prompt(answer);
    }

    pub(super) fn terminal_key(&mut self, key: Key, mods: Mods) {
        let Some(tab) = self.tab_mut() else { return };
        // A finished call stays on screen to be read (and scrolled back)
        // until Alt-H clears it or another call is dialed.
        let (rows, max) = (tab.session.term.screen.rows(), tab.session.term.screen.scrollback_len());
        if tab.scroll > 0 {
            tab.scroll = match key {
                Key::Up => tab.scroll + 1,
                Key::Down => tab.scroll - 1,
                Key::PageUp => tab.scroll + rows,
                Key::PageDown => tab.scroll.saturating_sub(rows),
                Key::Home => max,
                _ => 0,
            }
            .min(max);
            return;
        }
        match key {
            Key::PageUp if mods.shift => tab.scroll = rows.min(max),
            Key::Escape if tab.redial.is_some() => {
                tab.redial = None;
                self.notify("Redial cancelled");
            }
            _ if tab.session.state == State::Closed => {}
            Key::Insert if mods.shift => self.paste(Which::Clipboard),
            _ => {
                let session = &mut tab.session;
                let asked = input::Asked::of(&session.term);
                let bytes = input::encode(key, mods, session.term.encoding, session.term.codepage(), asked);
                if !bytes.is_empty() {
                    session.term.interrupt();
                    // A RIP button's hot key sends the button's command.
                    let bytes = session.term.rip_hotkey(&bytes).unwrap_or(bytes);
                    session.send(&bytes);
                }
            }
        }
    }

    /// A letter with Alt in DoorWay mode: NUL and the key's scan code.
    fn doorway_alt(&mut self, press: &Press) {
        let Some(code) = press.code().and_then(input::alt_letter_scan_code) else { return };
        let Some(tab) = self.tab_mut() else { return };
        let session = &mut tab.session;
        if session.state == State::Connected && tab.scroll == 0 && session.term.keys.doorway() {
            session.term.interrupt();
            session.send(&[0, code]);
        }
    }

    /// The box saying why the call could not be made: call again, accept a
    /// BBS's new key, or close it.
    fn failure_key(&mut self, key: Key) {
        let t = self.active;
        let Some(tab) = self.tabs.get_mut(t) else { return };
        match key {
            Key::Char('r' | 'R') => {}
            Key::Char('a' | 'A') if tab.session.key_changed() => {
                if let Err(e) = tab.session.accept_new_key() {
                    return self.notify(format!("Could not forget the old key: {e}"));
                }
            }
            Key::Escape | Key::Enter => {
                tab.failure_closed = true;
                return;
            }
            _ => return,
        }
        let entry = tab.session.entry.clone();
        let index = self.entry_index(t);
        self.tabs[t].redial = Some(Redial { entry, index, attempt: 0, at: Instant::now() });
        self.redial_now(t);
    }

    pub(super) fn art_picker_key(&mut self, key: Key, mods: Mods) {
        let Some(picker) = self.art_picker.as_mut() else { return };
        if key == Key::Escape {
            self.art_picker = None;
            self.picking_script = false;
            return;
        }
        if let PickerAction::Chosen(paths) = picker.handle_key(key, mods) {
            let script = std::mem::take(&mut self.picking_script);
            if !script {
                self.art_dir = picker.dir().to_path_buf();
            }
            self.art_picker = None;
            match paths.first() {
                Some(path) if script => self.run_script(self.active, path),
                Some(path) => self.view_art(path),
                None => {}
            }
        }
    }

    pub(super) fn save_key(&mut self, key: Key, mods: Mods) {
        let Some(tab) = self.tab_mut() else { return };
        let Some(prompt) = tab.save_prompt.as_mut() else { return };
        match prompt.handle_key(key, mods) {
            SaveAction::None => {}
            SaveAction::Cancel => tab.save_prompt = None,
            SaveAction::Save(path) => {
                tab.save_prompt = None;
                let msg = match self.save(&path) {
                    Ok(what) => format!("Saved {what} to {}", path.display()),
                    Err(e) => format!("Save failed: {e:#}"),
                };
                self.notify(msg);
            }
        }
    }

    pub(super) fn prompt_key(&mut self, key: Key, mods: Mods) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(prompt) = tab.upload_prompt.as_mut() else { return };
        match prompt.handle_key(key, mods) {
            UploadAction::None => {}
            UploadAction::Cancel => {
                tab.upload_prompt = None;
                // A BBS waiting for the upload is told to give up.
                tab.session.decline_upload();
            }
            UploadAction::Send(protocol, paths) => {
                tab.upload_dir = prompt.picker.dir().to_path_buf();
                if !prompt.requested {
                    self.upload_protocol = prompt.protocol;
                }
                tab.upload_prompt = None;
                match protocol {
                    Proto::Zmodem => self.start_upload(paths),
                    Proto::Xy(p) => self.start_xy_upload(p, paths),
                    Proto::Kermit => self.start_kermit_upload(paths),
                }
            }
        }
    }

    pub(super) fn download_key(&mut self, key: Key, mods: Mods) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(prompt) = tab.download_prompt.as_mut() else { return };
        match prompt.handle_key(key, mods) {
            DownloadAction::None => {}
            DownloadAction::Cancel => tab.download_prompt = None,
            DownloadAction::Receive(protocol, name) => {
                self.download_protocol = prompt.protocol;
                tab.download_prompt = None;
                let session = &mut tab.session;
                let started = match protocol {
                    Proto::Xy(p) => session.start_xy_download(p, name),
                    Proto::Kermit | Proto::Zmodem => session.start_kermit_download(),
                };
                if let Err(e) = started {
                    self.notify(format!("Download failed: {e:#}"));
                }
                self.session_events(self.active);
            }
        }
    }

    pub(super) fn settings_key(&mut self, key: Key, mods: Mods) {
        match self.settings_ui.handle_key(key, mods, &mut self.settings) {
            settings_ui::Action::None => {}
            settings_ui::Action::Changed => self.apply_settings(),
            settings_ui::Action::Close => self.settings_open = false,
            settings_ui::Action::Report => {
                let log = crate::logfile::file_in(&self.paths.logs);
                let msg = match self.clip.set(&self.report(), false) {
                    Ok(()) => format!(
                        "A report is on the clipboard: paste it into a message to {}. The whole log is {}.",
                        crate::logfile::ISSUES,
                        log.display()
                    ),
                    Err(e) => format!("Could not copy the report ({e}). The log is {}.", log.display()),
                };
                self.settings_ui.show_message(msg);
            }
            settings_ui::Action::Import(path) => {
                let msg = match self.import_theme(&path) {
                    Ok((name, dest)) => format!(
                        "Imported \"{name}\" and switched to it. It is kept as {}, and is in the color scheme list.",
                        dest.display()
                    ),
                    Err(e) => format!("Could not import the theme: {e:#}"),
                };
                self.settings_ui.show_message(msg);
            }
            settings_ui::Action::Export(name) => {
                let file = ThemeFile { name: name.clone(), author: String::new(), colors: self.settings.colors };
                let dest = self.paths.themes.join(theme::file_name(&name));
                let msg = match file.save(&dest) {
                    Ok(()) => format!(
                        "Saved \"{name}\" as {}. Share that file: anyone can bring it in with Import a theme.",
                        dest.display()
                    ),
                    Err(e) => format!("Could not save the theme: {e:#}"),
                };
                self.settings_ui.set_themes(theme::user_themes(&self.paths.themes));
                self.settings_ui.show_message(msg);
            }
        }
    }

    /// The upload prompt, in tab `t`'s call.
    pub(super) fn open_upload(&mut self, t: usize, requested: bool) {
        let Some(tab) = self.tabs.get(t) else { return };
        let dir = match tab.upload_dir.as_os_str().is_empty() {
            // It starts in this BBS's folder.
            true => self.entry_folder(&tab.session.entry, Folders::UPLOADS),
            false => tab.upload_dir.clone(),
        };
        let prompt = UploadPrompt::new(requested, dir.clone(), self.upload_protocol);
        let tab = &mut self.tabs[t];
        tab.upload_dir = dir;
        tab.download_prompt = None;
        tab.upload_prompt = Some(prompt);
    }
}
