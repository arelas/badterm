//! What BadTerm's own screens are made of: the logo's materials. The
//! letters' metal, worked from light green through cyan to deep blue, frames
//! every window, lit from the top left; the gold ki burns off the corners of
//! the one that has the keys, and behind it the rest goes dark. The dialing
//! directory has the wordmark itself over it, burning (`assets/logo/header.bin`,
//! baked by `site-next/tools/header.py`).
//!
//! Everything here is cells: shades and half blocks in the scheme's own
//! colors (see [`Inks`]), so a scheme changes the metal and the fire with the
//! rest. It is worked out from where a cell is and the time, so a window of
//! any size has it and nothing is kept.

use std::cell::Cell as Held;
use std::f32::consts::TAU;

use badterm_core::screen::{Cell, Color, Look, Screen, flags};

use super::theme;

const LIGHT: u8 = 0xB0;
const MEDIUM: u8 = 0xB1;
const DARK: u8 = 0xB2;
const FULL: u8 = 0xDB;
const LOWER: u8 = 0xDC;
const UPPER: u8 = 0xDF;

/// How the interface is drawn, as set in the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Art {
    /// The fire burns.
    #[default]
    Alive,
    /// The same, standing still.
    Still,
    /// No header and no fire, for more rows of the directory.
    Plain,
}

impl Art {
    pub const ALL: [Art; 3] = [Art::Alive, Art::Still, Art::Plain];

    pub fn name(self) -> &'static str {
        match self {
            Art::Alive => "Alive",
            Art::Still => "Still",
            Art::Plain => "Plain",
        }
    }
}

/// The fire's loop, and how many pictures of it there are a second.
const LOOP: f32 = 4.0;
pub const FPS: u32 = 12;

thread_local! {
    static ART: Held<Art> = const { Held::new(Art::Alive) };
    /// Where in the fire's loop the screen is: 0 to 1.
    static PHASE: Held<f32> = const { Held::new(0.0) };
}

pub fn art() -> Art {
    ART.with(Held::get)
}

pub fn set_art(a: Art) {
    ART.with(|c| c.set(a));
}

/// What time it is, in seconds from any moment, for what is drawn next.
pub fn set_time(seconds: f64) {
    let pictures = (seconds * FPS as f64).floor() / FPS as f64;
    let phase = if art() == Art::Alive { (pictures / LOOP as f64).fract() as f32 } else { 0.0 };
    PHASE.with(|c| c.set(phase));
}

fn phase() -> f32 {
    PHASE.with(Held::get)
}

/// The scheme's colors, as materials. The default scheme is the logo's own.
#[derive(Clone, Copy)]
struct Inks {
    /// The metal, from its light to its shadow.
    metal: [Color; 4],
    /// The fire: white-hot, gold, and its rim.
    hot: Color,
    fire: Color,
    rim: Color,
    /// The grey ghost of a shadow.
    ghost: Color,
}

impl Inks {
    fn now() -> Inks {
        let t = theme::current();
        let ui = Color::Ui;
        // A color's darker half, if it has one.
        let darker = |c: u8| if c >= 9 { c & 7 } else { c };
        let mid = if t.title_bar.bg & 15 == 0 { t.title_bar.fg } else { t.title_bar.bg };
        let low = t.border.fg;
        // The shadow is the chosen row's ground, unless that is a light one.
        let deep = match t.selected.bg & 15 {
            0 => darker(low),
            light @ 7.. if light != 8 => 8,
            dark => dark,
        };
        let fire = t.keys.fg;
        let rim = if fire == 15 { 7 } else { darker(fire) };
        let theme::Metal([g, c, b, n, fire, rim]) =
            t.metal.unwrap_or(theme::Metal([t.headings.fg, mid, low, deep, fire, rim]));
        Inks { metal: [ui(g), ui(c), ui(b), ui(n)], hot: ui(15), fire: ui(fire), rim: ui(rim), ghost: ui(8) }
    }

    /// The header's art is in the VGA colors of the logo's; these are the
    /// same parts in the scheme's.
    fn of_logo(&self, vga: u8) -> Color {
        match vga {
            10 => self.metal[0],
            3 | 11 => self.metal[1],
            9 => self.metal[2],
            1 => self.metal[3],
            15 => self.hot,
            14 => self.fire,
            6 => self.rim,
            0 => Color::Ui(0),
            _ => self.ghost,
        }
    }

