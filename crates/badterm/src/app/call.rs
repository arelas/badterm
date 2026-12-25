//! Calls: dialing, hanging up, redialing, the session's events, and what
//! goes over the line (transfers, macros, paste, capture, saving).

use super::*;

/// Where a call goes: a tab of its own, or in place of a tab's call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Slot {
    New,
    Replace(usize),
}

impl App {
    /// Dial `entry`, for a tab.
    fn start_call(&mut self, mut entry: Entry, index: Option<usize>) -> Tab {
        match secrets::with_passwords(&entry, &*self.secrets) {
            Ok(e) => entry = e,
            // The login asks instead.
            Err(e) => self.notify(format!("Could not read the password from the keychain: {e}")),
        }
        // (Uploads start in this BBS's folder: a new tab has no last one.)
        let downloads = self.entry_folder(&entry, Folders::DOWNLOADS);
        let config = SessionConfig {
            scrollback: SCROLLBACK_LINES,
            known_hosts: self.paths.known_hosts.clone(),
            download_dir: downloads.clone(),
            ssh_agent: true,
            ssh_key_dir: self.paths.ssh_keys.clone(),
            modem: self.settings.modem.clone(),
        };
        let (cols, rows) = match entry.encoding.screen_size() {
            Some((c, r)) => (c as u16, r as u16),
            None => entry.screen_mode(),
        };
        let music = entry.music.unwrap_or(self.settings.music);
        let mut session = Session::new(entry, cols as usize, rows as usize, config);
        session.term.keys.available = true;
        Settings::sound_for(music, &mut session.term);
        session.term.syncterm.cache_dir = Some(self.paths.bbs_cache.join(cache_folder(&session.entry)));
        session.term.download_dir = Some(downloads);
        session.term.fonts_dir = Some(self.paths.fonts.clone());
        // Pixels copied from the screen (SyncTERM's P;Copy) hold its text
        // as it is drawn.
        session.term.screen.glyphs = Some(crate::render::Font::glyph_row);
        self.load_entry_font(&mut session);
        self.last_id += 1;
        let id = self.last_id;
        let proxy = self.proxy.clone();
        session.term.syncterm.open(move || {
            let _ = proxy.send_event(UserEvent::Cache(id));
        });
        let proxy = self.proxy.clone();
        session.connect(move |ev| {
            if let NetEvent::Data(d) = &ev {
                trace::say('A', &[trace::now(), d.len() as f64], "");
            }
            // Fails only when the event loop has exited.
            let _ = proxy.send_event(UserEvent::Net(id, ev));
        });
        Tab::new(session, id, index)
    }

    /// Dial `entry` (from the directory, a link or the command line) and
    /// show the call: in a tab of its own, or in place of a tab's call.
    pub(super) fn open_call(&mut self, entry: Entry, index: Option<usize>, slot: Slot) {
        let replace = match slot {
            Slot::Replace(t) if t < self.tabs.len() => Some(t),
            _ => None,
        };
        if replace.is_none() && self.tabs.len() >= tabs::MAX_TABS {
            return self.notify(format!("{} calls are open, the most there can be: hang one up first", tabs::MAX_TABS));
        }
        self.close_dialer();
        let tab = self.start_call(entry, index);
        let t = match replace {
            Some(t) => {
                self.stop_script(t, None);
                // The call it had hangs up, and its sound goes with it.
                self.player.forget(self.tabs[t].id);
                self.tabs[t] = tab;
                t
            }
            None => {
                self.tabs.push(tab);
                self.tabs.len() - 1
            }
        };
        self.show_tab(t);
    }

    /// Put tab `t` on screen.
    pub(super) fn show_tab(&mut self, t: usize) {
        let Some(tab) = self.tabs.get_mut(t) else { return };
        tab.unseen = false;
        tab.attention = false;
        let title = tab.title.clone();
        self.active = t;
        // Its music is heard now; a selection belonged to the one before.
        self.player.show(tab.id);
        self.selection = None;
        self.drag = None;
        self.mouse_held = None;
        self.mouse_reported = None;
        self.set_title(&title);
    }

    /// Hang up tab `t`'s call, if it is still on, and close the tab.
    pub(super) fn close_tab(&mut self, t: usize) {
        if t >= self.tabs.len() {
            return;
        }
        self.stop_script(t, None);
        let len = self.tabs.len();
        let on_screen = t == self.active;
        let closed = self.tabs.remove(t);
        self.player.forget(closed.id);
        if self.tabs.is_empty() {
            self.active = 0;
            self.selection = None;
            self.drag = None;
            return self.set_title("BadTerm");
        }
        let next = tabs::after_close(self.active, t, len);
        if on_screen {
            self.show_tab(next);
        } else {
            self.active = next;
        }
    }

