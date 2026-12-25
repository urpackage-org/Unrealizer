// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! CPU compositing for photo mode: backgrounds, contact shadow, outline,
//! bloom, colour grades, vignette, grain and text/logo overlays.
//!
//! Images are premultiplied RGBA in sRGB-encoded 0..1 floats, so gradients
//! and grades behave the way they look in a paint program.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use anyhow::Context;
use glam::{Mat4, Vec3, Vec4};
use rayon::prelude::*;

use super::cinematic::{agx_tonemap, ToneMap};
use super::{Anchor, Background, Look, Overlay, PhotoSettings, Rgb};
use crate::camera::OrbitCamera;
use crate::render::Lighting;

/// A premultiplied RGBA image.
#[derive(Debug, Clone)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub px: Vec<[f32; 4]>,
}

pub(crate) fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(c: f32) -> f32 {
    let c = c.max(0.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Cheap stable per-pixel noise in 0..1.
fn hash(x: u32, y: u32, seed: u32) -> f32 {
    let mut h =
        x.wrapping_mul(0x8da6_b343) ^ y.wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0xffff) as f32 / 65535.0
}

impl Canvas {
    pub fn new(width: u32, height: u32, fill: [f32; 4]) -> Self {
        Canvas {
            width,
            height,
            px: vec![fill; width as usize * height as usize],
        }
    }

    /// From the GPU capture (premultiplied linear light in sRGB bytes),
    /// box-downsampled by `ss` in linear light.
    pub fn from_premultiplied(raw: &[u8], width: u32, height: u32, ss: u32) -> Self {
        let lut: Vec<f32> = (0..256).map(|i| srgb_to_linear(i as f32 / 255.0)).collect();
        let (ow, oh) = (width / ss, height / ss);
        let inv = 1.0 / (ss * ss) as f32;
        let mut px = vec![[0f32; 4]; ow as usize * oh as usize];
        par_rows(&mut px, ow as usize, |y, row| {
            let y = y as u32;
            for (x, out) in row.iter_mut().enumerate() {
                let x = x as u32;
                let mut acc = [0f32; 4];
                for sy in 0..ss {
                    let row = ((y * ss + sy) * width + x * ss) as usize * 4;
                    for sx in 0..ss as usize {
                        let p = &raw[row + sx * 4..row + sx * 4 + 4];
                        acc[0] += lut[p[0] as usize];
                        acc[1] += lut[p[1] as usize];
                        acc[2] += lut[p[2] as usize];
                        acc[3] += p[3] as f32 / 255.0;
                    }
                }
                let a = acc[3] * inv;
                *out = if a <= 1e-5 {
                    [0.0; 4]
                } else {
                    let s = |c: f32| linear_to_srgb(c * inv / a).min(1.0) * a;
                    [s(acc[0]), s(acc[1]), s(acc[2]), a]
                };
            }
        });
        Canvas {
            width: ow,
            height: oh,
            px,
        }
    }

    /// From an `Rgba16Float` HDR GPU capture (premultiplied linear light),
    /// box-downsampled by `ss` in linear light without clipping above `1.0`.
    pub fn from_hdr_premultiplied(raw: &[[f32; 4]], width: u32, height: u32, ss: u32) -> Self {
        let (ow, oh) = (width / ss, height / ss);
        let inv = 1.0 / (ss * ss) as f32;
        let mut px = vec![[0f32; 4]; ow as usize * oh as usize];
        par_rows(&mut px, ow as usize, |y, row| {
            let y = y as u32;
            for (x, out) in row.iter_mut().enumerate() {
                let x = x as u32;
                let mut acc = [0f32; 4];
                for sy in 0..ss {
                    let row = ((y * ss + sy) * width + x * ss) as usize;
                    for sx in 0..ss as usize {
                        let p = raw[row + sx];
                        acc[0] += p[0].max(0.0);
                        acc[1] += p[1].max(0.0);
                        acc[2] += p[2].max(0.0);
                        acc[3] += p[3].clamp(0.0, 1.0);
                    }
                }
                let a = (acc[3] * inv).clamp(0.0, 1.0);
                *out = if a <= 1e-5 {
                    [0.0; 4]
                } else {
                    [acc[0] * inv, acc[1] * inv, acc[2] * inv, a]
                };
            }
        });
        Canvas {
            width: ow,
            height: oh,
            px,
        }
    }

    fn idx(&self, x: u32, y: u32) -> usize {
        (y * self.width + x) as usize
    }

    /// `top` over `self` (same size).
    pub fn over(&mut self, top: &Canvas) {
        self.px.par_iter_mut().zip(&top.px).for_each(|(d, s)| {
            let k = 1.0 - s[3];
            *d = [0, 1, 2, 3].map(|i| s[i] + d[i] * k);
        });
    }

    /// Blend a straight colour at `alpha` onto one pixel.
    fn blend(&mut self, x: i32, y: i32, color: [f32; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha <= 0.0 {
            return;
        }
        let i = self.idx(x as u32, y as u32);
        blend_px(&mut self.px[i], color, alpha);
    }

    /// Unpremultiply, dither and quantise.
    pub fn to_image(&self) -> image::RgbaImage {
        let mut out = image::RgbaImage::new(self.width, self.height);
        let w = self.width as usize;
        if w == 0 {
            return out;
        }
        out.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let s = self.px[y * w + x];
                let a = s[3].clamp(0.0, 1.0);
                let dither = hash(x as u32, y as u32, 7) - 0.5;
                let q = |c: f32| ((c * 255.0 + dither).round()).clamp(0.0, 255.0) as u8;
                p.copy_from_slice(&if a <= 1e-5 {
                    [0, 0, 0, 0]
                } else {
                    [
                        q(s[0] / a),
                        q(s[1] / a),
                        q(s[2] / a),
                        (a * 255.0).round() as u8,
                    ]
                });
            }
        });
        out
    }
}

/// Blend a straight colour at `alpha` onto one premultiplied pixel.
fn blend_px(d: &mut [f32; 4], color: [f32; 3], alpha: f32) {
    if alpha <= 0.0 {
        return;
    }
    let a = alpha.min(1.0);
    for c in 0..3 {
        d[c] = color[c] * a + d[c] * (1.0 - a);
    }
    d[3] = a + d[3] * (1.0 - a);
}

/// Run `f(y, row)` for every `w`-wide row of `buf`, spread over the CPU cores.
/// Each row is touched by one thread only, so results match a plain loop.
fn par_rows<T: Send>(buf: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    if w == 0 {
        return;
    }
    buf.par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| f(y, row));
}

/// Separable box blur, three passes (close to a Gaussian).
fn box_blur<const N: usize>(buf: &mut [[f32; N]], w: usize, h: usize, radius: usize) {
    if radius == 0 || w == 0 || h == 0 {
        return;
    }
    // Columns are blurred as rows of a transposed copy, so both passes can
    // run one line per thread; the arithmetic per line is unchanged.
    let mut cols = vec![[0f32; N]; w * h];
    for _ in 0..3 {
        buf.par_chunks_mut(w).for_each_init(
            || vec![[0f32; N]; w],
            |tmp, line| blur_line(line, 0, 1, w, radius, tmp),
        );
        transpose(buf, &mut cols, w, h);
        cols.par_chunks_mut(h).for_each_init(
            || vec![[0f32; N]; h],
            |tmp, line| blur_line(line, 0, 1, h, radius, tmp),
        );
        transpose(&cols, buf, h, w);
    }
}

/// Transpose `src` (`h` rows of `w`) into `dst` (`w` rows of `h`), in cache-sized tiles.
fn transpose<T: Copy + Send + Sync>(src: &[T], dst: &mut [T], w: usize, h: usize) {
    const TILE: usize = 32;
    dst.par_chunks_mut(h * TILE)
        .enumerate()
        .for_each(|(band, out)| {
            let x0 = band * TILE;
            let rows = out.len() / h;
            for y0 in (0..h).step_by(TILE) {
                for x in x0..x0 + rows {
                    for y in y0..(y0 + TILE).min(h) {
                        out[(x - x0) * h + y] = src[y * w + x];
                    }
                }
            }
        });
}

