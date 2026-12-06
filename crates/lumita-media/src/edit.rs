//! Photo edits (design §5.6): rotate, mirror, straighten and crop, light and color adjustments,
//! and preset looks. Everything is rendered on the CPU from upright pixels by one function,
//! [`render`], which draws both the editor's preview and the saved photo, so what you see is what
//! gets saved. No unsafe code.
//!
//! Geometry, in the order it is applied: quarter turns, mirror, straighten (the photo is turned
//! by a small angle and scaled up just enough to still cover its frame, so a straightened photo
//! never shows empty corners), then crop (a rectangle in fractions of that frame).

use crate::Image;

/// A rectangle in fractions of the frame (0..1 on both axes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Crop {
    pub const FULL: Crop = Crop {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    fn is_full(&self) -> bool {
        self.x.abs() < 1e-4
            && self.y.abs() < 1e-4
            && (self.w - 1.0).abs() < 1e-4
            && (self.h - 1.0).abs() < 1e-4
    }
}

/// Light and color sliders, each from -1 to 1 (0: unchanged).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Adjust {
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub saturation: f32,
    pub warmth: f32,
    pub tint: f32,
    pub vignette: f32,
}

impl Adjust {
    fn is_zero(&self) -> bool {
        *self == Adjust::default()
    }
}

/// Preset looks (filters). Each is a set of adjustments, applied at the chosen strength under the
/// user's own sliders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    #[default]
    Original,
    Vivid,
    Warm,
    Cool,
    Film,
    Fade,
    Dramatic,
    Mono,
    Noir,
}

pub const LOOKS: [Look; 9] = [
    Look::Original,
    Look::Vivid,
    Look::Warm,
    Look::Cool,
    Look::Film,
    Look::Fade,
    Look::Dramatic,
    Look::Mono,
    Look::Noir,
];

impl Look {
    pub fn name(self) -> &'static str {
        match self {
            Look::Original => "Original",
            Look::Vivid => "Vivid",
            Look::Warm => "Warm",
            Look::Cool => "Cool",
            Look::Film => "Film",
            Look::Fade => "Fade",
            Look::Dramatic => "Dramatic",
            Look::Mono => "Mono",
            Look::Noir => "Noir",
        }
    }

    fn params(self) -> Params {
        let a =
            |exposure, contrast, highlights, shadows, saturation, warmth, tint, vignette| Adjust {
                exposure,
                contrast,
                highlights,
                shadows,
                saturation,
                warmth,
                tint,
                vignette,
            };
        let mut p = Params::default();
        match self {
            Look::Original => {}
            Look::Vivid => p.adjust = a(0.0, 0.18, -0.1, 0.1, 0.38, 0.04, 0.0, 0.0),
            Look::Warm => p.adjust = a(0.02, 0.05, 0.0, 0.05, 0.08, 0.5, 0.06, 0.0),
            Look::Cool => p.adjust = a(0.0, 0.08, 0.0, 0.0, -0.05, -0.5, -0.04, 0.0),
            Look::Film => {
                p.adjust = a(0.0, 0.08, -0.15, 0.1, -0.12, 0.15, 0.0, 0.15);
                p.fade = 0.35;
                p.split = [[-0.03, 0.01, 0.04], [0.04, 0.015, -0.03]];
            }
            Look::Fade => {
                p.adjust = a(0.03, -0.2, -0.1, 0.15, -0.3, 0.05, 0.0, 0.0);
                p.fade = 0.7;
            }
            Look::Dramatic => {
                p.adjust = a(-0.03, 0.45, -0.4, 0.25, -0.18, 0.0, 0.0, 0.3);
            }
            Look::Mono => {
                p.adjust = a(0.0, 0.1, 0.0, 0.05, 0.0, 0.0, 0.0, 0.0);
                p.mono = 1.0;
            }
            Look::Noir => {
                p.adjust = a(-0.05, 0.6, -0.2, -0.25, 0.0, 0.0, 0.0, 0.35);
                p.mono = 1.0;
            }
        }
        p
    }
}

