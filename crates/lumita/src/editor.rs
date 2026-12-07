//! The photo editor (design §5.6, 0.3): the photo on the left, a panel on the right with three
//! tabs (Crop, Adjust, Filters) and Save / Cancel. The preview is rendered on the CPU by the same
//! code that saves the photo ([`lumita_media::edit`]), from a screen-size copy; the geometry is
//! kept while sliders move, so only the (cheaper) color pass runs on each step.

use std::path::PathBuf;

use lumita_media::edit::{self, Crop, Edit, Handle, LOOKS, Look};
use lumita_media::{Image, Orientation};
use lumita_render::gfx::{Color, Gfx, GpuPhoto, Rect, color, rect};
use windows::core::Result;

/// Panel width and margins (DIP).
const PANEL_W: f32 = 300.0;
const MARGIN: f32 = 16.0;
const TOP: f32 = 56.0;
const PAD: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Crop,
    Adjust,
    Filters,
}

const TABS: [(Tab, &str); 3] = [
    (Tab::Crop, "Crop"),
    (Tab::Adjust, "Adjust"),
    (Tab::Filters, "Filters"),
];

/// Crop shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aspect {
    Free,
    Original,
    Square,
    R4x3,
    R3x2,
    R16x9,
}

const ASPECTS: [(Aspect, &str); 6] = [
    (Aspect::Free, "Free"),
    (Aspect::Original, "Original"),
    (Aspect::Square, "Square"),
    (Aspect::R4x3, "4:3"),
    (Aspect::R3x2, "3:2"),
    (Aspect::R16x9, "16:9"),
];

/// The sliders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slider {
    Straighten,
    Exposure,
    Contrast,
    Highlights,
    Shadows,
    Saturation,
    Warmth,
    Tint,
    Vignette,
    Strength,
}

const ADJUST: [(Slider, &str); 8] = [
    (Slider::Exposure, "Exposure"),
    (Slider::Contrast, "Contrast"),
    (Slider::Highlights, "Highlights"),
    (Slider::Shadows, "Shadows"),
    (Slider::Saturation, "Saturation"),
    (Slider::Warmth, "Warmth"),
    (Slider::Tint, "Tint"),
    (Slider::Vignette, "Vignette"),
];

impl Slider {
    /// The slider's range: -1..1, or 0..1 for strength.
    fn min(self) -> f32 {
        if self == Slider::Strength { 0.0 } else { -1.0 }
    }

    fn get(self, e: &Edit) -> f32 {
        let a = &e.adjust;
        match self {
            Slider::Straighten => e.angle / 45.0,
            Slider::Exposure => a.exposure,
            Slider::Contrast => a.contrast,
            Slider::Highlights => a.highlights,
            Slider::Shadows => a.shadows,
            Slider::Saturation => a.saturation,
            Slider::Warmth => a.warmth,
            Slider::Tint => a.tint,
            Slider::Vignette => a.vignette,
            Slider::Strength => e.look_amount,
        }
    }

    fn set(self, e: &mut Edit, v: f32) {
        let v = v.clamp(self.min(), 1.0);
        let a = &mut e.adjust;
        match self {
            Slider::Straighten => e.angle = v * 45.0,
            Slider::Exposure => a.exposure = v,
            Slider::Contrast => a.contrast = v,
            Slider::Highlights => a.highlights = v,
            Slider::Shadows => a.shadows = v,
            Slider::Saturation => a.saturation = v,
            Slider::Warmth => a.warmth = v,
            Slider::Tint => a.tint = v,
            Slider::Vignette => a.vignette = v,
            Slider::Strength => e.look_amount = v,
        }
    }

    /// What the value reads as: degrees for straighten, else -100..100.
    fn label(self, e: &Edit) -> String {
        match self {
            Slider::Straighten => format!("{:.1}°", e.angle),
            _ => format!("{:.0}", self.get(e) * 100.0),
        }
    }

    /// The value it returns to when reset.
    fn rest(self) -> f32 {
        if self == Slider::Strength { 1.0 } else { 0.0 }
    }
}

/// Something in the panel that takes a click.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    Tab(Tab),
    RotateLeft,
    Mirror,
    Aspect(Aspect),
    Portrait(bool),
    ResetCrop,
    Slider(Slider),
    Look(Look),
    Save,
    SaveCopy,
    Cancel,
    Revert,
    ResetAll,
}