fn blur_line<const N: usize>(
    buf: &mut [[f32; N]],
    start: usize,
    stride: usize,
    len: usize,
    r: usize,
    tmp: &mut [[f32; N]],
) {
    let at = |i: isize| start + (i.clamp(0, len as isize - 1) as usize) * stride;
    let norm = 1.0 / (2 * r + 1) as f32;
    let mut sum = [0f32; N];
    for i in -(r as isize)..=(r as isize) {
        let v = buf[at(i)];
        for c in 0..N {
            sum[c] += v[c];
        }
    }
    for (i, slot) in tmp.iter_mut().enumerate().take(len) {
        *slot = sum.map(|s| s * norm);
        let add = buf[at(i as isize + r as isize + 1)];
        let sub = buf[at(i as isize - r as isize)];
        for c in 0..N {
            sum[c] += add[c] - sub[c];
        }
    }
    for (i, v) in tmp.iter().enumerate().take(len) {
        buf[start + i * stride] = *v;
    }
}

/// Euclidean distance (pixels) from each pixel to the nearest `inside` one
/// (Felzenszwalb & Huttenlocher).
fn distance_field(inside: &[bool], w: usize, h: usize) -> Vec<f32> {
    const INF: f32 = 1e12;
    let mut grid: Vec<f32> = inside.iter().map(|&b| if b { 0.0 } else { INF }).collect();
    let n = w.max(h);
    let (mut f, mut d) = (vec![0f32; n], vec![0f32; n]);
    let (mut v, mut z) = (vec![0usize; n], vec![0f32; n + 1]);
    let mut pass = |grid: &mut [f32], start: usize, stride: usize, len: usize| {
        for i in 0..len {
            f[i] = grid[start + i * stride];
        }
        let mut k = 0;
        v[0] = 0;
        z[0] = -INF;
        z[1] = INF;
        for q in 1..len {
            let mut s;
            loop {
                let p = v[k];
                s = ((f[q] + (q * q) as f32) - (f[p] + (p * p) as f32)) / (2.0 * (q - p) as f32);
                if s <= z[k] && k > 0 {
                    k -= 1;
                } else {
                    break;
                }
            }
            if s <= z[k] {
                // k == 0 and the new parabola wins everywhere.
                v[0] = q;
                z[1] = INF;
                continue;
            }
            k += 1;
            v[k] = q;
            z[k] = s;
            z[k + 1] = INF;
        }
        k = 0;
        for (q, dst) in d.iter_mut().enumerate().take(len) {
            while z[k + 1] < q as f32 {
                k += 1;
            }
            let p = v[k];
            let dq = q as f32 - p as f32;
            *dst = dq * dq + f[p];
        }
        for i in 0..len {
            grid[start + i * stride] = d[i];
        }
    };
    for x in 0..w {
        pass(&mut grid, x, w, h);
    }
    for y in 0..h {
        pass(&mut grid, y * w, 1, w);
    }
    grid.iter().map(|d| d.sqrt()).collect()
}

/// A loaded panorama: linear RGB plus what it says about the lighting.
pub struct Hdri {
    width: u32,
    height: u32,
    px: Vec<[f32; 3]>,
    sky: [f32; 3],
    ground: [f32; 3],
    mean: f32,
    /// Brightest region: (u, v, linear colour).
    sun: (f32, f32, [f32; 3]),
}

impl Hdri {
    fn load(path: &Path) -> anyhow::Result<Self> {
        let img = image::open(path)
            .with_context(|| format!("reading panorama {}", path.display()))?
            .into_rgb32f();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let linear = matches!(ext.as_str(), "hdr" | "exr");
        let (width, height) = img.dimensions();
        let px: Vec<[f32; 3]> = img
            .pixels()
            .map(|p| {
                if linear {
                    p.0.map(|c| c.max(0.0))
                } else {
                    p.0.map(srgb_to_linear)
                }
            })
            .collect();
        // Light probe from a 64×32 average grid.
        let (gw, gh) = (64u32, 32u32);
        let mut grid = vec![([0f32; 3], 0u32); (gw * gh) as usize];
        for (i, c) in px.iter().enumerate() {
            let (x, y) = (i as u32 % width, i as u32 / width);
            let g = &mut grid[((y * gh / height) * gw + x * gw / width) as usize];
            for (acc, v) in g.0.iter_mut().zip(c) {
                *acc += v;
            }
            g.1 += 1;
        }
        let cells: Vec<[f32; 3]> = grid
            .iter()
            .map(|(s, n)| s.map(|v| v / (*n).max(1) as f32))
            .collect();
        let avg = |rows: std::ops::Range<u32>| {
            let mut acc = [0f32; 3];
            let mut n = 0.0;
            for y in rows {
                for x in 0..gw {
                    let c = cells[(y * gw + x) as usize];
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                    n += 1.0;
                }
            }
            acc.map(|v| v / n)
        };
        let sky = avg(0..gh / 2);
        let ground = avg(gh / 2..gh);
        let mean = (luma(sky) + luma(ground)) * 0.5;
        let (best, color) = cells
            .iter()
            .enumerate()
            .max_by(|a, b| luma(*a.1).total_cmp(&luma(*b.1)))
            .map(|(i, c)| (i as u32, *c))
            .unwrap_or((0, [1.0; 3]));
        let sun = (
            ((best % gw) as f32 + 0.5) / gw as f32,
            ((best / gw) as f32 + 0.5) / gh as f32,
            color,
        );
        Ok(Hdri {
            width,
            height,
            px,
            sky,
            ground,
            mean,
            sun,
        })
    }

    /// Bilinear lookup in linear light.
    fn sample(&self, u: f32, v: f32) -> [f32; 3] {
        let x = u.rem_euclid(1.0) * self.width as f32 - 0.5;
        let y = (v.clamp(0.0, 1.0) * self.height as f32 - 0.5).clamp(0.0, self.height as f32 - 1.0);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let w = self.width as i64;
        let at = |xi: i64, yi: i64| {
            let xi = xi.rem_euclid(w) as u32;
            let yi = (yi.clamp(0, self.height as i64 - 1)) as u32;
            self.px[(yi * self.width + xi) as usize]
        };
        let (x0, y0) = (x0 as i64, y0 as i64);
        let top = mix3(at(x0, y0), at(x0 + 1, y0), fx);
        let bottom = mix3(at(x0, y0 + 1), at(x0 + 1, y0 + 1), fx);
        mix3(top, bottom, fy)
    }

    /// Ambient from the sky and ground halves; the key from the sun when
    /// one stands out.
    pub fn light(&self, rig: &mut Lighting, rotation_deg: f32) {
        let k = 0.5 / self.mean.max(1e-4);
        let scale = |c: [f32; 3]| c.map(|v| (v * k).min(1.5));
        rig.sky = scale(self.sky);
        rig.ground = scale(self.ground);
        let (u, v, color) = self.sun;
        let sun_luma = luma(color);
        if sun_luma > self.mean * 3.0 {
            let phi = (u - 0.5 - rotation_deg / 360.0) * std::f32::consts::TAU;
            let theta = v * std::f32::consts::PI;
            rig.key_world = Some(Vec3::new(
                theta.sin() * phi.cos(),
                theta.sin() * phi.sin(),
                theta.cos(),
            ));
            rig.key_color = color.map(|c| c / sun_luma * 1.1);
        } else {
            let tint = scale(self.sky);
            let t = luma(tint).max(1e-4);
            rig.key_color = rig.key_color.map(|c| c * 0.7).map(|c| c.min(1.5));
            for (kc, s) in rig.key_color.iter_mut().zip(tint) {
                *kc *= 0.6 + 0.4 * s / t;
            }
        }
    }
}

type Stamp = (std::time::SystemTime, u64);

fn stamp(path: &Path) -> anyhow::Result<Stamp> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    Ok((meta.modified()?, meta.len()))
}