/// Everything the user chose in the editor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edit {
    /// Clockwise quarter turns (0-3).
    pub turns: u8,
    /// Mirrored left to right (after the turns).
    pub mirror: bool,
    /// Straighten angle in degrees, clockwise, -45..45.
    pub angle: f32,
    pub crop: Crop,
    pub adjust: Adjust,
    pub look: Look,
    /// How strongly the look applies (0..1).
    pub look_amount: f32,
}

impl Default for Edit {
    fn default() -> Self {
        Self {
            turns: 0,
            mirror: false,
            angle: 0.0,
            crop: Crop::FULL,
            adjust: Adjust::default(),
            look: Look::Original,
            look_amount: 1.0,
        }
    }
}

impl Edit {
    /// Nothing changed: Save has nothing to do.
    pub fn is_identity(&self) -> bool {
        self.turns.is_multiple_of(4)
            && !self.mirror
            && self.angle.abs() < 0.01
            && self.crop.is_full()
            && !self.has_color()
    }

    /// Light, color or a look is applied.
    pub fn has_color(&self) -> bool {
        !self.adjust.is_zero() || (self.look != Look::Original && self.look_amount > 0.0)
    }

    /// The frame's size (after the turns) for a `w × h` photo.
    pub fn frame(&self, w: u32, h: u32) -> (u32, u32) {
        if self.turns % 2 == 1 { (h, w) } else { (w, h) }
    }

    /// The saved photo's size for a `w × h` photo.
    pub fn output_size(&self, w: u32, h: u32) -> (u32, u32) {
        let (fw, fh) = self.frame(w, h);
        (
            ((self.crop.w * fw as f32).round() as u32).max(1),
            ((self.crop.h * fh as f32).round() as u32).max(1),
        )
    }

    /// Turn a quarter counter-clockwise; the crop turns with the photo.
    pub fn rotate_left(&mut self) {
        let c = self.crop;
        self.crop = Crop {
            x: c.y,
            y: 1.0 - c.x - c.w,
            w: c.h,
            h: c.w,
        };
        // The turns come before the mirror: on a mirrored photo, a left turn on screen is a right
        // turn of the pixels underneath.
        self.turns = if self.mirror {
            (self.turns + 1) % 4
        } else {
            (self.turns + 3) % 4
        };
    }

    /// Mirror left to right; the crop mirrors with the photo, and so does the straightening.
    pub fn flip(&mut self) {
        self.mirror = !self.mirror;
        self.crop.x = 1.0 - self.crop.x - self.crop.w;
        self.angle = -self.angle;
    }

    /// The combined adjustments: the look at its strength, then the user's sliders.
    fn params(&self) -> Params {
        let mut p = self.look.params().scaled(self.look_amount.clamp(0.0, 1.0));
        let u = self.adjust;
        p.adjust.exposure += u.exposure;
        p.adjust.contrast += u.contrast;
        p.adjust.highlights += u.highlights;
        p.adjust.shadows += u.shadows;
        p.adjust.saturation += u.saturation;
        p.adjust.warmth += u.warmth;
        p.adjust.tint += u.tint;
        p.adjust.vignette += u.vignette;
        p
    }
}

/// Adjustments plus what only looks use.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Params {
    adjust: Adjust,
    /// Lifted blacks, 0..1.
    fade: f32,
    /// Black and white, 0..1.
    mono: f32,
    /// Color added to the shadows and to the highlights.
    split: [[f32; 3]; 2],
}

