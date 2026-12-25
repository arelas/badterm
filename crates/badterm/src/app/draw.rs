//! Drawing: the status bar, and each frame from whatever is on screen.

use std::ops::Range;

use super::*;
use crate::hotkeys::{in_list, label as hk};

impl App {
    /// The font for a screen this many rows high: 8x8 for 50 lines.
    /// The font for a screen this many rows high: 8x8 from 43 lines, as on
    /// an EGA or VGA.
    pub(super) fn font_for(rows: usize) -> Font {
        match rows {
            43.. => Font::vga_8x8(),
            28 => Font::vga_8x14(),
            _ => Font::vga_8x16(),
        }
    }

    /// The width of what is on screen: the session's (80 or 132 columns),
    /// or 80 for the dialer and the idle screen.
    pub(super) fn view_cols(&self) -> usize {
        if let Some(v) =
            self.art.as_ref().filter(|_| !self.help_open && !self.settings_open && self.art_picker.is_none())
        {
            return v.cols();
        }
        match self.session() {
            Some(s) if !self.dialer_open && !self.settings_open && !self.help_open => s.term.screen.cols(),
            _ => COLS,
        }
    }

    /// What "Exit BadTerm?" says: what exiting would end, or lose.
    pub(super) fn exit_question(&self) -> String {
        let live: Vec<&str> = self
            .tabs
            .iter()
            .filter(|t| t.session.state == State::Connected)
            .map(|t| t.session.entry.name.as_str())
            .collect();
        let mut msg = match live.as_slice() {
            [] => String::new(),
            [one] => format!("This hangs up the call to {one}."),
            [_, _] => "This hangs up both calls.".to_string(),
            many => format!("This hangs up all {} calls.", many.len()),
        };
        if self.directory_file.unsaved() {
            let lost = "The dialing directory's changes could not be saved: exiting loses them.";
            msg = if msg.is_empty() { lost.to_string() } else { format!("{msg} {lost}") };
        }
        msg
    }

    pub(super) fn cell_width(&self) -> usize {
        if self.settings.nine_dot { 9 } else { 8 }
    }

    pub(super) fn draw_status(&mut self) {
        let theme = ui::theme::current();
        let (fg, bg) = (theme.status.fg(), theme.status.bg());
        let cols = self.view_cols();
        if self.status.cols() != cols {
            self.status = Screen::new(cols, 1, 0);
        }
        let notice = self.shown_notice();
        let s = &mut self.status;
        s.fill_rect(0, 0, cols, 1, Cell::new(b' ', fg, bg));
        if let Some(v) =
            self.art.as_ref().filter(|_| !self.help_open && !self.settings_open && self.art_picker.is_none())
        {
            return ui::text(s, 0, 0, cols, &ui::fit_words(&v.status(), cols), fg, bg);
        }
        if self.art_picker.is_some() && !self.help_open && !self.settings_open {
            let what = if self.picking_script { " Run a Script" } else { " View ANSI Art" };
            return ui::text(s, 0, 0, cols, &format!("{what} \u{2502} Esc returns"), fg, bg);
        }
        if self.help_open || self.settings_open {
            let line = if self.help_open {
                ui::help::STATUS
            } else {
                " Settings \u{2502} Changes are saved as you make them \u{2502} Esc returns"
            };
            return ui::text(s, 0, 0, cols, &ui::fit_words(line, cols), fg, bg);
        }
        if self.dialer_open {
            let help = notice.unwrap_or_else(|| match self.new_tab_dial {
                true => format!("New tab \u{2502} {}", self.dialer.status_help()),
                false => self.dialer.status_help().to_string(),
            });
            ui::spots_in(1, ROWS, &help);
            return ui::text(s, 0, 0, cols, &ui::fit_words(&format!(" {help}"), cols), fg, bg);
        }
        let Some(tab) = self.tabs.get(self.active) else {
            // A notice has the bar to itself, as in a call: it is wrapped to
            // the bar's width, and read whole.
            let line = match notice {
                Some(notice) => format!(" {notice}"),
                None => {
                    let quick = crate::hotkeys::QUICK_DIAL;
                    let (d, z, x) = (hk("D"), hk("Z"), hk("X"));
                    format!(" Not connected \u{2502} {d} Directory  {quick} Quick dial  {z} Help  {x} Exit")
                }
            };
            return ui::text(s, 0, 0, cols, &ui::fit_words(&line, cols), fg, bg);
        };
        // With more than one call, a chip for each comes first.
        let mut x = 0;
        if self.tabs.len() > 1 {
            let marks: Vec<char> = self.tabs.iter().map(Tab::mark).collect();
            for (i, chip) in tabs::chips(&marks).iter().enumerate() {
                let a = if i == self.active { theme.status_alt } else { theme.status };
                ui::text(s, x, 0, tabs::CHIP_W, chip, a.fg(), a.bg());
                x += tabs::CHIP_W;
            }
            ui::text(s, x, 0, 1, "\u{2502}", fg, bg);
            x += 1;
        }
        let room = cols.saturating_sub(x);
        let (line, alt) = call_status(tab, notice, self.hover.clone(), self.tabs.len(), room);
        let a = if alt { theme.status_alt } else { theme.status };
        ui::text(s, x, 0, room, &line, a.fg(), a.bg());
    }