/// Where things are on screen.
pub struct Layout {
    pub panel: Rect,
    /// Where the photo may be drawn.
    pub area: Rect,
    pub controls: Vec<(Control, Rect)>,
    /// Slider rows: the whole row (label + track) and the track.
    pub sliders: Vec<(Slider, &'static str, Rect, Rect)>,
}

/// A drag under way: a slider, or the crop box (with the crop when it started and where the
/// pointer was, in DIP).
#[derive(Clone, Copy, Debug)]
pub enum Drag {
    Slider(Slider),
    Crop(Handle, Crop, (f32, f32)),
}

pub struct Editor {
    pub path: PathBuf,
    pub edit: Edit,
    pub tab: Tab,
    pub aspect: Aspect,
    pub portrait: bool,
    /// The screen-size copy the preview is drawn from (upright, display colors).
    src: Image,
    /// The preview's geometry for the current key, and the preview on the GPU.
    geo: Option<(GeoKey, Image)>,
    pub gpu: Option<GpuPhoto>,
    /// The preview is out of date.
    pub dirty: bool,
    pub looks: Vec<(Look, Option<GpuPhoto>)>,
    pub drag: Option<Drag>,
    /// Saving runs in the background.
    pub saving: bool,
    /// An original is kept: "Revert to original" is offered.
    pub can_revert: bool,
    /// The photo's format can be written in place (else only a copy).
    pub in_place: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GeoKey {
    turns: u8,
    mirror: bool,
    angle: f32,
    region: (f32, f32, f32, f32),
    max: (u32, u32),
}

/// The quarter turns and mirror that make stored pixels upright, as an edit.
pub fn upright_edit(o: Orientation) -> Edit {
    let (turns, mirror) = match o {
        Orientation::Normal => (0, false),
        Orientation::MirrorHorizontal => (0, true),
        Orientation::Rotate180 => (2, false),
        Orientation::MirrorVertical => (2, true),
        Orientation::Transpose => (1, true),
        Orientation::Rotate90 => (1, false),
        Orientation::Transverse => (3, true),
        Orientation::Rotate270 => (3, false),
    };
    Edit {
        turns,
        mirror,
        ..Edit::default()
    }
}

/// Stored pixels → upright pixels.
pub fn upright(img: &Image, o: Orientation) -> Image {
    if o == Orientation::Normal {
        return img.clone();
    }
    edit::transform(img, &upright_edit(o), Crop::FULL, u32::MAX, u32::MAX)
}

impl Editor {
    /// Start editing: `src` is a screen-size copy, `small` a small one for the filter previews
    /// (both upright).
    pub fn new(path: PathBuf, src: Image, small: &Image, can_revert: bool, g: &Gfx) -> Self {
        let in_place = lumita_media::export::Format::in_place(&path).is_some();
        let looks = LOOKS
            .iter()
            .map(|&look| {
                let e = Edit {
                    look,
                    ..Edit::default()
                };
                let img = edit::render(small, &e, Crop::FULL, 160, 160);
                (look, g.upload(&img, Orientation::Normal).ok())
            })
            .collect();
        Self {
            path,
            edit: Edit::default(),
            tab: Tab::Adjust,
            aspect: Aspect::Free,
            portrait: false,
            src,
            geo: None,
            gpu: None,
            dirty: true,
            looks,
            drag: None,
            saving: false,
            can_revert,
            in_place,
        }
    }

    /// The frame size (after the turns) of the preview source.
    fn frame(&self) -> (f32, f32) {
        let (w, h) = self.edit.frame(self.src.width, self.src.height);
        (w as f32, h as f32)
    }

    /// The part of the frame shown: the whole frame while cropping, else the crop.
    fn region(&self) -> Crop {
        if self.tab == Tab::Crop {
            Crop::FULL
        } else {
            self.edit.crop
        }
    }

