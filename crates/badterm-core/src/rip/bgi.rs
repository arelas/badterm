//! Borland's BGI as RIPterm drew with it: lines, ellipses, arcs, pies,
//! fills, flood fills and Bezier curves, pixel for pixel, so that a scene's
//! flood fills stay inside the outlines its artist drew. RIPterm worked in
//! BGI's integer arithmetic (a sine table, a metric for where an arc
//! starts and ends), and a fill that escapes through one wrong pixel
//! covers the whole picture.
//!
//! Ported from icy_engine's BGI (`palette_screen_buffer/bgi`, MIT or
//! Apache-2.0), which follows SyncTERM's `ripper.c` and RIPterm's own
//! output; the circle's aspect is SyncTERM's (7750 / 10000 on 640x350).
//!
//! Coordinates are the viewport's, as everywhere in RIP: [`Rip::plot`]
//! moves them to the screen and clips them.

use super::{HEIGHT, Rip};

/// BGI's sine table, sin(0)..sin(90 degrees) in units of 1/32768.
const SIN_TABLE: [u16; 91] = [
    0x0000, 0x023B, 0x0477, 0x06B2, 0x08ED, 0x0B27, 0x0D61, 0x0F99, 0x11D0, 0x1406, 0x163A, 0x186C, 0x1A9C, 0x1CCB,
    0x1EF7, 0x2120, 0x2348, 0x256C, 0x278D, 0x29AC, 0x2BC7, 0x2DDF, 0x2FF3, 0x3203, 0x340F, 0x3618, 0x381C, 0x3A1C,
    0x3C17, 0x3E0E, 0x4000, 0x41EC, 0x43D4, 0x45B6, 0x4793, 0x496A, 0x4B3C, 0x4D08, 0x4ECD, 0x508D, 0x5246, 0x53F9,
    0x55A6, 0x574B, 0x58EA, 0x5A82, 0x5C13, 0x5D9C, 0x5F1F, 0x609A, 0x620D, 0x6379, 0x64DD, 0x6639, 0x678D, 0x68D9,
    0x6A1D, 0x6B59, 0x6C8C, 0x6DB7, 0x6ED9, 0x6FF3, 0x7104, 0x720C, 0x730B, 0x7401, 0x74EF, 0x75D3, 0x76AD, 0x777F,
    0x7847, 0x7906, 0x79BC, 0x7A68, 0x7B0A, 0x7BA3, 0x7C32, 0x7CB8, 0x7D33, 0x7DA5, 0x7E0E, 0x7E6C, 0x7EC1, 0x7F0B,
    0x7F4C, 0x7F83, 0x7FB0, 0x7FD3, 0x7FEC, 0x7FFB, 0x8000,
];

/// The largest radius drawn: far bigger than the screen, and small enough
/// that the ellipse's sums cannot overflow.
const MAX_RADIUS: i32 = 4096;

/// sin(angle) as BGI's table gives it, doubled (Q1.16).
fn sin32(angle: i32) -> i32 {
    let mut angle = angle.rem_euclid(360);
    let negative = angle > 180;
    if negative {
        angle -= 180;
    }
    if angle > 90 {
        angle = 180 - angle;
    }
    let value = i32::from(SIN_TABLE[angle as usize]) << 1;
    if negative { -value } else { value }
}

/// BGI's 32 by 16 bit multiply, keeping the high word.
fn trig_mul(trig: i32, radius: i32) -> i32 {
    let low = (trig as u32 & 0xFFFF) as u16;
    let high = ((trig >> 16) as u32 & 0xFFFF) as u16;
    let radius = radius as u16;
    let high_product = u32::from(high) * u32::from(radius);
    let low_product = u32::from(low) * u32::from(radius);
    ((high_product & 0xFFFF) + (low_product >> 16)) as u16 as i16 as i32
}

/// Where the ray at `angle` degrees meets the ellipse, from its centre.
pub(super) fn angle_point(angle: i32, rx: i32, ry: i32) -> (i32, i32) {
    (trig_mul(sin32(angle + 90), rx), -trig_mul(sin32(angle), ry))
}