    pub(super) fn redraw(&mut self) {
        let fire = self.fire_time(Instant::now());
        ui::metal::set_time(fire);
        // What can be clicked is noted as it is drawn; what is drawn behind
        // something else is not for clicking.
        ui::take_spots();
        self.draw_status();
        self.dialer.news = self.update.as_ref().map(|(v, at)| updater::line(v, at, self.install.is_some()));
        let dialer_cursor =
            if self.dialer_open { self.dialer.draw(&mut self.dialer_screen, &self.directory) } else { None };
        let front = self.front();
        let mut spots = if front == Front::Dialer { ui::take_spots() } else { Vec::new() };
        ui::take_spots();
        let mut page_cursor = None;
        let splash = self.splash_until.is_some();
        if splash {
            ui::splash::draw(&mut self.page_screen);
        } else if self.help_open {
            ui::help::draw(&mut self.page_screen);
        } else if self.settings_open {
            let own = self.own_crt_mode().map(|m| m.name());
            self.settings_ui.sound = self.player.status();
            page_cursor = self.settings_ui.draw(
                &mut self.page_screen,
                &self.settings,
                own,
                self.dialer.news.as_ref().map(|(l, _)| l.as_str()),
            );
        } else if let Some(picker) = self.art_picker.as_mut() {
            page_cursor = if self.picking_script {
                art_ui::draw_picker_titled(&mut self.page_screen, picker, "Run a Script", "Enter run")
            } else {
                art_ui::draw_picker(&mut self.page_screen, picker)
            };
        }
        if matches!(front, Front::Help | Front::Settings | Front::Picker) {
            spots = ui::take_spots();
        }
        ui::take_spots();
        let crt = self.crt_mode();
        let exit_question = if self.confirm_exit { self.exit_question() } else { String::new() };
        let Some(gfx) = self.gfx.as_mut() else { return };
        let size = gfx.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };

        // Dialogs over the terminal are drawn on a copy of its screen.
        let mut overlay_cursor = None;
        if let Some(tab) = self.tabs.get(self.active) {
            let sc = &tab.session.term.screen;
            if (self.overlay.cols(), self.overlay.rows()) != (sc.cols(), sc.rows()) {
                self.overlay = Screen::new(sc.cols(), sc.rows(), 0);
            }
        }
        let overlay = match self.tabs.get_mut(self.active) {
            Some(tab) if tab.has_dialog() => {
                let sc = &tab.session.term.screen;
                for y in 0..sc.rows() {
                    for (x, cell) in sc.row(y).iter().enumerate() {
                        if let Some(c) = self.overlay.cell_mut(x, y) {
                            *c = *cell;
                        }
                    }
                }
                // The BBS goes dark behind it, unless it has graphics under
                // its text, which this cannot reach.
                if bbs_graphics(&tab.session).is_none() {
                    ui::metal::dim(&mut self.overlay, &sc.look, sc.ice_colors);
                }
                if let Some(login) = &tab.login {
                    overlay_cursor = Some(login.draw(&mut self.overlay));
                } else if let Some(prompt) = &mut tab.save_prompt {
                    overlay_cursor = prompt.draw(&mut self.overlay);
                } else if let Some(prompt) = &mut tab.upload_prompt {
                    overlay_cursor = prompt.draw(&mut self.overlay);
                } else if let Some(prompt) = &tab.download_prompt {
                    overlay_cursor = prompt.draw(&mut self.overlay);
                } else if let Some(t) = tab.session.transfer() {
                    transfer_ui::draw_progress(&mut self.overlay, t.name(), t.progress());
                } else if let Some(heading) = tab.session.failure().filter(|_| tab.failure_shown()) {
                    let detail = plain_error(tab.session.error.as_deref().unwrap_or_default());
                    let mut keys = vec![("R", "Call again")];
                    if tab.session.key_changed() {
                        keys.push(("A", "Accept the new key"));
                    }
                    keys.push(("Esc", "Close"));
                    ui::confirm_box(&mut self.overlay, heading, &detail, &keys);
                }
                true
            }
            _ => false,
        };

