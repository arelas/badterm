//! "Phosphor mode": the look of a CRT. Bright pixels glow, scanlines show
//! between rows of pixels, the glass curves and darkens toward its edges, and
//! optionally the colors become a green or amber monochrome monitor.
//!
//! It works on the native frame and the scaled result in software. The
//! curvature, scanline and vignette factors for every output pixel are
//! computed once per window size and cached, so a frame costs one pass for
//! the glow at native size, one scaling pass and one lookup per pixel, and
//! those only for the rows that changed.

use serde::{Deserialize, Serialize};

use std::ops::Range;

use crate::render::{Display, Scaler, Wide, grow, par_rows, runs};

pub use badterm_core::dialer::CrtMode;

/// The phosphor color of a monochrome monitor.
pub(crate) fn tint(mode: CrtMode) -> Option<(u32, u32, u32)> {
    match mode {
        CrtMode::Green => Some((51, 255, 102)),
        CrtMode::Amber => Some((255, 176, 0)),
        CrtMode::Off | CrtMode::Color => None,
    }
}

/// A monochrome monitor's colors by brightness (0 to 255, as [`luma`]
/// measures it), for a GPU to tint with; none for a color one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn phosphor_colors(mode: CrtMode) -> Option<[u32; 256]> {
    tint(mode).map(phosphor)
}

/// How dark the edges get.
pub(crate) const VIGNETTE: f64 = 0.2;
/// How strong the scanlines are: the darkest point between them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scanlines {
    Off,
    /// Enough to texture the picture rather than stripe it.
    Light,
    #[default]
    Medium,
    Strong,
}

/// How much bright pixels glow onto their surroundings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Glow {
    Off,
    /// A soft halo that keeps text crisp.
    #[default]
    Light,
    Medium,
    Strong,
}

impl Glow {
    pub const ALL: [Glow; 4] = [Glow::Off, Glow::Light, Glow::Medium, Glow::Strong];

    pub fn name(self) -> &'static str {
        match self {
            Glow::Off => "Off",
            Glow::Light => "Light",
            Glow::Medium => "Medium",
            Glow::Strong => "Strong",
        }
    }

    /// How much of the light that spreads from bright pixels onto darker
    /// neighbours is added, in 256ths. Only the spread is added: an area of
    /// one color keeps its color, so the glow doesn't brighten or wash out
    /// the picture, only halo what is brighter than its surroundings.
    pub(crate) fn amount(self) -> u32 {
        match self {
            Glow::Off => 0,
            Glow::Light => 80,
            Glow::Medium => 140,
            Glow::Strong => 210,
        }
    }
}

/// How far the glass bulges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Curvature {
    /// A flat screen.
    #[default]
    Off,
    /// Enough to look like glass while text stays straight.
    Slight,
    Medium,
    Strong,
}

impl Curvature {
    pub const ALL: [Curvature; 4] = [Curvature::Off, Curvature::Slight, Curvature::Medium, Curvature::Strong];

    pub fn name(self) -> &'static str {
        match self {
            Curvature::Off => "Off (flat)",
            Curvature::Slight => "Slight",
            Curvature::Medium => "Medium",
            Curvature::Strong => "Strong",
        }
    }

    /// The barrel distortion factor.
    pub(crate) fn amount(self) -> f64 {
        match self {
            Curvature::Off => 0.0,
            Curvature::Slight => 0.012,
            Curvature::Medium => 0.03,
            Curvature::Strong => 0.05,
        }
    }
}

impl Scanlines {
    pub const ALL: [Scanlines; 4] = [Scanlines::Off, Scanlines::Light, Scanlines::Medium, Scanlines::Strong];

    pub fn name(self) -> &'static str {
        match self {
            Scanlines::Off => "Off",
            Scanlines::Light => "Light",
            Scanlines::Medium => "Medium",
            Scanlines::Strong => "Strong",
        }
    }

    pub(crate) fn depth(self) -> f64 {
        match self {
            Scanlines::Off => 0.0,
            Scanlines::Light => 0.25,
            Scanlines::Medium => 0.4,
            Scanlines::Strong => 0.6,
        }
    }
}

/// How many rows away the glow of a pixel reaches.
pub fn spread(glow: Glow) -> usize {
    if glow == Glow::Off { 0 } else { 2 * BLURS }
}