    /// The metal at `v`: 0 in the light, 1 in the shadow.
    fn metal(&self, v: f32) -> (u8, Color, Color) {
        let [g, c, b, n] = self.metal;
        let ramp = [
            (DARK, g, c),
            (MEDIUM, g, c),
            (LIGHT, g, c),
            (FULL, c, c),
            (FULL, c, c),
            (LIGHT, b, c),
            (MEDIUM, b, c),
            (DARK, b, c),
            (FULL, b, b),
            (FULL, b, b),
            (DARK, b, n),
            (MEDIUM, b, n),
        ];
        ramp[((v * ramp.len() as f32).max(0.0) as usize).min(ramp.len() - 1)]
    }

    /// The one color the metal is nearest to at `v`.
    fn solid(&self, v: f32) -> Color {
        self.metal[if v < 0.12 { 0 } else { [0.5, 0.85].iter().filter(|e| v >= **e).count() + 1 }]
    }
}

/// A number from 0 to 1 that is always the same for the same place.
fn hash(a: i32, b: i32) -> f32 {
    let mut v = (a as u32).wrapping_mul(0x9E37_79B1) ^ (b as u32).wrapping_add(0x7F4A_7C15).wrapping_mul(0x85EB_CA6B);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2C1B_3C6D);
    v ^= v >> 12;
    v = v.wrapping_mul(0x297A_2D39);
    (v ^ v >> 15) as f32 / u32::MAX as f32
}

/// [`hash`], smooth, with bumps about `size` apart.
fn noise(x: f32, size: f32, seed: i32) -> f32 {
    let i = (x / size).floor();
    let f = x / size - i;
    let f = f * f * (3.0 - 2.0 * f);
    hash(i as i32, seed) * (1.0 - f) + hash(i as i32 + 1, seed) * f
}

fn put(s: &mut Screen, x: usize, y: usize, (ch, fg, bg): (u8, Color, Color)) {
    if let Some(c) = s.cell_mut(x, y) {
        *c = Cell::new(ch, fg, bg);
    }
}

/// Color one half of a cell: `qy` counts half rows. The other half keeps its
/// color, if it was one; text gives way to black.
fn half(s: &mut Screen, x: usize, qy: usize, color: Color) {
    let black = Color::Ui(0);
    let Some(c) = s.cell_mut(x, qy / 2) else { return };
    let (mut top, mut low) = match c.ch {
        FULL => (c.fg, c.fg),
        UPPER => (c.fg, c.bg),
        LOWER => (c.bg, c.fg),
        _ => (black, black),
    };
    if qy.is_multiple_of(2) {
        top = color
    } else {
        low = color
    }
    *c = if top == low {
        Cell::new(if top == black { b' ' } else { FULL }, top, black)
    } else if top == black {
        Cell::new(LOWER, low, black)
    } else {
        Cell::new(UPPER, top, low)
    };
}

/// A window's edge in metal, `w` x `h` with its corner at (x, y). The light
/// falls from the top left, so it darkens down and across; its texture runs
/// along each bar in streaks of no one length.
pub fn edge(s: &mut Screen, x: usize, y: usize, w: usize, h: usize, seed: i32) {
    let inks = Inks::now();
    let black = Color::Ui(0);
    let light = |xx: usize, yy: usize, along: usize| {
        let across = (xx - x) as f32 / (w.max(2) - 1) as f32;
        let down = (yy - y) as f32 / (h.max(2) - 1) as f32;
        0.03 + 0.60 * down + 0.24 * across + 0.20 * (noise(along as f32, 1.7, seed) - 0.5)
    };
    let cell = |v: f32| {
        let (ch, fg, bg) = inks.metal(v);
        (ch, fg, if ch == FULL { black } else { bg })
    };
    for xx in x..x + w {
        let v = light(xx, y, xx);
        let (lip, body) = (inks.solid((v - 0.30).max(0.0)), inks.solid(v));
        // Here and there the top has a lip that catches the light.
        let lit = noise(xx as f32, 3.1, seed + 5) > 0.42 && lip != body;
        put(s, xx, y, if lit { (UPPER, lip, body) } else { cell(v) });
        put(s, xx, y + h - 1, cell(light(xx, y + h - 1, xx + 400)));
    }
    for yy in y + 1..y + h - 1 {
        put(s, x, yy, cell(light(x, yy, yy * 2 + 90)));
        put(s, x + w - 1, yy, cell((light(x + w - 1, yy, yy * 2 + 170) + 0.06).min(0.99)));
    }
}

