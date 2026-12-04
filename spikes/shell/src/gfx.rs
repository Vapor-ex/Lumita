//! Direct3D 11 + Direct2D + DirectComposition: three layers (scene, photo, overlay), each a visual
//! with its own premultiplied-alpha swap chain, so the DWM backdrop shows through and opacity and
//! transforms can be animated by the compositor.

use std::mem::ManuallyDrop;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows_numerics::{Matrix3x2, Vector2};

pub const SCENE: usize = 0;
pub const PHOTO: usize = 1;
pub const OVERLAY: usize = 2;

pub struct Layer {
    pub visual: IDCompositionVisual2,
    swap: IDXGISwapChain1,
    target: Option<ID2D1Bitmap1>,
}

pub struct Gfx {
    pub dc: ID2D1DeviceContext,
    pub dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    pub layers: Vec<Layer>,
    dxgi_factory: IDXGIFactory2,
    d3d: ID3D11Device,
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
    shadow: Option<(D2D_RECT_F, ID2D1Effect)>,
}

pub fn color(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

pub fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

/// The device objects, which don't need the window. Created on a worker thread while the main thread
/// reads the photo and creates the window; then handed over (used by one thread at a time).
pub struct Parts {
    d3d: ID3D11Device,
    dxgi_factory: IDXGIFactory2,
    dc: ID2D1DeviceContext,
    dcomp: IDCompositionDesktopDevice,
}
unsafe impl Send for Parts {}

pub fn create_parts() -> Result<Parts> {
    unsafe {
        let mut d3d = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?;
        let d3d = d3d.unwrap();
        let dxgi: IDXGIDevice = d3d.cast()?;
        let adapter = dxgi.GetAdapter()?;
        let desc = adapter.GetDesc()?;
        let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
        crate::timing::log(&format!("adapter: {name}"));
        let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dc = factory.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice3(&dxgi)?;
        Ok(Parts { d3d, dxgi_factory, dc, dcomp })
    }
}

impl Gfx {
    pub fn new(parts: Parts, hwnd: HWND, width: u32, height: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let Parts { d3d, dxgi_factory, dc, dcomp } = parts;
            // topmost = false: our layers render beneath child windows, so on-demand WinUI panels (child
            // windows) appear above them.
            let target = dcomp.CreateTargetForHwnd(hwnd, false)?;
            let root = dcomp.CreateVisual()?;
            let mut g = Gfx {
                dc,
                dcomp,
                _target: target,
                layers: Vec::new(),
                dxgi_factory,
                d3d,
                width,
                height,
                dpi,
                shadow: None,
            };
            for _ in 0..3 {
                let visual = g.dcomp.CreateVisual()?;
                let swap = g.make_swap(width, height)?;
                visual.SetContent(&swap)?;
                // With no reference visual, insertAbove = false adds at the TOP of the z-order
                // (true would add at the bottom), so layers stack scene < photo < overlay.
                root.AddVisual(&visual, false, None)?;
                g.layers.push(Layer { visual, swap, target: None });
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
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        unsafe { self.dxgi_factory.CreateSwapChainForComposition(&self.d3d, &desc, None) }
    }

    pub fn resize(&mut self, w: u32, h: u32, dpi: f32) -> Result<()> {
        if (w, h, dpi) == (self.width, self.height, self.dpi) || w == 0 || h == 0 {
            return Ok(());
        }
        self.width = w;
        self.height = h;
        self.dpi = dpi;
        unsafe {
            self.dc.SetTarget(None);
            for l in &mut self.layers {
                l.target = None;
                l.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            }
        }
        Ok(())
    }

    /// Window size in DIPs.
    pub fn size_dip(&self) -> (f32, f32) {
        let s = self.dpi / 96.0;
        (self.width as f32 / s, self.height as f32 / s)
    }

    /// Begin drawing a layer in DIPs; the layer is cleared to transparent.
    pub fn begin(&mut self, layer: usize) -> Result<()> {
        unsafe {
            if self.layers[layer].target.is_none() {
                let surface: IDXGISurface = self.layers[layer].swap.GetBuffer(0)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: self.dpi,
                    dpiY: self.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    colorContext: ManuallyDrop::new(None),
                };
                self.layers[layer].target = Some(self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?);
            }
            let target: ID2D1Image = self.layers[layer].target.as_ref().unwrap().cast()?;
            self.dc.SetTarget(&target);
            self.dc.SetDpi(self.dpi, self.dpi);
            self.dc.BeginDraw();
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.Clear(Some(&color(0, 0.0)));
        }
        Ok(())
    }

    pub fn end(&mut self, layer: usize) -> Result<()> {
        unsafe {
            self.dc.EndDraw(None, None)?;
            self.layers[layer].swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp.Commit() }
    }

    /// Block until the compositor has picked up the last commit (used to time "first pixels").
    pub fn wait_commit(&self) -> Result<()> {
        unsafe { self.dcomp.WaitForCommitCompletion() }
    }

    pub fn brush(&self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.dc.CreateSolidColorBrush(&c, None) }
    }

    pub fn fill_round(&self, r: D2D_RECT_F, radius: f32, c: D2D1_COLOR_F) -> Result<()> {
        let b = self.brush(c)?;
        unsafe {
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &b);
        }
        Ok(())
    }

    pub fn line(&self, a: (f32, f32), b: (f32, f32), c: D2D1_COLOR_F, width: f32) -> Result<()> {
        let br = self.brush(c)?;
        unsafe {
            self.dc.DrawLine(Vector2 { X: a.0, Y: a.1 }, Vector2 { X: b.0, Y: b.1 }, &br, width, None);
        }
        Ok(())
    }

    pub fn bitmap(&self, src: &IWICBitmapSource) -> Result<ID2D1Bitmap1> {
        unsafe { self.dc.CreateBitmapFromWicBitmap(src, None) }
    }

    /// Draw a photo into `dest` (DIPs) with rounded corners (`radius`, 0 for square) and optionally a
    /// soft drop shadow. `orientation` is the EXIF value. `fill` crops the center to the destination's
    /// shape (tiles, filmstrip) instead of stretching; without it the caller passes a rectangle with
    /// the photo's own aspect ratio (the viewer).
    pub fn draw_photo(&mut self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, orientation: u16, radius: f32, shadow: bool, fill: bool) -> Result<()> {
        unsafe {
            if shadow {
                self.draw_shadow(dest, radius)?;
            }
            let factory = self.dc.GetFactory()?;
            let geo = factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect: dest, radiusX: radius, radiusY: radius })?;
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect(-1e7, -1e7, 1e7, 1e7),
                geometricMask: ManuallyDrop::new(Some(geo.cast()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.dc.PushLayer(&params, None);
            // Orientation: rotate around the destination's center, drawing into the un-rotated box.
            let (cx, cy) = ((dest.left + dest.right) / 2.0, (dest.top + dest.bottom) / 2.0);
            let (dw, dh) = (dest.right - dest.left, dest.bottom - dest.top);
            let (angle, flip_box) = match orientation {
                3 => (180.0, false),
                6 => (90.0, true),
                8 => (270.0, true),
                _ => (0.0, false),
            };
            let (bw, bh) = if flip_box { (dh, dw) } else { (dw, dh) };
            let box_ = rect(cx - bw / 2.0, cy - bh / 2.0, cx + bw / 2.0, cy + bh / 2.0);
            self.dc.SetTransform(&Matrix3x2::rotation_around(angle, Vector2 { X: cx, Y: cy }));
            let mode = if dw > bmp.GetPixelSize().width as f32 * 4.0 {
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
            } else {
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
            };
            // Aspect fill: take the centered part of the bitmap with the box's aspect ratio.
            let size = bmp.GetSize();
            let src = if fill {
                let k = (bw / size.width).max(bh / size.height);
                let (sw, sh) = (bw / k, bh / k);
                let (sx, sy) = ((size.width - sw) / 2.0, (size.height - sh) / 2.0);
                Some(rect(sx, sy, sx + sw, sy + sh))
            } else {
                None
            };
            self.dc.DrawBitmap(bmp, Some(&box_), 1.0, mode, src.as_ref().map(|r| r as *const _), None);
            self.dc.SetTransform(&Matrix3x2::identity());
            self.dc.PopLayer();
            ManuallyDrop::drop(&mut { params }.geometricMask);
        }
        Ok(())
    }

    fn draw_shadow(&mut self, dest: D2D_RECT_F, radius: f32) -> Result<()> {
        unsafe {
            let need = match &self.shadow {
                Some((r, _)) => *r != dest,
                None => true,
            };
            if need {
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
                fx.SetValue(D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &10f32.to_le_bytes())?;
                let mut c = Vec::new();
                for v in [0.0f32, 0.0, 0.0, 0.38] {
                    c.extend_from_slice(&v.to_le_bytes());
                }
                fx.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &c)?;
                self.shadow = Some((dest, fx));
                self.dc.SetTarget(&prev);
                self.dc.BeginDraw();
                self.dc.SetTransform(&Matrix3x2::identity());
            }
            let fx = &self.shadow.as_ref().unwrap().1;
            self.dc.DrawImage(&fx.GetOutput()?, Some(&Vector2 { X: 0.0, Y: 6.0 }), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        }
        Ok(())
    }

    /// Ease-out cubic from `from` to `to` over `secs`, as a compositor animation.
    pub fn ease(&self, from: f32, to: f32, secs: f64) -> Result<IDCompositionAnimation> {
        unsafe {
            let a = self.dcomp.CreateAnimation()?;
            let d = (to - from) as f64;
            let t = secs;
            a.AddCubic(0.0, from, (3.0 * d / t) as f32, (-3.0 * d / (t * t)) as f32, (d / (t * t * t)) as f32)?;
            a.End(t, to)?;
            Ok(a)
        }
    }

    pub fn animate_opacity(&self, layer: usize, from: f32, to: f32, secs: f64) -> Result<()> {
        unsafe {
            let v: IDCompositionVisual3 = self.layers[layer].visual.cast()?;
            v.SetOpacity(&self.ease(from, to, secs)?)?;
        }
        Ok(())
    }

    pub fn set_opacity(&self, layer: usize, value: f32) -> Result<()> {
        unsafe {
            let v: IDCompositionVisual3 = self.layers[layer].visual.cast()?;
            v.SetOpacity2(value)?;
        }
        Ok(())
    }

    /// Animate a layer's uniform scale + translation (pixels) between two states.
    pub fn animate_transform(&self, layer: usize, from: (f32, f32, f32), to: (f32, f32, f32), secs: f64) -> Result<()> {
        unsafe {
            let m = self.dcomp.CreateMatrixTransform()?;
            m.SetMatrix(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 })?;
            m.SetMatrixElement(0, 0, &self.ease(from.0, to.0, secs)?)?;
            m.SetMatrixElement(1, 1, &self.ease(from.0, to.0, secs)?)?;
            m.SetMatrixElement(2, 0, &self.ease(from.1, to.1, secs)?)?;
            m.SetMatrixElement(2, 1, &self.ease(from.2, to.2, secs)?)?;
            self.layers[layer].visual.SetTransform(&m)?;
        }
        Ok(())
    }

    pub fn clear_transform(&self, layer: usize) -> Result<()> {
        unsafe { self.layers[layer].visual.SetTransform2(&Matrix3x2::identity()) }
    }

    /// Animate a rounded rectangle clip on a layer (pixels, in the layer's own coordinates, i.e. before
    /// its transform). Used so the flying photo is cropped down to the tile's square as it lands.
    pub fn animate_clip(&self, layer: usize, from: (D2D_RECT_F, f32), to: (D2D_RECT_F, f32), secs: f64) -> Result<()> {
        unsafe {
            let c = self.dcomp.CreateRectangleClip()?;
            c.SetLeft(&self.ease(from.0.left, to.0.left, secs)?)?;
            c.SetTop(&self.ease(from.0.top, to.0.top, secs)?)?;
            c.SetRight(&self.ease(from.0.right, to.0.right, secs)?)?;
            c.SetBottom(&self.ease(from.0.bottom, to.0.bottom, secs)?)?;
            let r = self.ease(from.1, to.1, secs)?;
            c.SetTopLeftRadiusX(&r)?;
            c.SetTopLeftRadiusY(&r)?;
            c.SetTopRightRadiusX(&r)?;
            c.SetTopRightRadiusY(&r)?;
            c.SetBottomLeftRadiusX(&r)?;
            c.SetBottomLeftRadiusY(&r)?;
            c.SetBottomRightRadiusX(&r)?;
            c.SetBottomRightRadiusY(&r)?;
            self.layers[layer].visual.SetClip(&c)?;
        }
        Ok(())
    }

    pub fn clear_clip(&self, layer: usize) -> Result<()> {
        unsafe { self.layers[layer].visual.SetClip(None) }
    }
}