/// Two box blurs of radius 2 approximate a Gaussian.
const BLURS: usize = 2;

/// How dark the scanlines get (`depth`, [`Scanlines::depth`]) on a picture
/// `nh` frame pixels high shown `dh` pixels high. They need about two pixels
/// a frame pixel to read as lines rather than as moire: full depth from
/// twice the size, none below 1.2 times.
pub fn scan_depth(depth: f64, nh: usize, dh: usize) -> f64 {
    let scale_y = dh as f64 / nh as f64;
    ((scale_y - 1.2) / 0.8).clamp(0.0, 1.0) * depth
}

#[derive(Default)]
pub struct Crt {
    /// What `map` and `shade` were built for.
    key: (usize, usize, usize, usize, usize),
    /// For each pixel of the output rectangle, the pixel of `flat` to show,
    /// or `u32::MAX` for none (beyond the curved edge). Empty for flat
    /// glass, where each pixel shows itself.
    map: Vec<u32>,
    /// And its brightness, in 256ths.
    shade: Vec<u16>,
    /// The rows of `flat` each output row shows, on curved glass.
    shows: Vec<Range<usize>>,
    /// The native frame with tint and glow.
    lit: Vec<u32>,
    plain: Vec<u32>,
    blur: Vec<u32>,
    tmp: Vec<u32>,
    /// `lit`, scaled to the output rectangle, for curved glass.
    flat: Vec<u32>,
}

impl Crt {
    /// The native frame, tinted and glowing.
    pub fn lit(&self) -> &[u32] {
        &self.lit
    }

    /// Whether the glass is curved: [`Crt::shade_row`] then finds its own
    /// pixels, instead of shading the ones it is given.
    pub fn curved(&self) -> bool {
        !self.map.is_empty()
    }

    /// Tint the native frame and make it glow, where its rows `dirty`
    /// differ from the last time.
    pub fn light(&mut self, display: &Display, native: &[u32], w: usize, h: usize, dirty: &[Range<usize>]) {
        self.lit.resize(w * h, 0);
        let tint = tint(display.crt).map(phosphor);
        let paint = |out: &mut [u32], from: &[u32]| match &tint {
            Some(t) => out.iter_mut().zip(from).for_each(|(o, &px)| *o = t[luma(px)]),
            None => out.copy_from_slice(from),
        };
        let reach = spread(display.glow);
        for run in grow(dirty, reach, h) {
            if reach == 0 {
                let at = run.start * w..run.end * w;
                paint(&mut self.lit[at.clone()], &native[at]);
                continue;
            }
            // The light that falls on these rows comes from as far again.
            let from = run.start.saturating_sub(reach)..(run.end + reach).min(h);
            let n = from.len();
            self.plain.resize(n * w, 0);
            self.blur.resize(n * w, 0);
            self.tmp.resize(n * w, 0);
            paint(&mut self.plain, &native[from.start * w..from.end * w]);
            for i in 0..BLURS {
                blur5_across(if i == 0 { &self.plain } else { &self.blur }, &mut self.tmp, w);
                blur5_down(&self.tmp, &mut self.blur, w, n);
            }
            let inner = (run.start - from.start) * w..(run.end - from.start) * w;
            let amount = display.glow.amount();
            let lit = &mut self.lit[run.start * w..run.end * w];
            for ((px, &own), &around) in lit.iter_mut().zip(&self.plain[inner.clone()]).zip(&self.blur[inner]) {
                // Add what the blurred copy has beyond the pixel itself.
                let ch = |s: u32| {
                    let (own, spread) = ((own >> s) & 0xFF, (around >> s) & 0xFF);
                    (own + spread.saturating_sub(own) * amount / 256).min(255) << s
                };
                *px = ch(16) | ch(8) | ch(0);
            }
        }
    }