/// The ki round a window: white against the metal, gold, a rim; tongues off
/// its top, highest at the corners and gone in the middle, and a glow down
/// its sides that ends half way. Each tongue has whole beats in the loop.
fn ki(s: &mut Screen, x: usize, y: usize, w: usize, h: usize, seed: i32) {
    /// Where a tongue stands, its height, half its width, its beats and
    /// where in them it starts.
    type Tongue = (f32, f32, f32, f32, f32);
    let (inks, t) = (Inks::now(), phase());
    let mut tongues: Vec<Tongue> = Vec::new();
    let mut at = x as f32 - 1.5;
    for k in 0.. {
        if at >= (x + w) as f32 + 2.0 {
            break;
        }
        let r = |n: i32, lo: f32, hi: f32| lo + (hi - lo) * hash(k * 7 + n, seed);
        let tall = k % 2 == 0;
        let (height, half) = if tall { (r(0, 4.6, 6.4), r(1, 2.2, 3.0)) } else { (r(0, 2.2, 3.4), r(1, 1.5, 2.1)) };
        tongues.push((at, height, half, [1.0, 2.0, 2.0, 3.0][(r(2, 0.0, 3.99)) as usize], r(3, 0.0, 1.0)));
        at += r(4, 3.6, 5.4);
    }
    let (left, right, top) = (x as f32, (x + w - 1) as f32, (y * 2) as f32);
    let tall = (h * 2 - 1) as f32;
    let heat = |xx: usize, qy: usize| -> Option<f32> {
        let (fx, fy) = (xx as f32, qy as f32);
        let (dx, dy) = ((left - fx).max(fx - right).max(0.0), (top - fy).max(0.0));
        if dx == 0.0 && dy == 0.0 {
            return None;
        }
        let away = (dx * dx + dy * dy).sqrt();
        let corner = ((fx - (left + right) / 2.0).abs() / (w as f32 / 2.0)).min(1.0).powi(3);
        let reach = if dy > 0.0 {
            let mut tongue = 0f32;
            for &(at, height, half, beats, start) in &tongues {
                let a = TAU * (beats * t + start);
                let e = 1.0 - (fx + 0.5 - at - 0.7 * (a + dy * 0.5).sin() * (dy / 5.0).min(1.0)).abs() / half;
                if e > 0.0 {
                    tongue = tongue.max(height * (0.80 + 0.20 * a.sin()) * e.powf(1.3));
                }
            }
            let up = (dy / away).powi(2);
            (1.2 + tongue) * corner * up + 1.9 * (1.0 - up) * corner
        } else {
            let down = (fy - top) / tall;
            let lick = 0.85 + 0.3 * noise(fy, 2.3, seed + i32::from(fx > right)) + 0.12 * (TAU * (t + fy * 0.11)).sin();
            2.4 * (1.0 - down / 0.55).max(0.0) * lick
        };
        let v = (away - 0.5) / (reach + 0.5);
        (reach > 0.5 && v < 1.0).then_some(v)
    };
    for yy in y.saturating_sub(5)..(y + h).min(s.rows()) {
        for xx in x.saturating_sub(6)..(x + w + 6).min(s.cols()) {
            match (heat(xx, yy * 2), heat(xx, yy * 2 + 1)) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    let (v, streak) = ((a + b) / 2.0, (hash(xx as i32, seed) * 4.0) as u8);
                    let cell = match v {
                        v if v < 0.14 => (FULL, inks.hot, Color::Ui(0)),
                        v if v < 0.30 => (if streak % 2 == 1 { DARK } else { MEDIUM }, inks.hot, inks.fire),
                        v if v < 0.42 && streak == 0 => (MEDIUM, inks.hot, inks.fire),
                        v if v < 0.66 => (FULL, inks.fire, Color::Ui(0)),
                        v if v < 0.88 => (DARK, inks.fire, inks.rim),
                        _ => (MEDIUM, inks.fire, inks.rim),
                    };
                    put(s, xx, yy, cell);
                }
                (a, b) => {
                    let v = a.or(b).unwrap_or(1.0);
                    let color = if v < 0.2 {
                        inks.hot
                    } else if v < 0.86 {
                        inks.fire
                    } else {
                        inks.rim
                    };
                    put(s, xx, yy, (b' ', inks.ghost, Color::Ui(0)));
                    half(s, xx, yy * 2 + usize::from(a.is_none()), color);
                }
            }
        }
    }
}