    /// What a call has to say, in the status bar: off screen, with which tab
    /// it is in; on screen, with that said too if another is on screen by
    /// the time it is read.
    pub(super) fn notify_from(&mut self, t: usize, msg: impl Into<String>) {
        let msg = msg.into();
        match self.tabs.get(t) {
            Some(tab) if t != self.active => {
                let name = truncate(&tab.session.entry.name, 24);
                self.notify(format!("{name} (tab {}): {msg}", t + 1));
            }
            Some(tab) => self.notify_about(Some(tab.id), msg),
            None => self.notify(msg),
        }
    }

    /// A call off screen wants the user: its chip says so, and the status
    /// bar says what for and how to get there.
    fn call_for(&mut self, t: usize, what: &str) {
        let Some(tab) = self.tabs.get_mut(t).filter(|_| t != self.active) else { return };
        tab.attention = true;
        let name = truncate(&tab.session.entry.name, 24);
        self.notify(format!("{name} {what}: tab {} ({} switches)", t + 1, crate::hotkeys::label("T")));
    }

    /// Dial an address that was typed (quick dial, the command line) or in a
    /// link: with the directory's settings for that system, if it has an
    /// entry for it.
    pub(super) fn dial_address(&mut self, e: Entry) {
        let (e, index) = self.entry_for_address(e);
        // Where the hang-up question shows, if one is needed; no to it is
        // back to the call.
        self.quick_only |= !self.dialer_open;
        self.dialer_open = true;
        self.dial(e, index);
    }

    /// The entry to call an address with, and its index if it is one of the
    /// directory's. An address that names an account the directory has none
    /// for is shown as that system is, and logs in as nobody else: none of
    /// the entry's names and passwords go with it.
    pub(super) fn entry_for_address(&self, mut e: Entry) -> (Entry, Option<usize>) {
        let id = e.system_id();
        let of_system = |x: &&(usize, &Entry)| x.1.system_id() == id;
        let all: Vec<(usize, &Entry)> = self.directory.entries.iter().enumerate().collect();
        let Some((first, look)) = all.iter().find(of_system) else {
            // One not in the directory gets the settings' font and screen
            // mode, as a new entry would.
            self.new_entry_defaults(&mut e);
            return (e, None);
        };
        if e.username.is_empty() {
            return ((*look).clone(), Some(*first));
        }
        let is = |name: &str| name.trim().eq_ignore_ascii_case(e.username.trim());
        if let Some((i, x)) = all.iter().filter(of_system).find(|(_, x)| is(&x.username)) {
            let mut x = (*x).clone();
            // A password in the address is the one to try.
            if !e.password.is_empty() {
                (x.password, x.keychain) = (e.password, false);
            }
            return (x, Some(*i));
        }
        // The login to SSH, where the BBS has a login of its own after it.
        if let Some((i, x)) =
            all.iter().filter(of_system).find(|(_, x)| e.protocol == dialer::Protocol::Ssh && is(&x.ssh_user))
        {
            return ((*x).clone(), Some(*i));
        }
        let other = Entry {
            id: String::new(),
            name: e.name,
            username: e.username,
            password: e.password,
            keychain: false,
            system_password: String::new(),
            system_keychain: false,
            ssh_user: String::new(),
            pinned: false,
            ..(*look).clone()
        };
        (other, None)
    }

    /// The entry's font file, in place of its built-in font.
    fn load_entry_font(&mut self, session: &mut Session) {
        let name = session.entry.font_file.trim();
        if name.is_empty() {
            return;
        }
        let path = ui::expand_home(name);
        let path = if path.is_absolute() { path } else { self.paths.fonts.join(path) };
        let font = std::fs::read(&path).map_err(anyhow::Error::from).and_then(|d| badterm_core::fontfile::parse(&d));
        match font {
            Ok(data) => {
                use badterm_core::screen::ENTRY_FONT;
                let sc = &mut session.term.screen;
                sc.look.load_font(ENTRY_FONT, &data);
                sc.base_font = ENTRY_FONT;
                sc.look.fonts[0] = ENTRY_FONT;
            }
            Err(e) => self.notify(format!("Font {}: {e:#}", path.display())),
        }
    }

    /// Dial from the directory (or a link): straight away if no call is on
    /// screen, or one has ended (its tab is used again); in a new tab when
    /// the dialer was opened for one (Alt-N); otherwise after asking
    /// whether to call in a new tab or hang up the call on screen.
    pub(super) fn dial(&mut self, entry: Entry, index: Option<usize>) {
        // Not as another protocol, or to another port, than the entry's.
        if let Some(why) = entry.cannot_call() {
            self.dialer.show_message(why);
            self.dialer_open = true;
            return;
        }
        if self.new_tab_dial {
            return self.open_call(entry, index, Slot::New);
        }
        match self.session().filter(|s| s.state != State::Closed) {
            Some(s) => {
                let current = s.entry.name.clone();
                let room = self.tabs.len() < tabs::MAX_TABS;
                self.dialer.confirm_hang_up(&current, &entry.name, room);
                self.pending_dial = Some((entry, index));
            }
            None => self.open_call(entry, index, Slot::Replace(self.active)),
        }
    }