    /// Ready the glass for a picture `size` (w, h), and on curved glass the
    /// scaled picture behind it.
    pub fn bend(
        &mut self,
        display: &Display,
        scaler: &Scaler,
        nw: usize,
        nh: usize,
        size: (usize, usize),
        dirty: &[Range<usize>],
    ) {
        let (dw, dh) = size;
        self.ready(display, nw, nh, size);
        if !self.curved() {
            self.flat = Vec::new();
            return;
        }
        self.flat.resize(dw * dh, 0);
        let rows = scaler.rows_showing(&grow(dirty, spread(display.glow), nh));
        let lit = &self.lit;
        par_rows(&mut self.flat, dw, &rows, |band, rows| {
            let mut wide = Wide::new(dw);
            for (y, row) in rows.zip(band.chunks_mut(dw)) {
                scaler.row(lit, nw, y, &mut wide, row);
            }
        });
    }

    /// Build the glass for a picture `size` (w, h) of a frame `nw` x `nh`,
    /// unless it is built.
    fn ready(&mut self, display: &Display, nw: usize, nh: usize, size: (usize, usize)) {
        let key = (nw, nh, size.0, size.1, display.scanlines as usize * 8 + display.curvature as usize);
        if key != self.key {
            self.build(nh, size.0, size.1, display.scanlines.depth(), display.curvature.amount());
            self.key = key;
        }
    }

    /// The glass for a picture `size` (w, h) of a frame `nw` x `nh`, for a
    /// GPU to draw it with: for each of the picture's pixels, the pixel of
    /// the scaled picture it shows (`u32::MAX` for none; empty on flat glass,
    /// where each shows itself), and how bright, in 256ths. Built once for a
    /// size and setting.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn glass(&mut self, display: &Display, nw: usize, nh: usize, size: (usize, usize)) -> (&[u32], &[u16]) {
        self.ready(display, nw, nh, size);
        (&self.map, &self.shade)
    }

    /// Row `y` of the picture as the glass shows it. Flat glass shades the
    /// pixels already in `row`.
    pub fn shade_row(&self, y: usize, row: &mut [u32]) {
        let dw = row.len();
        let shade = &self.shade[y * dw..][..dw];
        if !self.curved() {
            return row.iter_mut().zip(shade).for_each(|(d, &s)| *d = brighten(*d, s as u32));
        }
        for ((d, &m), &s) in row.iter_mut().zip(&self.map[y * dw..][..dw]).zip(shade) {
            *d = if m == u32::MAX { 0 } else { brighten(self.flat[m as usize], s as u32) };
        }
    }

    /// The output rows that show any of the scaled picture's `rows` (on
    /// curved glass; on flat, they are the same rows).
    pub fn rows_showing(&self, rows: &[Range<usize>]) -> Vec<Range<usize>> {
        runs(self.shows.iter().map(|s| rows.iter().any(|r| r.start < s.end && s.start < r.end)))
    }

    /// Precompute where each output pixel samples from and how bright it is.
    fn build(&mut self, nh: usize, dw: usize, dh: usize, depth: f64, curve: f64) {
        let curved = curve != 0.0;
        self.map = vec![0; if curved { dw * dh } else { 0 }];
        self.shade.resize(dw * dh, 0);
        self.shows = vec![0..0; if curved { dh } else { 0 }];
        let scale_y = dh as f64 / nh as f64;
        let depth = scan_depth(depth, nh, dh);
        // Edges fade out over a couple of pixels, for a smooth curve.
        let fade_px = 2.0;
        // Brightest mid-row, darkest between rows.
        let scan = |fy: f64| 1.0 - depth * (std::f64::consts::PI * ((fy + 0.5) / scale_y)).cos().powi(2);
        let build_row = |y: usize, map: &mut [u32], shade: &mut [u16], shows: &mut Range<usize>| {
            let v = (y as f64 + 0.5) / dh as f64 * 2.0 - 1.0;
            let across = |sv: f64| ((sv + 1.0) / 2.0 * dh as f64).clamp(0.0, dh as f64 - 1.0);
            let level = scan(across(v));
            let (mut lo, mut hi) = (usize::MAX, 0);
            for x in 0..dw {
                let u = (x as f64 + 0.5) / dw as f64 * 2.0 - 1.0;
                // Barrel distortion: points move outward more toward the
                // corners, so the picture bulges and its edges curve.
                let su = u * (1.0 + curve * v * v);
                let sv = v * (1.0 + curve * u * u);
                let edge = (1.0 - su.abs()) * dw as f64 / 2.0;
                let edge = edge.min((1.0 - sv.abs()) * dh as f64 / 2.0);
                if edge <= 0.0 {
                    map[x] = u32::MAX;
                    shade[x] = 0;
                    continue;
                }
                let mut scan_here = level;
                if curved {
                    let fx = ((su + 1.0) / 2.0 * dw as f64).clamp(0.0, dw as f64 - 1.0);
                    let fy = across(sv);
                    map[x] = (fy as usize * dw + fx as usize) as u32;
                    (lo, hi) = (lo.min(fy as usize), hi.max(fy as usize + 1));
                    scan_here = scan(fy);
                }
                let vignette = 1.0 - VIGNETTE * (su * su + sv * sv) / 2.0;
                let fade = (edge / fade_px).min(1.0);
                // Rows show at their true brightness; the scanlines only darken
                // between them, as on a real tube.
                shade[x] = (scan_here * vignette * fade * 256.0).round().clamp(0.0, 256.0) as u16;
            }
            *shows = lo.min(hi)..hi;
        };
        if dw == 0 || dh == 0 {
            return;
        }
        // Resizing the window does this for every size on the way.
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        let per = dh.div_ceil(cores);
        std::thread::scope(|scope| {
            let (mut map, mut shows) = (self.map.as_mut_slice(), self.shows.as_mut_slice());
            let mut first = None;
            for (i, shade) in self.shade.chunks_mut(per * dw).enumerate() {
                let n = shade.len() / dw;
                let (m, rest) = std::mem::take(&mut map).split_at_mut(if curved { n * dw } else { 0 });
                map = rest;
                let (s, rest) = std::mem::take(&mut shows).split_at_mut(if curved { n } else { 0 });
                shows = rest;
                let build_row = &build_row;
                let work = move || {
                    for (r, shade) in shade.chunks_mut(dw).enumerate() {
                        let (mut none, mut nothing) = (0..0, []);
                        let map = if curved { &mut m[r * dw..][..dw] } else { &mut nothing[..] };
                        let shows = if curved { &mut s[r] } else { &mut none };
                        build_row(i * per + r, map, shade, shows);
                    }
                };
                // The first share is this thread's own: with one core (or
                // none to start, as on the web) there is no other.
                if i == 0 {
                    first = Some(work);
                } else {
                    scope.spawn(work);
                }
            }
            if let Some(mut work) = first {
                work();
            }
        });
    }
}

