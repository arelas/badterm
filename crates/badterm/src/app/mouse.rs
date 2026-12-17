//! The mouse: the BBS's, when it asked for it; BadTerm's own screens; and
//! otherwise selecting and copying text, pasting, links and the wheel.

use super::*;
use crate::selection::{At, Grain, Shape, stretch, url_at};

/// Two clicks this close together, on one cell, are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// What one notch of a wheel scrolls.
const NOTCH: f64 = 3.0;

/// Counts clicks on one place: 1, 2, 3 and round again.
#[derive(Default)]
pub(super) struct Clicks {
    last: Option<(Instant, MouseButton, At, u8)>,
}

impl Clicks {
    fn count(&mut self, now: Instant, button: MouseButton, at: At) -> u8 {
        let n = match self.last {
            Some((then, b, place, n)) if b == button && place == at && now - then < DOUBLE_CLICK => n % 3 + 1,
            _ => 1,
        };
        self.last = Some((now, button, at, n));
        n
    }
}

/// How far the wheel turned, in lines: a touchpad, or a wheel without
/// notches, turns by less than one at a time, and those add up.
#[derive(Default)]
pub(super) struct Wheel(f64);

impl Wheel {
    pub(super) fn turn(&mut self, lines: f64) {
        // What was left over was of the other direction.
        if self.0 * lines < 0.0 {
            self.0 = 0.0;
        }
        self.0 += lines;
    }

    /// The whole steps of `size` lines there are now.
    fn take(&mut self, size: f64) -> isize {
        let n = (self.0 / size).trunc();
        self.0 -= n * size;
        n as isize
    }
}

/// How often a drag held past the top or bottom of the text scrolls it.
const DRAG_SCROLL: Duration = Duration::from_millis(50);

/// Text being selected. What was on screen as it began stays on screen until
/// the button is up, whatever the BBS draws meanwhile: what is copied is what
/// was marked. (Only the picture waits. The call goes on underneath.) Held
/// past the top or the bottom of the text, or with the wheel turned, it
/// scrolls through the scrollback, as in desktop terminals, and selects on.
pub(super) struct Drag {
    /// What it can select from, oldest first, in the coordinates of its
    /// selection: the scrollback as it was when it began (a line is fetched
    /// when it is first wanted; one in the scrollback does not change), then
    /// the screen as it was.
    lines: Vec<Vec<Cell>>,
    /// The scrollback's count of lines ([`Screen::scrollback_pushed`]) for
    /// `lines[0]`.
    first: u64,
    /// The line at the top of the window, and the window's rows.
    top: usize,
    window: usize,
    /// The selection, in `lines`.
    sel: Option<Selection>,
    /// When it scrolls next, while the mouse is past the top or the bottom.
    pub(super) scroll_at: Option<Instant>,
    /// What it began on: the first and last cells.
    start: (At, At),
    grain: Grain,
    shape: Shape,
    /// The BBS has the mouse, and Shift was held to keep it from it.
    kept: bool,
    moved: bool,
    /// A web address to open, if the button comes up where it went down.
    link: Option<String>,
    /// The BBS drew meanwhile.
    pub(super) stale: bool,
}

impl Drag {
    /// The rows in the window now.
    pub(super) fn rows(&self) -> Vec<&[Cell]> {
        self.lines[self.top..self.top + self.window].iter().map(Vec::as_slice).collect()
    }

    /// The lowest the top of the window goes: the screen as it began.
    fn bottom(&self) -> usize {
        self.lines.len() - self.window
    }

    /// Fetch the lines in `range` from the scrollback, the first time they
    /// are wanted. One that has left it since (a full scrollback and a BBS
    /// still sending) is blank.
    fn fetch(&mut self, sc: &Screen, range: std::ops::Range<usize>) {
        let kept = sc.scrollback_pushed() - sc.scrollback_len() as u64;
        let cols = sc.cols();
        for y in range.start..range.end.min(self.lines.len()) {
            if self.lines[y].is_empty() {
                let i = (self.first + y as u64).checked_sub(kept).map(|i| i as usize);
                self.lines[y] = match i.filter(|&i| i < sc.scrollback_len()) {
                    Some(i) => sc.scrollback_line(i).to_vec(),
                    None => vec![Cell::default(); cols],
                };
            }
        }
    }