/// A window, with what it is over still showing round it: its fire, its
/// shadow, its metal and a bare inside.
pub fn window(s: &mut Screen, x: usize, y: usize, w: usize, h: usize, title: &str, inside: Cell) {
    let inks = Inks::now();
    // The same window has the same metal each time it is opened.
    let seed = title.bytes().fold(w as i32 * 31 + h as i32, |a, b| a.wrapping_mul(33) ^ b as i32) & 0xFFFF;
    let black = Cell::new(b' ', inks.ghost, Color::Ui(0));
    // A cell of black all round, so nothing behind it touches the metal.
    let (bx, by) = (x.saturating_sub(1), y.saturating_sub(1));
    s.fill_rect(bx, by, (x + w + 1).min(s.cols()) - bx, (y + h + 1).min(s.rows()) - by, black);
    if art() != Art::Plain {
        ki(s, x, y, w, h, seed);
    }
    // The ghost: grey, a cell right and half a row down, below the fire.
    for yy in y + (h * 5).div_ceil(8)..y + h {
        put(s, x + w, yy, (FULL, inks.ghost, Color::Ui(0)));
    }
    for xx in x + 1..=x + w {
        put(s, xx, y + h, (UPPER, inks.ghost, Color::Ui(0)));
    }
    s.fill_rect(x, y, w, h, inside);
    edge(s, x, y, w, h, seed);
    // Where the pen left the metal: drips under its foot.
    if art() != Art::Plain && w > 16 {
        for (at, long) in [(1, 3), (w * 21 / 100, 1), (w * 64 / 100, 2), (w - 3, 2)] {
            for k in 0..long {
                half(s, x + at, (y + h) * 2 + k, inks.metal[if k + 1 < long || long == 1 { 2 } else { 3 }]);
            }
        }
    }
    if !title.is_empty() {
        let words = format!(" {title} ");
        let n = words.chars().count();
        let tx = x + w.saturating_sub(n) / 2;
        let t = theme::current();
        let color = readable(inside.bg, &[t.window_title.fg(), t.keys.fg(), t.window_text.fg()]);
        super::label(s, tx, y, &words, color, inside.bg);
        // The bar ends in half a cell of metal either side of it.
        put(s, tx - 1, y, (0xDD, inks.solid(0.2), inside.bg));
        put(s, tx + n, y, (0xDE, inks.solid(0.3), inside.bg));
    }
}

/// Columns, rows, pictures and pictures a second of [`HEADER`].
const HEADER: &[u8] = include_bytes!("../../assets/logo/header.bin");
pub const HEADER_ROWS: usize = HEADER[5] as usize;

/// The wordmark over the top of the screen, burning.
pub fn header(s: &mut Screen) {
    let (cols, rows, pictures) = (HEADER[4] as usize, HEADER_ROWS, HEADER[6] as usize);
    let inks = Inks::now();
    let size = cols * rows * 2;
    let k = ((phase() * pictures as f32) as usize).min(pictures - 1);
    for (i, c) in HEADER[8 + k * size..][..size].chunks(2).enumerate() {
        let cell = (c[0], inks.of_logo(c[1] & 15), inks.of_logo(c[1] >> 4));
        put(s, i % cols, i / cols, cell);
    }
}

/// Words on the header, at the right end of row `y`, where it is dark. The
/// `loud` ones are white-hot, the rest the metal or, `quiet`, grey.
pub fn on_header(s: &mut Screen, y: usize, words: &str, loud: bool, quiet: bool) {
    let inks = Inks::now();
    let x = s.cols() - 1 - words.chars().count();
    let ink = if loud {
        inks.hot
    } else if quiet {
        Color::Ui(7)
    } else {
        inks.metal[1]
    };
    super::label(s, x, y, words, ink, Color::Ui(0));
}

/// A cold fire off the floor of an empty list: the metal's shadow, only a
/// breath of it, in the `rows` rows over `floor`.
pub fn embers(s: &mut Screen, x: usize, w: usize, floor: usize, rows: usize, bg: Color) {
    if art() == Art::Plain {
        return;
    }
    let (inks, t) = (Inks::now(), phase());
    for xx in x..x + w {
        let side = ((xx - x) as f32 / w as f32 * 2.0 - 1.0).abs();
        let breath = 0.85 + 0.15 * (TAU * (t + hash(xx as i32 / 3, 4))).sin();
        let height = (0.8 + rows as f32 * 1.4 * side.powf(1.6)) * (0.35 + noise(xx as f32, 2.2, 4)) * breath;
        for k in 0..rows {
            let v = (k as f32 + 0.5) / height.max(0.1);
            if v < 1.0 {
                put(s, xx, floor - k, (if v < 0.35 { MEDIUM } else { LIGHT }, inks.metal[3], bg));
            }
        }
    }
}