/// Images, panoramas and fonts by path, so live previews don't reload them.
#[derive(Default)]
pub struct Cache {
    images: HashMap<PathBuf, (Stamp, Arc<image::RgbaImage>)>,
    hdris: HashMap<PathBuf, (Stamp, Arc<Hdri>)>,
    fonts: HashMap<PathBuf, (Option<Stamp>, FontArc)>,
}

impl Cache {
    pub fn image(&mut self, path: &Path) -> anyhow::Result<Arc<image::RgbaImage>> {
        let current = stamp(path)?;
        if let Some((_, img)) = self.images.get(path).filter(|(old, _)| *old == current) {
            return Ok(img.clone());
        }
        let img = Arc::new(
            image::open(path)
                .with_context(|| format!("reading image {}", path.display()))?
                .into_rgba8(),
        );
        self.images
            .insert(path.to_path_buf(), (current, img.clone()));
        Ok(img)
    }

    pub fn hdri(&mut self, path: &Path) -> anyhow::Result<Arc<Hdri>> {
        let current = stamp(path)?;
        if let Some((_, h)) = self.hdris.get(path).filter(|(old, _)| *old == current) {
            return Ok(h.clone());
        }
        let h = Arc::new(Hdri::load(path)?);
        self.hdris.insert(path.to_path_buf(), (current, h.clone()));
        Ok(h)
    }

    fn font(&mut self, path: Option<&Path>) -> anyhow::Result<FontArc> {
        let key = path.map(Path::to_path_buf).unwrap_or_default();
        let current = path.map(stamp).transpose()?;
        if let Some((_, f)) = self.fonts.get(&key).filter(|(old, _)| *old == current) {
            return Ok(f.clone());
        }
        let font = match path {
            Some(p) => FontArc::try_from_vec(
                std::fs::read(p).with_context(|| format!("reading font {}", p.display()))?,
            )
            .with_context(|| format!("{} is not a TrueType/OpenType font", p.display()))?,
            None => FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT)
                .context("bundled font")?,
        };
        self.fonts.insert(key, (current, font.clone()));
        Ok(font)
    }
}

/// Bilinear sample of an RGBA8 image at pixel coords, premultiplied 0..1.
fn sample_image(img: &image::RgbaImage, x: f32, y: f32) -> [f32; 4] {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let (x, y) = (x - 0.5, y - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |xi: i64, yi: i64| {
        let p = img
            .get_pixel(xi.clamp(0, w - 1) as u32, yi.clamp(0, h - 1) as u32)
            .0;
        let a = p[3] as f32 / 255.0;
        [
            p[0] as f32 / 255.0 * a,
            p[1] as f32 / 255.0 * a,
            p[2] as f32 / 255.0 * a,
            a,
        ]
    };
    let (x0, y0) = (x0 as i64, y0 as i64);
    let lerp = |a: [f32; 4], b: [f32; 4], t: f32| [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * t);
    lerp(
        lerp(at(x0, y0), at(x0 + 1, y0), fx),
        lerp(at(x0, y0 + 1), at(x0 + 1, y0 + 1), fx),
        fy,
    )
}

fn background_blur_radius(blur: f32, w: u32, h: u32) -> usize {
    let r = (blur * h as f32 / 1080.0).round() as usize;
    r.min(4 * w.max(h) as usize)
}

/// Fill a canvas with the background.
pub fn background(
    bg: &Background,
    w: u32,
    h: u32,
    view_proj: Mat4,
    cache: &mut Cache,
) -> anyhow::Result<Canvas> {
    background_with_space(bg, w, h, view_proj, cache, false)
}

/// Fill a linear HDR canvas with the background (preserving unclipped HDRIs).
pub fn background_linear(
    bg: &Background,
    w: u32,
    h: u32,
    view_proj: Mat4,
    cache: &mut Cache,
) -> anyhow::Result<Canvas> {
    background_with_space(bg, w, h, view_proj, cache, true)
}

fn background_with_space(
    bg: &Background,
    w: u32,
    h: u32,
    view_proj: Mat4,
    cache: &mut Cache,
    linear: bool,
) -> anyhow::Result<Canvas> {
    let mut c = Canvas::new(w, h, [0.0; 4]);
    let to_space = |rgb: [f32; 3]| {
        if linear {
            rgb.map(srgb_to_linear)
        } else {
            rgb
        }
    };
    let opaque = |rgb: [f32; 3]| [rgb[0], rgb[1], rgb[2], 1.0];
    // Dither smooth ramps so 8-bit output doesn't band.
    let ramp = |x: u32, y: u32, rgb: [f32; 3]| {
        let n = (hash(x, y, 3) - 0.5) / if linear { 510.0 } else { 255.0 };
        opaque(rgb.map(|v| (v + n).max(0.0)))
    };
    match bg {
        Background::Transparent => {}
        Background::Solid { color } => c.px.fill(opaque(to_space(color.0))),
        Background::Gradient { top, bottom } => {
            let (top_c, bot_c) = (to_space(top.0), to_space(bottom.0));
            par_rows(&mut c.px, w as usize, |y, row| {
                let y = y as u32;
                let t = smoothstep(0.0, 1.0, (y as f32 + 0.5) / h as f32);
                let rgb = mix3(top_c, bot_c, t);
                for (x, p) in row.iter_mut().enumerate() {
                    *p = ramp(x as u32, y, rgb);
                }
            });
        }
        Background::Radial { center, edge } => {
            let (ctr_c, edge_c) = (to_space(center.0), to_space(edge.0));
            let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.45);
            let scale = 1.0 / (w.max(h) as f32 * 0.62);
            par_rows(&mut c.px, w as usize, |y, row| {
                let y = y as u32;
                for (x, p) in row.iter_mut().enumerate() {
                    let x = x as u32;
                    let (dx, dy) = ((x as f32 - cx) * scale, (y as f32 - cy) * scale);
                    let t = smoothstep(0.0, 1.0, (dx * dx + dy * dy).sqrt());
                    *p = ramp(x, y, mix3(ctr_c, edge_c, t));
                }
            });
        }
        Background::Image { path, blur } => {
            let img = cache.image(path)?;
            let scale = (w as f32 / img.width() as f32).max(h as f32 / img.height() as f32);
            let ox = (img.width() as f32 * scale - w as f32) * 0.5;
            let oy = (img.height() as f32 * scale - h as f32) * 0.5;
            par_rows(&mut c.px, w as usize, |y, row| {
                for (x, p) in row.iter_mut().enumerate() {
                    let mut s = sample_image(
                        &img,
                        (x as f32 + 0.5 + ox) / scale,
                        (y as f32 + 0.5 + oy) / scale,
                    );
                    if linear && s[3] > 1e-5 {
                        let a = s[3];
                        s[0] = srgb_to_linear(s[0] / a) * a;
                        s[1] = srgb_to_linear(s[1] / a) * a;
                        s[2] = srgb_to_linear(s[2] / a) * a;
                    }
                    *p = s;
                }
            });
            let r = background_blur_radius(*blur, w, h);
            box_blur(&mut c.px, w as usize, h as usize, r);
        }
        Background::Hdri {
            path,
            rotation,
            exposure,
            ..
        } => {
            let hdri = cache.hdri(path)?;
            let inv = view_proj.inverse();
            let gain = 2f32.powf(*exposure);
            let rot = rotation / 360.0;
            par_rows(&mut c.px, w as usize, |y, row| {
                let ny = 1.0 - (y as f32 + 0.5) / h as f32 * 2.0;
                for (x, p) in row.iter_mut().enumerate() {
                    let nx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
                    let near = inv * Vec4::new(nx, ny, 0.0, 1.0);
                    let far = inv * Vec4::new(nx, ny, 1.0, 1.0);
                    let d =
                        (far.truncate() / far.w - near.truncate() / near.w).normalize_or(Vec3::X);
                    let u = 0.5 + d.y.atan2(d.x) / std::f32::consts::TAU + rot;
                    let v = d.z.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;
                    let lin = hdri.sample(u, v);
                    *p = if linear {
                        opaque(lin.map(|l| (l * gain).max(0.0)))
                    } else {
                        opaque(lin.map(|l| linear_to_srgb(l * gain).min(1.0)))
                    };
                }
            });
        }
    }
    Ok(c)
}