    /// Render the preview again if needed, to fit `max` pixels.
    pub fn refresh(&mut self, g: &Gfx, max: (u32, u32)) -> Result<()> {
        let region = self.region();
        let key = GeoKey {
            turns: self.edit.turns,
            mirror: self.edit.mirror,
            angle: self.edit.angle,
            region: (region.x, region.y, region.w, region.h),
            max,
        };
        let same_geometry = self.geo.as_ref().is_some_and(|(k, _)| *k == key);
        if !self.dirty && self.gpu.is_some() && same_geometry {
            return Ok(());
        }
        if !same_geometry {
            let img = edit::transform(&self.src, &self.edit, region, max.0.max(1), max.1.max(1));
            self.geo = Some((key, img));
        }
        let Some((_, geo)) = &self.geo else {
            return Ok(());
        };
        let shaded = edit::shade_image(geo, &self.edit);
        let reuse = self.gpu.clone();
        self.gpu = Some(g.upload_reuse(reuse.as_ref(), &shaded, Orientation::Normal)?);
        self.dirty = false;
        Ok(())
    }

    /// Where the preview is drawn (DIP): its pixels fitted into the photo area.
    pub fn photo_rect(&self, l: &Layout) -> Option<Rect> {
        let (_, img) = self.geo.as_ref()?;
        let a = l.area;
        let (aw, ah) = (a.right - a.left, a.bottom - a.top);
        let (iw, ih) = (img.width as f32, img.height as f32);
        let k = (aw / iw).min(ah / ih);
        let (w, h) = (iw * k, ih * k);
        let (cx, cy) = ((a.left + a.right) / 2.0, (a.top + a.bottom) / 2.0);
        Some(rect(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0))
    }

    /// The crop box on screen (cropping only).
    pub fn crop_rect(&self, l: &Layout) -> Option<Rect> {
        if self.tab != Tab::Crop {
            return None;
        }
        let f = self.photo_rect(l)?;
        let (fw, fh) = (f.right - f.left, f.bottom - f.top);
        let c = self.edit.crop;
        Some(rect(
            f.left + c.x * fw,
            f.top + c.y * fh,
            f.left + (c.x + c.w) * fw,
            f.top + (c.y + c.h) * fh,
        ))
    }

    /// The chosen shape as width / height of the frame, if any.
    fn ratio(&self) -> Option<f32> {
        let base = match self.aspect {
            Aspect::Free => return None,
            Aspect::Original => {
                let (w, h) = (self.src.width as f32, self.src.height as f32);
                w.max(h) / w.min(h)
            }
            Aspect::Square => 1.0,
            Aspect::R4x3 => 4.0 / 3.0,
            Aspect::R3x2 => 1.5,
            Aspect::R16x9 => 16.0 / 9.0,
        };
        Some(if self.portrait { 1.0 / base } else { base })
    }

    pub fn set_aspect(&mut self, a: Aspect) {
        self.aspect = a;
        if a == Aspect::Original {
            // The photo's own orientation, as it is shown now.
            let (fw, fh) = self.frame();
            self.portrait = fh > fw;
        }
        self.apply_ratio();
    }

    pub fn set_portrait(&mut self, portrait: bool) {
        self.portrait = portrait;
        self.apply_ratio();
    }

    fn apply_ratio(&mut self) {
        if let Some(r) = self.ratio() {
            let (fw, fh) = self.frame();
            self.edit.crop = edit::fit_aspect(self.edit.crop, r, fw, fh);
        }
        self.dirty = true;
    }

    pub fn rotate_left(&mut self) {
        self.edit.rotate_left();
        if self.aspect != Aspect::Free && self.aspect != Aspect::Square {
            self.portrait = !self.portrait;
        }
        self.dirty = true;
    }

    pub fn mirror(&mut self) {
        self.edit.flip();
        self.dirty = true;
    }

    pub fn reset_crop(&mut self) {
        self.edit.turns = 0;
        self.edit.mirror = false;
        self.edit.angle = 0.0;
        self.edit.crop = Crop::FULL;
        self.aspect = Aspect::Free;
        self.dirty = true;
    }

    pub fn reset_all(&mut self) {
        self.edit = Edit::default();
        self.aspect = Aspect::Free;
        self.dirty = true;
    }

    pub fn set_slider(&mut self, s: Slider, v: f32) {
        s.set(&mut self.edit, v);
        self.dirty = true;
    }

    pub fn reset_slider(&mut self, s: Slider) {
        self.set_slider(s, s.rest());
    }