/// How far something is: metal, with the fire at the front of it pushing.
pub fn progress(s: &mut Screen, x: usize, y: usize, w: usize, done: f64, bg: Color) {
    let inks = Inks::now();
    let n = (done.clamp(0.0, 1.0) * w as f64).round() as usize;
    for i in 0..w {
        let cell = match n.saturating_sub(i) {
            0 => (LIGHT, inks.ghost, bg),
            1 => (FULL, inks.hot, bg),
            2 => (DARK, inks.hot, inks.fire),
            3 => (MEDIUM, inks.hot, inks.fire),
            4 | 5 => (FULL, inks.fire, bg),
            6 => (DARK, inks.fire, inks.rim),
            7 => (MEDIUM, inks.fire, inks.rim),
            _ => inks.metal((0.84 * (1.0 - i as f32 / n as f32) + 0.10 * (noise(i as f32, 1.7, 9) - 0.5)).min(0.95)),
        };
        put(s, x + i, y, cell);
    }
}

/// The marks at the ends of the row the keys are on, `w` wide: gold where it
/// starts, and the metal fading out of it where it ends.
pub fn chosen(s: &mut Screen, x: usize, y: usize, w: usize, bg: Color) {
    let inks = Inks::now();
    put(s, x, y, (FULL, inks.fire, bg));
    put(s, x + 1, y, (0xDD, inks.fire, bg));
    if bg != Color::Ui(0) {
        for (k, ch) in [DARK, MEDIUM, LIGHT].into_iter().enumerate() {
            put(s, x + w - 1 - k, y, (ch, inks.metal[2], bg));
        }
    }
}

/// Put everything on the screen in the dark, for a window to stand in front
/// of. `look` is whose colors its cells are in.
pub fn dim(s: &mut Screen, look: &Look, ice: bool) {
    for y in 0..s.rows() {
        for x in 0..s.cols() {
            let Some(c) = s.cell_mut(x, y) else { continue };
            let (fg, bg, _) = c.resolve_with(ice, look);
            c.fg = Color::Rgb(darken(fg));
            c.bg = Color::Rgb(darken(bg));
            c.flags &= !(flags::REVERSE | flags::BLINK);
            c.tile = 0;
        }
    }
}

/// How bright a color of the scheme's is: 0 to 255.
pub fn light(c: Color) -> u32 {
    grey(theme::ui_look().rgb(c))
}

/// The first of `colors` that can be read on `ground`.
pub fn readable(ground: Color, colors: &[Color]) -> Color {
    let far = |c: &&Color| light(**c).abs_diff(light(ground)) >= 60;
    *colors.iter().find(far).unwrap_or(&Color::Ui(if light(ground) < 128 { 15 } else { 0 }))
}

fn grey(rgb: u32) -> u32 {
    (((rgb >> 16) & 0xFF) * 77 + ((rgb >> 8) & 0xFF) * 150 + (rgb & 0xFF) * 29) >> 8
}