impl Params {
    fn scaled(self, k: f32) -> Params {
        let a = self.adjust;
        Params {
            adjust: Adjust {
                exposure: a.exposure * k,
                contrast: a.contrast * k,
                highlights: a.highlights * k,
                shadows: a.shadows * k,
                saturation: a.saturation * k,
                warmth: a.warmth * k,
                tint: a.tint * k,
                vignette: a.vignette * k,
            },
            fade: self.fade * k,
            mono: self.mono * k,
            split: self.split.map(|c| c.map(|v| v * k)),
        }
    }
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// One channel's tone curve: white balance and exposure (in linear light), then shadows,
/// highlights, contrast and fade (on the encoded value). `gain` is the channel's white balance.
fn tone(v: f32, gain: f32, p: &Params) -> f32 {
    let a = p.adjust;
    let lin = to_linear(v) * gain * 2f32.powf(a.exposure * 2.0);
    let mut x = to_srgb(lin.clamp(0.0, 1.0));
    // Shadows act most around a third of the way up, highlights around two thirds; black and
    // white stay where they are.
    let ws = x * (1.0 - x) * (1.0 - x) * 6.75;
    let wh = x * x * (1.0 - x) * 6.75;
    x += 0.3 * (a.shadows * ws + a.highlights * wh);
    x = x.clamp(0.0, 1.0);
    let c = a.contrast.clamp(-1.0, 1.0);
    if c > 0.0 {
        let s = x * x * (3.0 - 2.0 * x);
        x += (s - x) * c;
    } else if c < 0.0 {
        x += (0.5 + (x - 0.5) * 0.55 - x) * -c;
    }
    let f = p.fade.clamp(0.0, 1.0);
    x = f * 0.16 + x * (1.0 - f * 0.22);
    x.clamp(0.0, 1.0)
}

/// Lookup tables for the three channels (B, G, R order, like the pixels).
fn tone_tables(p: &Params) -> [[f32; 256]; 3] {
    let a = p.adjust;
    let gain_r = 1.0 + 0.14 * a.warmth.clamp(-1.0, 1.0);
    let gain_b = 1.0 - 0.14 * a.warmth.clamp(-1.0, 1.0);
    let gain_g = 1.0 - 0.10 * a.tint.clamp(-1.0, 1.0);
    let mut t = [[0f32; 256]; 3];
    for (c, gain) in [gain_b, gain_g, gain_r].into_iter().enumerate() {
        for (i, out) in t[c].iter_mut().enumerate() {
            *out = tone(i as f32 / 255.0, gain, p);
        }
    }
    t
}

/// Where an output pixel's center comes from in the source (continuous pixel coordinates).
struct Mapper {
    /// Frame size (after the turns) and its center.
    fw: f32,
    fh: f32,
    /// Source size.
    sw: f32,
    sh: f32,
    turns: u8,
    mirror: bool,
    cos: f32,
    sin: f32,
    /// The straightened photo's scale (covers the frame).
    k: f32,
    /// Output pixel to frame: frame = origin + out * step.
    ox: f32,
    oy: f32,
    step_x: f32,
    step_y: f32,
}

/// How much a photo turned by `angle` must grow to still cover a `w × h` frame.
pub fn straighten_scale(angle_deg: f32, w: f32, h: f32) -> f32 {
    let t = angle_deg.to_radians().abs();
    let ratio = (w / h).max(h / w);
    t.cos() + ratio * t.sin()
}

impl Mapper {
    fn new(src_w: u32, src_h: u32, e: &Edit, region: Crop, out_w: u32, out_h: u32) -> Self {
        let (fw, fh) = e.frame(src_w, src_h);
        let (fw, fh) = (fw as f32, fh as f32);
        let a = e.angle.clamp(-45.0, 45.0).to_radians();
        Self {
            fw,
            fh,
            sw: src_w as f32,
            sh: src_h as f32,
            turns: e.turns % 4,
            mirror: e.mirror,
            cos: a.cos(),
            sin: a.sin(),
            k: straighten_scale(e.angle.clamp(-45.0, 45.0), fw, fh),
            ox: region.x * fw,
            oy: region.y * fh,
            step_x: region.w * fw / out_w as f32,
            step_y: region.h * fh / out_h as f32,
        }
    }