    pub fn set_look(&mut self, look: Look) {
        if self.edit.look != look {
            self.edit.look = look;
            self.edit.look_amount = 1.0;
            self.dirty = true;
        }
    }

    pub fn set_tab(&mut self, t: Tab) {
        if self.tab != t {
            self.tab = t;
            self.dirty = true;
        }
    }

    /// A slider's value for a pointer at `x` over its track.
    pub fn slider_value(s: Slider, track: &Rect, x: f32) -> f32 {
        let t = ((x - track.left) / (track.right - track.left)).clamp(0.0, 1.0);
        s.min() + t * (1.0 - s.min())
    }

    /// Which part of the crop box is under `(x, y)` (handles reach a little outside it).
    pub fn crop_handle(&self, l: &Layout, x: f32, y: f32) -> Option<Handle> {
        let r = self.crop_rect(l)?;
        const NEAR: f32 = 14.0;
        let near = |a: f32, b: f32| (a - b).abs() <= NEAR;
        let inside_x = x >= r.left - NEAR && x <= r.right + NEAR;
        let inside_y = y >= r.top - NEAR && y <= r.bottom + NEAR;
        if !inside_x || !inside_y {
            return None;
        }
        let (w, e) = (near(x, r.left), near(x, r.right));
        let (n, s) = (near(y, r.top), near(y, r.bottom));
        Some(match (n, s, w, e) {
            (true, _, true, _) => Handle::NW,
            (true, _, _, true) => Handle::NE,
            (_, true, true, _) => Handle::SW,
            (_, true, _, true) => Handle::SE,
            (true, ..) => Handle::N,
            (_, true, ..) => Handle::S,
            (_, _, true, _) => Handle::W,
            (_, _, _, true) => Handle::E,
            _ if x > r.left && x < r.right && y > r.top && y < r.bottom => Handle::Move,
            _ => return None,
        })
    }

    /// The crop box follows a drag that started at `from` (DIP) with crop `start`.
    pub fn drag_crop(
        &mut self,
        l: &Layout,
        h: Handle,
        start: Crop,
        from: (f32, f32),
        to: (f32, f32),
    ) {
        let Some(f) = self.photo_rect(l) else { return };
        let (fw, fh) = self.frame();
        // DIP on screen → frame pixels.
        let k = fw / (f.right - f.left);
        let (dx, dy) = ((to.0 - from.0) * k, (to.1 - from.1) * k);
        self.edit.crop = edit::drag_crop(start, h, dx, dy, self.ratio(), fw, fh);
        self.dirty = true;
    }