/// The colors of a monochrome monitor, by brightness ([`luma`]).
fn phosphor((r, g, b): (u32, u32, u32)) -> [u32; 256] {
    // A little gamma lift, so dark-gray text stays readable.
    std::array::from_fn(|i| {
        let l = ((i as f64 / 255.0).powf(0.8) * 255.0) as u32;
        ((r * l / 255) << 16) | ((g * l / 255) << 8) | (b * l / 255)
    })
}

fn luma(px: u32) -> usize {
    let l = (((px >> 16) & 0xFF) * 77 + ((px >> 8) & 0xFF) * 150 + (px & 0xFF) * 29) >> 8;
    l.min(255) as usize
}

/// Scale a pixel's brightness by `s`/256 (at most 1).
fn brighten(px: u32, s: u32) -> u32 {
    // Red and blue at once, then green: each has room for its product.
    (((px & 0xFF00FF) * s) >> 8) & 0xFF00FF | (((px >> 8) & 0xFF) * s) & 0xFF00
}

/// The average of five pixels.
#[inline(always)]
fn mean5(t: [u32; 5]) -> u32 {
    let rb: u32 = t.iter().map(|t| t & 0xFF00FF).sum();
    let g: u32 = t.iter().map(|t| (t >> 8) & 0xFF).sum();
    // A fifth of at most 5 x 255, exactly.
    let fifth = |n: u32| (n * 52429) >> 18;
    fifth(rb >> 16) << 16 | fifth(g) << 8 | fifth(rb & 0xFFFF)
}

/// Box blur of radius 2 along the rows, the end pixels repeating.
fn blur5_across(src: &[u32], dst: &mut [u32], w: usize) {
    for (src, dst) in src.chunks(w.max(1)).zip(dst.chunks_mut(w.max(1))) {
        let at = |i: isize| src[i.clamp(0, w as isize - 1) as usize];
        for x in (0..w.min(2)).chain(w.saturating_sub(2).max(2)..w) {
            dst[x] = mean5(std::array::from_fn(|i| at(x as isize + i as isize - 2)));
        }
        if w > 4 {
            for (d, t) in dst[2..w - 2].iter_mut().zip(src.windows(5)) {
                *d = mean5([t[0], t[1], t[2], t[3], t[4]]);
            }
        }
    }
}