        if matches!(front, Front::Login | Front::Save | Front::Upload | Front::Download | Front::Transfer) {
            spots = ui::take_spots();
        }
        ui::take_spots();

        // Art in the viewer: the letter spacing, font and shape it was drawn
        // with, when its SAUCE record says.
        let dots = if self.settings.nine_dot { 9 } else { 8 };
        let art_asks = self
            .art
            .as_ref()
            .filter(|_| !(splash || self.help_open || self.settings_open || self.art_picker.is_some()))
            .map(|v| (v.art.cell_width(dots), v.art.font_height, v.art.sauce.as_ref().and_then(|s| s.stretch)));
        // An entry can do without the status bar on its screen.
        let mut has_status = true;
        // The system a call's screen is of, when one is showing.
        let mut shown_encoding = None;
        let frame = match self.tabs.get(self.active) {
            _ if splash || self.help_open || self.settings_open || self.art_picker.is_some() => {
                let mut rows: Vec<&[Cell]> = (0..settings_ui::ROWS).map(|y| self.page_screen.row(y)).collect();
                rows.push(self.status.row(0));
                Frame::plain(rows, page_cursor, true)
            }
            _ if self.art.is_some() => {
                let v = self.art.as_ref().expect("checked");
                let mut rows = v.rows();
                rows.push(self.status.row(0));
                let sc = &v.art.term.screen;
                Frame { look: &sc.look, look_rows: art_ui::ROWS, ..Frame::plain(rows, None, sc.ice_colors) }
            }
            _ if self.dialer_open => {
                let mut rows: Vec<&[Cell]> = (0..dialer_ui::ROWS).map(|y| self.dialer_screen.row(y)).collect();
                rows.push(self.status.row(0));
                Frame::plain(rows, dialer_cursor, true)
            }
            Some(tab) if overlay => {
                let session = &tab.session;
                shown_encoding = Some(session.term.encoding);
                let mut rows: Vec<&[Cell]> = (0..self.overlay.rows()).map(|y| self.overlay.row(y)).collect();
                has_status = !session.entry.hide_status;
                if has_status {
                    rows.push(self.status.row(0));
                }
                // Dialogs are drawn in the BBS's look too, so the screen
                // behind them keeps its fonts and colors.
                let sc = &session.term.screen;
                let graphics = bbs_graphics(session);
                Frame {
                    look: &sc.look,
                    look_rows: sc.rows(),
                    graphics,
                    tiles: Some(&sc.tiles),
                    ..Frame::plain(rows, overlay_cursor, sc.ice_colors)
                }
            }
            Some(tab) => {
                let session = &tab.session;
                shown_encoding = Some(session.term.encoding);
                let sc = &session.term.screen;
                // While text is being selected, what is selected from.
                let mut rows: Vec<&[Cell]> = match &self.drag {
                    Some(d) => d.rows(),
                    None => terminal_rows(session, tab.scroll),
                };
                has_status = !session.entry.hide_status;
                if has_status {
                    rows.push(self.status.row(0));
                }
                let live = tab.scroll == 0 || sc.scrollback_len() == 0;
                let cursor = (live && sc.cursor_visible && session.state == State::Connected).then(|| sc.cursor());
                let selection = self.selection;
                // Graphics belong to the live screen, not the scrollback.
                let graphics = bbs_graphics(session).filter(|_| tab.scroll == 0);
                Frame {
                    selection,
                    look: &sc.look,
                    look_rows: sc.rows(),
                    graphics,
                    tiles: Some(&sc.tiles),
                    ..Frame::plain(rows, cursor, sc.ice_colors)
                }
            }
            None => {
                let mut rows: Vec<&[Cell]> = (0..ROWS).map(|y| self.idle_screen.row(y)).collect();
                rows.push(self.status.row(0));
                Frame::plain(rows, None, true)
            }
        };
        // "Exit BadTerm?" over whatever is showing.
        let confirm_screen;
        let frame = if self.confirm_exit {
            let n = frame.rows.len() - usize::from(has_status);
            let cols = frame.rows.first().map_or(COLS, |r| r.len());
            let mut sc = Screen::new(cols, n, 0);
            for (y, row) in frame.rows[..n].iter().enumerate() {
                for (x, c) in row.iter().enumerate() {
                    if let Some(cell) = sc.cell_mut(x, y) {
                        *cell = *c;
                    }
                }
            }
            if frame.graphics.is_none() {
                let own = ui::theme::ui_look();
                let look = if frame.look_rows > 0 { frame.look } else { &own };
                ui::metal::dim(&mut sc, look, frame.ice);
            }
            ui::confirm_box(&mut sc, "Exit BadTerm?", &exit_question, &[("Y", "Exit"), ("N", "Stay")]);
            spots = ui::take_spots();
            confirm_screen = sc;
            let mut rows: Vec<&[Cell]> = (0..n).map(|y| confirm_screen.row(y)).collect();
            rows.extend(frame.rows.get(n).copied());
            Frame { rows, cursor: None, ..frame }
        } else {
            frame
        };
        // BadTerm's own screens in the theme's colors.
        self.spots = spots;
        let ui_look = ui::theme::ui_look();
        let frame = Frame { ui_look: &ui_look, ..frame };
        // The terminal's own height (and font) unless the dialer or the idle
        // screen is showing; one more row for the status bar.
        let text_rows = frame.rows.len() - usize::from(has_status);
        let cols = frame.rows.first().map_or(COLS, |r| r.len());
        let cell_w = art_asks.map_or(dots, |a| a.0);
        // A C64 or Atari screen is laid out in its 8x8 font.
        let base = if frame.look_rows > 0 && Font::eight_only(frame.look.fonts[0]) {
            Font::vga_8x8()
        } else if let Some(h) = art_asks.and_then(|a| a.1) {
            crate::viewer::font_of_height(h)
        } else {
            Self::font_for(text_rows)
        };
        self.renderer.set_layout(base, cell_w, cols, frame.rows.len());
        // Steady: what blinks stays on.
        let steady = !self.settings.blinking;
        let (text_on, cursor_on) = blink_phases(self.tick, shown_encoding);
        self.renderer.draw(&frame, steady || text_on, steady || cursor_on);
        if self.flash_until.is_some() {
            self.renderer.flash(text_rows);
        }