/// Soft dark ellipse on the floor under the subject's bounds.
pub fn ground_shadow(canvas: &mut Canvas, view_proj: Mat4, bounds: (Vec3, Vec3), strength: f32) {
    let (lo, hi) = bounds;
    let center = Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z);
    let radius = (hi.x - lo.x).max(hi.y - lo.y) * 0.5 * 0.9;
    let (w, h) = (canvas.width as f32, canvas.height as f32);
    let to_px = |p: Vec3| {
        let clip = view_proj * p.extend(1.0);
        (clip.w > 0.0).then(|| {
            let n = clip.truncate() / clip.w;
            ((n.x + 1.0) * 0.5 * w, (1.0 - n.y) * 0.5 * h)
        })
    };
    let pts: Vec<(f32, f32)> = (0..32)
        .filter_map(|i| {
            let a = i as f32 / 32.0 * std::f32::consts::TAU;
            to_px(center + Vec3::new(a.cos(), a.sin(), 0.0) * radius)
        })
        .collect();
    if pts.len() < 32 {
        return; // camera under the floor
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (x, y) in &pts {
        x0 = x0.min(*x);
        y0 = y0.min(*y);
        x1 = x1.max(*x);
        y1 = y1.max(*y);
    }
    let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
    let (rx, ry) = (((x1 - x0) * 0.5).max(1.0), ((y1 - y0) * 0.5).max(1.0));
    let (minx, maxx) = (
        (cx - rx * 1.6).max(0.0) as u32,
        (cx + rx * 1.6).min(w - 1.0).max(0.0) as u32,
    );
    let (miny, maxy) = (
        (cy - ry * 1.6).max(0.0) as u32,
        (cy + ry * 1.6).min(h - 1.0).max(0.0) as u32,
    );
    for y in miny..=maxy {
        for x in minx..=maxx {
            let (dx, dy) = ((x as f32 + 0.5 - cx) / rx, (y as f32 + 0.5 - cy) / ry);
            let r2 = dx * dx + dy * dy;
            let a = strength.min(1.0)
                * 0.7
                * (-2.5 * r2).exp()
                * (1.0 - smoothstep(1.2, 1.6, r2.sqrt()));
            canvas.blend(x as i32, y as i32, [0.0; 3], a);
        }
    }
}

/// Depth bias for the floor's key shadow lookups.
pub const CAST_SHADOW_BIAS: f32 = 0.002;

/// The key light's shadow on the floor plane under the subject, softened
/// with a blur that widens away from the feet. `shadowed` holds, per canvas
/// pixel, how many of the 9 shadow map taps at the floor point are blocked
/// ([`crate::render::ViewportRenderer::floor_shadow`]).
pub fn cast_shadow(canvas: &mut Canvas, shadowed: &[u8], strength: f32) {
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    if shadowed.len() != w * h {
        return;
    }
    let mut mask: Vec<[f32; 1]> = shadowed
        .par_iter()
        .map(|&s| {
            let lit = (9 - s.min(9)) as f32;
            [1.0 - lit / 9.0]
        })
        .collect();
    let radius = (h / 300).max(2);
    box_blur(&mut mask, w, h, radius);
    box_blur(&mut mask, w, h, radius);
    let a = strength.min(1.0) * 0.55;
    canvas.px.par_iter_mut().zip(&mask).for_each(|(d, m)| {
        if m[0] > 0.0 {
            blend_px(d, [0.0; 3], m[0] * a);
        }
    });
}