/// BGI's measure of how far round an ellipse a point is, growing counter-
/// clockwise from three o'clock: arcs start and stop by it.
fn arc_metric(x: i32, y: i32) -> i32 {
    let y = -y;
    match (x >= 0, y >= 0) {
        (true, true) => y - x,
        (true, false) => x + 6000 + y,
        (false, true) => -x + 2000 - y,
        (false, false) => x + 4000 - y,
    }
}

fn arc_limit(rx: i32, ry: i32, angle: i32) -> i32 {
    let (x, y) = angle_point(angle, rx, ry);
    arc_metric(x, y)
}

/// A circle's height on the EGA's 640x350, whose pixels are tall: SyncTERM's
/// sum for RIPterm's.
pub(super) fn circle_ry(r: i32) -> i32 {
    r * 7750 / 10000
}

/// Pixels collected row by row, for fills: row `y + 1` holds row `y`'s x
/// positions (rows -1 to the bottom of the canvas).
struct Rows(Vec<Vec<i32>>);

impl Rows {
    fn new() -> Self {
        Rows(vec![Vec::new(); HEIGHT + 2])
    }

    fn add(&mut self, x: i32, y: i32) {
        if (-1..=HEIGHT as i32).contains(&y) {
            self.0[(y + 1) as usize].push(x);
        }
    }

    /// Each row's pixels, by y.
    fn rows(&mut self) -> impl Iterator<Item = (i32, &mut Vec<i32>)> {
        self.0.iter_mut().enumerate().map(|(i, r)| (i as i32 - 1, r))
    }
}

/// The edge from `a` to `b` into `rows`, BGI's way: one x a row, the end
/// rows only when `full` or on the side that is lower.
fn scan_line(a: (i32, i32), b: (i32, i32), rows: &mut Rows, full: bool) {
    let dy = (b.1 - a.1).abs();
    if full || a.1 < b.1 {
        rows.add(a.0, a.1);
    }
    if dy > 0 {
        let dx = if a.1 > b.1 { a.0 - b.0 } else { b.0 - a.0 };
        let min_x = if a.1 > b.1 { b.0 } else { a.0 };
        let top = a.1.min(b.1);
        for count in 1..dy {
            rows.add(dx * count / dy + min_x, top + count);
        }
    }
    if full || b.1 < a.1 {
        rows.add(b.0, b.1);
    }
}

/// A pie's straight side into `rows`.
fn scan_edge(mut a: (i32, i32), mut b: (i32, i32), rows: &mut Rows) {
    if b.1 < a.1 {
        std::mem::swap(&mut a, &mut b);
    }
    if a.1 == b.1 {
        return;
    }
    for y in a.1..b.1 {
        rows.add(a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1), y);
    }
}

/// The pixel of an arc nearest where it should end, so a pie's sides meet
/// its arc.
fn closest_point(rows: &Rows, center: (i32, i32), target: (i32, i32), target_metric: i32) -> (i32, i32) {
    rows.0
        .iter()
        .enumerate()
        .flat_map(|(row, xs)| xs.iter().map(move |&x| (x, row as i32 - 1)))
        .min_by_key(|&(x, y)| {
            let metric = (arc_metric(x - center.0, y - center.1) - target_metric).abs();
            let (dx, dy) = (x - target.0, y - target.1);
            (metric, dx * dx + dy * dy)
        })
        .unwrap_or(target)
}

impl Rip {
    fn thickness(&self) -> i32 {
        if self.thick { 3 } else { 1 }
    }

    /// Whether the line style draws the `n`th pixel of a line.
    fn style_bit(&self, n: i32) -> bool {
        self.line_style & (1 << n.rem_euclid(16)) != 0
    }

    /// The viewport's size.
    fn view_size(&self) -> (i32, i32) {
        let v = self.view;
        ((v.x1 - v.x0 + 1) as i32, (v.y1 - v.y0 + 1) as i32)
    }