        // Auto: fullscreen and maximized windows fill the screen; a
        // normal window keeps whole-number scaling.
        let fill = gfx.window.fullscreen().is_some() || gfx.window.is_maximized();
        let scaling = match self.settings.scaling {
            ScaleMode::Auto if fill => Scaling::Fill,
            ScaleMode::Auto | ScaleMode::Integer => Scaling::Integer,
            ScaleMode::Fit => Scaling::Fill,
            ScaleMode::Stretch => Scaling::Stretch,
        };
        // A forced shape for the text area (4:3: 640x400, or
        // 720x400, as on a CRT); the status bar comes along.
        let ratio = match art_asks.and_then(|a| a.2) {
            Some(true) => Some(4.0 / 3.0),
            Some(false) => None,
            None if self.settings.aspect == crate::settings::Aspect::Machine => {
                shown_encoding.and_then(|e| crate::settings::Aspect::machine_ratio(e, cols, text_rows))
            }
            None => self.settings.aspect.ratio(),
        };
        let pixel_aspect = match ratio {
            Some(ratio) => {
                let text_h = (self.renderer.native_height() * text_rows / frame.rows.len()) as f64;
                self.renderer.native_width() as f64 / text_h / ratio
            }
            None => 1.0,
        };
        let (ww, wh) = (w.get() as usize, h.get() as usize);
        // The shape the window would have no borders at: the
        // bezel's, or the picture's.
        let (nw, nh) = (self.renderer.native_width() as f64, self.renderer.native_height() as f64);
        let want = match &self.bezel {
            Some(b) => b.shape(),
            None => nw / (nh * pixel_aspect),
        };
        // BadTerm's own screens over a call leave the window the call's shape.
        let own_screen = splash
            || self.help_open
            || self.settings_open
            || self.art_picker.is_some()
            || (self.dialer_open && self.art.is_none());
        let over_call = own_screen && self.tabs.get(self.active).is_some();
        self.shape.want(want, self.settings.scaling == ScaleMode::Fit && !fill, over_call);
        if let Some(b) = &self.bezel
            && self.bezel_frame.as_ref().is_none_or(|(size, _)| *size != (ww, wh))
        {
            self.bezel_frame = Some(((ww, wh), b.render(ww, wh)));
            self.bezel_no += 1;
        }
        let display = Display {
            scaling,
            pixel_aspect,
            crt,
            glow: self.settings.glow,
            scanlines: self.settings.scanlines,
            curvature: self.settings.curvature,
        };
        let (area, display, bezel) = match self.bezel_frame.as_ref().filter(|_| self.bezel.is_some()) {
            Some((_, frame)) => {
                // The picture fills the monitor's screen, as on a
                // real one, whatever the pixel shape.
                let (sw, sh) = (frame.screen.2.max(1) as f64, frame.screen.3.max(1) as f64);
                let display = Display { scaling: Scaling::Fill, pixel_aspect: sh / sw * nw / nh, ..display };
                (frame.screen, display, Some((&frame.pixels[..], self.bezel_no)))
            }
            None => ((0, 0, ww, wh), display, None),
        };
        let drawing = std::time::Instant::now();
        // macOS: the GPU scales the frame into the window, as the web build's
        // does (mac_metal.rs).
        #[cfg(target_os = "macos")]
        if let Some(gpu) = gfx.gpu.as_mut() {
            // Measuring the two against each other: the CPU's picture too.
            let want = mac_metal::checking().then(|| {
                self.renderer.show(ww, wh, area, &display, bezel);
                self.renderer.picture().to_vec()
            });
            let shown = self.renderer.show_by_gpu(ww, wh, area, &display, bezel.map(|(_, n)| n));
            self.view_rect = shown.rect;
            let drawn = drawing.elapsed();
            if !shown.changed && !self.present_all {
                crate::stats::skipped();
                return;
            }
            let presenting = std::time::Instant::now();
            if let Err(e) = gfx.surface.resize(w, h) {
                return log::error!("resizing surface: {e}");
            }
            let native = (self.renderer.native_width(), self.renderer.native_height());
            let picture = mac_metal::Picture {
                frame: self.renderer.pixels(),
                native,
                dirty: &shown.dirty,
                rect: shown.rect,
                display: &display,
                bezel,
            };
            let (mut cost, mut check) = (None, None);
            let result = gfx.surface.show_whole(|target| {
                cost = Some(gpu.draw(target, &picture)?);
                if let Some(want) = &want {
                    gpu.finish()?;
                    check = Some(mac_metal::compare(target, want)?);
                }
                Ok(())
            });
            match result {
                Ok(()) => {
                    self.present_all = false;
                    self.pictures += 1;
                }
                Err(e) => {
                    log::error!("drawing on the GPU: {e:#}; the CPU draws the window from now on");
                    gfx.gpu = None;
                    self.present_all = true;
                }
            }
            let rows = shown.dirty.iter().map(|r| r.len()).sum();
            let (upload, on_gpu) = cost.map_or(Default::default(), |c| (c.upload, c.gpu));
            crate::stats::gpu(on_gpu);
            crate::stats::frame(drawn, upload, presenting.elapsed().saturating_sub(upload), (rows, native.1), (ww, wh));
            if let Some((differ, worst)) = check {
                crate::stats::checked(differ, worst, ww * wh);
            }
            return;
        }
        let shown = self.renderer.show(ww, wh, area, &display, bezel);
        self.view_rect = shown.rect;
        let drawn = drawing.elapsed();
        // The same picture as before: the window has it already.
        if shown.changed.is_empty() && !self.present_all {
            crate::stats::skipped();
            return;
        }
        // Should this fail, the next frame is presented whole.
        let all = std::mem::replace(&mut self.present_all, true);
        // macOS: the surface is written straight from the picture, only the
        // rows that changed (see mac_surface.rs).
        #[cfg(target_os = "macos")]
        {
            let presenting = std::time::Instant::now();
            if let Err(e) = gfx.surface.resize(w, h) {
                return log::error!("resizing surface: {e}");
            }
            let changed: Vec<Range<usize>> = if all { std::iter::once(0..wh).collect() } else { shown.changed };
            let rows = changed.iter().map(|r| r.len()).sum();
            match gfx.surface.show(self.renderer.picture(), &changed) {
                Ok(()) => {
                    self.present_all = false;
                    self.pictures += 1;
                }
                Err(e) => log::error!("presenting frame: {e}"),
            }
            crate::stats::frame(drawn, std::time::Duration::ZERO, presenting.elapsed(), (rows, wh), (ww, wh));
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Err(e) = gfx.surface.resize(w, h) {
                return log::error!("resizing surface: {e}");
            }
            let copying = std::time::Instant::now();
            let mut buf = match gfx.surface.buffer_mut() {
                Ok(buf) => buf,
                Err(e) => return log::error!("getting frame buffer: {e}"),
            };
            let before = std::mem::replace(&mut self.last_changed, shown.changed);
            let rows = rows_to_copy(buf.age(), all, wh, &self.last_changed, &before);
            let picture = self.renderer.picture();
            for r in &rows {
                let at = r.start * ww..r.end * ww;
                buf[at.clone()].copy_from_slice(&picture[at]);
            }
            let damage: Vec<softbuffer::Rect> = rows
                .iter()
                .filter_map(|r| {
                    let height = NonZeroU32::new(r.len() as u32)?;
                    Some(softbuffer::Rect { x: 0, y: r.start as u32, width: w, height })
                })
                .collect();
            let copied = copying.elapsed();
            let presenting = std::time::Instant::now();
            match buf.present_with_damage(&damage) {
                Ok(()) => {
                    self.present_all = false;
                    self.pictures += 1;
                }
                Err(e) => log::error!("presenting frame: {e}"),
            }
            let rows_copied = rows.iter().map(|r| r.len()).sum();
            crate::stats::frame(drawn, copied, presenting.elapsed(), (rows_copied, wh), (ww, wh));
        }
    }
}