    /// The selection as the window shows it: the part of it in the window.
    fn shown(&self) -> Option<Selection> {
        let sel = self.sel?;
        let (top, last) = (self.top, self.top + self.window - 1);
        let key = |(x, y): At| (y, x);
        let (first, end) =
            if key(sel.anchor) <= key(sel.head) { (sel.anchor, sel.head) } else { (sel.head, sel.anchor) };
        if end.1 < top || first.1 > last {
            return None;
        }
        let right = self.lines[last].len().saturating_sub(1);
        // A run goes on from the window's first cell or to its last; a
        // rectangle keeps its columns.
        let clip = |(x, y): At| match (sel.shape, y < top, y > last) {
            (Shape::Run, true, _) => (0, 0),
            (Shape::Run, _, true) => (right, last - top),
            _ => (x, y.clamp(top, last) - top),
        };
        Some(Selection { anchor: clip(first), head: clip(end), shape: sel.shape })
    }
}

impl App {
    /// The cell of the window under the mouse, the status bar's row among
    /// them: none on a border or the bezel, or with `clamp` the nearest.
    fn grid_cell(&self, clamp: bool) -> Option<At> {
        let (ox, oy, w, h) = self.view_rect;
        let (mx, my) = self.mouse;
        let (x, y) = (mx - ox as f64, my - oy as f64);
        if !clamp && (x < 0.0 || y < 0.0 || x >= w as f64 || y >= h as f64) {
            return None;
        }
        let place = |v: f64, size: usize, n: usize| (v.max(0.0) as usize * n / size.max(1)).min(n.saturating_sub(1));
        Some((place(x, w, self.renderer.cols()), place(y, h, self.renderer.rows())))
    }

    /// The cell of the BBS's screen under the mouse, if that is what is in
    /// front (with `clamp`, the nearest one).
    fn mouse_cell(&self, clamp: bool) -> Option<At> {
        if self.front() != Front::Terminal {
            return None;
        }
        let rows = self.session()?.term.screen.rows();
        let (x, y) = self.grid_cell(clamp)?;
        (clamp || y < rows).then(|| (x, y.min(rows - 1)))
    }

    /// Whether the BBS wants the mouse, and may have it now: its screen is in
    /// front and live, and Shift is not held, which keeps the mouse for
    /// selecting.
    fn bbs_has_mouse(&self) -> bool {
        self.typing() && !self.mods.shift_key() && self.session().is_some_and(|s| s.term.mouse.tracking())
    }

    /// Where the mouse is, for a report to the BBS: the cell, and the pixel on
    /// the terminal's own pixel grid.
    fn mouse_place(&self, clamp: bool) -> Option<(At, At)> {
        let cell = self.mouse_cell(clamp)?;
        let s = self.session()?;
        let (ox, oy, w, h) = self.view_rect;
        let (mx, my) = (self.mouse.0.max(0.0) as usize, self.mouse.1.max(0.0) as usize);
        let nx = mx.saturating_sub(ox) * self.renderer.native_width() / w.max(1);
        let ny = my.saturating_sub(oy) * self.renderer.native_height() / h.max(1);
        let sc = &s.term.screen;
        let (pw, ph) = sc.size_px();
        let text_h = self.renderer.native_height() * sc.rows() / self.renderer.rows().max(1);
        let px = (nx * pw / self.renderer.native_width().max(1)).min(pw - 1);
        let py = (ny * ph / text_h.max(1)).min(ph - 1);
        Some((cell, (px, py)))
    }

    /// Tell the BBS what the mouse did, if it wants to hear of this.
    fn mouse_report(&mut self, event: badterm_core::mouse::MouseEvent, (cell, pixel): (At, At)) {
        let mods =
            badterm_core::mouse::MouseMods { shift: false, alt: self.mods.alt_key(), ctrl: self.mods.control_key() };
        let Some(session) = self.tab_mut().map(|t| &mut t.session) else { return };
        if let Some(bytes) = session.term.mouse.report(event, cell, pixel, mods) {
            session.send(&bytes);
            self.mouse_reported = Some((cell, pixel));
        }
    }

