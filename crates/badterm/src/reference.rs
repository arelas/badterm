//! How pictures were drawn before only the changed rows were (0.4.17), one
//! pass at a time over all of it: what [`crate::render`] and [`crate::crt`]
//! must still match to the pixel.

use crate::crt::{Curvature, Glow, Scanlines, VIGNETTE, tests::box_blur, tint};
use crate::render::taps;
use badterm_core::dialer::CrtMode;

/// Blend two 0RGB pixels: `w`/256 of `a`, the rest `b`.
fn mix(a: u32, b: u32, w: u32) -> u32 {
    let ch = |shift: u32| {
        let (ca, cb) = ((a >> shift) & 0xFF, (b >> shift) & 0xFF);
        ((ca * w + cb * (256 - w)) / 256) << shift
    };
    ch(16) | ch(8) | ch(0)
}

fn par_rows(region: &mut [u32], _: usize, rows: usize, _: usize, f: impl Fn(usize, &mut [u32], usize)) {
    f(0, region, rows);
}

fn blur5(src: &[u32], dst: &mut [u32], w: usize, h: usize, horizontal: bool) {
    box_blur(src, dst, w, h, 2, horizontal);
}

pub fn scale_into(
    src: &[u32],
    nw: usize,
    nh: usize,
    out: &mut [u32],
    stride: usize,
    rect: (usize, usize, usize, usize),
) {
    let (ox, oy, dw, dh) = rect;
    if dw == 0 || dh == 0 || nw == 0 || nh == 0 {
        return;
    }
    let region = &mut out[oy * stride..(oy + dh - 1) * stride + ox + dw];
    if dw >= nw && dh >= nh {
        let xs = taps(nw, dw);
        let ys = taps(nh, dh);
        par_rows(region, stride, dh, dw, |first, band, rows| {
            // A row lying wholly within the same frame row as the one
            // before it is a copy of it.
            let mut prev: Option<(usize, usize)> = None;
            for r in 0..rows {
                let (sy, wy) = ys[first + r];
                let at = r * stride + ox;
                if wy == 256
                    && let Some((psy, pat)) = prev
                    && psy == sy
                {
                    band.copy_within(pat..pat + dw, at);
                    continue;
                }
                let row0 = &src[sy * nw..][..nw];
                let row1 = &src[(sy + 1).min(nh - 1) * nw..][..nw];
                let dst = &mut band[at..at + dw];
                for (d, &(sx, wx)) in dst.iter_mut().zip(&xs) {
                    let x1 = (sx + 1).min(nw - 1);
                    *d = if wy == 256 {
                        if wx == 256 { row0[sx] } else { mix(row0[sx], row0[x1], wx) }
                    } else {
                        let top = if wx == 256 { row0[sx] } else { mix(row0[sx], row0[x1], wx) };
                        let bottom = if wx == 256 { row1[sx] } else { mix(row1[sx], row1[x1], wx) };
                        mix(top, bottom, wy)
                    };
                }
                prev = (wy == 256).then_some((sy, at));
            }
        });
        return;
    }
    let xmap: Vec<usize> = (0..dw).map(|dx| dx * nw / dw).collect();
    par_rows(region, stride, dh, dw, |first, band, rows| {
        for r in 0..rows {
            let row = &src[((first + r) * nh / dh) * nw..][..nw];
            let dst = &mut band[r * stride + ox..][..dw];
            for (d, &sx) in dst.iter_mut().zip(&xmap) {
                *d = row[sx];
            }
        }
    });
}

#[derive(Default)]
pub struct Crt {
    key: (usize, usize, usize, usize, usize),
    map: Vec<u32>,
    shade: Vec<u16>,
    lit: Vec<u32>,
    blur: Vec<u32>,
    tmp: Vec<u32>,
    flat: Vec<u32>,
}

impl Crt {
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        mode: CrtMode,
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
        let (ox, oy, dw, dh) = rect;
        self.lit.clear();
        match tint(mode) {
            Some(tint) => self.lit.extend(native.iter().map(|&px| monochrome(px, tint))),
            None => self.lit.extend_from_slice(native),
        }
        if glow != Glow::Off {
            self.glow(nw, nh, glow.amount());
        }

        self.flat.resize(dw * dh, 0);
        scale_into(&self.lit, nw, nh, &mut self.flat, dw, (0, 0, dw, dh));