    /// Hang up the call on screen, and close its tab; and for a BBS called
    /// by its address, ask whether to keep it.
    pub(super) fn hang_up(&mut self) {
        let answered = self.session().is_some_and(Session::was_connected) && self.settings.offer_to_save;
        let keep = self.call_to_keep().filter(|_| answered);
        self.close_tab(self.active);
        if let Some(e) = keep {
            self.dialer_open |= self.dialer.offer_to_save(e);
        }
    }

    pub(super) fn on_net(&mut self, id: u64, ev: NetEvent) {
        let Some(t) = self.tab_of(id) else {
            // A connection that finished after its tab was closed.
            if let NetEvent::Connected(writer) = ev {
                writer.shutdown();
            }
            return;
        };
        let on_screen = t == self.active;
        let connected = matches!(ev, NetEvent::Connected(_));
        let closed = matches!(ev, NetEvent::Closed(_));
        let data = matches!(ev, NetEvent::Data(_));
        let began = trace::now();
        // New text moves what a selection was over (or will have, once the
        // button is up).
        if data && on_screen && self.tabs[t].scroll == 0 {
            match &mut self.drag {
                Some(d) => d.stale = true,
                None => self.selection = None,
            }
        }
        let tab = &mut self.tabs[t];
        tab.session.handle(ev);
        if data && !on_screen {
            tab.unseen = true;
        }
        // The question went away (the connection closed).
        if tab.session.auth_prompt().is_none() && tab.login.as_ref().is_some_and(|l| !l.rip) {
            tab.login = None;
        }
        if connected && let Some(e) = self.entry_mut(t) {
            e.calls += 1;
            e.last_connected = Some(dialer::now());
            self.save_directory();
        }
        self.feed_script(t);
        if closed {
            // What the BBS sent before it hung up is shown and heard first,
            // as in SyncTERM: a goodbye tune in the foreground plays whole,
            // and the text after it shows, before the call is over.
            if self.tabs[t].session.showing() {
                self.tabs[t].ending = true;
            } else {
                self.call_ended(t);
            }
        }
        self.session_events(t);
        self.request_redraw();
        if data && trace::on() {
            trace::say('N', &[began, trace::now() - began], "");
        }
    }

    /// The cache of the call `id` has an answer: a sound to play, a list for
    /// the BBS, a file text waits behind.
    pub(super) fn on_cache(&mut self, id: u64) {
        let Some(t) = self.tab_of(id) else { return };
        let began = trace::now();
        let waited = self.tabs[t].session.term.syncterm.hold.is_some();
        self.tabs[t].session.tick();
        self.session_events(t);
        if waited {
            self.request_redraw();
        }
        trace::away(began, "cache");
    }

    /// Tab `t`'s call is over, and all it sent has been shown.
    fn call_ended(&mut self, t: usize) {
        // The music ends with the call: a BBS cannot reach a line that is
        // down to stop what it queued, and a loop would play on for ever.
        let tab = &mut self.tabs[t];
        tab.ending = false;
        self.player.forget(tab.id);
        if tab.login.as_ref().is_some_and(|l| l.rip) {
            tab.login = None;
        }
        let was_on = tab.session.was_connected();
        self.stop_script(t, Some("stopped, as the call ended"));
        // A BBS called by its address, that answered: worth keeping?
        if was_on
            && t == self.active
            && self.settings.offer_to_save
            && !self.dialer_open
            && let Some(e) = self.call_to_keep()
        {
            self.dialer_open = self.dialer.offer_to_save(e);
        }
        self.schedule_redial(t);
        // Off screen, the end of a call is news (a busy one that will
        // be redialed is not yet).
        if self.tabs[t].redial.is_none() {
            self.call_for(t, if was_on { "disconnected" } else { "could not connect" });
        }
    }

    /// Dial a busy or unreachable BBS again after a while, a few times.
    pub(super) fn schedule_redial(&mut self, t: usize) {
        let Some(tab) = self.tabs.get(t).filter(|tab| tab.session.should_redial()) else { return };
        if !self.settings.redial || tab.redials >= MAX_REDIALS {
            return;
        }
        let (entry, attempt) = (tab.session.entry.clone(), tab.redials + 1);
        let index = self.entry_index(t);
        self.tabs[t].redial = Some(Redial { entry, index, attempt, at: Instant::now() + REDIAL_DELAY });
    }

    /// Make tab `t`'s waiting redial now, in the same tab.
    pub(super) fn redial_now(&mut self, t: usize) {
        let Some(r) = self.tabs.get_mut(t).and_then(|tab| tab.redial.take()) else { return };
        // (What the call before is still playing as it ends goes with it.)
        self.player.forget(self.tabs[t].id);
        let mut tab = self.start_call(r.entry, r.index);
        tab.redials = r.attempt;
        // Off screen, it stays there (with its mark) until it is wanted.
        tab.unseen = self.tabs[t].unseen;
        tab.attention = self.tabs[t].attention;
        self.tabs[t] = tab;
        if t == self.active {
            self.show_tab(t);
        }
    }