    pub(super) fn on_mouse_button(&mut self, button: MouseButton, state: ElementState) {
        use badterm_core::mouse::MouseEvent;
        let code = match button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => return,
        };
        if state == ElementState::Released {
            // A RIP button or mouse area sends its command now.
            if button == MouseButton::Left && self.rip_let_go() {
                return;
            }
            // A button the BBS saw go down comes up for it too, wherever the
            // mouse is by now.
            if self.mouse_held == Some(code) {
                self.mouse_held = None;
                if let Some(at) = self.mouse_place(true) {
                    self.mouse_report(MouseEvent::Release(code), at);
                }
            } else if button == MouseButton::Left {
                self.end_drag();
            }
            return;
        }
        // Any click closes the splash screen, as any key does.
        if self.splash_until.take().is_some() || self.drag.is_some() {
            return self.request_redraw();
        }
        // A tab's chip in the status bar shows its call.
        if button == MouseButton::Left
            && let Some(t) = self.chip_under_mouse()
        {
            self.show_tab(t);
            return self.request_redraw();
        }
        if self.front() != Front::Terminal {
            return self.click_screen(button);
        }
        let Some(cell) = self.mouse_cell(false) else { return };
        // Ctrl (Cmd on a Mac) and a click open a web address, also where the
        // BBS has the mouse; a click alone a link the BBS made, as in CTerm.
        let ctrl = if OS == Os::Mac { self.mods.super_key() } else { self.mods.control_key() };
        let link = match (button, ctrl) {
            (MouseButton::Left, true) => self.url_under(cell),
            (MouseButton::Left, false) if !self.bbs_has_mouse() => self.made_link_under(cell),
            _ => None,
        };
        if self.bbs_has_mouse() {
            match link {
                Some(url) => self.open_link(&url),
                None => {
                    if let Some(at) = self.mouse_place(false) {
                        self.mouse_report(MouseEvent::Press(code), at);
                        self.mouse_held = Some(code);
                    }
                }
            }
            return;
        }
        match button {
            MouseButton::Middle => self.paste(Which::Selected),
            MouseButton::Right if self.settings.right_click == RightClick::Paste => self.paste(Which::Clipboard),
            MouseButton::Right => {}
            // A RIPscrip button or mouse region sends its command.
            _ if self.scroll() == 0 && link.is_none() && (self.rip_click() || self.igs_click()) => {}
            _ => self.begin_drag(cell, link),
        }
        self.request_redraw();
    }

    /// The mouse went down on the text, to select some.
    fn begin_drag(&mut self, cell: At, link: Option<String>) {
        let Some(tab) = self.tab() else { return };
        let kept = tab.scroll == 0 && tab.session.state == State::Connected && tab.session.term.mouse.tracking();
        let sc = &tab.session.term.screen;
        let (sb, window) = (sc.scrollback_len(), sc.rows());
        let top = sb - tab.scroll.min(sb);
        // The window and the screen as they are now; the rest of the
        // scrollback when it is wanted.
        let mut lines = vec![Vec::new(); sb + window];
        for y in (top..top + window).chain(sb..sb + window) {
            if lines[y].is_empty() {
                lines[y] = if y < sb { sc.scrollback_line(y) } else { sc.row(y - sb) }.to_vec();
            }
        }
        let first = sc.scrollback_pushed() - sb as u64;
        let grain = Grain::of_clicks(self.clicks.count(Instant::now(), MouseButton::Left, cell));
        // Alt takes a rectangle, as in SyncTERM; so does Ctrl, as many
        // desktops move a window by Alt and the mouse.
        let shape = match self.mods.alt_key() || self.mods.control_key() {
            true => Shape::Rect,
            false => Shape::Run,
        };
        let rows: Vec<&[Cell]> = lines[top..top + window].iter().map(Vec::as_slice).collect();
        let ((x0, y0), (x1, y1)) = grain.around(&rows, cell);
        let start = ((x0, y0 + top), (x1, y1 + top));
        let sel = (grain != Grain::Character).then(|| stretch(start, start, Shape::Run));
        let d = Drag {
            lines,
            first,
            top,
            window,
            sel,
            scroll_at: None,
            start,
            grain,
            shape,
            kept,
            moved: false,
            link,
            stale: false,
        };
        self.selection = d.shown();
        self.drag = Some(d);
    }

    /// The button came up: copy what is selected, or open the address it went
    /// down on.
    fn end_drag(&mut self) {
        let Some(mut d) = self.drag.take() else { return };
        self.request_redraw();
        if let Some(url) = d.link.take().filter(|_| !d.moved) {
            return self.open_link(&url);
        }
        if let Some(sel) = d.sel {
            // Its lines, and the one after (an address may run on).
            let (y0, y1) = (sel.anchor.1.min(sel.head.1), sel.anchor.1.max(sel.head.1));
            let end = (y1 + 2).min(d.lines.len());
            if let Some(tab) = self.tab() {
                d.fetch(&tab.session.term.screen, y0..end);
            }
            let rows = d.lines[y0..end].to_vec();
            let sel =
                Selection { anchor: (sel.anchor.0, sel.anchor.1 - y0), head: (sel.head.0, sel.head.1 - y0), ..sel };
            let (shift, ctrl) = (self.mods.shift_key(), self.mods.control_key());
            // Shift copies with colors, as ANSI; where it is what keeps the
            // mouse from the BBS, with Ctrl.
            self.copy(sel, &rows, if d.kept { shift && ctrl } else { shift });
            // The copy key copies all of it again, not only what shows.
            self.selected = d.shown().map(|shown| (shown, sel, rows));
        }
        // It was over what is gone now.
        if d.stale {
            self.selection = None;
        }
    }

    /// What is past the top (negative) or the bottom of the text the mouse
    /// is, in rows: 0 on it.
    fn past_text_edge(&self) -> isize {
        let (_, oy, _, h) = self.view_rect;
        let row = h as f64 / self.renderer.rows().max(1) as f64;
        let text = self.session().map_or(self.renderer.rows(), |s| s.term.screen.rows()) as f64 * row;
        let y = self.mouse.1 - oy as f64;
        let rows = if y < 0.0 {
            -(-y / row).ceil()
        } else if y >= text {
            ((y - text) / row).floor() + 1.0
        } else {
            0.0
        };
        rows.clamp(-(ROWS as f64), ROWS as f64) as isize
    }

    /// The selection goes on to the cell of the window `cell`.
    fn drag_select(&mut self, cell: At) {
        let Some(d) = &mut self.drag else { return };
        let ((x0, y0), (x1, y1)) = d.grain.around(&d.rows(), cell);
        let sel = stretch(d.start, ((x0, y0 + d.top), (x1, y1 + d.top)), d.shape);
        // (Within the cell it began on, it is a click yet.)
        if !d.moved && (cell.0, cell.1 + d.top) == d.start.0 && d.grain == Grain::Character {
            return;
        }
        if d.sel != Some(sel) {
            d.sel = Some(sel);
            d.moved = true;
            self.selection = d.shown();
            self.request_redraw();
        }
    }

    /// The window of a drag scrolls by `lines` (up is positive), through
    /// the scrollback and down to the screen as it was, and the selection
    /// goes on to the mouse. The view stays there when the button is up.
    fn drag_scroll(&mut self, lines: isize) {
        let t = self.active;
        let (Some(d), Some(tab)) = (&mut self.drag, self.tabs.get_mut(t)) else { return };
        let top = d.top.saturating_add_signed(-lines).min(d.bottom());
        if top == d.top {
            return;
        }
        d.top = top;
        let sc = &tab.session.term.screen;
        d.fetch(sc, top..top + d.window);
        // At the bottom, the live screen once the button is up.
        let pushed = sc.scrollback_pushed();
        tab.scroll = match top == d.bottom() {
            true => 0,
            false => usize::try_from(pushed.saturating_sub(d.first + top as u64)).unwrap_or(0).min(sc.scrollback_len()),
        };
        tab.scrolled_in = pushed;
        self.selection = d.shown();
        if let Some(cell) = self.mouse_cell(true) {
            self.drag_select(cell);
        }
        self.request_redraw();
    }

    /// A drag held past the top or the bottom of the text scrolls on, a
    /// line a step for each row it is past, as in desktop terminals.
    pub(super) fn drag_autoscroll(&mut self) {
        let past = self.past_text_edge();
        let Some(d) = &mut self.drag else { return };
        if past == 0 {
            d.scroll_at = None;
            return;
        }
        d.scroll_at = Some(Instant::now() + DRAG_SCROLL);
        self.drag_scroll(-past);
    }

    /// The web address under the mouse, if there is one: a link the BBS
    /// made, or an address in the text.
    fn url_under(&self, cell: At) -> Option<String> {
        if let Some(url) = self.made_link_under(cell) {
            return Some(url);
        }
        let tab = self.tab()?;
        url_at(&terminal_rows(&tab.session, tab.scroll), cell).map(|(url, ..)| url)
    }

    /// The address of a link the BBS made (OSC 8) at a cell, if it is one.
    fn made_link_under(&self, (x, y): At) -> Option<String> {
        let tab = self.tab()?;
        let id = terminal_rows(&tab.session, tab.scroll).get(y)?.get(x)?.link;
        tab.session.term.screen.link(id).filter(|u| crate::selection::can_open(u)).map(str::to_string)
    }

    fn open_link(&mut self, url: &str) {
        let msg = match (self.open_url)(url) {
            Ok(()) => format!("Opening {url}"),
            // It can be pasted somewhere, at least.
            Err(e) => match self.clip.set(url, true) {
                Ok(()) => format!("Copied the address ({e})"),
                Err(_) => format!("Could not open {url}: {e}"),
            },
        };
        self.notify(msg);
        self.request_redraw();
    }

    /// A click on one of BadTerm's own screens.
    fn click_screen(&mut self, button: MouseButton) {
        let front = self.front();
        if button == MouseButton::Middle {
            return self.paste(Which::Selected);
        }
        // The right button goes back, as in SyncTERM; but it never stops a
        // file on its way, as Esc there does.
        if button == MouseButton::Right {
            if front != Front::Transfer {
                self.front_key(Key::Escape, Mods::default());
            }
            return;
        }
        let Some((x, y)) = self.grid_cell(false) else { return };
        let twice = self.clicks.count(Instant::now(), button, (x, y)) == 2;
        if let Some(spot) = self.spots.iter().find(|s| s.has((x, y))) {
            return self.front_key(spot.key, Mods::default());
        }
        let (cols, rows) = self.session().map_or((COLS, ROWS), |s| (s.term.screen.cols(), s.term.screen.rows()));
        let hit = match front {
            Front::Help => Hit::Key(Key::Escape),
            Front::Settings => {
                let colors = self.settings.colors;
                let hit = self.settings_ui.click(x, y, &mut self.settings);
                if self.settings.colors != colors {
                    self.apply_settings();
                }
                hit
            }
            Front::Dialer => self.dialer.click(x, y, &self.directory),
            Front::Picker => self.art_picker.as_mut().map_or(Hit::Nothing, |p| p.click(y)),
            Front::Idle => {
                if let Some(key) = idle_key(x, y) {
                    self.hotkey_usually(key);
                }
                Hit::Nothing
            }
            _ => match self.tab_mut() {
                Some(Tab { save_prompt: Some(p), .. }) if front == Front::Save => p.picker.click(y),
                Some(Tab { upload_prompt: Some(p), .. }) if front == Front::Upload => p.picker.click(y),
                Some(Tab { download_prompt: Some(p), .. }) if front == Front::Download => p.click(y, cols, rows),
                _ => Hit::Nothing,
            },
        };
        match hit {
            Hit::Key(key) => self.front_key(key, Mods::default()),
            Hit::Row if twice => self.front_key(Key::Enter, Mods::default()),
            Hit::Row | Hit::Focus | Hit::Nothing => self.request_redraw(),
        }
    }

    /// The tab whose chip in the status bar is under the mouse, if the
    /// chips are showing (more than one call, the terminal on screen).
    fn chip_under_mouse(&self) -> Option<usize> {
        let front = self.front();
        let covered =
            matches!(front, Front::Exit | Front::Help | Front::Settings | Front::Picker | Front::Art | Front::Dialer);
        if self.tabs.len() < 2 || covered || self.tab()?.session.entry.hide_status {
            return None;
        }
        let (x, y) = self.grid_cell(false)?;
        let t = x / tabs::CHIP_W;
        (y + 1 == self.renderer.rows() && t < self.tabs.len()).then_some(t)
    }

    /// Where the mouse is on the RIP graphics of the call on screen, if it
    /// is on them.
    fn rip_point(&self) -> Option<(usize, usize)> {
        self.mouse_cell(false)?;
        let session = self.session()?;
        session.term.rip()?;
        let (ox, oy, w, h) = self.view_rect;
        let (mx, my) = (self.mouse.0.max(0.0) as usize, self.mouse.1.max(0.0) as usize);
        let x = mx.saturating_sub(ox) * self.renderer.native_width() / w.max(1);
        let y = my.saturating_sub(oy) * self.renderer.native_height() / h.max(1);
        let rows = session.term.screen.rows();
        self.renderer.graphics_point(x, y, rows, badterm_core::rip::WIDTH, badterm_core::rip::HEIGHT)
    }

    /// The left button went down on a RIP button or mouse area, if there is
    /// one under the mouse: it shows pressed, and sends its command when
    /// the button comes up on it (see [`App::rip_let_go`]).
    fn rip_click(&mut self) -> bool {
        let Some((gx, gy)) = self.rip_point() else { return false };
        let t = self.active;
        let Some(session) = self.tabs.get_mut(t).map(|t| &mut t.session).filter(|s| s.state == State::Connected) else {
            return false;
        };
        if !session.rip_down(gx, gy) {
            return false;
        }
        self.rip_held = Some(self.tabs[t].id);
        true
    }

    /// The left button came up after going down on a RIP button or mouse
    /// area: it is drawn back, and sends its command if the mouse is still
    /// on it. False if none was held.
    fn rip_let_go(&mut self) -> bool {
        let Some(id) = self.rip_held.take() else { return false };
        let Some(t) = self.tab_of(id) else { return true };
        let at = if t == self.active { self.rip_point() } else { None };
        self.tabs[t].session.rip_up(at);
        // A question it raised shows now.
        self.session_events(t);
        self.request_redraw();
        true
    }

    /// Click an IGS mouse zone, when the BBS is waiting for one.
    fn igs_click(&mut self) -> bool {
        if self.mouse_cell(false).is_none() {
            return false;
        }
        let (ox, oy, w, h) = self.view_rect;
        let (mx, my) = (self.mouse.0.max(0.0) as usize, self.mouse.1.max(0.0) as usize);
        let x = mx.saturating_sub(ox) * self.renderer.native_width() / w.max(1);
        let y = my.saturating_sub(oy) * self.renderer.native_height() / h.max(1);
        let t = self.active;
        let Some(session) = self.tabs.get_mut(t).map(|t| &mut t.session).filter(|s| s.state == State::Connected) else {
            return false;
        };
        let rows = session.term.screen.rows();
        // SkyPix reports every click.
        if let Some(sky) = session.term.skypix() {
            let (sw, sh) = (badterm_core::skypix::WIDTH, badterm_core::skypix::HEIGHT);
            let Some((gx, gy)) = self.renderer.graphics_point(x, y, rows, sw, sh) else { return false };
            let text = sky.click(gx as i32, gy as i32);
            session.send(&text);
            return true;
        }
        let Some(igs) = session.term.igs_mut() else { return false };
        let (iw, ih) = (igs.width(), igs.height());
        let Some((gx, gy)) = self.renderer.graphics_point(x, y, rows, iw, ih) else { return false };
        let Some(text) = igs.click(gx as i32, gy as i32) else { return false };
        session.send(&text);
        true
    }

    pub(super) fn on_mouse_move(&mut self, x: f64, y: f64) {
        self.mouse = (x, y);
        // Where it is on RIP's graphics, for the BBS's `$X$` and `$Y$`.
        if let Some((gx, gy)) = self.rip_point()
            && let Some(tab) = self.tab_mut()
        {
            tab.session.term.rip_pointer(gx, gy);
        }
        if let Some(d) = &self.drag {
            let Some(cell) = self.mouse_cell(true) else { return };
            // Past the top or the bottom of the text, it scrolls: at once,
            // and on while it is held there.
            let past = self.past_text_edge() != 0;
            let begins = past && d.scroll_at.is_none();
            if !past && let Some(d) = &mut self.drag {
                d.scroll_at = None;
            }
            if begins {
                self.drag_autoscroll();
            } else {
                self.drag_select(cell);
            }
            return;
        }
        // Where a link the BBS made goes, in the status bar while the mouse
        // is on it.
        let link = self.mouse_cell(false).and_then(|c| self.made_link_under(c));
        let hover = link.map(|url| {
            let key = if OS == Os::Mac { "Cmd-click" } else { "Ctrl-click" };
            format!("{url} \u{2502} {} opens it", if self.bbs_has_mouse() { key } else { "A click" })
        });
        if hover != self.hover {
            self.hover = hover;
            self.request_redraw();
        }
        // Movement, for a BBS that wants it, when it's into another cell
        // (or pixel, if it asked for pixels); with a button held, over the
        // edge too.
        let held = self.mouse_held;
        if (self.bbs_has_mouse() || held.is_some())
            && let Some((cell, pixel)) = self.mouse_place(held.is_some())
        {
            let pixels = self.session().is_some_and(|s| s.term.mouse.pixels());
            if self.mouse_reported.is_none_or(|(c, p)| if pixels { p != pixel } else { c != cell }) {
                self.mouse_report(badterm_core::mouse::MouseEvent::Move(held), (cell, pixel));
            }
        }
    }

    /// Copy what is selected of `rows`, as text or with its colors as ANSI.
    fn copy(&mut self, sel: Selection, rows: &[Vec<Cell>], as_ansi: bool) {
        let Some(session) = self.session() else { return };
        let rows: Vec<&[Cell]> = rows.iter().map(Vec::as_slice).collect();
        let lines = sel.lines(&rows);
        let text = if as_ansi {
            let opts =
                AnsiOptions { ice: session.term.screen.ice_colors, unicode: true, codepage: session.term.codepage() };
            String::from_utf8_lossy(&export::ansi(&lines, opts)).into_owned()
        } else if let Some(url) = sel.url(&rows) {
            // An address that runs over the end of a row, whole.
            url
        } else {
            export::text_in(&lines, session.term.text_codepage()).trim_end_matches('\n').to_string()
        };
        if text.trim().is_empty() {
            return;
        }
        let msg = match self.clip.set(&text, true) {
            Ok(()) if as_ansi => "Copied as ANSI".to_string(),
            Ok(()) => "Copied".to_string(),
            Err(e) => format!("Copy failed: {e}"),
        };
        self.notify(msg);
    }

    /// The copy key: what is selected, which letting go of the mouse copied
    /// already.
    pub(super) fn copy_again(&mut self) {
        // A drag's, longer than the window, whole.
        if let Some((shown, whole, rows)) = self.selected.take().filter(|s| Some(s.0) == self.selection) {
            self.copy(whole, &rows, false);
            self.selected = Some((shown, whole, rows));
            return;
        }
        let Some((sel, tab)) = self.selection.zip(self.tab()) else {
            return self.notify("Nothing is selected: drag over the text to copy");
        };
        let rows: Vec<Vec<Cell>> = terminal_rows(&tab.session, tab.scroll).into_iter().map(<[Cell]>::to_vec).collect();
        self.copy(sel, &rows, false);
    }

    /// The wheel turned, by lines (up is positive) or by pixels.
    pub(super) fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let cell = self.view_rect.3 as f64 / self.renderer.rows().max(1) as f64;
        self.wheel.turn(match delta {
            MouseScrollDelta::LineDelta(_, y) => y as f64 * NOTCH,
            MouseScrollDelta::PixelDelta(p) => p.y / cell.max(1.0),
        });
        // For a BBS that wants the mouse, a report for each notch.
        if self.bbs_has_mouse() {
            let notches = self.wheel.take(NOTCH);
            if let Some(at) = self.mouse_place(false) {
                for _ in 0..notches.abs() {
                    self.mouse_report(badterm_core::mouse::MouseEvent::Wheel(notches > 0), at);
                }
            }
            return;
        }
        let lines = self.wheel.take(1.0);
        if lines == 0 {
            return;
        }
        // During a drag, its window scrolls and it selects on.
        if self.drag.is_some() {
            return self.drag_scroll(lines);
        }
        match self.front() {
            Front::Art => {
                if let Some(v) = self.art.as_mut() {
                    v.scroll(lines);
                }
            }
            Front::Settings => self.settings_ui.scroll(lines),
            Front::Dialer => self.dialer.scroll(lines, &self.directory),
            Front::Picker => {
                if let Some(p) = self.art_picker.as_mut() {
                    p.scroll(lines);
                }
            }
            front => match self.tab_mut() {
                Some(Tab { save_prompt: Some(p), .. }) if front == Front::Save => p.picker.scroll(lines),
                Some(Tab { upload_prompt: Some(p), .. }) if front == Front::Upload => p.picker.scroll(lines),
                Some(tab) if front == Front::Terminal => {
                    let max = tab.session.term.screen.scrollback_len();
                    tab.scroll = tab.scroll.saturating_add_signed(lines).min(max);
                    self.selection = None;
                }
                _ => {}
            },
        }
        self.request_redraw();
    }
}