    /// A horizontal run of a line, as thick as the line.
    fn fill_x(&mut self, y: i32, start_x: i32, count: i32, offset: &mut i32) {
        let (vw, vh) = self.view_size();
        let start_y = (y - self.thickness() / 2).max(0);
        let end_y = (y - self.thickness() / 2 + self.thickness() - 1).min(vh - 1);
        let mut end_x = start_x + count;
        if count > 0 {
            end_x -= 1;
        } else {
            end_x += 1;
            *offset -= count;
        }
        let inc = if count >= 0 { 1 } else { -1 };
        let (mut a, b) = (start_x.min(end_x), start_x.max(end_x).min(vw - 1));
        if a >= vw {
            return;
        }
        a = a.max(0);
        for x in a..=b {
            if self.style_bit(*offset) {
                for cy in start_y..=end_y {
                    self.plot(x, cy, self.color);
                }
            }
            *offset += inc;
        }
        if count < 0 {
            *offset -= count;
        }
    }

    /// A vertical run of a line, as thick as the line.
    fn fill_y(&mut self, x: i32, start_y: i32, count: i32, offset: &mut i32) {
        let (vw, vh) = self.view_size();
        let start_x = (x - self.thickness() / 2).max(0);
        let end_x = (x - self.thickness() / 2 + self.thickness() - 1).min(vw - 1);
        let mut end_y = start_y + count;
        if count > 0 {
            end_y -= 1;
        } else {
            end_y += 1;
            *offset -= count;
        }
        let (mut a, b) = (start_y.min(end_y), start_y.max(end_y).min(vh - 1));
        if a >= vh {
            return;
        }
        a = a.max(0);
        for y in a..=b {
            if self.style_bit(*offset) {
                for cx in start_x..=end_x {
                    self.plot(cx, y, self.color);
                }
            }
            *offset += 1;
        }
        if count < 0 {
            *offset += count;
        }
    }

    /// A line in the color, style and thickness, BGI's way: runs of pixels
    /// along its longer side (a run-slice line, not a Bresenham).
    pub(super) fn line(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        let dy = (y2 - y1).abs();
        let dx = (x2 - x1).abs();
        let mut offset = 0;
        if dx == 0 && dy == 0 && self.thick && self.line_style == 0xFFFF {
            for y in y1 - 1..=y1 + 1 {
                self.plot(x1, y, self.color);
            }
            return;
        }
        if dx == 0 {
            self.fill_y(x1, y1.min(y2), dy + 1, &mut offset);
        } else if dy == 0 {
            self.fill_x(y1, x1.min(x2), dx + 1, &mut offset);
        } else if dx >= dy {
            // From the top end, whole runs along x a row.
            let ((mut x, mut y), step) = if y1 < y2 {
                ((x1, y1), if x1 > x2 { -1 } else { 1 })
            } else {
                ((x2, y2), if x2 > x1 { -1 } else { 1 })
            };
            let whole = (dx / dy) * step;
            let mut adj_up = dx % dy;
            let adj_down = dy * 2;
            let mut error = adj_up - adj_down;
            adj_up *= 2;
            let mut start = whole / 2 + step;
            let end = start;
            if adj_up == 0 && whole & 1 == 0 {
                start -= step;
            }
            if whole & 1 != 0 {
                error += dy;
            }
            self.fill_x(y, x, start, &mut offset);
            x += start;
            y += 1;
            for _ in 0..dy - 1 {
                let mut run = whole;
                error += adj_up;
                if error > 0 {
                    run += step;
                    error -= adj_down;
                }
                self.fill_x(y, x, run, &mut offset);
                x += run;
                y += 1;
            }
            self.fill_x(y, x, end, &mut offset);
        } else {
            let ((mut x, mut y), advance) = if y1 < y2 {
                ((x1, y1), if x1 > x2 { -1 } else { 1 })
            } else {
                ((x2, y2), if x2 > x1 { -1 } else { 1 })
            };
            let whole = dy / dx;
            let mut adj_up = dy % dx;
            let adj_down = dx * 2;
            let mut error = adj_up - adj_down;
            adj_up *= 2;
            let mut start = whole / 2 + 1;
            let end = start;
            if adj_up == 0 && whole & 1 == 0 {
                start -= 1;
            }
            if whole & 1 != 0 {
                error += dx;
            }
            self.fill_y(x, y, start, &mut offset);
            y += start;
            x += advance;
            for _ in 0..dx - 1 {
                let mut run = whole;
                error += adj_up;
                if error > 0 {
                    run += 1;
                    error -= adj_down;
                }
                self.fill_y(x, y, run, &mut offset);
                y += run;
                x += advance;
            }
            self.fill_y(x, y, end, &mut offset);
        }
    }