    fn source(&self, ox: u32, oy: u32) -> (f32, f32) {
        // Output pixel center → frame.
        let fx = self.ox + (ox as f32 + 0.5) * self.step_x;
        let fy = self.oy + (oy as f32 + 0.5) * self.step_y;
        // Undo the straightening: turn back about the center and shrink.
        let (cx, cy) = (self.fw / 2.0, self.fh / 2.0);
        let (dx, dy) = (fx - cx, fy - cy);
        let qx = cx + (dx * self.cos + dy * self.sin) / self.k;
        let qy = cy + (-dx * self.sin + dy * self.cos) / self.k;
        // Undo the mirror.
        let qx = if self.mirror { self.fw - qx } else { qx };
        // Undo the quarter turns (clockwise).
        match self.turns {
            1 => (qy, self.sh - qx),
            2 => (self.sw - qx, self.sh - qy),
            3 => (self.sw - qy, qx),
            _ => (qx, qy),
        }
    }
}

/// Bilinear sample at continuous coordinates (pixel centers at +0.5), edges clamped.
fn sample(src: &Image, x: f32, y: f32) -> [f32; 4] {
    let maxx = src.width as i64 - 1;
    let maxy = src.height as i64 - 1;
    let (x, y) = (x - 0.5, y - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (tx, ty) = (x - x0, y - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let px = |xx: i64, yy: i64| {
        let (xx, yy) = (xx.clamp(0, maxx) as usize, yy.clamp(0, maxy) as usize);
        let i = yy * src.stride as usize + xx * 4;
        &src.pixels[i..i + 4]
    };
    let (a, b, c, d) = (
        px(x0, y0),
        px(x0 + 1, y0),
        px(x0, y0 + 1),
        px(x0 + 1, y0 + 1),
    );
    std::array::from_fn(|k| {
        let top = f32::from(a[k]) * (1.0 - tx) + f32::from(b[k]) * tx;
        let bottom = f32::from(c[k]) * (1.0 - tx) + f32::from(d[k]) * tx;
        top * (1.0 - ty) + bottom * ty
    })
}

/// Render `region` of the edited frame (the crop, or [`Crop::FULL`] to see the whole frame while
/// cropping) from upright `src`, at most `max_w × max_h` (never enlarged beyond the photo's own
/// pixels). Uses every core.
pub fn render(src: &Image, e: &Edit, region: Crop, max_w: u32, max_h: u32) -> Image {
    let (out_w, out_h) = render_size(src, e, region, max_w, max_h);
    let map = Mapper::new(src.width, src.height, e, region, out_w, out_h);
    let p = e.params();
    let color = e.has_color();
    let tables = tone_tables(&p);
    rows(out_w, out_h, |ox, oy| {
        let (sx, sy) = map.source(ox, oy);
        let px = sample(src, sx, sy);
        if color {
            shade(px, &p, &tables, ox as f32, oy as f32, out_w, out_h)
        } else {
            px.map(|v| v.round().clamp(0.0, 255.0) as u8)
        }
    })
}

/// The size [`render`] produces.
pub fn render_size(src: &Image, e: &Edit, region: Crop, max_w: u32, max_h: u32) -> (u32, u32) {
    let (fw, fh) = e.frame(src.width, src.height);
    let full_w = (region.w * fw as f32).max(1.0);
    let full_h = (region.h * fh as f32).max(1.0);
    let scale = (max_w as f32 / full_w).min(max_h as f32 / full_h).min(1.0);
    (
        ((full_w * scale).round() as u32).max(1),
        ((full_h * scale).round() as u32).max(1),
    )
}

/// Only the geometry of [`render`] (turns, mirror, straighten, crop, size): the editor keeps this
/// while sliders move and runs [`shade_image`] on it, which is much cheaper than resampling.
pub fn transform(src: &Image, e: &Edit, region: Crop, max_w: u32, max_h: u32) -> Image {
    let geometry_only = Edit {
        adjust: Adjust::default(),
        look: Look::Original,
        ..*e
    };
    render(src, &geometry_only, region, max_w, max_h)
}

/// Only the light and color of [`render`], on an already transformed image.
pub fn shade_image(img: &Image, e: &Edit) -> Image {
    if !e.has_color() {
        return img.clone();
    }
    let p = e.params();
    let tables = tone_tables(&p);
    let (w, h) = (img.width, img.height);
    rows(w, h, |x, y| {
        let i = (y * img.stride + x * 4) as usize;
        let px = std::array::from_fn(|k| f32::from(img.pixels[i + k]));
        shade(px, &p, &tables, x as f32, y as f32, w, h)
    })
}

/// A `w × h` image with every pixel from `f(x, y)`, rows split across the cores.
fn rows(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4] + Sync) -> Image {
    let stride = w as usize * 4;
    let mut pixels = vec![0u8; stride * h as usize];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 16);
    let rows_per = (h as usize).div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (band, chunk) in pixels.chunks_mut(rows_per * stride).enumerate() {
            let f = &f;
            s.spawn(move || {
                let y0 = band * rows_per;
                for (dy, row) in chunk.chunks_mut(stride).enumerate() {
                    let y = (y0 + dy) as u32;
                    for (x, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        *out = f(x as u32, y);
                    }
                }
            });
        }
    });
    Image {
        width: w,
        height: h,
        stride: w * 4,
        pixels,
    }
}

