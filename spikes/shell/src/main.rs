//! Spike: frosted borderless window (#3), GPU photo layer (#4), cold-start timing (#5),
//! 10,000-tile grid and viewer ↔ tile fly animation (#7).
//!
//! Usage: spike-shell <photo.jpg> [--bench-start] [--bench-scroll]
//! Keys: F frost/clear · I immersive · L library · B scroll benchmark (library) · Esc quit
//! Results go to %TEMP%\lumita-spike\log.txt
#![windows_subsystem = "windows"]

mod gfx;
mod image;
mod panel;
mod timing;

use std::time::Instant;

use gfx::{color, rect, Gfx, OVERLAY, PHOTO, SCENE};
use windows::core::{w, Result, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::D2D::IWICImagingFactory2;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// Layout in DIPs.
const MARGIN_SIDE: f32 = 40.0;
const MARGIN_TOP: f32 = 56.0;
const MARGIN_BOTTOM: f32 = 150.0;
const BTN_W: f32 = 46.0;
const BTN_H: f32 = 32.0;
const PATCH_PAD: f32 = 8.0;
const PANEL_W: f32 = 240.0;
const TILE: f32 = 118.0;
const GAP: f32 = 4.0;
const TILE_COUNT: usize = 10_000;
const PHOTO_TILE: usize = 37;
/// Flight duration; LUMITA_fly_secs() slows it down for inspection.
fn fly_secs() -> f64 {
    std::env::var("LUMITA_fly_secs()").ok().and_then(|v| v.parse().ok()).unwrap_or(0.30)
}
const TIMER_IDLE: usize = 1;
const TIMER_FLY: usize = 2;
const TIMER_BENCH: usize = 99;

struct App {
    hwnd: HWND,
    gfx: Option<Gfx>,
    wic: IWICImagingFactory2,
    photo: image::Photo,
    preview: Option<ID2D1Bitmap1>,
    sharp: Option<ID2D1Bitmap1>,
    frost: bool,
    zoom: f32,
    pan: (f32, f32),
    hover: u32,
    pressed: u32,
    overlay_visible: bool,
    last_move: Instant,
    library: bool,
    flying: bool,
    scroll: f32,
    drag: Option<(f32, f32, (f32, f32))>,
    panel: Option<panel::Panel>,
}

fn main() -> Result<()> {
    timing::mark("main");
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_default();
    // File associations pass only the path, so a ".bench." file name also selects the start benchmark.
    let bench_start = args.iter().any(|a| a == "--bench-start") || path.contains(".bench.");
    let bench_scroll = args.iter().any(|a| a == "--bench-scroll");
    let no_transition = args.iter().any(|a| a == "--no-transition");
    // GPU device setup runs in parallel with reading the photo and creating the window.
    let parts = std::thread::spawn(|| {
        let p = gfx::create_parts();
        timing::mark("device_ready");
        p
    });
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let wic = image::factory()?;
        let photo = image::open(&wic, &path)?;
        timing::mark("header");

        // Initial window size (design §5.1) on the monitor under the pointer.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = dx as f32 / 96.0;
        let wa = mi.rcWork;
        let (aw, ah) = ((wa.right - wa.left) as f32 / s, (wa.bottom - wa.top) as f32 / s);
        let (pw, ph) = photo_display_dip(&photo, s, aw, ah);
        let win_w = (pw + 2.0 * MARGIN_SIDE).min(aw).max(640.0);
        let win_h = (ph + MARGIN_TOP + MARGIN_BOTTOM).min(ah).max(480.0);
        let (px, py) = ((win_w * s) as i32, (win_h * s) as i32);
        let x = wa.left + ((wa.right - wa.left) - px) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - py) / 2;

        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("Lumita.Spike");
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        let app_ptr = Box::into_raw(Box::new(App {
            hwnd: HWND::default(),
            gfx: None,
            wic,
            photo,
            preview: None,
            sharp: None,
            frost: true,
            zoom: 1.0,
            pan: (0.0, 0.0),
            hover: 0,
            pressed: 0,
            overlay_visible: true,
            last_move: Instant::now(),
            library: false,
            flying: false,
            scroll: 0.0,
            drag: None,
            panel: None,
        }));
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            class,
            w!("Lumita spike"),
            // No WS_SYSMENU: with the frame extended over the window, DWM would draw its own caption
            // buttons underneath ours. Thick frame + caption keep resizing, snapping and animations.
            WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX,
            x,
            y,
            px,
            py,
            None,
            None,
            Some(hinst),
            Some(app_ptr as *const _),
        )?;
        timing::mark("window");
        let app = &mut *app_ptr;
        app.hwnd = hwnd;
        let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 });
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        app.apply_backdrop();
        if no_transition {
            let off = BOOL(1);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as _, 4);
        }
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);

        // First pixels: the embedded preview (or a small decode when the file has none).
        let pre = match image::embedded_preview(&app.wic, &app.photo) {
            Some(p) => p,
            None => image::decode_scaled(&app.wic, &app.photo, 320, 320)?,
        };
        timing::mark("preview_decoded");

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let parts = parts.join().expect("device thread")?;
        app.gfx = Some(Gfx::new(parts, hwnd, rc.right as u32, rc.bottom as u32, GetDpiForWindow(hwnd) as f32)?);
        timing::mark("gfx");
        app.preview = Some(app.gfx.as_ref().unwrap().bitmap(&pre)?);
        // Show the window cloaked (invisible to the compositor), present the first frame, wait until
        // the compositor has it, then uncloak: no empty frame or placeholder icon is ever shown.
        let cloak = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &cloak as *const _ as _, 4);
        let _ = ShowWindow(hwnd, SW_SHOW);
        app.render_all()?;
        timing::mark("rendered");
        app.gfx.as_ref().unwrap().wait_commit()?;
        let uncloak = BOOL(0);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &uncloak as *const _ as _, 4);
        let _ = DwmFlush();
        timing::mark("first_pixels");

        // Sharp screen-size image.
        let d = app.photo_rect();
        let sc = app.gfx.as_ref().unwrap().dpi / 96.0;
        let sharp = image::decode_scaled(&app.wic, &app.photo, ((d.right - d.left) * sc) as u32, ((d.bottom - d.top) * sc) as u32)?;
        app.sharp = Some(app.gfx.as_ref().unwrap().bitmap(&sharp)?);
        timing::mark("sharp_decoded");
        app.render_photo()?;
        app.gfx.as_ref().unwrap().commit()?;
        app.gfx.as_ref().unwrap().wait_commit()?;
        timing::mark("sharp_pixels");

        let marks = timing::marks();
        timing::log(&format!(
            "start {} {}",
            path.rsplit(['\\', '/']).next().unwrap_or(""),
            marks.iter().map(|(n, t)| format!("{n}={t:.1}")).collect::<Vec<_>>().join(" ")
        ));
        if bench_start {
            DestroyWindow(hwnd)?;
        } else {
            SetTimer(Some(hwnd), TIMER_IDLE, 250, None);
            if bench_scroll {
                app.toggle_library()?;
                SetTimer(Some(hwnd), TIMER_BENCH, 800, None);
            }
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(app_ptr));
    }
    Ok(())
}