    /// What tab `t`'s call has to say. On screen it may take the screen
    /// (a login, an upload); off screen it marks the tab and says so.
    pub(super) fn session_events(&mut self, t: usize) {
        let Some(tab) = self.tabs.get_mut(t) else { return };
        tab.hold_view();
        let on_screen = t == self.active;
        for ev in tab.session.take_events() {
            match ev {
                SessionEvent::Term(TermEvent::Bell) => self.bell(t),
                SessionEvent::Term(TermEvent::RipQuestion(q)) => {
                    let tab = &mut self.tabs[t];
                    tab.login = Some(LoginPrompt::rip_question(&q, &tab.session.entry.name));
                    tab.scroll = 0;
                    if on_screen {
                        self.close_dialer();
                    }
                    self.call_for(t, "asks a question");
                }
                SessionEvent::Term(TermEvent::Title(title)) => {
                    let title = format!("BadTerm \u{2014} {title}");
                    if on_screen {
                        self.set_title(&title);
                    }
                    self.tabs[t].title = title;
                }
                // (Only the call on screen is heard.)
                SessionEvent::Term(TermEvent::Music(tones)) => {
                    if self.music(t) != Music::Off {
                        self.player.play(self.tabs[t].id, tones);
                    }
                }
                // SyncTERM's audio; Alt-M's "off" silences it too.
                SessionEvent::Term(TermEvent::Audio(op)) => {
                    if self.music(t) != Music::Off {
                        self.player.audio(self.tabs[t].id, op);
                    }
                }
                SessionEvent::Notice(msg) => self.notify_from(t, msg),
                SessionEvent::Connected => {
                    // Got through after redialing: worth a look.
                    if self.tabs[t].redials > 0 {
                        self.attention();
                        self.call_for(t, "answered");
                    }
                    let s = &self.tabs[t].session;
                    if s.entry.capture && s.capture_path().is_none() {
                        self.toggle_capture(t);
                    }
                    // The entry's login script.
                    let script = self.tabs[t].session.entry.script.clone();
                    if !script.trim().is_empty() {
                        let path = self.script_path(&script);
                        self.run_script(t, &path);
                    }
                    if let Some(pw) = self.tabs[t].remember.take()
                        && let Some(e) = self.entry_mut(t)
                    {
                        e.password = pw;
                        self.save_directory();
                    }
                }
                SessionEvent::AuthPrompt => {
                    let keychain = self.keychain_works();
                    let tab = &mut self.tabs[t];
                    let Some(p) = tab.session.auth_prompt() else { continue };
                    let keep = tab.index.is_some() && tab.session.prompt_is_the_entrys_password();
                    tab.login = Some(LoginPrompt::new(p, keep, keychain));
                    tab.scroll = 0;
                    if on_screen {
                        self.close_dialer();
                    }
                    self.call_for(t, "asks you to log in");
                    self.attention();
                }
                // Both need the terminal view (the prompt and progress window
                // live there), so they close the dialer if it is open.
                SessionEvent::UploadRequested => {
                    self.tabs[t].scroll = 0;
                    self.open_upload(t, true);
                    if on_screen {
                        self.close_dialer();
                    }
                    self.call_for(t, "is waiting for an upload");
                    self.attention();
                }
                SessionEvent::UploadWithdrawn => {
                    self.tabs[t].upload_prompt = None;
                    self.notify_from(t, "The BBS stopped waiting for the upload");
                }
                SessionEvent::TransferStarted => {
                    if on_screen {
                        self.close_dialer();
                    }
                    let tab = &mut self.tabs[t];
                    tab.scroll = 0;
                    tab.upload_prompt = None;
                    tab.download_prompt = None;
                    tab.transfer_direction = tab.session.transfer().map(|x| x.progress().direction);
                }
                SessionEvent::TransferFinished(outcome) => {
                    let msg = self.describe_outcome(t, &outcome);
                    self.tabs[t].transfer_direction = None;
                    if on_screen {
                        self.notify(msg);
                    } else {
                        self.tabs[t].attention = true;
                        self.notify_from(t, msg);
                    }
                    self.attention();
                }
            }
        }
        // A call that hung up while what it sent was still being shown has
        // ended, now that it has been.
        if self.tabs.get(t).is_some_and(|tab| tab.ending && !tab.session.showing()) {
            self.call_ended(t);
        }
    }