    pub fn layout(&self, ww: f32, wh: f32) -> Layout {
        let panel = rect(ww - MARGIN - PANEL_W, TOP, ww - MARGIN, wh - MARGIN);
        let area = rect(MARGIN + 8.0, TOP, panel.left - MARGIN - 8.0, wh - MARGIN);
        let (x0, x1) = (panel.left + PAD, panel.right - PAD);
        let mut controls = Vec::new();
        let mut sliders = Vec::new();
        // Tabs.
        let tw = (x1 - x0) / 3.0;
        for (k, (t, _)) in TABS.iter().enumerate() {
            let l = x0 + k as f32 * tw;
            controls.push((
                Control::Tab(*t),
                rect(l, panel.top + 14.0, l + tw, panel.top + 46.0),
            ));
        }
        // The footer, from the bottom up.
        let buttons_top = panel.bottom - PAD - 36.0;
        let half = (x1 - x0 - 8.0) / 2.0;
        controls.push((
            Control::Cancel,
            rect(x0, buttons_top, x0 + half, buttons_top + 36.0),
        ));
        controls.push((
            Control::Save,
            rect(x1 - half, buttons_top, x1, buttons_top + 36.0),
        ));
        let links = buttons_top - 34.0;
        if self.in_place {
            controls.push((Control::SaveCopy, rect(x0, links, x0 + 120.0, links + 24.0)));
        }
        controls.push((Control::ResetAll, rect(x1 - 90.0, links, x1, links + 24.0)));
        let mut bottom = links - 8.0;
        if self.can_revert {
            let r = links - 30.0;
            controls.push((Control::Revert, rect(x0, r, x0 + 160.0, r + 24.0)));
            bottom = r - 8.0;
        }
        // The tab's contents.
        let mut y = panel.top + 64.0;
        let row = |y: f32, h: f32| rect(x0, y, x1, y + h);
        match self.tab {
            Tab::Crop => {
                controls.push((Control::RotateLeft, rect(x0, y, x0 + half, y + 36.0)));
                controls.push((Control::Mirror, rect(x1 - half, y, x1, y + 36.0)));
                y += 52.0;
                let r = row(y, 44.0);
                sliders.push((Slider::Straighten, "Straighten", r, track(&r)));
                y += 60.0;
                // "Aspect ratio" heading, then the shapes in three columns.
                y += 22.0;
                let cw = (x1 - x0 - 16.0) / 3.0;
                for (k, (a, _)) in ASPECTS.iter().enumerate() {
                    let (c, rr) = (k % 3, k / 3);
                    let l = x0 + c as f32 * (cw + 8.0);
                    let t = y + rr as f32 * 40.0;
                    controls.push((Control::Aspect(*a), rect(l, t, l + cw, t + 32.0)));
                }
                y += 88.0;
                controls.push((Control::Portrait(false), rect(x0, y, x0 + half, y + 32.0)));
                controls.push((Control::Portrait(true), rect(x1 - half, y, x1, y + 32.0)));
                y += 48.0;
                controls.push((Control::ResetCrop, rect(x0, y, x0 + 120.0, y + 24.0)));
            }
            Tab::Adjust => {
                let h = ((bottom - y) / ADJUST.len() as f32).clamp(30.0, 50.0);
                for (s, label) in ADJUST {
                    let r = row(y, h - 4.0);
                    sliders.push((s, label, r, track(&r)));
                    y += h;
                }
            }
            Tab::Filters => {
                let cw = (x1 - x0 - 16.0) / 3.0;
                for (k, look) in LOOKS.iter().enumerate() {
                    let (c, rr) = (k % 3, k / 3);
                    let l = x0 + c as f32 * (cw + 8.0);
                    let t = y + rr as f32 * (cw + 26.0);
                    controls.push((Control::Look(*look), rect(l, t, l + cw, t + cw + 20.0)));
                }
                y += 3.0 * (cw + 26.0) + 8.0;
                if self.edit.look != Look::Original {
                    let r = row(y, 44.0);
                    sliders.push((Slider::Strength, "Strength", r, track(&r)));
                }
            }
        }
        Layout {
            panel,
            area,
            controls,
            sliders,
        }
    }

    pub fn hit(&self, l: &Layout, x: f32, y: f32) -> Option<Control> {
        let inside = |r: &Rect| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if let Some((s, ..)) = l.sliders.iter().find(|(_, _, r, _)| inside(r)) {
            return Some(Control::Slider(*s));
        }
        l.controls.iter().find(|(_, r)| inside(r)).map(|(c, _)| *c)
    }