/// Apply the color adjustments to one pixel (BGRA, 0..255, opaque photos).
fn shade(px: [f32; 4], p: &Params, t: &[[f32; 256]; 3], x: f32, y: f32, w: u32, h: u32) -> [u8; 4] {
    // The tables are indexed by whole values; interpolate between neighbours so smooth gradients
    // stay smooth.
    let lut = |c: usize, v: f32| {
        let v = v.clamp(0.0, 255.0);
        let i = v.floor() as usize;
        let j = (i + 1).min(255);
        let f = v - i as f32;
        t[c][i] * (1.0 - f) + t[c][j] * f
    };
    let (mut b, mut g, mut r) = (lut(0, px[0]), lut(1, px[1]), lut(2, px[2]));
    let a = p.adjust;
    let sat = ((1.0 + a.saturation.clamp(-1.0, 1.0)) * (1.0 - p.mono.clamp(0.0, 1.0))).max(0.0);
    let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if (sat - 1.0).abs() > 1e-4 {
        r = l + (r - l) * sat;
        g = l + (g - l) * sat;
        b = l + (b - l) * sat;
    }
    if p.split != [[0.0; 3]; 2] {
        let (ws, wh) = ((1.0 - l) * (1.0 - l), l * l);
        let [s, hl] = p.split;
        r += s[0] * ws + hl[0] * wh;
        g += s[1] * ws + hl[1] * wh;
        b += s[2] * ws + hl[2] * wh;
    }
    let v = a.vignette.clamp(-1.0, 1.0);
    if v.abs() > 1e-4 {
        let nx = (x + 0.5) / w as f32 * 2.0 - 1.0;
        let ny = (y + 0.5) / h as f32 * 2.0 - 1.0;
        let d = ((nx * nx + ny * ny) / 2.0).sqrt();
        let k = 1.0 - v * 0.65 * smoothstep(0.3, 1.0, d);
        r *= k;
        g *= k;
        b *= k;
    }
    let q = |c: f32| (c * 255.0).round().clamp(0.0, 255.0) as u8;
    [q(b), q(g), q(r), px[3].round().clamp(0.0, 255.0) as u8]
}

/// Which part of the crop box is being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Move,
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

/// The smallest crop, in pixels of the frame.
const MIN_CROP: f32 = 48.0;

/// Drag the crop box: `dx, dy` in frame pixels from where the drag started (`start` is the crop
/// then), keeping `aspect` (width / height, in pixels) if given, inside a `fw × fh` frame.
pub fn drag_crop(
    start: Crop,
    handle: Handle,
    dx: f32,
    dy: f32,
    aspect: Option<f32>,
    fw: f32,
    fh: f32,
) -> Crop {
    let (l, t) = (start.x * fw, start.y * fh);
    let (r, b) = (l + start.w * fw, t + start.h * fh);
    let min = MIN_CROP.min(fw / 2.0).min(fh / 2.0);
    let (mut nl, mut nt, mut nr, mut nb) = (l, t, r, b);
    match handle {
        Handle::Move => {
            let ox = dx.clamp(-l, fw - r);
            let oy = dy.clamp(-t, fh - b);
            nl += ox;
            nr += ox;
            nt += oy;
            nb += oy;
        }
        _ => {
            let west = matches!(handle, Handle::W | Handle::NW | Handle::SW);
            let east = matches!(handle, Handle::E | Handle::NE | Handle::SE);
            let north = matches!(handle, Handle::N | Handle::NE | Handle::NW);
            let south = matches!(handle, Handle::S | Handle::SE | Handle::SW);
            if west {
                nl = (l + dx).clamp(0.0, r - min);
            }
            if east {
                nr = (r + dx).clamp(l + min, fw);
            }
            if north {
                nt = (t + dy).clamp(0.0, b - min);
            }
            if south {
                nb = (b + dy).clamp(t + min, fh);
            }
            if let Some(ar) = aspect {
                // Keep the shape: the side that moved sets the size; the anchor stays put
                // (the opposite corner, or the middle of the opposite edge).
                let (w0, h0) = (nr - nl, nb - nt);
                let horizontal = west || east;
                let vertical = north || south;
                let mut w = if horizontal && vertical {
                    w0.max(h0 * ar)
                } else if horizontal {
                    w0
                } else {
                    h0 * ar
                };
                // Room toward the drag, horizontally and vertically.
                let room_w = if west {
                    r
                } else if east {
                    fw - l
                } else {
                    2.0 * ((l + r) / 2.0).min(fw - (l + r) / 2.0)
                };
                let room_h = if north {
                    b
                } else if south {
                    fh - t
                } else {
                    2.0 * ((t + b) / 2.0).min(fh - (t + b) / 2.0)
                };
                w = w.min(room_w).min(room_h * ar).max(min.max(min * ar));
                let h = w / ar;
                let (cx, cy) = ((l + r) / 2.0, (t + b) / 2.0);
                (nl, nr) = if west {
                    (r - w, r)
                } else if east {
                    (l, l + w)
                } else {
                    (cx - w / 2.0, cx + w / 2.0)
                };
                (nt, nb) = if north {
                    (b - h, b)
                } else if south {
                    (t, t + h)
                } else {
                    (cy - h / 2.0, cy + h / 2.0)
                };
            }
        }
    }
    Crop {
        x: nl / fw,
        y: nt / fh,
        w: (nr - nl) / fw,
        h: (nb - nt) / fh,
    }
}