/// Natural size × display scaling, clamped to 65% of the work area and a minimum size (design §5.1).
fn photo_display_dip(p: &image::Photo, scale: f32, aw: f32, ah: f32) -> (f32, f32) {
    let (w, h) = p.display_size();
    let (mut pw, mut ph) = (w as f32 / scale, h as f32 / scale);
    let k = (0.65 * aw / pw).min(0.65 * ah / ph);
    if k < 1.0 {
        pw *= k;
        ph *= k;
    }
    let min_short = 160f32.max(0.25 * aw.min(ah));
    let short = pw.min(ph);
    if short < min_short {
        let e = min_short / short;
        pw *= e;
        ph *= e;
    }
    (pw, ph)
}

impl App {
    fn gfx(&mut self) -> &mut Gfx {
        self.gfx.as_mut().unwrap()
    }

    fn apply_backdrop(&self) {
        let kind: DWM_SYSTEMBACKDROP_TYPE = if self.frost { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE };
        // Frost: extend the frame over the whole window so DWM draws the backdrop there.
        // Clear: no frame extension, so transparent pixels show the desktop (an extended frame
        // without a backdrop is painted black).
        let m = if self.frost { -1 } else { 0 };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(self.hwnd, &MARGINS { cxLeftWidth: m, cxRightWidth: m, cyTopHeight: m, cyBottomHeight: m });
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &kind as *const _ as _, 4);
        }
    }

    /// Photo rectangle in the viewer (DIPs): fitted inside the margins, never above its clamped natural size.
    fn photo_rect(&self) -> D2D_RECT_F {
        let g = self.gfx.as_ref().unwrap();
        let (ww, wh) = g.size_dip();
        let (bw, bh) = (ww - 2.0 * MARGIN_SIDE, wh - MARGIN_TOP - MARGIN_BOTTOM);
        let (iw, ih) = self.photo.display_size();
        let s = g.dpi / 96.0;
        let (nw, _) = photo_display_dip(&self.photo, s, ww / 0.65, wh / 0.65);
        let fit = (bw / iw as f32).min(bh / ih as f32);
        let base = fit.min(nw / iw as f32).max(0.0);
        let (pw, ph) = (iw as f32 * base * self.zoom, ih as f32 * base * self.zoom);
        let cx = MARGIN_SIDE + bw / 2.0 + self.pan.0;
        let cy = MARGIN_TOP + bh / 2.0 + self.pan.1;
        rect(cx - pw / 2.0, cy - ph / 2.0, cx + pw / 2.0, cy + ph / 2.0)
    }

    fn render_all(&mut self) -> Result<()> {
        self.render_scene()?;
        self.render_photo()?;
        self.render_overlay()?;
        self.gfx().commit()
    }

    fn render_photo(&mut self) -> Result<()> {
        let dest = self.photo_rect();
        let (ww, wh) = self.gfx().size_dip();
        let edge = dest.left <= 0.0 && dest.top <= 0.0 && dest.right >= ww && dest.bottom >= wh;
        let bmp = self.sharp.clone().or(self.preview.clone());
        let orientation = self.photo.orientation;
        let g = self.gfx();
        g.begin(PHOTO)?;
        if let Some(b) = bmp {
            g.draw_photo(&b, dest, orientation, if edge { 0.0 } else { 8.0 }, !edge, false)?;
        }
        g.end(PHOTO)
    }

    fn columns(&self) -> usize {
        let (ww, _) = self.gfx.as_ref().unwrap().size_dip();
        let x0 = 16.0 + PANEL_W + 16.0;
        (((ww - x0 - 16.0) / (TILE + GAP)).floor() as usize).max(1)
    }

    fn tile_rect(&self, i: usize) -> D2D_RECT_F {
        let x0 = 16.0 + PANEL_W + 16.0;
        let cols = self.columns();
        let (c, r) = ((i % cols) as f32, (i / cols) as f32);
        let x = x0 + c * (TILE + GAP);
        let y = MARGIN_TOP + r * (TILE + GAP) - self.scroll;
        rect(x, y, x + TILE, y + TILE)
    }

    fn render_scene(&mut self) -> Result<()> {
        let library = self.library;
        let (_, wh) = self.gfx().size_dip();
        let preview = self.preview.clone();
        let orientation = self.photo.orientation;
        // Only the visible rows are drawn: the layout is pure arithmetic (design §8.1).
        let mut tiles = Vec::new();
        if library {
            let cols = self.columns();
            let first_row = ((self.scroll - MARGIN_TOP).max(0.0) / (TILE + GAP)).floor() as usize;
            let mut i = first_row * cols;
            while i < TILE_COUNT {
                let r = self.tile_rect(i);
                if r.top > wh {
                    break;
                }
                tiles.push((i, r));
                i += 1;
            }
        }
        let show_photo_tile = library && !self.flying;
        let has_panel = self.panel.is_some();
        let g = self.gfx();
        g.begin(SCENE)?;
        if library {
            for (i, r) in tiles {
                if i == PHOTO_TILE && show_photo_tile {
                    if let Some(b) = &preview {
                        g.draw_photo(b, r, orientation, 4.0, false, true)?;
                        continue;
                    }
                }
                let h = (i as u32).wrapping_mul(2654435761);
                g.fill_round(r, 4.0, color(0x404040 + (h & 0x3f3f3f), 1.0))?;
            }
            // Library side panel: a WinUI panel in the real app, a frosted placeholder here.
            g.fill_round(rect(16.0, MARGIN_TOP, 16.0 + PANEL_W, wh - 16.0), 8.0, color(0x202020, 0.55))?;
            for k in 0..if has_panel { 0 } else { 9 } {
                let y = MARGIN_TOP + 24.0 + k as f32 * 34.0;
                g.fill_round(rect(36.0, y, 36.0 + 110.0 + (k % 3) as f32 * 25.0, y + 10.0), 5.0, color(0xffffff, 0.35))?;
            }
        }
        g.end(SCENE)
    }

    fn caption_rects(&self) -> [D2D_RECT_F; 3] {
        let (ww, _) = self.gfx.as_ref().unwrap().size_dip();
        let r = ww - PATCH_PAD;
        let mut out = [rect(0.0, 0.0, 0.0, 0.0); 3];
        for (k, o) in out.iter_mut().enumerate() {
            let right = r - (2 - k) as f32 * BTN_W;
            *o = rect(right - BTN_W, PATCH_PAD, right, PATCH_PAD + BTN_H);
        }
        out
    }

    fn render_overlay(&mut self) -> Result<()> {
        let btns = self.caption_rects();
        let hover = self.hover;
        let library = self.library;
        let frost = self.frost;
        let (ww, wh) = self.gfx().size_dip();
        let preview = self.preview.clone();
        let orientation = self.photo.orientation;
        let g = self.gfx();
        g.begin(OVERLAY)?;
        let patch_bg = if frost { color(0x2b2b2b, 0.35) } else { color(0x202020, 0.78) };
        // Caption patch with minimize, maximize, close.
        g.fill_round(rect(btns[0].left, btns[0].top, btns[2].right, btns[2].bottom), 8.0, patch_bg)?;
        let codes = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE];
        for (k, b) in btns.iter().enumerate() {
            if hover == codes[k] {
                let c = if k == 2 { color(0xc42b1c, 1.0) } else { color(0xffffff, 0.12) };
                g.fill_round(*b, 6.0, c)?;
            }
            let (cx, cy) = ((b.left + b.right) / 2.0, (b.top + b.bottom) / 2.0);
            let fg = color(0xffffff, 0.92);
            match k {
                0 => g.line((cx - 5.0, cy), (cx + 5.0, cy), fg, 1.0)?,
                1 => {
                    let r = rect(cx - 5.0, cy - 5.0, cx + 5.0, cy + 5.0);
                    g.line((r.left, r.top), (r.right, r.top), fg, 1.0)?;
                    g.line((r.right, r.top), (r.right, r.bottom), fg, 1.0)?;
                    g.line((r.right, r.bottom), (r.left, r.bottom), fg, 1.0)?;
                    g.line((r.left, r.bottom), (r.left, r.top), fg, 1.0)?;
                }
                _ => {
                    g.line((cx - 5.0, cy - 5.0), (cx + 5.0, cy + 5.0), fg, 1.0)?;
                    g.line((cx + 5.0, cy - 5.0), (cx - 5.0, cy + 5.0), fg, 1.0)?;
                }
            }
        }
        // Round Library button, top left.
        g.fill_round(rect(16.0, 16.0, 56.0, 56.0), 20.0, if library { color(0xffffff, 0.30) } else { patch_bg })?;
        for k in 0..3 {
            let y = 28.0 + k as f32 * 8.0;
            g.line((28.0, y), (44.0, y), color(0xffffff, 0.9), 1.5)?;
        }
        if !library {
            // Floating toolbar.
            let tb = rect(ww / 2.0 - 110.0, wh - 132.0, ww / 2.0 + 110.0, wh - 92.0);
            g.fill_round(tb, 20.0, patch_bg)?;
            for k in 0..5 {
                let cx = tb.left + 30.0 + k as f32 * 40.0;
                g.fill_round(rect(cx - 7.0, wh - 119.0, cx + 7.0, wh - 105.0), 7.0, color(0xffffff, 0.8))?;
            }
            // Filmstrip: about 10 thumbnails, the current one highlighted.
            let n = 10;
            let (tw, gap) = (54.0, 6.0);
            let total = n as f32 * tw + (n - 1) as f32 * gap;
            for k in 0..n {
                let x = ww / 2.0 - total / 2.0 + k as f32 * (tw + gap);
                let r = rect(x, wh - 72.0, x + tw, wh - 72.0 + tw);
                if k == 4 {
                    g.fill_round(rect(r.left - 3.0, r.top - 3.0, r.right + 3.0, r.bottom + 3.0), 6.0, color(0xffffff, 0.9))?;
                    if let Some(b) = &preview {
                        g.draw_photo(b, r, orientation, 4.0, false, true)?;
                        continue;
                    }
                }
                let h = (k as u32 * 977).wrapping_mul(2654435761);
                g.fill_round(r, 4.0, color(0x505050 + (h & 0x2f2f2f), 1.0))?;
            }
        }
        g.end(OVERLAY)
    }

    fn set_overlay(&mut self, visible: bool) -> Result<()> {
        if visible == self.overlay_visible {
            return Ok(());
        }
        self.overlay_visible = visible;
        let (a, b) = if visible { (0.0, 1.0) } else { (1.0, 0.0) };
        self.gfx().animate_opacity(OVERLAY, a, b, 0.25)?;
        self.gfx().commit()
    }

    /// Viewer ↔ library: the photo layer flies into its tile (or back) while the grid fades.
    fn toggle_library(&mut self) -> Result<()> {
        if self.flying {
            return Ok(());
        }
        if !self.library {
            // Scroll so the photo's tile is in view (centered) before flying into it.
            self.scroll = 0.0;
            let (_, wh) = self.gfx().size_dip();
            let t0 = self.tile_rect(PHOTO_TILE);
            if t0.bottom > wh - 16.0 {
                self.scroll = (t0.top + TILE / 2.0 - wh / 2.0).max(0.0);
            }
        }
        let p = self.photo_rect();
        let t = self.tile_rect(PHOTO_TILE);
        let s = self.gfx().dpi / 96.0;
        let k = ((t.right - t.left) / (p.right - p.left)).max((t.bottom - t.top) / (p.bottom - p.top));
        let (pcx, pcy) = ((p.left + p.right) / 2.0, (p.top + p.bottom) / 2.0);
        let (tcx, tcy) = ((t.left + t.right) / 2.0, (t.top + t.bottom) / 2.0);
        let docked = (k, (tcx - k * pcx) * s, (tcy - k * pcy) * s);
        // Clip in the layer's own pixels: from the whole layer (photo, corners and shadow visible) to
        // the part of the photo that lands inside the tile, with the tile's 4 DIP corners.
        let (ww, wh) = self.gfx().size_dip();
        let full = (rect(0.0, 0.0, ww * s, wh * s), 8.0 * s);
        let to_local = |x: f32, off: f32| (x * s - off) / k;
        let tile_local = (
            rect(to_local(t.left, docked.1), to_local(t.top, docked.2), to_local(t.right, docked.1), to_local(t.bottom, docked.2)),
            4.0 * s / k,
        );
        self.flying = true;
        timing::mark("fly_start");
        if !self.library {
            self.library = true;
            self.render_scene()?;
            self.render_overlay()?;
            let g = self.gfx();
            g.animate_opacity(SCENE, 0.0, 1.0, fly_secs())?;
            g.animate_transform(PHOTO, (1.0, 0.0, 0.0), docked, fly_secs())?;
            g.animate_clip(PHOTO, full, tile_local, fly_secs())?;
        } else {
            self.library = false;
            let g = self.gfx();
            g.set_opacity(PHOTO, 1.0)?;
            g.animate_transform(PHOTO, docked, (1.0, 0.0, 0.0), fly_secs())?;
            g.animate_clip(PHOTO, tile_local, full, fly_secs())?;
            g.animate_opacity(SCENE, 1.0, 0.0, fly_secs())?;
            self.library = true;
            self.render_scene()?;
            self.library = false;
            self.render_overlay()?;
        }
        self.gfx().commit()?;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_FLY, (fly_secs() * 1000.0) as u32 + 20, None);
        }
        // The flight runs on the compositor, so loading WinUI now does not stall it.
        self.update_panel()?;
        Ok(())
    }

    /// Load the WinUI side panel on first use and place it over the frosted panel area.
    fn update_panel(&mut self) -> Result<()> {
        if self.library && self.panel.is_none() {
            match panel::Panel::load(self.hwnd) {
                Ok((p, ms)) => {
                    timing::log(&format!("winui side panel loaded in {ms:.0} ms (during the flight)"));
                    self.panel = Some(p);
                    self.render_scene()?;
                    self.gfx().commit()?;
                }
                Err(e) => timing::log(&format!("winui side panel failed: {e}")),
            }
        }
        if let Some(p) = &self.panel {
            let g = self.gfx.as_ref().unwrap();
            let s = g.dpi / 96.0;
            let (_, wh) = g.size_dip();
            let (x, y, w, h) = (16.0 * s, MARGIN_TOP * s, PANEL_W * s, (wh - 16.0 - MARGIN_TOP) * s);
            p.place(x as i32, y as i32, w as i32, h as i32, self.library)?;
        }
        Ok(())
    }

    fn fly_done(&mut self) -> Result<()> {
        self.flying = false;
        if self.library {
            // Docked: the tile shows the photo; hide the flying layer.
            self.render_scene()?;
            let g = self.gfx();
            g.set_opacity(PHOTO, 0.0)?;
            g.clear_transform(PHOTO)?;
            g.clear_clip(PHOTO)?;
        } else {
            self.render_scene()?;
            self.gfx().clear_transform(PHOTO)?;
            self.gfx().clear_clip(PHOTO)?;
        }
        self.gfx().commit()?;
        let start = timing::marks().iter().rev().find(|m| m.0 == "fly_start").map(|m| m.1).unwrap_or(0.0);
        timing::log(&format!("fly {} done after {:.0} ms", if self.library { "to library" } else { "to viewer" }, timing::now_ms() - start));
        Ok(())
    }

    /// Scroll benchmark: 240 frames of continuous scrolling through the 10,000-tile grid.
    fn bench_scroll(&mut self) -> Result<()> {
        let mut info = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        let refresh = unsafe {
            if DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_ok() && info.rateRefresh.uiDenominator != 0 {
                info.rateRefresh.uiNumerator as f64 / info.rateRefresh.uiDenominator as f64
            } else {
                60.0
            }
        };
        let mut frames = Vec::with_capacity(240);
        let mut last = Instant::now();
        let t0 = Instant::now();
        for _ in 0..240 {
            self.scroll += 14.0;
            self.render_scene()?;
            let now = Instant::now();
            frames.push((now - last).as_secs_f64() * 1000.0);
            last = now;
        }
        let total = t0.elapsed().as_secs_f64();
        frames.remove(0);
        let mut sorted = frames.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mean = frames.iter().sum::<f64>() / frames.len() as f64;
        let p95 = sorted[(sorted.len() as f64 * 0.95) as usize];
        let budget = 1000.0 / refresh;
        let slow = frames.iter().filter(|&&f| f > budget * 1.5).count();
        timing::log(&format!(
            "scroll refresh={refresh:.0}Hz budget={budget:.2}ms fps={:.0} mean={mean:.2}ms p95={p95:.2}ms max={:.2}ms slow_frames={slow}/{} cols={}",
            240.0 / total,
            sorted[sorted.len() - 1],
            frames.len(),
            self.columns()
        ));
        Ok(())
    }

    fn hit_test(&self, x: f32, y: f32) -> u32 {
        let g = self.gfx.as_ref().unwrap();
        let (ww, wh) = g.size_dip();
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        if !maximized {
            let e = 6.0;
            let (l, r, t, b) = (x < e, x > ww - e, y < e, y > wh - e);
            match (l, r, t, b) {
                (true, _, true, _) => return HTTOPLEFT,
                (_, true, true, _) => return HTTOPRIGHT,
                (true, _, _, true) => return HTBOTTOMLEFT,
                (_, true, _, true) => return HTBOTTOMRIGHT,
                (true, ..) => return HTLEFT,
                (_, true, ..) => return HTRIGHT,
                (_, _, true, _) => return HTTOP,
                (.., true) => return HTBOTTOM,
                _ => {}
            }
        }
        let inside = |r: D2D_RECT_F| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        let btns = self.caption_rects();
        for (k, code) in [HTMINBUTTON, HTMAXBUTTON, HTCLOSE].into_iter().enumerate() {
            if inside(btns[k]) {
                return code;
            }
        }
        if inside(rect(16.0, 16.0, 56.0, 56.0)) {
            return HTCLIENT;
        }
        if self.library {
            return if y < MARGIN_TOP - 8.0 { HTCAPTION } else { HTCLIENT };
        }
        if y > wh - MARGIN_BOTTOM + 10.0 {
            return HTCLIENT;
        }
        if inside(self.photo_rect()) && self.zoom > 1.0 {
            return HTCLIENT;
        }
        HTCAPTION
    }
}