/// The rows a window's buffer lacks. `age` is how many frames ago it was
/// shown (0 when it holds nothing), `changed` the rows that changed since
/// the last frame, and `before` those that changed in it.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn rows_to_copy(
    age: u8,
    all: bool,
    height: usize,
    changed: &[Range<usize>],
    before: &[Range<usize>],
) -> Vec<Range<usize>> {
    match age {
        1 if !all => changed.to_vec(),
        2 if !all => {
            let mut rows = [changed, before].concat();
            rows.sort_by_key(|r| r.start);
            crate::render::grow(&rows, 0, height)
        }
        _ => std::iter::once(0..height).collect(),
    }
}

/// The status bar for a call, in `room` columns: the line, and whether it's
/// in the scrollback's colors. `calls` is how many are open, for which keys
/// it suggests. A notice takes the whole bar of a connected call (a long one
/// comes a bar at a time, and the time and keys come back after it); what
/// the mouse points at takes the keys' place; the line ends at a whole word.
pub(super) fn call_status(
    tab: &Tab,
    notice: Option<String>,
    hover: Option<String>,
    calls: usize,
    room: usize,
) -> (String, bool) {
    let (line, alt) = call_line(tab, notice, hover, calls, room);
    (ui::fit_words(&line, room), alt)
}