    pub(super) fn describe_outcome(&self, t: usize, outcome: &Outcome) -> String {
        let tab = self.tabs.get(t);
        match (outcome, tab.and_then(|tab| tab.transfer_direction)) {
            (Outcome::Completed(files), Some(Direction::Download)) => match files.as_slice() {
                [] => "Download finished; no files were sent".into(),
                [one] => format!("Downloaded {}", one.display()),
                many => {
                    let dir = tab.map_or_else(
                        || self.folder(Folders::DOWNLOADS),
                        |tab| tab.session.download_dir().to_path_buf(),
                    );
                    format!("Downloaded {} files to {}", many.len(), dir.display())
                }
            },
            (Outcome::Completed(files), _) => match files.as_slice() {
                [one] => format!("Uploaded {}", one.file_name().unwrap_or_default().to_string_lossy()),
                many => format!("Uploaded {} files", many.len()),
            },
            (Outcome::Refused { sent, refused }, _) => {
                let names: Vec<String> =
                    refused.iter().map(|f| f.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
                let also = if sent.is_empty() { String::new() } else { format!("; {} uploaded", sent.len()) };
                format!("The BBS did not take {} (it may have it already){also}", names.join(", "))
            }
            (Outcome::Skipped { done, skipped }, direction) => {
                let download = direction == Some(Direction::Download);
                // Why first: a notice is read a page at a time.
                let why = skipped.first().map_or("", |(_, why)| why.as_str());
                let names: Vec<&str> = skipped.iter().take(3).map(|(name, _)| name.as_str()).collect();
                let more = match skipped.len() {
                    n if n > 3 => format!(" and {} more", n - 3),
                    _ => String::new(),
                };
                // Where, last: what to do about it is often the folder.
                let verb = if download { "could not save" } else { "could not send" };
                let place = match tab.filter(|_| download) {
                    Some(tab) => format!(" in {}", tab.session.download_dir().display()),
                    None => String::new(),
                };
                let rest = match (done.len(), download) {
                    (0, _) => String::new(),
                    (1, true) => format!("; downloaded {}", done[0].display()),
                    (n, true) => format!("; {n} downloaded"),
                    (1, false) => "; 1 uploaded".into(),
                    (n, false) => format!("; {n} uploaded"),
                };
                format!("{why}: {verb} {}{more}{place}{rest}", names.join(", "))
            }
            (Outcome::Cancelled, _) => "Transfer cancelled".into(),
            (Outcome::Failed(why), _) => format!("Transfer failed: {why}"),
        }
    }

    /// Upload, in the call on screen.
    pub(super) fn start_xy_upload(&mut self, protocol: badterm_core::transfer::XyProtocol, paths: Vec<PathBuf>) {
        let Some(session) = self.tab_mut().map(|t| &mut t.session) else { return };
        if session.state != State::Connected {
            return self.notify("Not connected");
        }
        if let Err(e) = session.start_xy_upload(protocol, paths) {
            self.notify(format!("Upload failed: {e:#}"));
        }
        self.session_events(self.active);
    }

    /// Upload, in the call on screen.
    pub(super) fn start_kermit_upload(&mut self, paths: Vec<PathBuf>) {
        let Some(session) = self.tab_mut().map(|t| &mut t.session) else { return };
        if session.state != State::Connected {
            return self.notify("Not connected");
        }
        if let Err(e) = session.start_kermit_upload(paths) {
            self.notify(format!("Upload failed: {e:#}"));
        }
        self.session_events(self.active);
    }

    /// Upload, in the call on screen.
    pub(super) fn start_upload(&mut self, paths: Vec<PathBuf>) {
        let Some(session) = self.tab_mut().map(|t| &mut t.session) else { return };
        if session.state != State::Connected {
            return self.notify("Not connected");
        }
        if let Err(e) = session.start_upload(paths) {
            self.notify(format!("Upload failed: {e:#}"));
        }
        self.session_events(self.active);
    }

    /// Where the entry tab `t`'s call was dialed from is in the directory
    /// now, found by its id: editing the directory, here or in another
    /// BadTerm, can move it, and one board can have two entries.
    pub(super) fn entry_index(&self, t: usize) -> Option<usize> {
        let tab = self.tabs.get(t)?;
        tab.index?;
        self.directory.position(&tab.session.entry.id)
    }

    pub(super) fn entry_mut(&mut self, t: usize) -> Option<&mut Entry> {
        let i = self.entry_index(t)?;
        self.tabs[t].index = Some(i);
        self.directory.entries.get_mut(i)
    }

    /// Alt-M on a system with its own choice of music: the next one, for it.
    /// False if it has none, and Alt-M is the settings'.
    pub(super) fn next_own_music(&mut self) -> bool {
        let t = self.active;
        let Some(next) = self.own_music(t).map(Music::next) else { return false };
        self.tabs[t].session.entry.music = Some(next);
        if let Some(e) = self.entry_mut(t) {
            e.music = Some(next);
            self.save_directory();
        }
        self.apply_sound();
        let name = self.tabs[t].session.entry.name.clone();
        self.notify_switch(format!("{} for {name}", next.name()));
        true
    }

    /// The call on screen, if it is to a BBS the directory has not got: what
    /// an entry for it would be.
    pub(super) fn call_to_keep(&self) -> Option<Entry> {
        let tab = self.tab().filter(|tab| tab.index.is_none())?;
        let e = &tab.session.entry;
        let known = self.directory.entries.iter().any(|x| x.system_id() == e.system_id() && x.username == e.username);
        let now = Some(dialer::now());
        (!known).then(|| Entry { id: String::new(), added: now, last_connected: now, calls: 1, ..e.clone() })
    }

    /// Tab `t`'s system's own choice of music, as it is in the directory (so
    /// an edit made while connected is heard at once).
    fn own_music(&self, t: usize) -> Option<Music> {
        match self.entry_index(t) {
            Some(i) => self.directory.entries[i].music,
            None => self.tabs.get(t).and_then(|tab| tab.session.entry.music),
        }
    }

    /// Which of tab `t`'s music plays: its system's own choice, or Alt-M's.
    pub(super) fn music(&self, t: usize) -> Music {
        self.own_music(t).unwrap_or(self.settings.music)
    }

    /// The phosphor mode the system on screen asks for, as it is in the
    /// directory (so edits made while connected show at once).
    pub(super) fn own_crt_mode(&self) -> Option<CrtMode> {
        match self.entry_index(self.active) {
            Some(i) => self.directory.entries[i].crt,
            None => self.session().and_then(|s| s.entry.crt),
        }
    }

    pub(super) fn crt_mode(&self) -> CrtMode {
        self.own_crt_mode().unwrap_or(self.settings.crt)
    }

    /// What the bell does on tab `t`'s system: its own setting, or the
    /// global one.
    pub(super) fn bell_mode(&self, t: usize) -> BellMode {
        let own = match self.entry_index(t) {
            Some(i) => self.directory.entries[i].bell,
            None => self.tabs.get(t).and_then(|tab| tab.session.entry.bell),
        };
        own.unwrap_or(self.settings.bell)
    }

    /// Ring tab `t`'s bell: a beep, a flash, or both (at most every so
    /// often, as some BBSes ring it in bursts), and a nudge on the taskbar
    /// when the window is in the background. Off screen, it beeps and marks
    /// the tab, but doesn't flash the call on screen.
    pub(super) fn bell(&mut self, t: usize) {
        if let Some(g) = self.gfx.as_ref().filter(|g| !g.window.has_focus()) {
            g.window.request_user_attention(Some(UserAttentionType::Informational));
        }
        let on_screen = t == self.active;
        if let Some(tab) = self.tabs.get_mut(t).filter(|_| !on_screen) {
            tab.attention = true;
        }
        let now = Instant::now();
        let mode = self.bell_mode(t);
        if due(&mut self.last_bell, now, BELL_GAP) {
            match ring(mode) {
                Some(Ring::System) => crate::sound::system_bell(),
                Some(Ring::Beep) => self.player.bell(),
                None => {}
            }
        }
        if mode.visual() && on_screen && due(&mut self.last_flash, now, FLASH_GAP) {
            self.flash_until = Some(now + FLASH);
            self.request_redraw();
        }
    }

    /// Send keyboard macro `i` (Alt-1 is 0) to the call on screen, pausing
    /// where it says.
    pub(super) fn start_macro(&mut self, i: usize) {
        if !self.can_send() {
            return;
        }
        let Some(session) = self.session() else { return };
        // The entry's own, or the settings'.
        let own = session.entry.macros.get(i).filter(|m| !m.is_empty());
        let text = own.or(self.settings.macros.get(i)).cloned().unwrap_or_default();
        if text.is_empty() {
            let key = crate::macros::key_name(i);
            return self.notify(format!(
                "{HOTKEY}-{key} has no macro yet: set one in Settings ({})",
                crate::hotkeys::label("O")
            ));
        }
        let e = &session.entry;
        let steps = crate::macros::expand(&text, &e.username, &e.password).into();
        let t = self.active;
        self.tabs[t].macro_steps = steps;
        self.tabs[t].macro_at = Instant::now();
        self.run_macro(t);
    }

    /// Send what tab `t`'s macro has ready, up to its next pause.
    pub(super) fn run_macro(&mut self, t: usize) {
        let Some(tab) = self.tabs.get_mut(t) else { return };
        if tab.macro_steps.is_empty() || Instant::now() < tab.macro_at {
            return;
        }
        if tab.session.state != State::Connected {
            tab.macro_steps.clear();
            return;
        }
        // Not into a file on its way, or one the BBS waits for.
        if tab.session.transfer().is_some() || tab.session.upload_requested() {
            tab.macro_at = Instant::now() + crate::macros::PAUSE;
            return;
        }
        while let Some(step) = tab.macro_steps.pop_front() {
            match step {
                crate::macros::Step::Send(text) => {
                    let bytes = tab.session.term.encoding.encode_text(&text);
                    tab.session.send(&bytes);
                }
                crate::macros::Step::Pause => {
                    tab.macro_at = Instant::now() + crate::macros::PAUSE;
                    return;
                }
            }
        }
    }

    /// Start or stop capturing tab `t`'s call to a file.
    pub(super) fn toggle_capture(&mut self, t: usize) {
        let Some(session) = self.tabs.get_mut(t).map(|tab| &mut tab.session) else { return };
        if session.capture_path().is_some() {
            session.stop_capture();
            return self.notify_from(t, "Capture stopped");
        }
        let entry = session.entry.clone();
        let path = capture_file(&entry, &self.folder(Folders::CAPTURES), dialer::now());
        let msg = match self.tabs[t].session.start_capture(path.clone()) {
            Ok(()) => format!("Capturing to {}", path.display()),
            Err(e) => format!("Capture failed: {e:#}"),
        };
        self.notify_from(t, msg);
    }

    /// Paste: into the text field that has the cursor, or to the BBS.
    pub(super) fn paste(&mut self, which: Which) {
        let field = self.takes();
        if field == Takes::Nothing && !self.can_send() {
            return;
        }
        let text = match self.clip.get(which) {
            Ok(t) if t.is_empty() => return self.notify("There is no text to paste"),
            Ok(t) => t,
            Err(e) => return self.notify(format!("Paste failed: {e}")),
        };
        if field != Takes::Nothing {
            return self.paste_into_field(&text, field);
        }
        let Some(session) = self.tab_mut().map(|t| &mut t.session) else { return };
        let bytes = session.term.paste(&text.replace("\r\n", "\r").replace('\n', "\r"));
        session.term.interrupt();
        session.send(&bytes);
        self.selection = None;
    }

    /// Type text from the clipboard into a text field: its first line, as a
    /// field has one.
    fn paste_into_field(&mut self, text: &str, field: Takes) {
        let line = text.trim_start_matches(['\r', '\n']).lines().next().unwrap_or("");
        let line = if field == Takes::Secret { line } else { line.trim() };
        let mut changed = false;
        for c in line.chars().filter(|c| !c.is_control()) {
            if self.front() == Front::Dialer {
                // What changes is saved once, not at each character.
                let action = self.dialer.handle_key(Key::Char(c), Mods::default(), &mut self.directory);
                changed |= matches!(action, Action::Changed);
            } else {
                self.front_key(Key::Char(c), Mods::default());
            }
        }
        if changed {
            self.save_directory();
        }
        self.request_redraw();
    }

    /// Write the scrollback (or, for a PNG, the screen) to `path`; returns
    /// what was saved, for the notice.
    pub(super) fn save(&mut self, path: &std::path::Path) -> Result<String> {
        let Some(tab) = self.tabs.get(self.active) else { anyhow::bail!("not connected") };
        let session = &tab.session;
        let Some(format) = SaveFormat::from_path(path) else {
            anyhow::bail!("use a file name ending in .ans, .txt or .png");
        };
        let sc = &session.term.screen;
        let all: Vec<&[Cell]> =
            (0..sc.scrollback_len()).map(|i| sc.scrollback_line(i)).chain((0..sc.rows()).map(|y| sc.row(y))).collect();
        let (data, what) = match format {
            SaveFormat::Ansi => (ans_file(session, &all, self.settings.nine_dot), format!("{} lines", all.len())),
            SaveFormat::Text => {
                (export::text_in(&all, session.term.text_codepage()).into_bytes(), format!("{} lines", all.len()))
            }
            SaveFormat::Png => {
                let r = screen_picture(session, tab.scroll, self.cell_width());
                (crate::png::encode(r.pixels(), r.native_width(), r.native_height()), "the screen".into())
            }
        };
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(path, data).with_context(|| format!("writing {}", path.display()))?;
        Ok(what)
    }
}

/// The screen as an `.ans` file, with a SAUCE record of the BBS's name,
/// its width, iCE colors, letter spacing and font. A C64's or Atari's
/// screen is written as the CP437 it looks like.
fn ans_file(session: &Session, all: &[&[Cell]], nine_dot: bool) -> Vec<u8> {
    let sc = &session.term.screen;
    let codepage = session.term.text_codepage();
    let font = if codepage.is_some_and(|cp| cp.screen_codes()) { 0 } else { sc.look.fonts[0] };
    let opts = AnsiOptions { ice: sc.ice_colors, unicode: false, codepage };
    let sauce = badterm_core::sauce::Sauce {
        title: session.entry.name.chars().take(35).collect(),
        spacing: nine_dot.then_some(9),
        font: badterm_core::sauce::font_name(font).into(),
        ..Default::default()
    };
    export::ans_file(all, opts, &sauce)
}

/// The screen as it is drawn, for a PNG: with the BBS's graphics under its
/// text (RIP, IGS, SkyPix), unless it is scrolled back.
fn screen_picture(session: &Session, scroll: usize, cell_w: usize) -> Renderer {
    let sc = &session.term.screen;
    let mut r = Renderer::new(Font::vga_8x16(), sc.cols(), sc.rows());
    let font = if Font::eight_only(sc.look.fonts[0]) { Font::vga_8x8() } else { App::font_for(sc.rows()) };
    r.set_layout(font, cell_w, sc.cols(), sc.rows());
    let rows = terminal_rows(session, scroll);
    let look_rows = rows.len();
    let graphics = super::draw::bbs_graphics(session).filter(|_| scroll == 0);
    let frame = Frame {
        look: &sc.look,
        look_rows,
        graphics,
        tiles: Some(&sc.tiles),
        ..Frame::plain(rows, None, sc.ice_colors)
    };
    r.draw(&frame, true, false);
    r
}

/// Where an entry's capture goes: its own file name (with `{name}`,
/// `{date}` and `{time}` filled in, as the user's clock has them; relative
/// names in the captures folder), or `name-date-time.ans` there. A relative
/// name stays in that folder: `..` in it goes nowhere.
pub(super) fn capture_file(e: &Entry, captures: &std::path::Path, now: u64) -> PathBuf {
    use badterm_core::dates;
    let pattern = e.capture_file.trim();
    if pattern.is_empty() {
        return captures.join(format!("{}-{}.ans", file_stem(&e.name), stamp(now)));
    }
    let name = pattern
        .replace("{name}", &file_stem(&e.name))
        .replace("{date}", &dates::date(now))
        .replace("{time}", &dates::time(now));
    let path = expand_home(&name);
    if path.is_absolute() {
        return path;
    }
    let inside: PathBuf = path.components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect();
    captures.join(inside)
}

/// A BBS's cache folder: its address, made safe as a file name.
pub(super) fn cache_folder(entry: &Entry) -> String {
    let name: String = format!("{}_{}", entry.host, entry.port)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    name.trim_start_matches('.').to_string()
}

/// Whether something that happens at most once in `gap` may happen `now`;
/// if so, it is noted as having happened.
pub(super) fn due(last: &mut Option<Instant>, now: Instant, gap: Duration) -> bool {
    let ready = last.is_none_or(|t| now.duration_since(t) >= gap);
    if ready {
        *last = Some(now);
    }
    ready
}

/// What the bell sounds like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ring {
    /// The system's own alert (Windows and macOS).
    System,
    /// BadTerm's beep.
    Beep,
}