unsafe fn app_of(hwnd: HWND) -> Option<&'static mut App> {
    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    p.as_mut()
}

fn dip_from_lparam(hwnd: HWND, lp: LPARAM, screen: bool) -> (f32, f32) {
    let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
    unsafe {
        if screen {
            let _ = ScreenToClient(hwnd, &mut pt);
        }
        let s = GetDpiForWindow(hwnd) as f32 / 96.0;
        (pt.x as f32 / s, pt.y as f32 / s)
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let Some(app) = app_of(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if msg == WM_NCCALCSIZE && wp.0 != 0 {
            // Remove the standard frame; when maximized, keep the window inside the monitor.
            if IsZoomed(hwnd).as_bool() {
                let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                let dpi = GetDpiForWindow(hwnd);
                let fx = GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                let fy = GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                p.rgrc[0].left += fx;
                p.rgrc[0].right -= fx;
                p.rgrc[0].top += fy;
                p.rgrc[0].bottom -= fy;
            }
            return LRESULT(0);
        }
        if app.gfx.is_none() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match handle(app, hwnd, msg, wp, lp) {
            Ok(Some(r)) => r,
            Ok(None) => DefWindowProcW(hwnd, msg, wp, lp),
            Err(e) => {
                timing::log(&format!("error in msg {msg:#x}: {e}"));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
    }
}

const CAPTION_CODES: [u32; 3] = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE];

unsafe fn handle(app: &mut App, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Result<Option<LRESULT>> {
    match msg {
        WM_NCHITTEST => {
            let (x, y) = dip_from_lparam(hwnd, lp, true);
            Ok(Some(LRESULT(app.hit_test(x, y) as isize)))
        }
        WM_NCMOUSEMOVE => {
            let code = wp.0 as u32;
            let code = if CAPTION_CODES.contains(&code) { code } else { 0 };
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            app.last_move = Instant::now();
            app.set_overlay(true)?;
            if code != app.hover {
                app.hover = code;
                app.render_overlay()?;
                app.gfx().commit()?;
            }
            Ok(None)
        }
        WM_NCMOUSELEAVE => {
            if app.hover != 0 {
                app.hover = 0;
                app.render_overlay()?;
                app.gfx().commit()?;
            }
            Ok(None)
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if CAPTION_CODES.contains(&(wp.0 as u32)) => {
            app.pressed = wp.0 as u32;
            Ok(Some(LRESULT(0)))
        }
        WM_NCLBUTTONUP if CAPTION_CODES.contains(&(wp.0 as u32)) => {
            let code = wp.0 as u32;
            if code == app.pressed {
                match code {
                    HTMINBUTTON => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    }
                    HTMAXBUTTON => {
                        let _ = ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                    }
                    _ => {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            app.pressed = 0;
            Ok(Some(LRESULT(0)))
        }
        WM_SIZE => {
            let (w, h) = ((lp.0 & 0xffff) as u32, ((lp.0 >> 16) & 0xffff) as u32);
            let dpi = GetDpiForWindow(hwnd) as f32;
            if w > 0 && h > 0 {
                app.gfx().resize(w, h, dpi)?;
                app.render_all()?;
                app.update_panel()?;
            }
            Ok(Some(LRESULT(0)))
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            Ok(Some(LRESULT(0)))
        }
        WM_MOUSEMOVE => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            app.last_move = Instant::now();
            app.set_overlay(true)?;
            if app.hover != 0 {
                app.hover = 0;
                app.render_overlay()?;
                app.gfx().commit()?;
            }
            if let Some((sx, sy, (px, py))) = app.drag {
                app.pan = (px + x - sx, py + y - sy);
                app.render_photo()?;
            }
            Ok(Some(LRESULT(0)))
        }
        WM_LBUTTONDOWN => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            if !app.library && app.zoom > 1.0 {
                app.drag = Some((x, y, app.pan));
                SetCapture(hwnd);
            }
            Ok(Some(LRESULT(0)))
        }
        WM_LBUTTONUP => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            if app.drag.take().is_some() {
                let _ = ReleaseCapture();
                return Ok(Some(LRESULT(0)));
            }
            let in_lib_btn = (16.0..56.0).contains(&x) && (16.0..56.0).contains(&y);
            if in_lib_btn {
                app.toggle_library()?;
            } else if app.library {
                let t = app.tile_rect(PHOTO_TILE);
                if x >= t.left && x < t.right && y >= t.top && y < t.bottom {
                    app.toggle_library()?;
                }
            }
            Ok(Some(LRESULT(0)))
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
            if app.library {
                app.scroll = (app.scroll - delta * 60.0).max(0.0);
                app.render_scene()?;
            } else {
                let (mx, my) = dip_from_lparam(hwnd, lp, true);
                let before = app.photo_rect();
                let old = app.zoom;
                app.zoom = (app.zoom * 1.15f32.powf(delta)).clamp(1.0, 8.0);
                if app.zoom == 1.0 {
                    app.pan = (0.0, 0.0);
                } else {
                    // Keep the point under the pointer fixed.
                    let (cx, cy) = ((before.left + before.right) / 2.0, (before.top + before.bottom) / 2.0);
                    let k = app.zoom / old;
                    app.pan.0 += (mx - cx) * (1.0 - k);
                    app.pan.1 += (my - cy) * (1.0 - k);
                }
                app.render_photo()?;
            }
            Ok(Some(LRESULT(0)))
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => DestroyWindow(hwnd)?,
                VK_F => {
                    app.frost = !app.frost;
                    app.apply_backdrop();
                    app.render_overlay()?;
                    app.gfx().commit()?;
                }
                VK_I => {
                    app.last_move = Instant::now() - std::time::Duration::from_secs(10);
                    app.set_overlay(false)?;
                }
                VK_L => app.toggle_library()?,
                VK_B if app.library => app.bench_scroll()?,
                _ => {}
            }
            Ok(Some(LRESULT(0)))
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_IDLE => {
                    if !app.library && app.overlay_visible && app.last_move.elapsed().as_secs_f32() > 2.0 {
                        app.set_overlay(false)?;
                    }
                }
                TIMER_FLY => {
                    let _ = KillTimer(Some(hwnd), TIMER_FLY);
                    app.fly_done()?;
                }
                TIMER_BENCH => {
                    let _ = KillTimer(Some(hwnd), TIMER_BENCH);
                    app.bench_scroll()?;
                    DestroyWindow(hwnd)?;
                }
                _ => {}
            }
            Ok(Some(LRESULT(0)))
        }
        WM_PAINT => {
            let _ = ValidateRect(Some(hwnd), None);
            Ok(Some(LRESULT(0)))
        }
        WM_ERASEBKGND => Ok(Some(LRESULT(1))),
        WM_DESTROY => {
            PostQuitMessage(0);
            Ok(Some(LRESULT(0)))
        }
        _ => Ok(None),
    }
}