/// [`call_status`]'s line, before it is fitted.
fn call_line(tab: &Tab, notice: Option<String>, hover: Option<String>, calls: usize, room: usize) -> (String, bool) {
    let session = &tab.session;
    let screen = &session.term.screen;
    if tab.scroll > 0 {
        let where_ = format!(" SCROLLBACK {}/{}", tab.scroll, screen.scrollback_len());
        // Narrow, the keys go and the way back stays.
        let long = format!("{where_}  \u{2191}\u{2193} PgUp PgDn Home  Any other key returns");
        let line = if long.chars().count() <= room { long } else { format!("{where_}  Any other key returns") };
        return (line, true);
    }
    let e = &session.entry;
    if let Some(t) = session.transfer() {
        // Narrow, the words go first, then the name; how to cancel stays.
        let (proto, bar, esc) = (t.name(), " \u{2502} ", "Esc cancels");
        let named = |what: &str| {
            let left = room.saturating_sub(1 + 2 * bar.chars().count() + what.chars().count() + esc.len());
            (left >= 8).then(|| format!(" {}{bar}{what}{bar}{esc}", truncate(&e.name, left.min(30))))
        };
        let line = named(&format!("{proto} transfer in progress"))
            .or_else(|| named(proto))
            .or_else(|| Some(format!(" {proto} transfer{bar}{esc}")).filter(|l| l.chars().count() <= room))
            .unwrap_or_else(|| format!(" {proto}{bar}{esc}"));
        return (line, false);
    }
    if let Some(l) = &tab.login {
        let line = if l.rip {
            format!(" {} asks \u{2502} Enter answer  Esc cancel", truncate(&e.name, 40))
        } else {
            format!(" Logging in to {} \u{2502} Enter log in  Esc cancel", truncate(&e.name, 40))
        };
        return (line, false);
    }
    if let Some(r) = tab.redial.as_ref().filter(|_| session.state == State::Closed) {
        let why = match &session.error {
            Some(_) => session.failure().unwrap_or("No connection"),
            None => "Busy",
        };
        let secs = r.at.saturating_duration_since(Instant::now()).as_secs() + 1;
        let line = format!(
            " {why} \u{2502} Calling again in {secs}s (redial {} of {MAX_REDIALS}) \u{2502} Esc cancel  {} now",
            r.attempt,
            hk("R")
        );
        return (line, false);
    }
    let line = match session.state {
        State::Connecting if tab.redials > 0 => {
            format!(" Redialing {} (redial {} of {MAX_REDIALS})...  {} cancel", e.address(), tab.redials, hk("H"))
        }
        State::Connecting => format!(" Connecting to {}...  {} cancel", e.address(), hk("H")),
        State::Closed => match &session.error {
            Some(err) => match session.failure() {
                Some(heading) => format!(" {heading} \u{2502} {} Call again", hk("R")),
                None => format!(" Disconnected: {} \u{2502} {} Call again", plain_error(err), hk("R")),
            },
            None => {
                let lead = " Disconnected \u{2502}";
                let keys = [
                    (in_list("R"), "Call again"),
                    (in_list("D"), "Directory"),
                    (in_list("H"), "Clear"),
                    (in_list("B"), "Back"),
                ];
                let hints =
                    ui::fit_hints(&format!("{HOTKEY}:"), &keys, "  ", room.saturating_sub(lead.chars().count() + 1));
                format!("{lead} {hints}").trim_end_matches([' ', '\u{2502}']).to_string()
            }
        },
        State::Connected => {
            let t = session.elapsed().as_secs();
            let mut flags = String::new();
            if screen.ice_colors {
                flags.push_str(" iCE");
            }
            if session.capture_path().is_some() {
                flags.push_str(" CAP");
            }
            if tab.script.is_some() {
                flags.push_str(" SCRIPT");
            }
            // The speed shown at: the entry's, or what the BBS asked for.
            if session.term.speed > 0 {
                flags.push_str(&format!(" {}bps", session.term.speed));
            }
            let left = format!(
                " {} \u{2502} {:02}:{:02}:{:02}{} \u{2502} ",
                truncate(&e.name, 16),
                t / 3600,
                t / 60 % 60,
                t % 60,
                flags
            );
            let rest = room.saturating_sub(left.chars().count());
            match (notice, hover) {
                (Some(n), _) => format!(" {n}"),
                (None, Some(h)) if h.chars().count() > rest => format!(" {h}"),
                (None, Some(h)) => format!("{left}{h}"),
                (None, None) => {
                    let keys: &[(String, &str)] = if calls > 1 {
                        &[
                            (in_list("T"), "Next tab"),
                            (in_list("D"), "Dir"),
                            (in_list("H"), "Hangup"),
                            (in_list("Z"), "Help"),
                        ]
                    } else {
                        &[
                            (in_list("D"), "Dir"),
                            (in_list("H"), "Hangup"),
                            (in_list("U"), "Upload"),
                            (in_list("Z"), "Help"),
                            (in_list("X"), "Exit"),
                        ]
                    };
                    let lead = format!("{HOTKEY}:");
                    // All of them, or all but Upload (a Mac's Hang up, said
                    // whole, takes its room beside a long name).
                    let all = ["", "Upload"].into_iter().find_map(|without| {
                        let keys: Vec<_> = keys.iter().filter(|(_, what)| *what != without).cloned().collect();
                        let line = ui::fit_hints(&lead, &keys, " ", usize::MAX);
                        (line.chars().count() <= rest).then_some(line)
                    });
                    let line = if let Some(all) = all {
                        format!("{left}{all}")
                    } else {
                        // Narrower, Help and Hang up are the keys that
                        // matter most; the name goes first, then the time.
                        let most =
                            ui::fit_hints(&lead, &[(in_list("Z"), "Help"), (in_list("H"), "Hangup")], " ", usize::MAX);
                        let time = format!(" {:02}:{:02}:{:02}{} \u{2502} ", t / 3600, t / 60 % 60, t % 60, flags);
                        [left, time, " ".to_string()]
                            .into_iter()
                            .map(|l| format!("{l}{most}"))
                            .find(|l| l.chars().count() <= room)
                            .unwrap_or_else(|| format!(" {most}"))
                    };
                    line.trim_end_matches([' ', '\u{2502}']).to_string()
                }
            }
        }
    };
    (line, false)
}