/// Physical full-frame camera Depth of Field in linear HDR light, using a
/// 32-tap rotated Vogel disk gather parallelized across CPU cores.
#[allow(clippy::too_many_arguments)]
pub fn apply_dof_bokeh(
    canvas: &mut Canvas,
    depth_ndc: &[f32],
    camera: &OrbitCamera,
    focal_mm: f32,
    fstop: f32,
    focus_dist_uu: f32,
    meters_per_unit: f32,
) {
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    if w == 0 || h == 0 || depth_ndc.len() != w * h {
        return;
    }
    let (near, far) = camera.near_far();
    let denom = far - near;
    let eff_mpu = if focus_dist_uu > 1e-3 && focus_dist_uu * meters_per_unit < 0.35 {
        0.35 / focus_dist_uu
    } else {
        meters_per_unit
    };
    let f_dist_m = (focus_dist_uu * eff_mpu).max(0.35);
    let f_m = (focal_mm * 0.001).clamp(0.004, 0.5);
    let aperture_m = f_m / fstop.clamp(0.7, 22.0);
    let max_radius = (h as f32 * 0.030).clamp(8.0, 36.0);
    let coc_scale = (h as f32 / 24.0) * 0.5;
    let focus_denom_m = (f_dist_m - f_m).max(0.05);

    let mut view_z = vec![0f32; w * h];
    let mut coc = vec![0f32; w * h];
    for i in 0..(w * h) {
        let d = depth_ndc[i].clamp(0.0, 1.0);
        let z_uu = if d >= 0.999_99 {
            focus_dist_uu * 100.0
        } else {
            (near * far) / (far - d * denom).max(1e-5)
        };
        let d_m = (z_uu * eff_mpu).max(0.02);
        let coc_mm = ((aperture_m * f_m * (d_m - f_dist_m).abs()) / (d_m * focus_denom_m)) * 1000.0;
        view_z[i] = z_uu;
        coc[i] = (coc_mm * coc_scale).clamp(0.0, max_radius);
    }

    const TAPS: usize = 32;
    const GOLDEN: f32 = 2.399_963_2;
    // Tap offsets on the unit disk; each pixel rotates them by its own angle.
    let taps: [(f32, f32, f32); TAPS] = std::array::from_fn(|t| {
        let a = t as f32 * GOLDEN;
        (a.cos(), a.sin(), ((t as f32 + 0.5) / TAPS as f32).sqrt())
    });
    let src = &canvas.px;
    let mut dst = src.clone();
    let (view_z, coc) = (&view_z, &coc);
    par_rows(&mut dst, w, |y, row| {
        let (wi, hi) = (w as i32 - 1, h as i32 - 1);
        for (x, out_px) in row.iter_mut().enumerate() {
            let idx = y * w + x;
            let center_r = coc[idx];
            if center_r < 0.75 {
                continue;
            }
            let cz = view_z[idx];
            let depth_tol = cz * 0.08;
            let rot = hash(x as u32, y as u32, 19) * std::f32::consts::TAU;
            let (rs, rc) = rot.sin_cos();
            let mut acc = src[idx];
            let mut weight_sum = 1.0f32;
            for &(tc, ts, tr) in &taps {
                let r = tr * center_r;
                // cos/sin of (tap angle + rot) by the angle-sum rule.
                let (ca, sa) = (tc * rc - ts * rs, ts * rc + tc * rs);
                let sx = (x as f32 + ca * r).round() as i32;
                let sy = (y as f32 + sa * r).round() as i32;
                let sidx = sy.clamp(0, hi) as usize * w + sx.clamp(0, wi) as usize;
                let sz = view_z[sidx];
                // Background must never pull in sharp foreground pixels
                // (causes silhouette halos): a nearer pixel contributes
                // only when its own blur circle reaches this pixel.
                if sz + depth_tol < cz && coc[sidx] < r.max(1.0) {
                    continue;
                }
                let sp = src[sidx];
                acc[0] += sp[0];
                acc[1] += sp[1];
                acc[2] += sp[2];
                acc[3] += sp[3];
                weight_sum += 1.0;
            }
            let inv = 1.0 / weight_sum;
            *out_px = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    });
    canvas.px = dst;
}

/// Optical FOG_GLOW bloom in linear HDR space (4-level pyramid before tone mapping).
pub fn bloom_hdr(canvas: &mut Canvas, strength: f32, threshold: f32) {
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    if w < 4 || h < 4 || strength <= 0.0 {
        return;
    }
    let thresh = threshold.max(0.05);
    let knee = thresh * 0.25;

    let downsample = |src: &[[f32; 3]], sw: usize, sh: usize| -> (Vec<[f32; 3]>, usize, usize) {
        let (dw, dh) = (sw.div_ceil(2).max(1), sh.div_ceil(2).max(1));
        let mut out = vec![[0f32; 3]; dw * dh];
        par_rows(&mut out, dw, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let mut acc = [0f32; 3];
                let mut n = 0.0f32;
                for dy in 0..2 {
                    let sy = (y * 2 + dy).min(sh - 1);
                    for dx in 0..2 {
                        let sx = (x * 2 + dx).min(sw - 1);
                        let c = src[sy * sw + sx];
                        acc[0] += c[0];
                        acc[1] += c[1];
                        acc[2] += c[2];
                        n += 1.0;
                    }
                }
                *o = acc.map(|v| v / n);
            }
        });
        (out, dw, dh)
    };

    // Level 0 at 1/2 resolution with soft-knee HDR bright pass.
    let (lw0, lh0) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
    let mut l0 = vec![[0f32; 3]; lw0 * lh0];
    let src = &canvas.px;
    par_rows(&mut l0, lw0, |ly, out| {
        for y in ly * 2..(ly * 2 + 2).min(h) {
            for x in 0..w {
                let p = src[y * w + x];
                let lum = luma([p[0], p[1], p[2]]);
                let rq = (lum - thresh + knee).clamp(0.0, 2.0 * knee);
                let soft = rq * rq / (4.0 * knee + 1e-5);
                let contrib = soft.max(lum - thresh) / lum.max(1e-5);
                if contrib > 0.0 {
                    let capped = (lum * contrib).min(16.0) / lum.max(1e-5);
                    let dst = &mut out[x / 2];
                    for k in 0..3 {
                        dst[k] += (p[k] * capped) * 0.25;
                    }
                }
            }
        }
    });

    let (mut l1, lw1, lh1) = downsample(&l0, lw0, lh0);
    let (mut l2, lw2, lh2) = downsample(&l1, lw1, lh1);
    let (mut l3, lw3, lh3) = downsample(&l2, lw2, lh2);

    let blur_r = |height: usize, mul: f32| ((height as f32 * 0.015 * mul).round() as usize).max(1);
    box_blur(&mut l0, lw0, lh0, blur_r(lh0, 1.0));
    box_blur(&mut l1, lw1, lh1, blur_r(lh1, 1.4));
    box_blur(&mut l2, lw2, lh2, blur_r(lh2, 1.8));
    box_blur(&mut l3, lw3, lh3, blur_r(lh3, 2.2));

    let sample_bilerp = |buf: &[[f32; 3]], bw: usize, bh: usize, x: usize, y: usize| -> [f32; 3] {
        let sx = ((x as f32 + 0.5) * bw as f32 / w as f32 - 0.5).clamp(0.0, (bw - 1) as f32);
        let sy = ((y as f32 + 0.5) * bh as f32 / h as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
        let (x0, fx) = (sx.floor() as usize, sx.fract());
        let (y0, fy) = (sy.floor() as usize, sy.fract());
        let (x1, y1) = ((x0 + 1).min(bw - 1), (y0 + 1).min(bh - 1));
        let top = mix3(buf[y0 * bw + x0], buf[y0 * bw + x1], fx);
        let bot = mix3(buf[y1 * bw + x0], buf[y1 * bw + x1], fx);
        mix3(top, bot, fy)
    };

    let gain = strength * 0.42;
    par_rows(&mut canvas.px, w, |y, row| {
        for (x, p) in row.iter_mut().enumerate() {
            let b0 = sample_bilerp(&l0, lw0, lh0, x, y);
            let b1 = sample_bilerp(&l1, lw1, lh1, x, y);
            let b2 = sample_bilerp(&l2, lw2, lh2, x, y);
            let b3 = sample_bilerp(&l3, lw3, lh3, x, y);
            let glow = [
                b0[0] * 0.25 + b1[0] * 0.35 + b2[0] * 0.25 + b3[0] * 0.15,
                b0[1] * 0.25 + b1[1] * 0.35 + b2[1] * 0.25 + b3[1] * 0.15,
                b0[2] * 0.25 + b1[2] * 0.35 + b2[2] * 0.25 + b3[2] * 0.15,
            ];
            for c in 0..3 {
                p[c] += glow[c] * gain;
            }
            p[3] = p[3].max((luma(glow) * gain).min(1.0)).min(1.0);
        }
    });
}

/// Apply view-transform tone mapping in linear HDR space and encode to sRGB.
pub fn tonemap_to_srgb(canvas: &mut Canvas, tonemap: ToneMap, exposure: f32) {
    let gain = 2f32.powf(exposure);
    canvas.px.par_iter_mut().for_each(|p| {
        let a = p[3];
        if a <= 1e-5 {
            *p = [0.0; 4];
            return;
        }
        let lin = [
            (p[0] / a * gain).max(0.0),
            (p[1] / a * gain).max(0.0),
            (p[2] / a * gain).max(0.0),
        ];
        let srgb = match tonemap {
            ToneMap::Agx => agx_tonemap(lin, false),
            ToneMap::AgxHigh => agx_tonemap(lin, true),
            ToneMap::Aces => lin.map(|c| {
                let m = ((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14)).clamp(0.0, 1.0);
                linear_to_srgb(m).clamp(0.0, 1.0)
            }),
        };
        p[0] = srgb[0] * a;
        p[1] = srgb[1] * a;
        p[2] = srgb[2] * a;
    });
}

/// Everything after the background: outline, subject, bloom, grade,
/// vignette, grain, retro pixels, overlays (legacy sRGB path).
pub fn finish(
    canvas: &mut Canvas,
    subject: Canvas,
    settings: &PhotoSettings,
    cache: &mut Cache,
) -> anyhow::Result<()> {
    finish_composite_and_grade(canvas, subject, settings, cache, None)
}

/// Full linear HDR finish: outline, subject, physical DoF bokeh, HDR optical
/// bloom, AgX/ACES tone map + exposure -> shared look/vignette/grain/overlays.
#[allow(clippy::too_many_arguments)]
pub fn finish_hdr(
    canvas: &mut Canvas,
    subject: Canvas,
    depth: Option<&[f32]>,
    camera: &OrbitCamera,
    focus_dist_uu: f32,
    meters_per_unit: f32,
    settings: &PhotoSettings,
    cache: &mut Cache,
) -> anyhow::Result<()> {
    finish_composite_and_grade(
        canvas,
        subject,
        settings,
        cache,
        Some((depth, camera, focus_dist_uu, meters_per_unit)),
    )
}

type HdrContext<'a> = (Option<&'a [f32]>, &'a OrbitCamera, f32, f32);

