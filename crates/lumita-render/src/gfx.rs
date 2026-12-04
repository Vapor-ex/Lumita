//! Direct3D 11 + Direct2D + DirectComposition (design §4). Each layer is a composition visual with
//! its own premultiplied-alpha swap chain, so the DWM backdrop shows through, and opacity can be
//! animated by the compositor without redrawing.
//!
//! Learned in the spike: layers are added with `insertAbove = false` (which stacks upwards); the
//! composition target is created with `topmost = false` so WinUI child windows appear above it;
//! device creation runs on a worker thread in parallel with reading the photo.

use std::mem::ManuallyDrop;

use lumita_media::{Image, Orientation};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

use crate::sizing::Filter;

/// Layers, bottom to top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// Library grid and panels (0.2).
    Scene = 0,
    /// The photo: the embedded preview, then whatever is current.
    Photo = 1,
    /// The sharp decode, faded in over the preview.
    Sharp = 2,
    /// Controls: caption buttons, toolbar, filmstrip.
    Overlay = 3,
}

const LAYERS: usize = 4;

struct Surface {
    visual: IDCompositionVisual2,
    swap: IDXGISwapChain1,
    target: Option<ID2D1Bitmap1>,
}

pub type Rect = D2D_RECT_F;
pub type Color = D2D1_COLOR_F;

pub const fn rect(l: f32, t: f32, r: f32, b: f32) -> Rect {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

pub fn color(hex: u32, a: f32) -> Color {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

/// Device objects that don't need the window, created on a worker thread and handed over.
pub struct Parts {
    d3d: ID3D11Device,
    dxgi_factory: IDXGIFactory2,
    dc: ID2D1DeviceContext,
    dcomp: IDCompositionDesktopDevice,
    pub adapter: String,
}

// SAFETY: the objects are created on one thread and then used only by the UI thread; they are
// never used from two threads at once.
unsafe impl Send for Parts {}

/// Create the GPU device on the **minimum-power adapter** (the integrated GPU on hybrid laptops),
/// so opening a photo never wakes the discrete GPU.
pub fn create_parts() -> Result<Parts> {
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)?;
        let desc = adapter.GetDesc1()?;
        let name = String::from_utf16_lossy(&desc.Description)
            .trim_end_matches('\0')
            .to_string();
        let mut d3d = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?;
        let d3d = d3d.ok_or(windows::Win32::Foundation::E_FAIL)?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dc = d2d
            .CreateDevice(&dxgi)?
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice3(&dxgi)?;
        Ok(Parts {
            d3d,
            dxgi_factory: factory.cast()?,
            dc,
            dcomp,
            adapter: name,
        })
    }
}

/// A photo uploaded to the GPU, with what is needed to draw it upright.
#[derive(Clone)]
pub struct GpuPhoto {
    pub bitmap: ID2D1Bitmap1,
    pub orientation: Orientation,
}

pub struct Gfx {
    dc: ID2D1DeviceContext,
    dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    /// Corner radius (DIP) everything is clipped to; 0 for square corners.
    corners: f32,
    surfaces: Vec<Surface>,
    dxgi_factory: IDXGIFactory2,
    d3d: ID3D11Device,
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
    shadow: Option<(Rect, f32, ID2D1Effect)>,
    /// DirectWrite, created on first use (the viewer's first frame has no text).
    text_formats: Vec<(u32, IDWriteTextFormat)>,
    dwrite: Option<IDWriteFactory>,
}