/// A RIP, IGS or SkyPix system's graphics, to draw under its screen.
pub(super) fn bbs_graphics(session: &Session) -> Option<crate::render::Graphics<'_>> {
    if let Some(igs) = session.term.igs() {
        return Some(crate::render::Graphics {
            pixels: igs.pixels(),
            width: igs.width(),
            height: igs.height(),
            palette: igs.palette(),
        });
    }
    if let Some(sky) = session.term.skypix() {
        return Some(crate::render::Graphics {
            pixels: sky.pixels(),
            width: badterm_core::skypix::WIDTH,
            height: badterm_core::skypix::HEIGHT,
            palette: sky.palette(),
        });
    }
    let rip = session.term.rip()?;
    Some(crate::render::Graphics {
        pixels: rip.pixels(),
        width: badterm_core::rip::WIDTH,
        height: badterm_core::rip::HEIGHT,
        palette: rip.palette(),
    })
}

/// Whether blinking text and the cursor show at tick `tick`. A PC's screen
/// blinks as a VGA (and SyncTERM) does: the cursor every 133 ms, a tick, and
/// text every 266. The 8-bit machines' and the others' blink at half that.
fn blink_phases(tick: u64, encoding: Option<Encoding>) -> (bool, bool) {
    let other = matches!(
        encoding,
        Some(
            Encoding::Petscii
                | Encoding::C128
                | Encoding::Atascii
                | Encoding::Viewdata
                | Encoding::Mode7
                | Encoding::Igs
                | Encoding::Skypix
        )
    );
    let t = if other { tick / 2 } else { tick };
    ((t / 2).is_multiple_of(2), t.is_multiple_of(2))
}