fn finish_composite_and_grade(
    canvas: &mut Canvas,
    subject: Canvas,
    settings: &PhotoSettings,
    cache: &mut Cache,
    hdr: Option<HdrContext<'_>>,
) -> anyhow::Result<()> {
    let fx = &settings.post;
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let res = h as f32 / 1080.0;

    if fx.outline > 0.0 {
        let inside: Vec<bool> = subject.px.iter().map(|p| p[3] > 0.5).collect();
        let dist = distance_field(&inside, w, h);
        let width = fx.outline * res;
        let col = if hdr.is_some() {
            fx.outline_color.0.map(srgb_to_linear)
        } else {
            fx.outline_color.0
        };
        canvas.px.par_iter_mut().zip(&dist).for_each(|(p, d)| {
            let a = (width + 0.5 - d).clamp(0.0, 1.0);
            if a > 0.0 {
                blend_px(p, col, a);
            }
        });
    }
    canvas.over(&subject);

    if let Some((depth_opt, camera, focus_dist_uu, meters_per_unit)) = hdr {
        if settings.camera.dof.enabled {
            if let Some(depth) = depth_opt {
                apply_dof_bokeh(
                    canvas,
                    depth,
                    camera,
                    super::cinematic::effective_focal_mm(camera),
                    settings.camera.dof.fstop,
                    focus_dist_uu,
                    meters_per_unit,
                );
            }
        }
        if fx.bloom > 0.0 {
            bloom_hdr(canvas, fx.bloom, fx.bloom_threshold);
        }
        tonemap_to_srgb(canvas, fx.tonemap, fx.exposure);
    } else if fx.bloom > 0.0 {
        bloom(canvas, fx.bloom, fx.bloom_threshold);
    }

    let gain = if hdr.is_some() {
        1.0
    } else {
        2f32.powf(fx.exposure)
    };
    canvas.px.par_iter_mut().for_each(|p| {
        let a = p[3];
        if a <= 1e-5 {
            return;
        }
        let c = [p[0] / a * gain, p[1] / a * gain, p[2] / a * gain];
        let c = grade(look(c, fx.look), fx.contrast, fx.saturation);
        for k in 0..3 {
            p[k] = c[k].clamp(0.0, 1.0) * a;
        }
    });

    if fx.vignette > 0.0 {
        let half_diag = ((w * w + h * h) as f32).sqrt() * 0.5;
        par_rows(&mut canvas.px, w, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let (dx, dy) = (x as f32 - w as f32 * 0.5, y as f32 - h as f32 * 0.5);
                let r = (dx * dx + dy * dy).sqrt() / half_diag;
                let f = 1.0 - fx.vignette.min(1.0) * smoothstep(0.35, 1.05, r);
                for c in p.iter_mut().take(3) {
                    *c *= f;
                }
            }
        });
    }

    if fx.grain > 0.0 {
        let amount = fx.grain * 0.12;
        par_rows(&mut canvas.px, w, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let n = (hash(x as u32, y as u32, 11) - 0.5) * amount;
                let a = p[3];
                for c in p.iter_mut().take(3) {
                    *c = (*c + n * a).clamp(0.0, a);
                }
            }
        });
    }

    if fx.look == Look::Retro {
        retro(canvas);
    }

    for overlay in &settings.overlays {
        match overlay {
            Overlay::Text {
                text,
                anchor,
                size,
                color,
                shadow,
                font,
            } => {
                let font = cache.font(font.as_deref())?;
                draw_text(
                    canvas,
                    &font,
                    text,
                    text_size(*size, canvas.height)?,
                    *anchor,
                    *color,
                    *shadow,
                );
            }
            Overlay::Logo {
                path,
                anchor,
                size,
                opacity,
            } => {
                let img = cache.image(path)?;
                draw_logo(canvas, &img, *anchor, *size, *opacity);
            }
        }
    }
    Ok(())
}

fn bloom(canvas: &mut Canvas, strength: f32, threshold: f32) {
    const DOWN: usize = 4;
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let (bw, bh) = (w.div_ceil(DOWN), h.div_ceil(DOWN));
    let t = threshold.clamp(0.0, 0.99);
    let mut small = vec![[0f32; 3]; bw * bh];
    let src = &canvas.px;
    par_rows(&mut small, bw, |sy, out| {
        for y in sy * DOWN..(sy * DOWN + DOWN).min(h) {
            for x in 0..w {
                let p = src[y * w + x];
                let s = &mut out[x / DOWN];
                for c in 0..3 {
                    s[c] += ((p[c] - t) / (1.0 - t)).max(0.0) / (DOWN * DOWN) as f32;
                }
            }
        }
    });
    let radius = ((bh as f32 * 0.025).round() as usize).max(1);
    box_blur(&mut small, bw, bh, radius);
    let k = strength * 1.6;
    par_rows(&mut canvas.px, w, |y, row| {
        // Bilinear upsample.
        let sy = ((y as f32 + 0.5) / DOWN as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
        let (y0, fy) = (sy.floor() as usize, sy.fract());
        let y1 = (y0 + 1).min(bh - 1);
        for (x, p) in row.iter_mut().enumerate() {
            let sx = ((x as f32 + 0.5) / DOWN as f32 - 0.5).clamp(0.0, (bw - 1) as f32);
            let (x0, fx) = (sx.floor() as usize, sx.fract());
            let x1 = (x0 + 1).min(bw - 1);
            let top = mix3(small[y0 * bw + x0], small[y0 * bw + x1], fx);
            let bot = mix3(small[y1 * bw + x0], small[y1 * bw + x1], fx);
            let b = mix3(top, bot, fy);
            for c in 0..3 {
                p[c] += b[c] * k;
            }
            p[3] = p[3].max(luma(b).min(1.0) * k.min(1.0));
        }
    });
}

fn look(c: [f32; 3], look: Look) -> [f32; 3] {
    match look {
        Look::None | Look::Retro => c,
        Look::Cinematic => {
            // Teal shadows, warm highlights, a little punch.
            let l = luma(c);
            let tinted = [0, 1, 2].map(|i| c[i] + (l - 0.5) * [0.14, 0.03, -0.12][i]);
            grade(tinted, 1.12, 1.05)
        }
        Look::Noir => {
            let l = ((luma(c) - 0.5) * 1.4 + 0.5).clamp(0.0, 1.0);
            [l * 0.98, l, l * 1.03]
        }
        Look::Vintage => {
            let sepia = [
                0.393 * c[0] + 0.769 * c[1] + 0.189 * c[2],
                0.349 * c[0] + 0.686 * c[1] + 0.168 * c[2],
                0.272 * c[0] + 0.534 * c[1] + 0.131 * c[2],
            ];
            mix3(c, sepia, 0.65).map(|v| v * 0.86 + 0.07)
        }
        Look::Synthwave => {
            let l = luma(c).clamp(0.0, 1.0);
            let (a, b, d) = (
                Rgb::hex(0x2b0a5a).0,
                Rgb::hex(0xff3fd0).0,
                Rgb::hex(0x2de2ff).0,
            );
            let duo = if l < 0.5 {
                mix3(a, b, l * 2.0)
            } else {
                mix3(b, d, (l - 0.5) * 2.0)
            };
            grade(mix3(c, duo, 0.5), 1.05, 1.15)
        }
        Look::Toon => grade(c, 1.05, 1.25),
    }
}

fn grade(c: [f32; 3], contrast: f32, saturation: f32) -> [f32; 3] {
    let l = luma(c);
    c.map(|v| {
        let v = l + (v - l) * saturation;
        (v - 0.5) * contrast + 0.5
    })
}

/// Chunky pixels and a small palette.
fn retro(canvas: &mut Canvas) {
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let block = (h / 180).max(2);
    let levels = 7.0;
    for by in (0..h).step_by(block) {
        for bx in (0..w).step_by(block) {
            let mut acc = [0f32; 4];
            let mut n = 0.0;
            for y in by..(by + block).min(h) {
                for x in bx..(bx + block).min(w) {
                    let p = canvas.px[y * w + x];
                    for c in 0..4 {
                        acc[c] += p[c];
                    }
                    n += 1.0;
                }
            }
            let a = acc[3] / n;
            let q = if a <= 1e-5 {
                [0.0; 4]
            } else {
                let s = |c: f32| ((c / n / a * levels).round() / levels).clamp(0.0, 1.0) * a;
                [s(acc[0]), s(acc[1]), s(acc[2]), a]
            };
            for y in by..(by + block).min(h) {
                for x in bx..(bx + block).min(w) {
                    canvas.px[y * w + x] = q;
                }
            }
        }
    }
}

/// Per-axis margin, capped so extreme aspect ratios never push overlays off-screen.
fn overlay_margins(w: f32, h: f32) -> (f32, f32) {
    let base = h * 0.045;
    (base.min(w * 0.25), base.min(h * 0.25))
}

/// Top-left corner of a `bw × bh` block placed at `anchor` with a margin.
fn place(canvas: &Canvas, anchor: Anchor, bw: f32, bh: f32) -> (f32, f32) {
    let (w, h) = (canvas.width as f32, canvas.height as f32);
    let (mx, my) = overlay_margins(w, h);
    let (fx, fy) = anchor.factors();
    (mx + fx * (w - 2.0 * mx - bw), my + fy * (h - 2.0 * my - bh))
}

fn text_size(size: f32, height: u32) -> anyhow::Result<f32> {
    anyhow::ensure!(
        size.is_finite() && size <= 4.0,
        "text size must be finite and at most 4"
    );
    Ok(size * height as f32)
}

fn draw_text(
    canvas: &mut Canvas,
    font: &FontArc,
    text: &str,
    size_px: f32,
    anchor: Anchor,
    color: Rgb,
    shadow: bool,
) {
    let scale = PxScale::from(size_px.max(4.0));
    let sf = font.as_scaled(scale);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return;
    }
    let width_of = |line: &str| {
        let mut x = 0.0;
        let mut prev = None;
        for ch in line.chars() {
            let id = sf.glyph_id(ch);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            x += sf.h_advance(id);
            prev = Some(id);
        }
        x
    };
    let widths: Vec<f32> = lines.iter().map(|l| width_of(l)).collect();
    let line_h = sf.height() + sf.line_gap();
    let block_w = widths.iter().copied().fold(0.0, f32::max);
    let block_h = line_h * (lines.len() - 1) as f32 + sf.height();
    let (x0, y0) = place(canvas, anchor, block_w, block_h);
    let (fx, _) = anchor.factors();

    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let mut mask = vec![[0f32; 1]; w * h];
    for (i, line) in lines.iter().enumerate() {
        let mut caret = x0 + fx * (block_w - widths[i]);
        let baseline = y0 + sf.ascent() + i as f32 * line_h;
        let mut prev = None;
        for ch in line.chars() {
            let id = sf.glyph_id(ch);
            if let Some(p) = prev {
                caret += sf.kern(p, id);
            }
            let glyph = id.with_scale_and_position(scale, ab_glyph::point(caret, baseline));
            caret += sf.h_advance(id);
            prev = Some(id);
            if let Some(outlined) = font.outline_glyph(glyph) {
                let b = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    let (x, y) = (b.min.x as i64 + gx as i64, b.min.y as i64 + gy as i64);
                    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                        let m = &mut mask[y as usize * w + x as usize][0];
                        *m = m.max(cov);
                    }
                });
            }
        }
    }
    if shadow {
        let off = (size_px * 0.05).round().max(1.0) as usize;
        let mut sh = vec![[0f32; 1]; w * h];
        for y in off..h {
            for x in off..w {
                sh[y * w + x] = mask[(y - off) * w + x - off];
            }
        }
        box_blur(&mut sh, w, h, (size_px * 0.04).round() as usize);
        for (i, s) in sh.iter().enumerate() {
            canvas.blend((i % w) as i32, (i / w) as i32, [0.0; 3], s[0] * 0.65);
        }
    }
    for (i, m) in mask.iter().enumerate() {
        canvas.blend((i % w) as i32, (i / w) as i32, color.0, m[0]);
    }
}