/// Box blur of radius 2 down the columns, the end pixels repeating.
fn blur5_down(src: &[u32], dst: &mut [u32], w: usize, h: usize) {
    let row = |y: isize| &src[y.clamp(0, h as isize - 1) as usize * w..][..w];
    for (y, dst) in dst.chunks_mut(w.max(1)).enumerate().take(h) {
        let y = y as isize;
        let (a, b, c, d, e) = (row(y - 2), row(y - 1), row(y), row(y + 1), row(y + 2));
        for (x, out) in dst.iter_mut().enumerate() {
            *out = mean5([a[x], b[x], c[x], d[x], e[x]]);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One pass of a box blur of radius `r`, horizontal or vertical: the
    /// plain way, which the blurs here must match.
    pub(crate) fn box_blur(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize, horizontal: bool) {
        let (len, lines) = if horizontal { (w, h) } else { (h, w) };
        let at = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
        let n = (2 * r + 1) as u32;
        for line in 0..lines {
            let mut sum = [0u32; 3];
            let add = |sum: &mut [u32; 3], px: u32, sign: i32| {
                for (k, s) in [16, 8, 0].into_iter().enumerate() {
                    let c = (px >> s) & 0xFF;
                    sum[k] = if sign > 0 { sum[k] + c } else { sum[k] - c };
                }
            };
            // Edges repeat the end pixels.
            let get = |i: isize| src[at(line, i.clamp(0, len as isize - 1) as usize)];
            for i in -(r as isize)..=(r as isize) {
                add(&mut sum, get(i), 1);
            }
            for i in 0..len {
                dst[at(line, i)] = ((sum[0] / n) << 16) | ((sum[1] / n) << 8) | (sum[2] / n);
                add(&mut sum, get(i as isize + r as isize + 1), 1);
                add(&mut sum, get(i as isize - r as isize), -1);
            }
        }
    }

    impl Crt {
        /// A whole picture drawn at `rect` of `out`.
        #[allow(clippy::too_many_arguments)]
        fn present(
            &mut self,
            crt: CrtMode,
            glow: Glow,
            scanlines: Scanlines,
            curvature: Curvature,
            native: &[u32],
            nw: usize,
            nh: usize,
            out: &mut [u32],
            stride: usize,
            rect: (usize, usize, usize, usize),
        ) {
            let display = Display { crt, glow, scanlines, curvature, ..Display::default() };
            let (ox, oy, dw, dh) = rect;
            let mut scaler = Scaler::default();
            scaler.set(nw, nh, dw, dh);
            self.light(&display, native, nw, nh, std::slice::from_ref(&(0..nh)));
            self.bend(&display, &scaler, nw, nh, (dw, dh), std::slice::from_ref(&(0..nh)));
            let mut wide = Wide::new(dw);
            for y in 0..dh {
                let row = &mut out[(oy + y) * stride + ox..][..dw];
                scaler.row(&self.lit, nw, y, &mut wide, row);
                self.shade_row(y, row);
            }
        }
    }

    #[test]
    fn fast_blur_matches_the_plain_one() {
        let (w, h) = (640, 416);
        let src: Vec<u32> = (0..w * h).map(|i| (i as u32).wrapping_mul(2_654_435_761) & 0xFFFFFF).collect();
        for horizontal in [true, false] {
            let (mut a, mut b) = (vec![0; w * h], vec![0; w * h]);
            box_blur(&src, &mut a, w, h, 2, horizontal);
            if horizontal {
                blur5_across(&src, &mut b, w)
            } else {
                blur5_down(&src, &mut b, w, h)
            }
            assert!(a == b, "horizontal: {horizontal}");
        }
    }

    #[test]
    fn modes_cycle() {
        let mut m = CrtMode::Off;
        let names: Vec<_> = (0..4)
            .map(|_| {
                m = m.next();
                m.name()
            })
            .collect();
        assert_eq!(names, ["Color CRT", "Green screen", "Amber screen", "Off"]);
    }

    #[test]
    fn monochrome_keeps_brightness_order() {
        let tint = phosphor(tint(CrtMode::Green).unwrap());
        let monochrome = |px| tint[luma(px)];
        let white = monochrome(0xFFFFFF);
        assert_eq!(white, 0x33FF66);
        assert_eq!(monochrome(0), 0);
        assert!(monochrome(0x555555) & 0xFF00 < monochrome(0xAAAAAA) & 0xFF00);
    }

    /// An area of one color keeps its color: the glow doesn't brighten it
    /// or wash it out.
    #[test]
    fn colors_stay_true() {
        let (nw, nh) = (40, 25);
        for color in [0x0000AAu32, 0xAA5500, 0xAA0000, 0x55FFFF, 0xFFFFFF] {
            let native = vec![color; nw * nh];
            let (w, h) = (160, 100);
            let mut out = vec![0; w * h];
            let mut crt = Crt::default();
            crt.present(
                CrtMode::Color,
                Glow::Strong,
                Scanlines::Off,
                Curvature::Off,
                &native,
                nw,
                nh,
                &mut out,
                w,
                (0, 0, w, h),
            );
            // The middle of the screen (no vignette to speak of).
            let px = out[(h / 2) * w + w / 2];
            for shift in [16, 8, 0] {
                let (want, got) = ((color >> shift) & 0xFF, (px >> shift) & 0xFF);
                assert!(got <= want && want - got <= 3, "{color:06x} came out {px:06x}");
            }
        }
    }

    #[test]
    fn glow_levels() {
        // A white dot: the more glow, the brighter its neighbourhood; none
        // with the glow off.
        let (nw, nh) = (40, 25);
        let mut native = vec![0u32; nw * nh];
        native[12 * nw + 20] = 0xFFFFFF;
        let (w, h) = (160, 100);
        let near = |glow| {
            let mut out = vec![0; w * h];
            let mut crt = Crt::default();
            crt.present(
                CrtMode::Color,
                glow,
                Scanlines::Off,
                Curvature::Off,
                &native,
                nw,
                nh,
                &mut out,
                w,
                (0, 0, w, h),
            );
            out[50 * w + 88] & 0xFF
        };
        let levels: Vec<u32> = Glow::ALL.into_iter().map(near).collect();
        assert_eq!(levels[0], 0);
        assert!(levels.windows(2).all(|p| p[0] < p[1]), "{levels:?}");
    }

    #[test]
    fn present_glows_and_curves() {
        // A white dot in the middle of a black frame.
        let (nw, nh) = (40, 25);
        let mut native = vec![0u32; nw * nh];
        native[12 * nw + 20] = 0xFFFFFF;
        let (w, h) = (160, 100);
        let mut out = vec![0x123456; w * h];
        let mut crt = Crt::default();
        crt.present(
            CrtMode::Color,
            Glow::Light,
            Scanlines::Light,
            Curvature::Slight,
            &native,
            nw,
            nh,
            &mut out,
            w,
            (0, 0, w, h),
        );
        // The dot's neighbourhood glows; the corners are past the curve.
        assert!(out[50 * w + 84] & 0xFF > 0, "glow");
        assert_eq!(out[0], 0);
        assert_eq!(out[w * h - 1], 0);
        // A second frame of the same size reuses the cached map.
        let map = crt.map.clone();
        crt.present(
            CrtMode::Green,
            Glow::Light,
            Scanlines::Light,
            Curvature::Slight,
            &native,
            nw,
            nh,
            &mut out,
            w,
            (0, 0, w, h),
        );
        assert_eq!(crt.map, map);
        let px = out[50 * w + 80];
        assert!(px >> 8 & 0xFF > px >> 16 & 0xFF, "green, not white: {px:06x}");
        // Another curvature is another map; flat glass needs none, and
        // reaches the corners.
        assert!(crt.curved());
        crt.present(
            CrtMode::Color,
            Glow::Strong,
            Scanlines::Off,
            Curvature::Off,
            &native,
            nw,
            nh,
            &mut out,
            w,
            (0, 0, w, h),
        );
        assert!(!crt.curved());
        assert!(crt.shade[0] > 0);
    }
}