    /// Draw the panel and (while cropping) the crop box, on the overlay layer.
    pub fn draw_overlay(&self, g: &mut Gfx, l: &Layout, hover: Option<Control>) -> Result<()> {
        let white = color(0xffffff, 0.95);
        let muted = color(0xffffff, 0.6);
        let accent = color(0x60cdff, 1.0);
        // The crop box: dimmed outside, thirds inside, handles at the corners.
        if let (Some(c), Some(f)) = (self.crop_rect(l), self.photo_rect(l)) {
            let dim = color(0x000000, 0.55);
            for r in [
                rect(f.left, f.top, f.right, c.top),
                rect(f.left, c.bottom, f.right, f.bottom),
                rect(f.left, c.top, c.left, c.bottom),
                rect(c.right, c.top, f.right, c.bottom),
            ] {
                if r.right > r.left && r.bottom > r.top {
                    g.fill_round(r, 0.0, dim)?;
                }
            }
            let thin = color(0xffffff, 0.35);
            for k in 1..3 {
                let x = c.left + (c.right - c.left) * k as f32 / 3.0;
                let y = c.top + (c.bottom - c.top) * k as f32 / 3.0;
                g.line((x, c.top), (x, c.bottom), thin, 1.0)?;
                g.line((c.left, y), (c.right, y), thin, 1.0)?;
            }
            g.stroke_round(c, 0.0, color(0xffffff, 0.9), 1.5)?;
            let (len, w) = (18.0, 3.5);
            for (cx, cy, sx, sy) in [
                (c.left, c.top, 1.0, 1.0),
                (c.right, c.top, -1.0, 1.0),
                (c.left, c.bottom, 1.0, -1.0),
                (c.right, c.bottom, -1.0, -1.0),
            ] {
                g.line((cx, cy), (cx + sx * len, cy), white, w)?;
                g.line((cx, cy), (cx, cy + sy * len), white, w)?;
            }
        }
        // The panel.
        let p = l.panel;
        g.fill_round(p, 12.0, color(0x202020, 0.86))?;
        g.stroke_round(
            rect(p.left + 0.5, p.top + 0.5, p.right - 0.5, p.bottom - 0.5),
            12.0,
            color(0xffffff, 0.10),
            1.0,
        )?;
        let button = |g: &mut Gfx, r: Rect, label: &str, on: bool, hot: bool| -> Result<()> {
            let fill: Color = if on {
                color(0xffffff, 0.16)
            } else if hot {
                color(0xffffff, 0.10)
            } else {
                color(0xffffff, 0.06)
            };
            g.fill_round(r, 6.0, fill)?;
            g.text(label, r, 13.0, white)
        };
        for (c, r) in &l.controls {
            let hot = hover == Some(*c);
            match c {
                Control::Tab(t) => {
                    let label = TABS.iter().find(|(x, _)| x == t).map_or("", |(_, s)| s);
                    if *t == self.tab {
                        g.fill_round(*r, 6.0, color(0xffffff, 0.14))?;
                    } else if hot {
                        g.fill_round(*r, 6.0, color(0xffffff, 0.07))?;
                    }
                    g.text(label, *r, 13.0, if *t == self.tab { white } else { muted })?;
                }
                Control::RotateLeft => button(g, *r, "Rotate", false, hot)?,
                Control::Mirror => button(g, *r, "Mirror", self.edit.mirror, hot)?,
                Control::Aspect(a) => {
                    let label = ASPECTS.iter().find(|(x, _)| x == a).map_or("", |(_, s)| s);
                    button(g, *r, label, *a == self.aspect, hot)?;
                }
                Control::Portrait(p) => {
                    let usable = !matches!(self.aspect, Aspect::Free | Aspect::Square);
                    let label = if *p { "Portrait" } else { "Landscape" };
                    if usable {
                        button(g, *r, label, *p == self.portrait, hot)?;
                    } else {
                        g.fill_round(*r, 6.0, color(0xffffff, 0.03))?;
                        g.text(label, *r, 13.0, color(0xffffff, 0.3))?;
                    }
                }
                Control::ResetCrop => {
                    g.text_left("Reset crop", *r, 13.0, accent, hot)?;
                }
                Control::Look(look) => {
                    let thumb = rect(r.left, r.top, r.right, r.bottom - 20.0);
                    if let Some((_, Some(t))) = self.looks.iter().find(|(x, _)| x == look) {
                        g.draw_photo(
                            t,
                            thumb,
                            6.0,
                            false,
                            true,
                            lumita_render::sizing::Filter::HighQuality,
                        )?;
                    }
                    if self.edit.look == *look {
                        g.stroke_round(thumb, 6.0, accent, 2.5)?;
                    } else if hot {
                        g.stroke_round(thumb, 6.0, color(0xffffff, 0.5), 1.5)?;
                    }
                    let label = rect(r.left, r.bottom - 18.0, r.right, r.bottom);
                    g.text(look.name(), label, 12.0, white)?;
                }
                Control::Save => {
                    let busy = self.saving;
                    let fill = if busy {
                        color(0x60cdff, 0.5)
                    } else if self.edit.is_identity() {
                        color(0x60cdff, 0.35)
                    } else {
                        color(0x60cdff, if hot { 1.0 } else { 0.92 })
                    };
                    g.fill_round(*r, 6.0, fill)?;
                    let label = if busy {
                        "Saving…"
                    } else if self.in_place {
                        "Save"
                    } else {
                        "Save a copy"
                    };
                    g.text(label, *r, 13.0, color(0x000000, 0.9))?;
                }
                Control::Cancel => button(g, *r, "Cancel", false, hot)?,
                Control::SaveCopy => g.text_left("Save as copy", *r, 13.0, accent, hot)?,
                Control::ResetAll => {
                    if !self.edit.is_identity() {
                        g.text_left("Reset all", *r, 13.0, accent, hot)?;
                    }
                }
                Control::Revert => g.text_left("Revert to original", *r, 13.0, accent, hot)?,
                Control::Slider(_) => {}
            }
        }
        if self.tab == Tab::Crop
            && let Some((_, r)) = l
                .controls
                .iter()
                .find(|(c, _)| *c == Control::Aspect(Aspect::Free))
        {
            let h = rect(r.left, r.top - 24.0, r.left + 200.0, r.top - 4.0);
            g.text_left("Aspect ratio", h, 11.0, muted, false)?;
        }
        for (s, label, r, t) in &l.sliders {
            let v = s.get(&self.edit);
            let lr = rect(r.left, r.top, r.right, r.top + 18.0);
            g.text_left(label, lr, 12.0, white, false)?;
            let value = s.label(&self.edit);
            let vw = g.text_width(&value, 12.0)?;
            g.text_left(
                &value,
                rect(r.right - vw - 2.0, r.top, r.right, r.top + 18.0),
                12.0,
                muted,
                false,
            )?;
            let cy = (t.top + t.bottom) / 2.0;
            g.fill_round(
                rect(t.left, cy - 2.0, t.right, cy + 2.0),
                2.0,
                color(0xffffff, 0.2),
            )?;
            let at = |v: f32| t.left + (v - s.min()) / (1.0 - s.min()) * (t.right - t.left);
            // Filled from zero (the middle; the left end for strength) to the value.
            let (x, zero) = (at(v), at(s.min().max(0.0)));
            let (a, b) = if x < zero { (x, zero) } else { (zero, x) };
            if b > a {
                g.fill_round(rect(a, cy - 2.0, b, cy + 2.0), 2.0, accent)?;
            }
            g.fill_round(rect(x - 7.0, cy - 7.0, x + 7.0, cy + 7.0), 7.0, white)?;
        }
        Ok(())
    }
}

/// A slider row's track: the lower part of the row.
fn track(r: &Rect) -> Rect {
    rect(r.left + 7.0, r.bottom - 18.0, r.right - 7.0, r.bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upright_edits_match_exif_orientations() {
        // A 3 × 2 image whose pixels know where they are, turned upright for every orientation
        // must match what the GPU matrix does (Orientation::matrix).
        let mut pixels = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                pixels.extend([x, y, 0, 255]);
            }
        }
        let img = Image {
            width: 3,
            height: 2,
            stride: 12,
            pixels,
        };
        for v in 1..=8 {
            let o = Orientation::from_exif(v);
            let up = upright(&img, o);
            let (dw, dh) = o.display_size(3, 2);
            assert_eq!((up.width, up.height), (dw, dh), "{o:?}");
            let m = o.matrix(3.0, 2.0);
            for sy in 0..2u32 {
                for sx in 0..3u32 {
                    let (cx, cy) = (f64::from(sx) + 0.5, f64::from(sy) + 0.5);
                    let dx = cx * m[0] + cy * m[2] + m[4];
                    let dy = cx * m[1] + cy * m[3] + m[5];
                    let p = up.pixel(dx.floor() as u32, dy.floor() as u32);
                    assert_eq!((p[0], p[1]), (sx as u8, sy as u8), "{o:?} at ({sx},{sy})");
                }
            }
        }
    }

    #[test]
    fn sliders_map_the_track() {
        let t = rect(100.0, 0.0, 300.0, 10.0);
        assert_eq!(Editor::slider_value(Slider::Exposure, &t, 200.0), 0.0);
        assert_eq!(Editor::slider_value(Slider::Exposure, &t, 50.0), -1.0);
        assert_eq!(Editor::slider_value(Slider::Strength, &t, 200.0), 0.5);
        let mut e = Edit::default();
        Slider::Straighten.set(&mut e, 0.5);
        assert_eq!(e.angle, 22.5);
        assert_eq!(Slider::Straighten.label(&e), "22.5°");
    }
}