fn draw_logo(canvas: &mut Canvas, img: &image::RgbaImage, anchor: Anchor, size: f32, opacity: f32) {
    if !size.is_finite() || !opacity.is_finite() || opacity <= 0.0 {
        return;
    }
    let mut lh = (size * canvas.height as f32).max(1.0);
    let mut lw = lh * img.width() as f32 / img.height().max(1) as f32;
    let (mx, my) = overlay_margins(canvas.width as f32, canvas.height as f32);
    let max_w = (canvas.width as f32 - 2.0 * mx).max(1.0);
    let max_h = (canvas.height as f32 - 2.0 * my).max(1.0);
    let fit = (max_w / lw).min(max_h / lh);
    if fit < 1.0 {
        lw = (lw * fit).max(1.0);
        lh = (lh * fit).max(1.0);
    }
    let (x0, y0) = place(canvas, anchor, lw, lh);
    let scale = img.height() as f32 / lh;
    let (w, h) = (canvas.width as i64, canvas.height as i64);
    let o = opacity.clamp(0.0, 1.0);
    for y in (y0.floor() as i64).max(0)..((y0 + lh).ceil() as i64).min(h) {
        for x in (x0.floor() as i64).max(0)..((x0 + lw).ceil() as i64).min(w) {
            let (lx, ly) = (x as f32 + 0.5 - x0, y as f32 + 0.5 - y0);
            if lx < 0.0 || ly < 0.0 || lx > lw || ly > lh {
                continue;
            }
            let s = sample_image(img, lx * scale, ly * scale);
            let a = s[3] * o;
            if a <= 0.0 {
                continue;
            }
            let i = (y * w + x) as usize;
            let d = &mut canvas.px[i];
            for c in 0..3 {
                d[c] = s[c] * o + d[c] * (1.0 - a);
            }
            d[3] = a + d[3] * (1.0 - a);
        }
    }
}