/// A third as bright, and half way to grey.
fn darken(rgb: u32) -> u32 {
    let ch = |s: u32| (rgb >> s) & 0xFF;
    let grey = grey(rgb);
    let dark = |c: u32| (c + grey) / 2 * 34 / 100;
    dark(ch(16)) << 16 | dark(ch(8)) << 8 | dark(ch(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(phase: f32, art: Art) {
        set_art(art);
        PHASE.with(|c| c.set(phase));
    }

    fn cells(s: &Screen) -> Vec<Cell> {
        (0..s.rows()).flat_map(|y| s.row(y).to_vec()).collect()
    }

    /// Windows of every size, anywhere on a screen of any size, stay on it
    /// and leave their inside bare.
    #[test]
    fn windows_of_every_size() {
        let inside = Cell::new(b' ', Color::Ui(7), Color::Ui(1));
        for (cols, rows) in [(80, 25), (40, 24), (132, 52)] {
            for art in Art::ALL {
                for k in 0..60 {
                    at(k as f32 / 60.0, art);
                    let mut s = Screen::new(cols, rows, 0);
                    let (w, h) = (4 + k * (cols - 4) / 59, 3 + k * 7 % (rows - 2));
                    let (x, y) = (k * 13 % (cols - w + 1), k * 5 % (rows - h + 1));
                    window(&mut s, x, y, w, h, if w > 20 { "Title" } else { "" }, inside);
                    for yy in y + 1..y + h - 1 {
                        assert!(s.row(yy)[x + 1..x + w - 1].iter().all(|c| *c == inside), "{w}x{h} at {x},{y}");
                    }
                }
            }
        }
        // Bigger than the screen, as a wide dialog is on 40 columns.
        let mut s = Screen::new(40, 24, 0);
        window(&mut s, 0, 0, 74, 30, "Too big", inside);
        at(0.0, Art::Alive);
    }

    /// The fire moves, comes round to where it began, and stands still when
    /// it is told to; without the art there is none.
    #[test]
    fn the_fire_is_a_loop() {
        let picture = |phase: f32, art: Art| {
            at(phase, art);
            let mut s = Screen::new(80, 25, 0);
            header(&mut s);
            window(&mut s, 10, 12, 60, 9, "Title", Cell::default());
            cells(&s)
        };
        assert!(picture(0.0, Art::Alive) != picture(0.3, Art::Alive));
        // Each tongue has whole beats: the last picture runs into the first.
        assert!(picture(0.0, Art::Alive)[9 * 80..] == picture(1.0, Art::Alive)[9 * 80..]);
        set_art(Art::Still);
        set_time(1.5);
        assert_eq!(phase(), 0.0);
        set_art(Art::Alive);
        set_time(LOOP as f64 + 1.0);
        assert!((phase() - 1.0 / LOOP).abs() < 1e-6);
        let gold = |c: &Vec<Cell>| c[9 * 80..].iter().filter(|c| c.fg == Color::Ui(14)).count();
        let (alive, plain) = (gold(&picture(0.0, Art::Alive)), gold(&picture(0.0, Art::Plain)));
        assert!(alive > plain + 20, "{alive} cells of gold, {plain} without");
        at(0.0, Art::Alive);
    }

    #[test]
    fn the_header_is_whole() {
        let (cols, rows, pictures) = (HEADER[4] as usize, HEADER[5] as usize, HEADER[6] as usize);
        assert_eq!(&HEADER[..4], b"BTH1");
        assert_eq!(HEADER.len(), 8 + cols * rows * 2 * pictures);
        assert_eq!((cols, pictures as u32, HEADER[7] as u32), (80, FPS * LOOP as u32, FPS));
        // The right end is dark in every picture, for the words on it.
        for (i, c) in HEADER[8..].chunks(2).enumerate() {
            assert!(i % cols < 69 || c[0] == b' ', "ink at column {} of picture {}", i % cols, i / (cols * rows));
        }
    }

    /// In every scheme the metal can be told from the black the logo stands
    /// on, and a window's title and the headings can be read.
    #[test]
    fn every_scheme_shows() {
        for (name, t) in theme::SCHEMES {
            theme::set_current(t);
            let inks = Inks::now();
            // The feet may be as dark as the VGA's dark blue, and no darker.
            for (c, least) in [(inks.metal[0], 60), (inks.metal[1], 35), (inks.metal[2], 19), (inks.fire, 60)] {
                assert!(light(c) >= least, "{name}: {c:?} is lost on black");
            }
            let mut s = Screen::new(80, 25, 0);
            window(&mut s, 10, 5, 50, 9, "Title", Cell::new(b' ', t.window.fg(), t.window.bg()));
            let title = s.row(5)[10..60].iter().find(|c| c.ch == b'T').expect("the title");
            assert!(light(title.fg).abs_diff(light(title.bg)) >= 60, "{name}: the title");
        }
        theme::set_current(theme::Theme::default());
    }

    #[test]
    fn what_is_behind_goes_dark() {
        let mut s = Screen::new(3, 1, 0);
        s.row(0);
        *s.cell_mut(0, 0).unwrap() = Cell::new(b'A', Color::Pc(15), Color::Pc(4));
        *s.cell_mut(1, 0).unwrap() = Cell { flags: flags::REVERSE, ..Cell::new(b'B', Color::Pc(7), Color::Pc(0)) };
        dim(&mut s, Look::standard(), true);
        let (a, b) = (s.row(0)[0], s.row(0)[1]);
        let grey_of = |c: Color| if let Color::Rgb(rgb) = c { grey(rgb) } else { panic!("{c:?}") };
        assert_eq!(a.ch, b'A');
        assert!((60..110).contains(&grey_of(a.fg)) && grey_of(a.bg) < 30);
        // Reversed cells stay reversed, in the colors themselves.
        assert!(b.flags & flags::REVERSE == 0 && grey_of(b.bg) > grey_of(b.fg));
    }
}