        let key = (nw, nh, dw, dh, scanlines as usize * 8 + curvature as usize);
        if key != self.key || self.map.len() != dw * dh {
            self.build(nh, dw, dh, scanlines.depth(), curvature.amount());
            self.key = key;
        }
        if dw == 0 || dh == 0 {
            return;
        }
        let (map, shade, flat) = (&self.map, &self.shade, &self.flat);
        let region = &mut out[oy * stride..(oy + dh - 1) * stride + ox + dw];
        par_rows(region, stride, dh, dw, |first, band, rows| {
            for r in 0..rows {
                let y = first + r;
                let row = &mut band[r * stride + ox..][..dw];
                let (map, shade) = (&map[y * dw..][..dw], &shade[y * dw..][..dw]);
                for ((d, &m), &s) in row.iter_mut().zip(map).zip(shade) {
                    *d = if m == u32::MAX { 0 } else { brighten(flat[m as usize], s as u32) };
                }
            }
        });
    }

    /// Add the glow: what a blurred copy of `lit` has beyond `lit` itself.
    fn glow(&mut self, w: usize, h: usize, amount: u32) {
        self.blur.clone_from(&self.lit);
        self.tmp.resize(w * h, 0);
        // Two box blurs approximate a Gaussian.
        for _ in 0..2 {
            blur5(&self.blur, &mut self.tmp, w, h, true);
            blur5(&self.tmp, &mut self.blur, w, h, false);
        }
        for (px, &b) in self.lit.iter_mut().zip(&self.blur) {
            let ch = |s: u32| {
                let (own, spread) = ((*px >> s) & 0xFF, (b >> s) & 0xFF);
                let v = own + spread.saturating_sub(own) * amount / 256;
                v.min(255) << s
            };
            *px = ch(16) | ch(8) | ch(0);
        }
    }

    /// Precompute where each output pixel samples from and how bright it is.
    fn build(&mut self, nh: usize, dw: usize, dh: usize, depth: f64, curve: f64) {
        self.map.resize(dw * dh, 0);
        self.shade.resize(dw * dh, 0);
        // Scanlines need about two output pixels per frame pixel to read as
        // lines rather than as moiré: full depth from twice the size.
        let scale_y = dh as f64 / nh as f64;
        let depth = ((scale_y - 1.2) / 0.8).clamp(0.0, 1.0) * depth;
        // Edges fade out over a couple of pixels, for a smooth curve.
        let fade_px = 2.0;
        for y in 0..dh {
            let v = (y as f64 + 0.5) / dh as f64 * 2.0 - 1.0;
            for x in 0..dw {
                let u = (x as f64 + 0.5) / dw as f64 * 2.0 - 1.0;
                // Barrel distortion: points move outward more toward the
                // corners, so the picture bulges and its edges curve.
                let su = u * (1.0 + curve * v * v);
                let sv = v * (1.0 + curve * u * u);
                let i = y * dw + x;
                let edge = (1.0 - su.abs()) * dw as f64 / 2.0;
                let edge = edge.min((1.0 - sv.abs()) * dh as f64 / 2.0);
                if edge <= 0.0 {
                    self.map[i] = u32::MAX;
                    self.shade[i] = 0;
                    continue;
                }
                let fx = ((su + 1.0) / 2.0 * dw as f64).clamp(0.0, dw as f64 - 1.0);
                let fy = ((sv + 1.0) / 2.0 * dh as f64).clamp(0.0, dh as f64 - 1.0);
                self.map[i] = (fy as usize * dw + fx as usize) as u32;
                // Brightest mid-row, darkest between rows.
                let t = (fy + 0.5) / scale_y;
                let scan = 1.0 - depth * (std::f64::consts::PI * t).cos().powi(2);
                let vignette = 1.0 - VIGNETTE * (su * su + sv * sv) / 2.0;
                let fade = (edge / fade_px).min(1.0);
                // Rows show at their true brightness; the scanlines only darken
                // between them, as on a real tube.
                self.shade[i] = (scan * vignette * fade * 256.0).round().clamp(0.0, 256.0) as u16;
            }
        }
    }
}

/// Monochrome: the pixel's brightness, in the phosphor's color.
fn monochrome(px: u32, (r, g, b): (u32, u32, u32)) -> u32 {
    let luma = (((px >> 16) & 0xFF) * 77 + ((px >> 8) & 0xFF) * 150 + (px & 0xFF) * 29) >> 8;
    // A little gamma lift, so dark-gray text stays readable.
    static LIFT: std::sync::LazyLock<[u32; 256]> =
        std::sync::LazyLock::new(|| std::array::from_fn(|i| ((i as f64 / 255.0).powf(0.8) * 255.0) as u32));
    let l = LIFT[luma.min(255) as usize];
    ((r * l / 255) << 16) | ((g * l / 255) << 8) | (b * l / 255)
}

/// Scale a pixel's brightness by `s`/256, saturating.
fn brighten(px: u32, s: u32) -> u32 {
    let ch = |shift: u32| ((((px >> shift) & 0xFF) * s / 256).min(255)) << shift;
    ch(16) | ch(8) | ch(0)
}