/// One line block of text on a transparent, premultiplied layer (movie
/// titles fade it in and out over the finished frame).
#[allow(clippy::too_many_arguments)]
pub fn text_layer(
    width: u32,
    height: u32,
    cache: &mut Cache,
    text: &str,
    size: f32,
    anchor: Anchor,
    color: Rgb,
    shadow: bool,
) -> anyhow::Result<Canvas> {
    let font = cache.font(None)?;
    let mut layer = Canvas::new(width, height, [0.0; 4]);
    draw_text(
        &mut layer,
        &font,
        text,
        text_size(size, height)?,
        anchor,
        color,
        shadow,
    );
    Ok(layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_text_is_rejected_before_drawing() {
        let settings: PhotoSettings =
            serde_json::from_str(r#"{"overlays":[{"type":"text","text":"W","size":50}]}"#).unwrap();
        let mut cache = Cache::default();
        let mut canvas = Canvas::new(8, 8, [0.0; 4]);
        assert!(finish(
            &mut canvas,
            Canvas::new(8, 8, [0.0; 4]),
            &settings,
            &mut cache
        )
        .is_err());
        assert!(text_layer(
            8,
            8,
            &mut cache,
            "W",
            50.0,
            Anchor::BottomLeft,
            Rgb::hex(0),
            false
        )
        .is_err());
        assert!(text_size(f32::NAN, 8).is_err());
        assert_eq!(text_size(4.0, 8).unwrap(), 32.0);
    }

    #[test]
    fn background_blur_work_is_bounded() {
        assert_eq!(background_blur_radius(1e12, 1920, 1080), 7680);
        assert_eq!(background_blur_radius(15.0, 1920, 1080), 15);
    }

    #[test]
    fn replaced_image_refreshes_cache() {
        super::super::tests::with_dir(|dir| {
            let path = dir.join("logo.png");
            let mut cache = Cache::default();
            image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
                .save(&path)
                .unwrap();
            let old = cache.image(&path).unwrap();
            assert!(Arc::ptr_eq(&old, &cache.image(&path).unwrap()));
            image::RgbaImage::from_pixel(3, 1, image::Rgba([0, 0, 255, 255]))
                .save(&path)
                .unwrap();
            assert_eq!(
                cache.image(&path).unwrap().get_pixel(0, 0).0,
                [0, 0, 255, 255]
            );
        });
    }

    #[test]
    fn parallel_box_blur_matches_a_plain_loop() {
        let (w, h, r) = (37, 23, 3);
        let mut buf: Vec<[f32; 2]> = (0..w * h)
            .map(|i| [hash(i as u32, 1, 5), hash(i as u32, 2, 5)])
            .collect();
        let mut want = buf.clone();
        let mut tmp = vec![[0f32; 2]; w.max(h)];
        for _ in 0..3 {
            for line in 0..h {
                blur_line(&mut want, line * w, 1, w, r, &mut tmp);
            }
            for col in 0..w {
                blur_line(&mut want, col, w, h, r, &mut tmp);
            }
        }
        box_blur(&mut buf, w, h, r);
        assert_eq!(buf, want);
    }

    #[test]
    fn distance_field_measures_pixels() {
        let (w, h) = (9, 5);
        let mut inside = vec![false; w * h];
        inside[2 * w + 4] = true;
        let d = distance_field(&inside, w, h);
        assert_eq!(d[2 * w + 4], 0.0);
        assert!((d[2 * w + 7] - 3.0).abs() < 1e-4);
        assert!((d[0] - (16.0f32 + 4.0).sqrt()).abs() < 1e-4);
    }

    #[test]
    fn supersampled_capture_averages_coverage() {
        // 2×2 block: one opaque white sample, three empty.
        let mut raw = vec![0u8; 2 * 2 * 4];
        raw[..4].copy_from_slice(&[255, 255, 255, 255]);
        let c = Canvas::from_premultiplied(&raw, 2, 2, 2);
        assert_eq!((c.width, c.height), (1, 1));
        let p = c.px[0];
        assert!((p[3] - 0.25).abs() < 1e-5);
        // Straight colour stays white.
        assert!((p[0] / p[3] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn blur_keeps_a_flat_image_flat() {
        let mut buf = vec![[0.5f32, 0.25]; 20 * 10];
        box_blur(&mut buf, 20, 10, 3);
        assert!(buf
            .iter()
            .all(|p| (p[0] - 0.5).abs() < 1e-5 && (p[1] - 0.25).abs() < 1e-5));
    }

    #[test]
    fn styles_and_overlays_render_without_a_gpu() {
        let mut settings = PhotoSettings {
            width: 160,
            height: 90,
            ..Default::default()
        };
        settings.post.outline = 3.0;
        settings.post.grain = 0.3;
        settings.overlays.push(Overlay::Text {
            text: "Unrealizer\nshowcase".into(),
            anchor: Anchor::BottomLeft,
            size: 0.12,
            color: Rgb::hex(0xffffff),
            shadow: true,
            font: None,
        });
        let mut cache = Cache::default();
        for style in super::super::STYLES {
            settings.apply_style(style).unwrap();
            let mut canvas =
                background(&settings.background, 160, 90, Mat4::IDENTITY, &mut cache).unwrap();
            let mut subject = Canvas::new(160, 90, [0.0; 4]);
            for y in 30..60 {
                for x in 70..90 {
                    subject.px[y * 160 + x] = [0.8, 0.2, 0.2, 1.0];
                }
            }
            finish(&mut canvas, subject, &settings, &mut cache).unwrap();
            let img = canvas.to_image();
            assert_eq!(img.dimensions(), (160, 90));
            // The subject survives the grade (not black, not background).
            assert!(img.get_pixel(80, 45).0[3] == 255);
        }
        // Text darkened or lit something in the bottom-left corner.
        settings.apply_style("showcase").unwrap();
        let blank = {
            let mut s = settings.clone();
            s.overlays.clear();
            let mut c = background(&s.background, 160, 90, Mat4::IDENTITY, &mut cache).unwrap();
            finish(&mut c, Canvas::new(160, 90, [0.0; 4]), &s, &mut cache).unwrap();
            c.to_image()
        };
        let mut c = background(&settings.background, 160, 90, Mat4::IDENTITY, &mut cache).unwrap();
        finish(
            &mut c,
            Canvas::new(160, 90, [0.0; 4]),
            &settings,
            &mut cache,
        )
        .unwrap();
        let with_text = c.to_image();
        let changed = (0..90)
            .flat_map(|y| (0..80).map(move |x| (x, y)))
            .filter(|&(x, y)| with_text.get_pixel(x, y) != blank.get_pixel(x, y))
            .count();
        assert!(changed > 50, "text changed only {changed} pixels");
    }

    #[test]
    fn hdr_cinematic_finish_applies_dof_bloom_and_agx() {
        let mut settings = PhotoSettings {
            width: 80,
            height: 60,
            ..Default::default()
        };
        settings.apply_style("cinematic").unwrap();
        let cam = OrbitCamera {
            target: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            distance: 100.0,
            fov_y: 0.3,
        };
        let mut raw = vec![[0.0f32; 4]; 80 * 60];
        let mut depth = vec![1.0f32; 80 * 60];
        // Bright HDR specular highlight at center in focus + blurred far dot.
        raw[30 * 80 + 40] = [5.0, 4.0, 3.0, 1.0];
        let (near, far) = cam.near_far();
        let focus_ndc = (far * (100.0 - near)) / (100.0 * (far - near));
        depth[30 * 80 + 40] = focus_ndc;
        raw[10 * 80 + 15] = [6.0, 6.0, 6.0, 1.0];

        let subject = Canvas::from_hdr_premultiplied(&raw, 80, 60, 1);
        let mut cache = Cache::default();
        let mut canvas =
            background_linear(&settings.background, 80, 60, Mat4::IDENTITY, &mut cache).unwrap();
        finish_hdr(
            &mut canvas,
            subject,
            Some(&depth),
            &cam,
            100.0,
            0.015,
            &settings,
            &mut cache,
        )
        .unwrap();
        let img = canvas.to_image();
        assert_eq!(img.dimensions(), (80, 60));
        // Highlight halo bled softly into adjacent background pixels.
        let center_px = img.get_pixel(40, 30).0;
        let halo_px = img.get_pixel(42, 30).0;
        let corner_px = img.get_pixel(0, 0).0;
        assert!(center_px[0] > corner_px[0]);
        assert!(halo_px[0] > corner_px[0]);
    }

    #[test]
    fn dof_macro_scale_keeps_close_focus_sharp_and_blurs_background() {
        // Focus at 15 UU with 0.01905 m/UU (< 0.35 m) engages symmetric macro scaling.
        let cam = OrbitCamera {
            target: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            distance: 15.0,
            fov_y: 0.4,
        };
        let (near, far) = cam.near_far();
        let focus_ndc = (far * (15.0 - near)) / (15.0 * (far - near));

        let mut canvas = Canvas::new(64, 64, [0.0, 0.0, 0.0, 1.0]);
        let mut depth = vec![1.0f32; 64 * 64];
        // Bright sharp in-focus dot at (16, 32)
        canvas.px[32 * 64 + 16] = [1.0, 1.0, 1.0, 1.0];
        depth[32 * 64 + 16] = focus_ndc;
        // Out-of-focus far dot at (48, 32)
        canvas.px[32 * 64 + 48] = [1.0, 1.0, 1.0, 1.0];
        depth[32 * 64 + 48] = 1.0;

        apply_dof_bokeh(&mut canvas, &depth, &cam, 85.0, 2.2, 15.0, 0.01905);

        let in_focus = canvas.px[32 * 64 + 16][0];
        let out_focus = canvas.px[32 * 64 + 48][0];
        let neighbor_sum: f32 = (26..=38)
            .flat_map(|y| (42..=54).map(move |x| (x, y)))
            .filter(|&(x, y)| (x, y) != (48, 32))
            .map(|(x, y)| canvas.px[y * 64 + x][0])
            .sum();
        assert!(
            in_focus > 0.9,
            "close focus center should stay sharp, got {in_focus}"
        );
        assert!(
            out_focus < in_focus * 0.6 && neighbor_sum > 0.05,
            "background dot should blur into neighbors ({out_focus} vs sum {neighbor_sum})"
        );
    }

    #[test]
    fn draw_logo_clamps_wide_logo_on_portrait_canvas() {
        let mut canvas = Canvas::new(108, 192, [0.0, 0.0, 0.0, 1.0]);
        // Very wide 8:1 opaque red logo; at 50% of 192px height it would be 768px wide.
        let logo = image::RgbaImage::from_pixel(160, 20, image::Rgba([255, 0, 0, 255]));
        draw_logo(&mut canvas, &logo, Anchor::TopRight, 0.5, 1.0);

        let m = (192.0 * 0.045) as usize;
        // Left margin must stay untouched (black) rather than overflowing off-canvas.
        assert_eq!(canvas.px[m * 108][0], 0.0);
        // Logo should appear centered within the margins near the top.
        let hit = (0..192).any(|y| canvas.px[y * 108 + 54][0] > 0.5);
        assert!(
            hit,
            "clamped logo should draw cleanly inside the portrait frame"
        );
    }
}