    /// A solid Bresenham line, from the top end, and one either side when
    /// `width` is 3: how BGI draws a pie's sides and a thick circle's sweep.
    fn solid_line(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, width: i32) {
        let ((ax, ay), (bx, by)) = if y2 < y1 { ((x2, y2), (x1, y1)) } else { ((x1, y1), (x2, y2)) };
        let (dx, dy) = ((bx - ax).abs(), (by - ay).abs());
        let (sx, sy) = (if bx < ax { -1 } else { 1 }, if by < ay { -1 } else { 1 });
        let (mut x, mut y) = (ax, ay);
        if dx >= dy {
            let mut error = 2 * dy - dx;
            loop {
                self.plot(x, y, self.color);
                if x == bx {
                    break;
                }
                if error >= 0 {
                    y += sy;
                    error -= 2 * dx;
                }
                error += 2 * dy;
                x += sx;
            }
        } else {
            let mut error = 2 * dx - dy;
            loop {
                self.plot(x, y, self.color);
                if y == by {
                    break;
                }
                if error >= 0 {
                    x += sx;
                    error -= 2 * dy;
                }
                error += 2 * dx;
                y += sy;
            }
        }
        if width == 3 {
            for side in [-1, 1] {
                if (x2 - x1).abs() >= (y2 - y1).abs() {
                    self.solid_line(x1, y1 + side, x2, y2 + side, 1);
                } else {
                    self.solid_line(x1 + side, y1, x2 + side, y2, 1);
                }
            }
        }
    }