impl Gfx {
    pub fn new(parts: Parts, hwnd: HWND, width: u32, height: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let Parts {
                d3d,
                dxgi_factory,
                dc,
                dcomp,
                ..
            } = parts;
            let target = dcomp.CreateTargetForHwnd(hwnd, false)?;
            let root = dcomp.CreateVisual()?;
            let mut g = Gfx {
                dc,
                dcomp,
                _target: target,
                root: root.clone(),
                corners: 0.0,
                surfaces: Vec::new(),
                dxgi_factory,
                d3d,
                width,
                height,
                dpi,
                shadow: None,
                text_formats: Vec::new(),
                dwrite: None,
            };
            for _ in 0..LAYERS {
                let visual = g.dcomp.CreateVisual()?;
                let swap = g.make_swap(width, height)?;
                visual.SetContent(&swap)?;
                root.AddVisual(&visual, false, None)?;
                g.surfaces.push(Surface {
                    visual,
                    swap,
                    target: None,
                });
            }
            g._target.SetRoot(&root)?;
            Ok(g)
        }
    }

    fn make_swap(&self, w: u32, h: u32) -> Result<IDXGISwapChain1> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w.max(1),
            Height: h.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        unsafe {
            self.dxgi_factory
                .CreateSwapChainForComposition(&self.d3d, &desc, None)
        }
    }

    pub fn resize(&mut self, w: u32, h: u32, dpi: f32) -> Result<()> {
        if (w, h, dpi) == (self.width, self.height, self.dpi) || w == 0 || h == 0 {
            return Ok(());
        }
        (self.width, self.height, self.dpi) = (w, h, dpi);
        unsafe {
            self.dc.SetTarget(None);
            for s in &mut self.surfaces {
                s.target = None;
                s.swap
                    .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            }
        }
        self.apply_clip()
    }

    /// Clip everything drawn to the window with rounded corners (`radius` DIP; 0: square), for
    /// when DWM does not round the window itself (no backdrop). Takes effect at the next commit.
    pub fn set_corner_radius(&mut self, radius: f32) -> Result<()> {
        if radius != self.corners {
            self.corners = radius;
            self.apply_clip()?;
        }
        Ok(())
    }

    fn apply_clip(&self) -> Result<()> {
        unsafe {
            if self.corners <= 0.0 {
                return self.root.SetClip(None);
            }
            let clip = self.dcomp.CreateRectangleClip()?;
            let r = self.corners * self.scale();
            clip.SetLeft2(0.0)?;
            clip.SetTop2(0.0)?;
            clip.SetRight2(self.width as f32)?;
            clip.SetBottom2(self.height as f32)?;
            clip.SetTopLeftRadiusX2(r)?;
            clip.SetTopLeftRadiusY2(r)?;
            clip.SetTopRightRadiusX2(r)?;
            clip.SetTopRightRadiusY2(r)?;
            clip.SetBottomLeftRadiusX2(r)?;
            clip.SetBottomLeftRadiusY2(r)?;
            clip.SetBottomRightRadiusX2(r)?;
            clip.SetBottomRightRadiusY2(r)?;
            self.root.SetClip(&clip)
        }
    }

    /// Scale factor (1.0 at 96 DPI).
    pub fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    /// Window size in DIP.
    pub fn size_dip(&self) -> (f32, f32) {
        let s = self.scale();
        (self.width as f32 / s, self.height as f32 / s)
    }

    /// Begin drawing a layer in DIP; the layer starts transparent.
    pub fn begin(&mut self, layer: Layer) -> Result<()> {
        let i = layer as usize;
        unsafe {
            if self.surfaces[i].target.is_none() {
                let surface: IDXGISurface = self.surfaces[i].swap.GetBuffer(0)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: self.dpi,
                    dpiY: self.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    colorContext: ManuallyDrop::new(None),
                };
                self.surfaces[i].target = Some(
                    self.dc
                        .CreateBitmapFromDxgiSurface(&surface, Some(&props))?,
                );
            }
            let target: ID2D1Image = self.surfaces[i]
                .target
                .as_ref()
                .ok_or(windows::Win32::Foundation::E_FAIL)?
                .cast()?;
            self.dc.SetTarget(&target);
            self.dc.SetDpi(self.dpi, self.dpi);
            self.dc.BeginDraw();
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.Clear(Some(&color(0, 0.0)));
        }
        Ok(())
    }

    pub fn end(&mut self, layer: Layer) -> Result<()> {
        unsafe {
            self.dc.EndDraw(None, None)?;
            self.surfaces[layer as usize]
                .swap
                .Present(1, DXGI_PRESENT(0))
                .ok()
        }
    }

    /// Clear a layer to transparent.
    pub fn clear(&mut self, layer: Layer) -> Result<()> {
        self.begin(layer)?;
        self.end(layer)
    }

    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp.Commit() }
    }

    /// Block until the compositor has picked up the last commit.
    pub fn wait_commit(&self) -> Result<()> {
        unsafe { self.dcomp.WaitForCommitCompletion() }
    }

    /// Upload decoded pixels (premultiplied BGRA).
    pub fn upload(&self, img: &Image, orientation: Orientation) -> Result<GpuPhoto> {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        let bitmap = unsafe {
            self.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: img.width,
                    height: img.height,
                },
                Some(img.pixels.as_ptr() as *const _),
                img.stride,
                &props,
            )?
        };
        Ok(GpuPhoto {
            bitmap,
            orientation,
        })
    }

    /// Like [`Gfx::upload`], but copies into `reuse` when it has the same size (video frames:
    /// no new GPU bitmap thirty times a second).
    pub fn upload_reuse(
        &self,
        reuse: Option<&GpuPhoto>,
        img: &Image,
        orientation: Orientation,
    ) -> Result<GpuPhoto> {
        if let Some(r) = reuse {
            let size = unsafe { r.bitmap.GetPixelSize() };
            if (size.width, size.height) == (img.width, img.height) {
                unsafe {
                    r.bitmap
                        .CopyFromMemory(None, img.pixels.as_ptr() as *const _, img.stride)?;
                }
                return Ok(GpuPhoto {
                    bitmap: r.bitmap.clone(),
                    orientation,
                });
            }
        }
        self.upload(img, orientation)
    }

    fn brush(&self, c: Color) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.dc.CreateSolidColorBrush(&c, None) }
    }

    pub fn fill_round(&self, r: Rect, radius: f32, c: Color) -> Result<()> {
        let b = self.brush(c)?;
        unsafe {
            self.dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                &b,
            );
        }
        Ok(())
    }

    /// Outline a rounded rectangle (the stroke is centered on `r`'s edge).
    pub fn stroke_round(&self, r: Rect, radius: f32, c: Color, width: f32) -> Result<()> {
        let b = self.brush(c)?;
        unsafe {
            self.dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                &b,
                width,
                None,
            );
        }
        Ok(())
    }

    pub fn line(&self, a: (f32, f32), b: (f32, f32), c: Color, width: f32) -> Result<()> {
        let br = self.brush(c)?;
        unsafe {
            self.dc.DrawLine(
                Vector2 { X: a.0, Y: a.1 },
                Vector2 { X: b.0, Y: b.1 },
                &br,
                width,
                None,
            );
        }
        Ok(())
    }

    /// Draw a photo upright into `dest` (DIP, in display orientation) with rounded corners and an
    /// optional drop shadow. `fill` crops the center to `dest`'s shape (tiles, filmstrip) instead
    /// of assuming `dest` has the photo's aspect ratio (viewer).
    pub fn draw_photo(
        &mut self,
        photo: &GpuPhoto,
        dest: Rect,
        radius: f32,
        shadow: bool,
        fill: bool,
        filter: Filter,
    ) -> Result<()> {
        unsafe {
            if shadow {
                self.shadow(dest, radius)?;
            }
            let factory = self.dc.GetFactory()?;
            let geo = factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
                rect: dest,
                radiusX: radius,
                radiusY: radius,
            })?;
            let mut params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect(-1e7, -1e7, 1e7, 1e7),
                geometricMask: ManuallyDrop::new(Some(geo.cast()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None);

            // Stored pixels → upright: the orientation matrix maps a stored w × h photo onto its
            // display size; then scale and move that onto `dest` (cropping for `fill`).
            let size = photo.bitmap.GetSize();
            let (sw, sh) = (size.width as f64, size.height as f64);
            let o = photo.orientation;
            let (uw, uh) = if o.swaps_axes() { (sh, sw) } else { (sw, sh) };
            let (dw, dh) = (
                (dest.right - dest.left) as f64,
                (dest.bottom - dest.top) as f64,
            );
            let (kx, ky, ox, oy) = if fill {
                let k = (dw / uw).max(dh / uh);
                (k, k, (dw - uw * k) / 2.0, (dh - uh * k) / 2.0)
            } else {
                (dw / uw, dh / uh, 0.0, 0.0)
            };
            let m = o.matrix(sw, sh);
            let t = Matrix3x2 {
                M11: (m[0] * kx) as f32,
                M12: (m[1] * ky) as f32,
                M21: (m[2] * kx) as f32,
                M22: (m[3] * ky) as f32,
                M31: (m[4] * kx + dest.left as f64 + ox) as f32,
                M32: (m[5] * ky + dest.top as f64 + oy) as f32,
            };
            self.dc.SetTransform(&t);
            let mode = match filter {
                Filter::Nearest => D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Filter::HighQuality => D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            };
            let src = rect(0.0, 0.0, size.width, size.height);
            self.dc
                .DrawBitmap(&photo.bitmap, Some(&src), 1.0, mode, None, None);
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.PopLayer();
            ManuallyDrop::drop(&mut params.geometricMask);
        }
        Ok(())
    }

    /// Clip what is drawn next to a rounded rectangle, until [`Gfx::pop_clip`].
    pub fn push_clip_round(&mut self, r: Rect, radius: f32) -> Result<()> {
        unsafe {
            let factory = self.dc.GetFactory()?;
            let geo = factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            })?;
            let mut params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect(-1e7, -1e7, 1e7, 1e7),
                geometricMask: ManuallyDrop::new(Some(geo.cast()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None);
            ManuallyDrop::drop(&mut params.geometricMask);
        }
        Ok(())
    }

    pub fn pop_clip(&mut self) {
        unsafe { self.dc.PopLayer() };
    }

    /// A soft drop shadow for a photo at `dest` (cached while `dest` stays the same).
    pub fn shadow(&mut self, dest: Rect, radius: f32) -> Result<()> {
        unsafe {
            let stale = !matches!(&self.shadow, Some((r, rad, _)) if *r == dest && *rad == radius);
            if stale {
                let prev = self.dc.GetTarget()?;
                self.dc.EndDraw(None, None)?;
                let list = self.dc.CreateCommandList()?;
                self.dc.SetTarget(&list);
                self.dc.BeginDraw();
                self.fill_round(dest, radius, color(0, 1.0))?;
                self.dc.EndDraw(None, None)?;
                list.Close()?;
                let fx = self.dc.CreateEffect(&CLSID_D2D1Shadow)?;
                fx.SetInput(0, &list, true);
                fx.SetValue(
                    D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32,
                    D2D1_PROPERTY_TYPE_FLOAT,
                    &10f32.to_le_bytes(),
                )?;
                let c: Vec<u8> = [0.0f32, 0.0, 0.0, 0.38]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect();
                fx.SetValue(
                    D2D1_SHADOW_PROP_COLOR.0 as u32,
                    D2D1_PROPERTY_TYPE_VECTOR4,
                    &c,
                )?;
                self.shadow = Some((dest, radius, fx));
                self.dc.SetTarget(&prev);
                self.dc.BeginDraw();
                self.dc.SetTransform(&Matrix3x2::identity());
            }
            if let Some((_, _, fx)) = &self.shadow {
                self.dc.DrawImage(
                    &fx.GetOutput()?,
                    Some(&Vector2 { X: 0.0, Y: 6.0 }),
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
            }
        }
        Ok(())
    }

    /// Draw one line of text centered in `r` (Segoe UI Variable, `size` DIP).
    pub fn text(&mut self, s: &str, r: Rect, size: f32, c: Color) -> Result<()> {
        self.draw_text(s, r, size, c, Style::Center)
    }

    /// Draw a Windows system icon (Segoe Fluent Icons, with Segoe MDL2 Assets as the fallback
    /// on systems without it) centered in `r`; `mirror` flips it left to right.
    pub fn icon(&mut self, glyph: char, r: Rect, size: f32, c: Color, mirror: bool) -> Result<()> {
        if mirror {
            let cx = (r.left + r.right) / 2.0;
            unsafe {
                self.dc.SetTransform(&Matrix3x2 {
                    M11: -1.0,
                    M12: 0.0,
                    M21: 0.0,
                    M22: 1.0,
                    M31: 2.0 * cx,
                    M32: 0.0,
                });
            }
        }
        let drawn = self.draw_text(glyph.encode_utf8(&mut [0; 4]), r, size, c, Style::Icon);
        if mirror {
            unsafe { self.dc.SetTransform(&Matrix3x2::identity()) };
        }
        drawn
    }

    /// The width (DIP) of one line of text at `size`.
    pub fn text_width(&mut self, s: &str, size: f32) -> Result<f32> {
        let format = self.text_format(size, Style::Center)?;
        let wide: Vec<u16> = s.encode_utf16().collect();
        let f = self
            .dwrite
            .as_ref()
            .ok_or(windows::Win32::Foundation::E_FAIL)?;
        unsafe {
            let layout = f.CreateTextLayout(&wide, &format, 10_000.0, 1_000.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok(m.widthIncludingTrailingWhitespace)
        }
    }

    /// One line of text, left-aligned and vertically centered in `r`, cut with "…" when it
    /// does not fit (`bold`: semibold, for headings).
    pub fn text_left(&mut self, s: &str, r: Rect, size: f32, c: Color, bold: bool) -> Result<()> {
        let style = if bold { Style::LeftBold } else { Style::Left };
        self.draw_text(s, r, size, c, style)
    }

    fn draw_text(&mut self, s: &str, r: Rect, size: f32, c: Color, style: Style) -> Result<()> {
        let format = self.text_format(size, style)?;
        let brush = self.brush(c)?;
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.dc.DrawText(
                &wide,
                &format,
                &r,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    fn text_format(&mut self, size: f32, style: Style) -> Result<IDWriteTextFormat> {
        let key = (size * 10.0) as u32 | (style as u32) << 28;
        let icons = style == Style::Icon;
        if !self.text_formats.iter().any(|(k, _)| *k == key) {
            if self.dwrite.is_none() {
                self.dwrite = Some(unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? });
            }
            let f = self
                .dwrite
                .as_ref()
                .ok_or(windows::Win32::Foundation::E_FAIL)?;
            let family = if !icons {
                windows::core::w!("Segoe UI Variable Text")
            } else if has_font(f, windows::core::w!("Segoe Fluent Icons")) {
                windows::core::w!("Segoe Fluent Icons")
            } else {
                windows::core::w!("Segoe MDL2 Assets")
            };
            let format = unsafe {
                let weight = if style == Style::LeftBold {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                };
                let format = f.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    windows::core::w!(""),
                )?;
                let left = matches!(style, Style::Left | Style::LeftBold);
                format.SetTextAlignment(if left {
                    DWRITE_TEXT_ALIGNMENT_LEADING
                } else {
                    DWRITE_TEXT_ALIGNMENT_CENTER
                })?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                if left {
                    // One line, cut with an ellipsis.
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    let sign = f.CreateEllipsisTrimmingSign(&format)?;
                    format.SetTrimming(
                        &DWRITE_TRIMMING {
                            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                            delimiter: 0,
                            delimiterCount: 0,
                        },
                        &sign,
                    )?;
                }
                format
            };
            self.text_formats.push((key, format));
        }
        let format = self
            .text_formats
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, f)| f.clone())
            .ok_or(windows::Win32::Foundation::E_FAIL)?;
        Ok(format)
    }

    /// Ease-out cubic from `from` to `to` over `secs`, as a compositor animation.
    fn ease(&self, from: f32, to: f32, secs: f64) -> Result<IDCompositionAnimation> {
        unsafe {
            let a = self.dcomp.CreateAnimation()?;
            let d = (to - from) as f64;
            let t = secs;
            a.AddCubic(
                0.0,
                from,
                (3.0 * d / t) as f32,
                (-3.0 * d / (t * t)) as f32,
                (d / (t * t * t)) as f32,
            )?;
            a.End(t, to)?;
            Ok(a)
        }
    }

    /// Fade a layer on the compositor (cross-fades, controls); takes effect at the next commit.
    pub fn fade(&self, layer: Layer, from: f32, to: f32, secs: f64) -> Result<()> {
        unsafe {
            let v: IDCompositionVisual3 = self.surfaces[layer as usize].visual.cast()?;
            v.SetOpacity(&self.ease(from, to, secs)?)
        }
    }

    pub fn set_opacity(&self, layer: Layer, value: f32) -> Result<()> {
        unsafe {
            let v: IDCompositionVisual3 = self.surfaces[layer as usize].visual.cast()?;
            v.SetOpacity2(value)
        }
    }
}

/// Whether a font family is installed.
fn has_font(f: &IDWriteFactory, family: windows::core::PCWSTR) -> bool {
    unsafe {
        let mut fonts = None;
        if f.GetSystemFontCollection(&mut fonts, false).is_err() {
            return false;
        }
        let (mut index, mut exists) = (0, windows::core::BOOL(0));
        fonts.is_some_and(|c| {
            c.FindFamilyName(family, &mut index, &mut exists).is_ok() && exists.as_bool()
        })
    }
}

/// How a line of text is set.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Center = 0,
    Icon = 1,
    Left = 2,
    LeftBold = 3,
}