/// A failure as people read it: without the system's "(os error 111)".
fn plain_error(err: &str) -> String {
    let mut s = err.to_string();
    while let Some(i) = s.find(" (os error ") {
        match s[i..].find(')') {
            Some(j) => s.replace_range(i..i + j + 1, ""),
            None => break,
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text blinks about twice a second on a PC's screen, as on a VGA and
    /// in SyncTERM (266 ms on, 266 off), and the cursor twice as fast.
    #[test]
    fn blinking_at_a_pcs_rate() {
        let toggles = |enc: Option<Encoding>, which: fn((bool, bool)) -> bool| {
            let ms = (0..60u64).filter(|&t| which(blink_phases(t, enc)) != which(blink_phases(t + 1, enc))).count();
            60 * TICK.as_millis() as usize / ms
        };
        for enc in [None, Some(Encoding::Cp437), Some(Encoding::Utf8)] {
            assert_eq!((toggles(enc, |p| p.0), toggles(enc, |p| p.1)), (266, 133));
        }
        assert_eq!((toggles(Some(Encoding::Petscii), |p| p.0), toggles(Some(Encoding::Petscii), |p| p.1)), (532, 266));
    }

    /// Windows with one, two and no kept buffers all show the picture,
    /// whatever changes and whenever the whole of it is asked for.
    #[test]
    fn every_kind_of_buffer_ends_up_with_the_picture() {
        for buffers in [1usize, 2, 3] {
            let mut bufs = vec![(vec![0u32; 50], 0u8); buffers];
            let mut picture = vec![0u32; 50];
            let mut before = Vec::new();
            for frame in 1..60u32 {
                let a = (frame * 7 % 45) as usize;
                let changed = Vec::from([a..a + 2, 48..49]);
                changed.iter().flat_map(|r| r.clone()).for_each(|y| picture[y] = frame);
                let (buf, age) = &mut bufs[frame as usize % buffers];
                let rows = rows_to_copy(*age, frame == 30, 50, &changed, &before);
                assert!(rows.windows(2).all(|p| p[0].end <= p[1].start), "{rows:?} in order, apart");
                rows.iter().flat_map(|r| r.clone()).for_each(|y| buf[y] = picture[y]);
                assert_eq!(*buf, picture, "{buffers} buffers, frame {frame}");
                for (i, (_, age)) in bufs.iter_mut().enumerate() {
                    *age = if i == frame as usize % buffers { 1 } else { *age + u8::from(*age > 0) };
                }
                before = changed;
            }
        }
    }

    #[test]
    fn plain_errors() {
        assert_eq!(
            plain_error("connecting to bbs:23: Connection refused (os error 111)"),
            "connecting to bbs:23: Connection refused"
        );
        assert_eq!(plain_error("no such host"), "no such host");
    }
}