    pub(super) fn polyline(&mut self, pts: &[(i32, i32)], closed: bool) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1);
        }
        if closed && let (Some(&a), Some(&b)) = (pts.last(), pts.first()) {
            self.line(a.0, a.1, b.0, b.1);
        }
    }

    /// The pixels of an elliptical arc from `st` to `end` degrees, BGI's
    /// way (McIlroy's ellipse, kept to the arc by BGI's metric), each to
    /// `put`.
    fn ellipse_pixels(st: i32, end: i32, rx: i32, ry: i32, mut put: impl FnMut(i32, i32)) {
        let (mut rx, mut ry) = (rx.min(MAX_RADIUS), ry.min(MAX_RADIUS));
        if ry <= 0 {
            ry = 1;
            rx -= 1;
        }
        rx = rx.max(1);
        let (mut ex, mut ey) = (0i32, ry);
        let (a2, b2) = (i64::from(rx) * i64::from(rx), i64::from(ry) * i64::from(ry));
        let crit1 = -(a2 / 4 + i64::from(rx % 2) + b2);
        let crit2 = -(b2 / 4 + i64::from(ry % 2) + a2);
        let crit3 = -(b2 / 4 + i64::from(ry % 2));
        let mut t = -(a2 * i64::from(ey));
        let mut dxt = 2 * b2 * i64::from(ex);
        let mut dyt = -2 * a2 * i64::from(ey);
        let (d2xt, d2yt) = (2 * b2, 2 * a2);
        let (start, stop) = (arc_limit(rx, ry, st), arc_limit(rx, ry, end));
        let inverted = stop <= start;
        let zero_span = st == end && !(st == 0 && end == 360);
        let in_range = |metric: i32, angle: i32| {
            if zero_span {
                angle == st
            } else if inverted {
                metric >= start || metric <= stop
            } else {
                metric >= start && metric <= stop
            }
        };
        let mut skip = false;
        while ey >= 0 && ex <= rx {
            let angle =
                if ey == 0 { 90 } else { (90.0 - (f64::from(ex) / f64::from(ey)).atan().to_degrees()).round() as i32 };
            if !skip {
                if ex != 0 || ey != 0 {
                    if in_range(ex - ey + 2000, 180 - angle) {
                        put(-ex, -ey);
                    }
                    if in_range(ey - ex, angle) {
                        put(ex, -ey);
                    }
                    if in_range(ey - ex + 4000, 180 + angle) {
                        put(-ex, ey);
                    }
                }
                if in_range(ex - ey + 6000, 360 - angle) {
                    put(ex, ey);
                }
            }
            skip = false;
            let x_move = |t: i64, ex: i32, ey: i32| t + b2 * i64::from(ex) <= crit1 || t + a2 * i64::from(ey) <= crit3;
            if x_move(t, ex, ey) {
                ex += 1;
                dxt += d2xt;
                t += dxt;
                if !x_move(t, ex, ey) && t - a2 * i64::from(ey) > crit2 {
                    skip = true;
                }
            } else if t - a2 * i64::from(ey) > crit2 {
                ey -= 1;
                dyt += d2yt;
                t += dyt;
                if x_move(t, ex, ey) {
                    skip = true;
                }
            } else {
                ex += 1;
                dxt += d2xt;
                t += dxt;
                ey -= 1;
                dyt += d2yt;
                t += dyt;
            }
        }
    }

    /// An elliptical arc (a whole ellipse from 0 to 360) in the color; a
    /// thick one is three, a pixel apart.
    pub(super) fn ellipse(&mut self, x: i32, y: i32, st: i32, end: i32, rx: i32, ry: i32) {
        let color = self.color;
        Self::ellipse_pixels(st, end, rx, ry, |dx, dy| self.plot(x + dx, y + dy, color));
        if self.thick {
            self.thick = false;
            if rx > 1 && ry > 1 {
                self.ellipse(x, y, st, end, rx - 1, ry - 1);
            }
            self.ellipse(x, y, st, end, rx + 1, ry + 1);
            self.thick = true;
        }
    }

    fn scan_ellipse(x: i32, y: i32, st: i32, end: i32, rx: i32, ry: i32, rows: &mut Rows) {
        Self::ellipse_pixels(st, end, rx, ry, |dx, dy| rows.add(x + dx, y + dy));
    }

    /// BGI's own fill of a small or thick-edged whole ellipse.
    fn scan_full_ellipse(x: i32, y: i32, rx: i32, ry: i32, rows: &mut Rows) {
        let (rx, ry) = (i64::from(rx.clamp(1, MAX_RADIUS)), i64::from(ry.clamp(1, MAX_RADIUS)));
        let bigger = rx.max(ry);
        let scaled = bigger * bigger * 100;
        let step = scaled / rx / rx;
        let step_constant = scaled / ry / ry;
        let temp = step_constant * ry;
        let (mut ex, mut ey) = (0i64, ry);
        let mut error = temp * ry - scaled;
        let mut delta = 2 * temp;
        let mut acc = 0;
        let mut plot = |ex: i64, ey: i64| {
            let (ex, ey) = (ex as i32, ey as i32);
            for (sx, sy) in [(1, -1), (-1, -1), (-1, 1), (1, 1)] {
                rows.add(x + sx * ex, y + sy * ey);
            }
        };
        plot(ex, ey);
        let mut inc = acc + step;
        let mut threshold = delta - step_constant;
        if 2 * error + 2 * inc >= threshold {
            ey -= 1;
            error -= threshold;
            delta = threshold - step_constant;
        }
        ex += 1;
        error += inc;
        acc = inc + step;
        while acc < delta {
            plot(ex, ey);
            inc = acc + step;
            threshold = delta - step_constant;
            if 2 * error + 2 * inc >= threshold {
                ey -= 1;
                error -= threshold;
                delta = threshold - step_constant;
            }
            ex += 1;
            error += inc;
            acc = inc + step;
        }
        while ey >= 0 {
            plot(ex, ey);
            inc = acc + step;
            threshold = delta - step_constant;
            if inc / 2 + error <= threshold {
                ex += 1;
                error += inc;
                acc = inc + step;
            }
            ey -= 1;
            error -= threshold;
            delta = threshold - step_constant;
        }
    }

    /// Fill each row from its leftmost pixel to its rightmost.
    fn fill_rows(&mut self, rows: &mut Rows) {
        let last = HEIGHT as i32;
        for (y, row) in rows.rows() {
            if y >= last || row.is_empty() {
                continue;
            }
            let (min, max) = row.iter().fold((i32::MAX, i32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
            self.bar(min, y, max, y);
        }
    }

    /// Plot every pixel collected, in the color.
    fn draw_rows(&mut self, rows: &mut Rows) {
        let color = self.color;
        let mut pixels = Vec::new();
        for (y, row) in rows.rows() {
            row.dedup();
            pixels.extend(row.iter().map(|&x| (x, y)));
        }
        for (x, y) in pixels {
            self.plot(x, y, color);
        }
    }

    /// `o`: a filled ellipse, its outline in the color.
    pub(super) fn fill_ellipse(&mut self, x: i32, y: i32, rx: i32, ry: i32) {
        let mut rows = Rows::new();
        let sweep = self.thick && self.fill_color != 0 && self.line_style == 0xFFFF;
        if sweep || rx <= 7 && ry <= 3 {
            Self::scan_full_ellipse(x, y, rx, ry, &mut rows);
        } else {
            Self::scan_ellipse(x, y, 0, 360, rx, ry, &mut rows);
        }
        self.fill_rows(&mut rows);
        if sweep {
            // A thick edge: BGI sweeps a thick line round it, a degree at
            // a time.
            let mut previous = angle_point(0, rx, ry);
            let (mut drew, mut capped) = (false, false);
            for angle in 1..=360 {
                let current = angle_point(angle, rx, ry);
                if current != previous {
                    self.solid_line(x + previous.0, y + previous.1, x + current.0, y + current.1, 3);
                    previous = current;
                    (drew, capped) = (true, false);
                } else if drew && !capped {
                    self.solid_line(x + current.0, y + current.1, x + current.0, y + current.1, 3);
                    capped = true;
                }
            }
        } else {
            self.draw_rows(&mut rows);
        }
    }

    /// `I`, `i`: a pie slice, filled, its arc and sides in the color.
    pub(super) fn pie(&mut self, x: i32, y: i32, st: i32, end: i32, rx: i32, ry: i32) {
        let center = (x, y);
        let at = |angle: i32| {
            let (dx, dy) = angle_point(angle, rx, ry);
            (x + dx, y + dy)
        };
        let (start, stop) = (at(st), at(end));
        let solid = self.line_style == 0xFFFF;
        let thick = self.thick;
        if !solid {
            self.thick = false;
        }
        let mut rows = Rows::new();
        Self::scan_ellipse(x, y, st, end, rx, ry, &mut rows);
        let fill_start = closest_point(&rows, center, start, arc_limit(rx, ry, st));
        let fill_stop = closest_point(&rows, center, stop, arc_limit(rx, ry, end));
        scan_edge(center, fill_start, &mut rows);
        scan_edge(center, fill_stop, &mut rows);
        if self.fill != [0; 8] {
            self.fill_rows(&mut rows);
        }
        if solid {
            let mut rows = Rows::new();
            Self::scan_ellipse(x, y, st, end, rx, ry, &mut rows);
            self.draw_rows(&mut rows);
            let width = if thick { 3 } else { 1 };
            self.solid_line(x, y, start.0, start.1, width);
            self.solid_line(x, y, stop.0, stop.1, width);
        } else {
            self.thick = thick;
            self.line(x, y, start.0, start.1);
            self.line(x, y, stop.0, stop.1);
        }
    }

    /// `B`: a rectangle in the fill pattern (the pattern is the screen's,
    /// so neighbouring bars line up).
    pub(super) fn bar(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        let (vw, vh) = self.view_size();
        let (l, r) = (x0.min(x1).max(0), x0.max(x1).min(vw - 1));
        let (t, b) = (y0.min(y1).max(0), y0.max(y1).min(vh - 1));
        for y in t..=b {
            for x in l..=r {
                self.fill_at(x, y);
            }
        }
    }

    /// `p`: a filled polygon, outlined unless the color is black. BGI
    /// draws nothing if its first point is off the viewport.
    pub(super) fn fill_polygon(&mut self, pts: &[(i32, i32)]) {
        let (vw, vh) = self.view_size();
        let Some(&first) = pts.first() else { return };
        if pts.len() < 2 || first.0 < 0 || first.1 < 0 || first.0 >= vw || first.1 >= vh {
            return;
        }
        self.fill_area(pts);
        if self.color != 0 {
            self.polyline(pts, true);
        }
    }

    /// A polygon's inside in the fill pattern, BGI's way: an edge's end
    /// rows are counted on its lower side.
    pub(super) fn fill_area(&mut self, pts: &[(i32, i32)]) {
        let Some(&first) = pts.first() else { return };
        let mut rows = Rows::new();
        for w in pts.windows(2) {
            scan_line(w[0], w[1], &mut rows, false);
        }
        scan_line(pts[pts.len() - 1], first, &mut rows, false);
        if self.fill != [0; 8] {
            let mut runs = Vec::new();
            for (y, row) in rows.rows() {
                row.sort_unstable();
                runs.extend(row.as_chunks::<2>().0.iter().map(|&[a, b]| (a, b, y)));
            }
            for (a, b, y) in runs {
                self.bar(a, y, b, y);
            }
        }
    }

    /// `Z`: a Bezier curve through `n` straight pieces, its points cut to
    /// whole pixels as RIPterm cuts them.
    pub(super) fn bezier(&mut self, p: [(i32, i32); 4], n: i32) {
        let n = n.clamp(1, 1024);
        let mut pts = vec![p[0]];
        for step in 1..n {
            let tf = f64::from(step) / f64::from(n);
            let tr = f64::from(n - step) / f64::from(n);
            let at = |c: fn(&(i32, i32)) -> i32| {
                tr.powi(3) * f64::from(c(&p[0]))
                    + 3.0 * tf * tr * tr * f64::from(c(&p[1]))
                    + 3.0 * tf * tf * tr * f64::from(c(&p[2]))
                    + tf.powi(3) * f64::from(c(&p[3]))
            };
            pts.push((at(|q| q.0) as i32, at(|q| q.1) as i32));
        }
        pts.push(p[3]);
        self.polyline(&pts, false);
    }

    /// The fill pattern's pixel at (x, y), as a flood fill paints it.
    fn flood_pixel(&mut self, x: i32, y: i32) {
        self.fill_at(x, y);
    }

    /// `F`: flood the area round (x, y) out to the `edge` color with the
    /// fill pattern, as RIPterm's BGI does: rows are filled from the left,
    /// and only the pattern's set pixels look above and below, which is
    /// why a fill can stop short of corners.
    pub(super) fn flood(&mut self, x: i32, y: i32, edge: u8) {
        if self.user_fill && edge == 0 {
            return self.flood_directional(x, y, edge);
        }
        let (vw, vh) = self.view_size();
        if x < 0 || y < 0 || x >= vw || y >= vh || self.get(x, y) == Some(edge) {
            return;
        }
        let v = self.view;
        let mut visited = vec![false; (vw * vh) as usize];
        let index = |x: i32, y: i32| (x >= 0 && y >= 0 && x < vw && y < vh).then(|| (y * vw + x) as usize);
        let mut stack = vec![(x, y, y)];
        while let Some((x, y, origin)) = stack.pop() {
            if self.get(x, y).is_none_or(|c| c == edge) || index(x, y).is_some_and(|i| visited[i]) {
                continue;
            }
            let mut left = x;
            while left > 0 {
                let next = left - 1;
                if self.get(next, y) == Some(edge) || index(next, y).is_some_and(|i| visited[i]) {
                    break;
                }
                left = next;
            }
            let row = self.fill[(v.y0 as i32 + y).rem_euclid(8) as usize];
            let zero = row == 0;
            let (mut above, mut below) = (false, false);
            let mut cx = left;
            while cx < vw {
                if self.get(cx, y) == Some(edge) || index(cx, y).is_none_or(|i| visited[i]) {
                    break;
                }
                let set = row & (0x80 >> (v.x0 as i32 + cx).rem_euclid(8)) != 0;
                self.flood_pixel(cx, y);
                if let Some(i) = index(cx, y) {
                    visited[i] = true;
                }
                if !zero && set {
                    for (ny, active) in [(y - 1, &mut above), (y + 1, &mut below)] {
                        if ny < 0 || ny >= vh || ny == origin && zero {
                            continue;
                        }
                        let pixel = self.get(cx, ny);
                        let seen = index(cx, ny).is_none_or(|i| visited[i]);
                        if *active {
                            if pixel == Some(edge) {
                                *active = false;
                            }
                        } else if cx > 0 && cx < vw - 1 && pixel != Some(edge) && !seen {
                            *active = true;
                            stack.push((cx, ny, y));
                        }
                    }
                }
                cx += 1;
            }
        }
    }

    /// A user pattern flooded out to black: RIPterm's other fill, which
    /// remembers which way it was going.
    fn flood_directional(&mut self, x: i32, y: i32, edge: u8) {
        let (vw, vh) = self.view_size();
        if x < 0 || y < 0 || x >= vw || y >= vh || self.get(x, y) == Some(edge) {
            return;
        }
        let v = self.view;
        let pattern = self.fill;
        let fill_color = self.fill_color;
        let expected_at = |x: i32, y: i32| {
            let row = pattern[(v.y0 as i32 + y).rem_euclid(8) as usize];
            if row & (0x80 >> (v.x0 as i32 + x).rem_euclid(8)) != 0 { fill_color } else { 0 }
        };
        let mut stack = vec![(x, y, 0i32)];
        let mut found_directional = false;
        let (mut prev_y, mut prev_left, mut prev_right) = (y, x, x);
        while let Some((sx, sy, direction)) = stack.pop() {
            if self.get(sx, sy).is_none_or(|c| c == edge) {
                continue;
            }
            let mut right = sx;
            while right < vw && self.get(right, sy) != Some(edge) {
                self.flood_pixel(right, sy);
                right += 1;
            }
            let right_edge = right - 1;
            let mut left = sx - 1;
            while left >= 0 && self.get(left, sy) != Some(edge) {
                self.flood_pixel(left, sy);
                left -= 1;
            }
            let left_edge = left + 1;
            let (mut up, mut down) = (true, true);
            if direction > 0 {
                up = false;
            } else if direction < 0 {
                down = false;
            } else if !found_directional && left_edge >= prev_left && right_edge <= prev_right {
                if prev_y + 1 == sy {
                    up = false;
                } else if prev_y - 1 == sy {
                    down = false;
                }
            }
            for (ny, dir, enabled) in [(sy - 1, -1, up), (sy + 1, 1, down)] {
                if !enabled || ny < 0 || ny >= vh {
                    continue;
                }
                let row = pattern[(v.y0 as i32 + ny).rem_euclid(8) as usize];
                let mut in_span = false;
                let scan_left = if left_edge == 0 { left_edge + 1 } else { left_edge };
                let scan_right = if right_edge == vw - 1 { right_edge - 1 } else { right_edge };
                let mut cx = scan_left;
                loop {
                    let pixel = self.get(cx, ny);
                    if pixel == Some(edge) {
                        in_span = false;
                    } else if !in_span {
                        if row == 0 || fill_color == 0 {
                            if stack.len() < 492 {
                                stack.push((cx, ny, dir));
                                found_directional = true;
                            }
                            in_span = true;
                        } else if pixel != Some(expected_at(cx, ny)) {
                            if stack.len() < 492 {
                                stack.push((cx, ny, 0));
                            }
                            in_span = true;
                        }
                    }
                    if cx >= scan_right {
                        break;
                    }
                    cx += 1;
                }
            }
            (prev_y, prev_left, prev_right) = (sy, left_edge, right_edge);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trig_and_metric_are_bgis() {
        assert_eq!(angle_point(0, 100, 77), (100, 0));
        assert_eq!(angle_point(90, 100, 77), (0, -77));
        assert_eq!(angle_point(180, 100, 77), (-100, 0));
        // The metric grows counter-clockwise from three o'clock.
        let m: Vec<i32> = [0, 45, 90, 135, 180, 225, 270, 315].iter().map(|&a| arc_limit(100, 77, a)).collect();
        assert!(m.windows(2).all(|w| w[0] < w[1]), "{m:?}");
        assert_eq!(circle_ry(100), 77);
    }
}