/// The largest crop with `aspect` (width / height in pixels) that fits the frame, centered on the
/// current crop's center as far as the frame allows.
pub fn fit_aspect(current: Crop, aspect: f32, fw: f32, fh: f32) -> Crop {
    let (w, h) = if fw / fh > aspect {
        (fh * aspect, fh)
    } else {
        (fw, fw / aspect)
    };
    let cx = (current.x + current.w / 2.0) * fw;
    let cy = (current.y + current.h / 2.0) * fh;
    let l = (cx - w / 2.0).clamp(0.0, fw - w);
    let t = (cy - h / 2.0).clamp(0.0, fh - h);
    Crop {
        x: l / fw,
        y: t / fh,
        w: w / fw,
        h: h / fh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w × h` image where each pixel encodes its position: B = x, G = y, R = 7.
    fn coords(w: u32, h: u32) -> Image {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend([x as u8, y as u8, 7, 255]);
            }
        }
        Image {
            width: w,
            height: h,
            stride: w * 4,
            pixels,
        }
    }

    fn solid(b: u8, g: u8, r: u8) -> Image {
        Image {
            width: 8,
            height: 8,
            stride: 32,
            pixels: [b, g, r, 255].repeat(64),
        }
    }

    #[test]
    fn nothing_changed_is_an_exact_copy() {
        let src = coords(40, 30);
        let e = Edit::default();
        assert!(e.is_identity());
        assert_eq!(render(&src, &e, e.crop, 1000, 1000), src);
    }

    #[test]
    fn quarter_turns_and_mirror_move_pixels_exactly() {
        let src = coords(4, 3);
        let mut e = Edit {
            turns: 1,
            ..Edit::default()
        };
        let out = render(&src, &e, Crop::FULL, 100, 100);
        assert_eq!((out.width, out.height), (3, 4));
        // Clockwise: the bottom-left source pixel ends up top left.
        assert_eq!(out.pixel(0, 0)[..2], [0, 2]);
        assert_eq!(out.pixel(2, 0)[..2], [0, 0]);
        assert_eq!(out.pixel(2, 3)[..2], [3, 0]);
        e.turns = 2;
        let out = render(&src, &e, Crop::FULL, 100, 100);
        assert_eq!(out.pixel(0, 0)[..2], [3, 2]);
        e.turns = 3;
        let out = render(&src, &e, Crop::FULL, 100, 100);
        assert_eq!(out.pixel(0, 0)[..2], [3, 0]);
        let m = Edit {
            mirror: true,
            ..Edit::default()
        };
        let out = render(&src, &m, Crop::FULL, 100, 100);
        assert_eq!(out.pixel(0, 1)[..2], [3, 1]);
    }

    #[test]
    fn crop_keeps_the_chosen_pixels() {
        let src = coords(100, 80);
        let e = Edit {
            crop: Crop {
                x: 0.25,
                y: 0.5,
                w: 0.5,
                h: 0.25,
            },
            ..Edit::default()
        };
        assert_eq!(e.output_size(100, 80), (50, 20));
        let out = render(&src, &e, e.crop, 1000, 1000);
        assert_eq!((out.width, out.height), (50, 20));
        assert_eq!(out.pixel(0, 0)[..2], [25, 40]);
        assert_eq!(out.pixel(49, 19)[..2], [74, 59]);
    }

    #[test]
    fn turning_left_keeps_the_same_crop_of_the_photo() {
        let src = coords(60, 40);
        let mut e = Edit {
            crop: Crop {
                x: 0.1,
                y: 0.2,
                w: 0.5,
                h: 0.3,
            },
            ..Edit::default()
        };
        let before = render(&src, &e, e.crop, 1000, 1000);
        e.rotate_left();
        let after = render(&src, &e, e.crop, 1000, 1000);
        assert_eq!((after.width, after.height), (before.height, before.width));
        // The top-right pixel before is the top-left after a left turn.
        assert_eq!(after.pixel(0, 0), before.pixel(before.width - 1, 0));
        // Four left turns are the identity.
        for _ in 0..3 {
            e.rotate_left();
        }
        assert_eq!(e.turns, 0);
        let again = render(&src, &e, e.crop, 1000, 1000);
        assert_eq!(again, before);
    }

    #[test]
    fn flipping_twice_is_the_identity() {
        let mut e = Edit {
            angle: 5.0,
            crop: Crop {
                x: 0.1,
                y: 0.0,
                w: 0.3,
                h: 1.0,
            },
            ..Edit::default()
        };
        let before = e;
        e.flip();
        assert!((e.crop.x - 0.6).abs() < 1e-6 && e.angle == -5.0);
        e.flip();
        assert!((e.crop.x - before.crop.x).abs() < 1e-6);
        assert_eq!((e.mirror, e.angle), (before.mirror, before.angle));
    }

    #[test]
    fn straightening_never_reaches_outside_the_photo() {
        for (w, h) in [(400u32, 300u32), (300, 400), (500, 100)] {
            for angle in [-45.0f32, -20.0, -3.5, 7.0, 30.0, 45.0] {
                let e = Edit {
                    angle,
                    ..Edit::default()
                };
                let (fw, fh) = e.frame(w, h);
                let m = Mapper::new(w, h, &e, Crop::FULL, fw, fh);
                for (x, y) in [(0, 0), (fw - 1, 0), (0, fh - 1), (fw - 1, fh - 1)] {
                    let (sx, sy) = m.source(x, y);
                    assert!(
                        (-0.01..=w as f32 + 0.01).contains(&sx)
                            && (-0.01..=h as f32 + 0.01).contains(&sy),
                        "{w}x{h} at {angle}°: corner ({x},{y}) samples ({sx},{sy})"
                    );
                }
            }
        }
    }

    #[test]
    fn geometry_then_color_matches_one_pass() {
        let src = coords(60, 40);
        let e = Edit {
            angle: 4.0,
            crop: Crop {
                x: 0.1,
                y: 0.1,
                w: 0.7,
                h: 0.6,
            },
            adjust: Adjust {
                exposure: 0.3,
                contrast: 0.2,
                ..Adjust::default()
            },
            look: Look::Film,
            ..Edit::default()
        };
        let one = render(&src, &e, e.crop, 50, 50);
        let two = shade_image(&transform(&src, &e, e.crop, 50, 50), &e);
        assert_eq!((one.width, one.height), (two.width, two.height));
        let worst = one
            .pixels
            .iter()
            .zip(&two.pixels)
            .map(|(a, b)| a.abs_diff(*b))
            .max();
        assert!(worst <= Some(3), "{worst:?}");
    }

    #[test]
    fn preview_fits_the_box() {
        let src = coords(200, 100);
        let out = render(&src, &Edit::default(), Crop::FULL, 50, 50);
        assert_eq!((out.width, out.height), (50, 25));
    }

    #[test]
    fn light_and_color_move_the_right_way() {
        let gray = solid(110, 110, 110);
        let lum = |img: &Image| img.pixel(4, 4)[1];
        let with = |adjust: Adjust| {
            let e = Edit {
                adjust,
                ..Edit::default()
            };
            render(&gray, &e, Crop::FULL, 100, 100)
        };
        let brighter = with(Adjust {
            exposure: 0.5,
            ..Adjust::default()
        });
        assert!(lum(&brighter) > 130, "{}", lum(&brighter));
        let darker = with(Adjust {
            exposure: -0.5,
            ..Adjust::default()
        });
        assert!(lum(&darker) < 90);
        let lifted = with(Adjust {
            shadows: 1.0,
            ..Adjust::default()
        });
        assert!(lum(&lifted) > 120);
        let warm = with(Adjust {
            warmth: 1.0,
            ..Adjust::default()
        });
        let [b, _, r, _] = warm.pixel(4, 4);
        assert!(r > b + 10, "warmer: red over blue ({r} vs {b})");

        let red = solid(40, 60, 200);
        let e = Edit {
            adjust: Adjust {
                saturation: -1.0,
                ..Adjust::default()
            },
            ..Edit::default()
        };
        let [b, g, r, _] = render(&red, &e, Crop::FULL, 100, 100).pixel(4, 4);
        assert!(
            b.abs_diff(r) <= 1 && g.abs_diff(r) <= 1,
            "gray: {b} {g} {r}"
        );
    }

    #[test]
    fn every_look_renders_and_mono_is_gray() {
        let img = solid(40, 120, 220);
        for look in LOOKS {
            let e = Edit {
                look,
                ..Edit::default()
            };
            assert_eq!(e.is_identity(), look == Look::Original);
            let out = render(&img, &e, Crop::FULL, 100, 100);
            assert_eq!((out.width, out.height), (8, 8));
            if matches!(look, Look::Mono | Look::Noir) {
                let [b, g, r, _] = out.pixel(3, 3);
                assert!(b.abs_diff(r) <= 1 && g.abs_diff(r) <= 1, "{look:?}");
            }
        }
        // At zero strength a look changes nothing.
        let e = Edit {
            look: Look::Noir,
            look_amount: 0.0,
            ..Edit::default()
        };
        assert!(!e.has_color());
    }

    #[test]
    fn crop_drags_stay_inside_and_keep_their_shape() {
        let (fw, fh) = (400.0, 300.0);
        let full = Crop::FULL;
        // Free: the corner follows the pointer.
        let c = drag_crop(full, Handle::SE, -100.0, -50.0, None, fw, fh);
        assert!((c.w * fw - 300.0).abs() < 1e-3 && (c.h * fh - 250.0).abs() < 1e-3);
        // Never past the frame.
        let c = drag_crop(c, Handle::Move, 500.0, 500.0, None, fw, fh);
        assert!((c.x + c.w - 1.0).abs() < 1e-5 && (c.y + c.h - 1.0).abs() < 1e-5);
        // Square: dragging a corner keeps 1:1 and stays in the frame.
        let sq = fit_aspect(full, 1.0, fw, fh);
        assert!((sq.w * fw - 300.0).abs() < 1e-3 && (sq.h * fh - 300.0).abs() < 1e-3);
        assert!((sq.x * fw - 50.0).abs() < 1e-3, "centered");
        for (h, dx, dy) in [
            (Handle::NW, 80.0, 10.0),
            (Handle::E, -60.0, 0.0),
            (Handle::S, 0.0, -90.0),
            (Handle::SE, 500.0, 500.0),
        ] {
            let c = drag_crop(sq, h, dx, dy, Some(1.0), fw, fh);
            let (w, hh) = (c.w * fw, c.h * fh);
            assert!((w - hh).abs() < 0.01, "{h:?}: {w} x {hh}");
            assert!(c.x >= -1e-5 && c.y >= -1e-5, "{h:?}: {c:?}");
            assert!(
                c.x + c.w <= 1.0 + 1e-5 && c.y + c.h <= 1.0 + 1e-5,
                "{h:?}: {c:?}"
            );
        }
        // Too small is not allowed.
        let c = drag_crop(full, Handle::SE, -1000.0, -1000.0, None, fw, fh);
        assert!(c.w * fw >= MIN_CROP - 1e-3 && c.h * fh >= MIN_CROP - 1e-3);
    }
}