/// What a bell sounds like in `mode`, if anything: the system's alert where
/// there is one, and BadTerm's beep where there is none (Linux), as for a
/// setting from another system.
pub(super) fn ring(mode: BellMode) -> Option<Ring> {
    match mode {
        BellMode::System if cfg!(any(windows, target_os = "macos")) => Some(Ring::System),
        m if m.sound() => Some(Ring::Beep),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use badterm_core::{Encoding, SessionConfig};

    fn session(encoding: Encoding) -> Session {
        let entry = Entry { name: "A BBS".into(), encoding, ..Entry::default() };
        let (cols, rows) = encoding.screen_size().unwrap_or((80, 25));
        let dir = std::env::temp_dir();
        let config = SessionConfig {
            scrollback: 100,
            known_hosts: dir.join("known"),
            download_dir: dir.clone(),
            ssh_agent: false,
            ssh_key_dir: None,
            modem: Default::default(),
        };
        Session::new(entry, cols, rows, config)
    }

    /// A RIP scene's PNG has the scene in it, not the empty text screen.
    #[test]
    fn a_png_of_rip_has_its_graphics() {
        let mut s = session(Encoding::Rip);
        s.term.feed(b"!|S0104|B0A0A6464\r\n");
        let red = badterm_core::palette::VGA[4];
        let r = screen_picture(&s, 0, 8);
        assert!(r.pixels().iter().any(|&p| p & 0xFF_FFFF == red), "the red bar is in the picture");
        // Scrolled back, the graphics stay with the live screen.
        let r = screen_picture(&s, 1, 8);
        assert!(!r.pixels().iter().any(|&p| p & 0xFF_FFFF == red));
    }

    #[test]
    fn an_ans_of_a_call_has_sauce() {
        let mut s = session(Encoding::Cp437);
        s.term.feed(b"\x1b[0;25 DHello");
        let sc = &s.term.screen;
        let all: Vec<&[Cell]> = (0..sc.rows()).map(|y| sc.row(y)).collect();
        let file = ans_file(&s, &all, true);
        let sauce = badterm_core::sauce::split(&file).1.expect("a record");
        assert_eq!((sauce.title.as_str(), sauce.width, sauce.lines), ("A BBS", 80, 1));
        assert_eq!((sauce.cterm_font(), sauce.spacing), (25, Some(9)));
    }

    /// "The system's" bell, in a settings file or an entry from Windows or a
    /// Mac, beeps on Linux, where the system has no alert of its own; there
    /// it is the system's.
    #[test]
    fn the_systems_bell_beeps_where_there_is_none() {
        let system = if cfg!(any(windows, target_os = "macos")) { Ring::System } else { Ring::Beep };
        assert_eq!(ring(BellMode::System), Some(system));
        assert_eq!([ring(BellMode::Sound), ring(BellMode::Both)], [Some(Ring::Beep); 2]);
        assert_eq!([ring(BellMode::Visual), ring(BellMode::Off)], [None; 2]);
    }
}
