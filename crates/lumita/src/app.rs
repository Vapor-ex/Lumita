//! The viewer window: one window, one process (design §3, §4, §5). Startup draws the embedded
//! preview first and cross-fades to the sharp screen-size decode; later double-clicks arrive by
//! `WM_COPYDATA` and replace the photo without resizing the window.

use std::path::{Path, PathBuf};

use lumita_core::settings::{Backdrop, Settings};
use lumita_media::{Codec, Photo};
use lumita_render::chrome::{self, Hit, layout};
use lumita_render::display;
use lumita_render::gfx::{self, Gfx, GpuPhoto, Layer, Parts, color, rect};
use lumita_render::sizing::{Display, Rules, Size, Sizing};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, Result};

use crate::{instance, timing};

const TIMER_SETTLE: usize = 1;
/// Cross-fade from the embedded preview to the sharp photo (design §5.2).
const CROSS_FADE: f64 = 0.15;

/// The photo on screen.
struct Current {
    path: PathBuf,
    photo: Photo,
    preview: Option<GpuPhoto>,
    sharp: Option<GpuPhoto>,
    /// The cross-fade has finished: the preview is no longer drawn under the sharp photo.
    settled: bool,
}

pub struct App {
    hwnd: HWND,
    gfx: Option<Gfx>,
    codec: Codec,
    settings: Settings,
    settings_path: Option<PathBuf>,
    monitor: HMONITOR,
    current: Option<Current>,
    /// The filmstrip: the photo's folder (design §3).
    files: Vec<PathBuf>,
    index: usize,
    /// `None`: at rest (the opening size or fit, see `Sizing::zoom_range`).
    zoom: Option<f64>,
    pan: (f32, f32),
    drag: Option<((f32, f32), (f32, f32))>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
}

/// The display the window is on, for sizing.
fn display_of(monitor: HMONITOR) -> Display {
    unsafe {
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = f64::from(dx) / 96.0;
        let wa = mi.rcWork;
        Display {
            scale,
            work_area: Size::new(
                f64::from(wa.right - wa.left) / scale,
                f64::from(wa.bottom - wa.top) / scale,
            ),
        }
    }
}

fn set_dwm<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: &T) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            attr,
            value as *const T as *const _,
            size_of::<T>() as u32,
        );
    }
}

impl App {
    /// Create the window for `path` (or an empty viewer) and show its first frame.
    pub fn start(
        path: Option<PathBuf>,
        parts: std::thread::JoinHandle<Result<Parts>>,
    ) -> Result<Box<App>> {
        let codec = Codec::new()?;
        let settings_path = Settings::default_path();
        let settings = settings_path
            .as_deref()
            .map(Settings::load)
            .unwrap_or_default();

        // Open the photo before the window exists, so its size is known.
        let opened = path.as_deref().and_then(|p| codec.open(p).ok());
        timing::mark("header");

        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let disp = display_of(monitor);
            let photo_dip = opened.as_ref().map_or((800.0, 600.0), |p| {
                let (w, h) = p.display_size();
                let s = Sizing::new(w, h, disp, Rules::default());
                let d = s.size_at(s.initial_zoom());
                (d.w as f32, d.h as f32)
            });
            let wa = (disp.work_area.w as f32, disp.work_area.h as f32);
            let (ww, wh) = chrome::initial_window(photo_dip, wa);
            let sc = disp.scale as f32;
            let (pw, ph) = ((ww * sc) as i32, (wh * sc) as i32);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            let r = mi.rcWork;
            let (x, y) = (
                r.left + (r.right - r.left - pw) / 2,
                r.top + (r.bottom - r.top - ph) / 2,
            );

            let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
            let class = HSTRING::from(instance::WINDOW_CLASS);
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst,
                lpszClassName: PCWSTR(class.as_ptr()),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let mut app = Box::new(App {
                hwnd: HWND::default(),
                gfx: None,
                codec,
                settings,
                settings_path,
                monitor,
                current: None,
                files: Vec::new(),
                index: 0,
                zoom: None,
                pan: (0.0, 0.0),
                drag: None,
                hover: None,
                pressed: None,
            });
            let title = HSTRING::from("Lumita");
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                &class,
                &title,
                // No WS_SYSMENU: DWM would draw its own caption buttons under ours (spike #3).
                WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX,
                x,
                y,
                pw,
                ph,
                None,
                None,
                Some(hinst),
                Some(&mut *app as *mut App as *const _),
            )?;
            timing::mark("window");
            app.hwnd = hwnd;
            set_dwm(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL(1));
            app.apply_backdrop();
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
            app.codec
                .set_display_profile(display::color_profile(monitor).as_deref())?;

            // First pixels: the embedded preview, or a small decode when the file has none.
            let preview = opened.as_ref().and_then(|p| {
                app.codec
                    .embedded_preview(p)
                    .or_else(|| app.codec.decode_scaled(p, 320, 320).ok())
            });
            timing::mark("preview_decoded");

            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let parts = parts
                .join()
                .map_err(|_| windows::core::Error::from(E_FAIL))??;
            timing::log(&format!("adapter: {}", parts.adapter));
            let gfx = Gfx::new(
                parts,
                hwnd,
                rc.right as u32,
                rc.bottom as u32,
                GetDpiForWindow(hwnd) as f32,
            )?;
            timing::mark("gfx");
            app.gfx = Some(gfx);
            app.gfx()?.set_opacity(Layer::Sharp, 0.0)?;
            if let (Some(p), Some(path)) = (opened, path) {
                let orientation = p.orientation;
                let preview = match preview {
                    Some(img) => Some(app.gfx()?.upload(&img, orientation)?),
                    None => None,
                };
                app.files = lumita_core::folder::listing(&path)
                    .map(|(f, i)| {
                        app.index = i;
                        f
                    })
                    .unwrap_or_else(|_| vec![path.clone()]);
                app.current = Some(Current {
                    path,
                    photo: p,
                    preview,
                    sharp: None,
                    settled: false,
                });
            }

            // Show the window cloaked, present the first frame, wait until the compositor has it,
            // then uncloak: no empty frame or placeholder icon is ever visible (spike #5).
            set_dwm(hwnd, DWMWA_CLOAK, &BOOL(1));
            let _ = ShowWindow(hwnd, SW_SHOW);
            app.render_all()?;
            app.gfx()?.wait_commit()?;
            set_dwm(hwnd, DWMWA_CLOAK, &BOOL(0));
            let _ = DwmFlush();
            timing::mark("first_pixels");

            app.load_sharp()?;
            timing::mark("sharp_pixels");
            Ok(app)
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    fn gfx(&mut self) -> Result<&mut Gfx> {
        self.gfx
            .as_mut()
            .ok_or_else(|| windows::core::Error::from(E_FAIL))
    }

    fn apply_backdrop(&self) {
        let frost = self.settings.backdrop == Backdrop::Frost;
        // Frost: extend the frame over the whole window so DWM draws the backdrop there. Clear: no
        // extension, so transparent pixels show the desktop (an extended frame without a backdrop
        // is painted black; spike #3).
        let m = if frost { -1 } else { 0 };
        let kind = if frost {
            DWMSBT_TRANSIENTWINDOW
        } else {
            DWMSBT_NONE
        };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(
                self.hwnd,
                &MARGINS {
                    cxLeftWidth: m,
                    cxRightWidth: m,
                    cyTopHeight: m,
                    cyBottomHeight: m,
                },
            );
        }
        set_dwm(self.hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &kind);
    }

    fn toggle_backdrop(&mut self) -> Result<()> {
        self.settings.backdrop = match self.settings.backdrop {
            Backdrop::Frost => Backdrop::Clear,
            Backdrop::Clear => Backdrop::Frost,
        };
        if let Some(p) = &self.settings_path
            && let Err(e) = self.settings.save(p)
        {
            timing::log(&format!("settings not saved: {e}"));
        }
        self.apply_backdrop();
        self.render_overlay()?;
        self.gfx()?.commit()
    }

    fn sizing(&self) -> Option<Sizing> {
        let c = self.current.as_ref()?;
        let (w, h) = c.photo.display_size();
        Some(Sizing::new(
            w,
            h,
            display_of(self.monitor),
            Rules::default(),
        ))
    }

    fn viewport(&self) -> Option<(gfx::Rect, Size)> {
        let (w, h) = self.gfx.as_ref()?.size_dip();
        let a = chrome::photo_area(w, h);
        Some((
            a,
            Size::new(f64::from(a.right - a.left), f64::from(a.bottom - a.top)),
        ))
    }

    fn zoom_now(&self) -> Option<f64> {
        let s = self.sizing()?;
        let (_, view) = self.viewport()?;
        Some(self.zoom.unwrap_or_else(|| s.zoom_range(view).0))
    }

    /// Where the photo is drawn (DIP).
    fn photo_rect(&self) -> Option<gfx::Rect> {
        let s = self.sizing()?;
        let (area, _) = self.viewport()?;
        let d = s.size_at(self.zoom_now()?);
        let (w, h) = (d.w as f32, d.h as f32);
        let cx = (area.left + area.right) / 2.0 + self.pan.0;
        let cy = (area.top + area.bottom) / 2.0 + self.pan.1;
        Some(rect(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0))
    }

    fn render_all(&mut self) -> Result<()> {
        self.gfx()?.clear(Layer::Scene)?;
        self.render_photo()?;
        self.render_overlay()?;
        self.gfx()?.commit()
    }

    fn render_photo(&mut self) -> Result<()> {
        let dest = self.photo_rect();
        let filter = match (self.sizing(), self.zoom_now()) {
            (Some(s), Some(z)) => s.filter(z),
            _ => lumita_render::sizing::Filter::HighQuality,
        };
        let (preview, sharp, settled) = match &self.current {
            Some(c) => (c.preview.clone(), c.sharp.clone(), c.settled),
            None => (None, None, true),
        };
        let g = self.gfx()?;
        let (ww, wh) = g.size_dip();
        // Edge to edge (zoomed in): square corners and no shadow (design §4.2).
        let edge =
            dest.is_some_and(|d| d.left <= 0.0 && d.top <= 0.0 && d.right >= ww && d.bottom >= wh);
        let radius = if edge { 0.0 } else { layout::RADIUS };
        // The photo layer carries the shadow, and the preview until the cross-fade is done; the
        // sharp layer carries the sharp photo.
        g.begin(Layer::Photo)?;
        if let Some(d) = dest {
            if !edge {
                g.shadow(d, radius)?;
            }
            if (!settled || sharp.is_none())
                && let Some(p) = &preview
            {
                g.draw_photo(p, d, radius, false, false, filter)?;
            }
        }
        g.end(Layer::Photo)?;
        g.begin(Layer::Sharp)?;
        if let (Some(d), Some(s)) = (dest, &sharp) {
            g.draw_photo(s, d, radius, false, false, filter)?;
        }
        g.end(Layer::Sharp)
    }

    fn render_overlay(&mut self) -> Result<()> {
        let frost = self.settings.backdrop == Backdrop::Frost;
        let hover = self.hover;
        let g = self.gfx()?;
        let (ww, _) = g.size_dip();
        let buttons = chrome::caption_buttons(ww);
        g.begin(Layer::Overlay)?;
        let patch = if frost {
            color(0x2b2b2b, 0.35)
        } else {
            color(0x202020, 0.78)
        };
        g.fill_round(chrome::caption_patch(ww), layout::RADIUS, patch)?;
        for (b, hit) in buttons
            .iter()
            .zip([Hit::Minimize, Hit::Maximize, Hit::Close])
        {
            if hover == Some(hit) {
                let c = if hit == Hit::Close {
                    color(0xc42b1c, 1.0)
                } else {
                    color(0xffffff, 0.12)
                };
                g.fill_round(*b, 6.0, c)?;
            }
            let (cx, cy) = ((b.left + b.right) / 2.0, (b.top + b.bottom) / 2.0);
            let fg = color(0xffffff, 0.92);
            match hit {
                Hit::Minimize => g.line((cx - 5.0, cy), (cx + 5.0, cy), fg, 1.0)?,
                Hit::Maximize => {
                    let (l, t, r, b) = (cx - 5.0, cy - 5.0, cx + 5.0, cy + 5.0);
                    g.line((l, t), (r, t), fg, 1.0)?;
                    g.line((r, t), (r, b), fg, 1.0)?;
                    g.line((r, b), (l, b), fg, 1.0)?;
                    g.line((l, b), (l, t), fg, 1.0)?;
                }
                _ => {
                    g.line((cx - 5.0, cy - 5.0), (cx + 5.0, cy + 5.0), fg, 1.0)?;
                    g.line((cx + 5.0, cy - 5.0), (cx - 5.0, cy + 5.0), fg, 1.0)?;
                }
            }
        }
        g.end(Layer::Overlay)
    }

    /// Decode the sharp screen-size photo and cross-fade it in.
    fn load_sharp(&mut self) -> Result<()> {
        let Some(dest) = self.photo_rect() else {
            return Ok(());
        };
        let s = self.gfx()?.scale();
        let (w, h) = (
            ((dest.right - dest.left) * s) as u32,
            ((dest.bottom - dest.top) * s) as u32,
        );
        let Some(c) = &self.current else {
            return Ok(());
        };
        let img = self.codec.decode_screen(&c.photo, w.max(1), h.max(1))?;
        let orientation = c.photo.orientation;
        let sharp = self.gfx()?.upload(&img, orientation)?;
        if let Some(c) = &mut self.current {
            c.sharp = Some(sharp);
        }
        self.render_photo()?;
        let g = self.gfx()?;
        g.fade(Layer::Sharp, 0.0, 1.0, CROSS_FADE)?;
        g.commit()?;
        unsafe {
            SetTimer(
                Some(self.hwnd),
                TIMER_SETTLE,
                (CROSS_FADE * 1000.0) as u32 + 50,
                None,
            );
        }
        Ok(())
    }

    /// Show another photo in the same window, which keeps its size (design §3).
    fn open(&mut self, path: &Path) -> Result<()> {
        let photo = self.codec.open(path)?;
        let orientation = photo.orientation;
        let preview = match self
            .codec
            .embedded_preview(&photo)
            .or_else(|| self.codec.decode_scaled(&photo, 320, 320).ok())
        {
            Some(img) => Some(self.gfx()?.upload(&img, orientation)?),
            None => None,
        };
        self.current = Some(Current {
            path: path.to_path_buf(),
            photo,
            preview,
            sharp: None,
            settled: false,
        });
        self.zoom = None;
        self.pan = (0.0, 0.0);
        self.gfx()?.set_opacity(Layer::Sharp, 0.0)?;
        self.render_all()?;
        self.load_sharp()
    }

    /// A photo handed over by a later double-click (single instance, #13).
    fn open_from_handoff(&mut self, path: Option<PathBuf>) -> Result<()> {
        if let Some(p) = path {
            if let Ok((files, i)) = lumita_core::folder::listing(&p) {
                self.files = files;
                self.index = i;
            }
            self.open(&p)?;
        }
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
        Ok(())
    }

    fn step(&mut self, delta: isize) -> Result<()> {
        if self.files.is_empty() {
            return Ok(());
        }
        let n = self.files.len() as isize;
        let i = (self.index as isize + delta).clamp(0, n - 1) as usize;
        if i != self.index {
            self.index = i;
            let p = self.files[i].clone();
            self.open(&p)?;
        }
        Ok(())
    }

    /// The window moved: on a new monitor, switch the color profile and re-decode (#17).
    fn check_monitor(&mut self) -> Result<()> {
        let m = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        if m == self.monitor {
            return Ok(());
        }
        self.monitor = m;
        self.codec
            .set_display_profile(display::color_profile(m).as_deref())?;
        if let Some(p) = self.current.as_ref().map(|c| c.path.clone()) {
            self.open(&p)?;
        }
        Ok(())
    }

    fn zoom_at(&mut self, factor: f64, at: (f32, f32)) -> Result<()> {
        let (Some(s), Some((_, view)), Some(before), Some(old)) = (
            self.sizing(),
            self.viewport(),
            self.photo_rect(),
            self.zoom_now(),
        ) else {
            return Ok(());
        };
        let z = s.clamp_zoom(old * factor, view);
        let (lo, _) = s.zoom_range(view);
        if (z - lo).abs() < 1e-9 {
            self.zoom = None;
            self.pan = (0.0, 0.0);
        } else {
            // Keep the point under the pointer still.
            let k = (z / old) as f32;
            let (cx, cy) = (
                (before.left + before.right) / 2.0,
                (before.top + before.bottom) / 2.0,
            );
            self.pan.0 += (at.0 - cx) * (1.0 - k);
            self.pan.1 += (at.1 - cy) * (1.0 - k);
            self.zoom = Some(z);
        }
        self.render_photo()?;
        self.gfx()?.commit()
    }

    fn interactive_areas(&self) -> Vec<gfx::Rect> {
        // A zoomed photo is dragged to pan; at rest, the photo drags the window like the backdrop.
        match (self.zoom, self.photo_rect()) {
            (Some(_), Some(r)) => vec![r],
            _ => Vec::new(),
        }
    }

    fn hit(&self, x: f32, y: f32) -> Hit {
        let (w, h) = self
            .gfx
            .as_ref()
            .map(|g| g.size_dip())
            .unwrap_or((0.0, 0.0));
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        chrome::hit_test(x, y, w, h, maximized, &self.interactive_areas())
    }
}

fn dip_from_lparam(hwnd: HWND, lp: LPARAM, screen: bool) -> (f32, f32) {
    let mut pt = POINT {
        x: (lp.0 & 0xffff) as i16 as i32,
        y: ((lp.0 >> 16) & 0xffff) as i16 as i32,
    };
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
        let Some(app) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App).as_mut() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        if msg == WM_NCCALCSIZE && wp.0 != 0 {
            // No standard frame; when maximized, keep the client area inside the monitor.
            if IsZoomed(hwnd).as_bool() {
                let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                let dpi = GetDpiForWindow(hwnd);
                let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                let fx = GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad;
                let fy = GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad;
                p.rgrc[0].left += fx;
                p.rgrc[0].right -= fx;
                p.rgrc[0].top += fy;
                p.rgrc[0].bottom -= fy;
            }
            return LRESULT(0);
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if app.gfx.is_none() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match handle(app, hwnd, msg, wp, lp) {
            Ok(Some(r)) => r,
            Ok(None) => DefWindowProcW(hwnd, msg, wp, lp),
            Err(e) => {
                timing::log(&format!("error in message {msg:#x}: {e}"));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
    }
}

fn handle(
    app: &mut App,
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> Result<Option<LRESULT>> {
    let done = Ok(Some(LRESULT(0)));
    match msg {
        WM_NCHITTEST => {
            let (x, y) = dip_from_lparam(hwnd, lp, true);
            Ok(Some(LRESULT(app.hit(x, y).code() as isize)))
        }
        WM_NCMOUSEMOVE => {
            let hover = Hit::from_code(wp.0 as u32);
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE | TME_NONCLIENT,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            if hover != app.hover {
                app.hover = hover;
                app.render_overlay()?;
                app.gfx()?.commit()?;
            }
            Ok(None)
        }
        WM_NCMOUSELEAVE | WM_MOUSEMOVE if app.hover.is_some() => {
            app.hover = None;
            app.render_overlay()?;
            app.gfx()?.commit()?;
            if msg == WM_MOUSEMOVE {
                return handle(app, hwnd, msg, wp, lp);
            }
            Ok(None)
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if Hit::from_code(wp.0 as u32).is_some() => {
            app.pressed = Hit::from_code(wp.0 as u32);
            done
        }
        WM_NCLBUTTONUP if Hit::from_code(wp.0 as u32).is_some() => {
            let hit = Hit::from_code(wp.0 as u32);
            if hit == app.pressed {
                unsafe {
                    match hit {
                        Some(Hit::Minimize) => {
                            let _ = ShowWindow(hwnd, SW_MINIMIZE);
                        }
                        Some(Hit::Maximize) => {
                            let cmd = if IsZoomed(hwnd).as_bool() {
                                SW_RESTORE
                            } else {
                                SW_MAXIMIZE
                            };
                            let _ = ShowWindow(hwnd, cmd);
                        }
                        _ => {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
            app.pressed = None;
            done
        }
        WM_SIZE => {
            let (w, h) = ((lp.0 & 0xffff) as u32, ((lp.0 >> 16) & 0xffff) as u32);
            if w > 0 && h > 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
                app.gfx()?.resize(w, h, dpi)?;
                app.render_all()?;
            }
            done
        }
        WM_DPICHANGED => {
            let r = unsafe { &*(lp.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            app.check_monitor()?;
            done
        }
        WM_EXITSIZEMOVE | WM_DISPLAYCHANGE => {
            app.check_monitor()?;
            Ok(None)
        }
        WM_COPYDATA => match unsafe { instance::decode(lp) } {
            Some(instance::Request::Open(path)) => {
                app.open_from_handoff(path)?;
                Ok(Some(LRESULT(1)))
            }
            None => Ok(None),
        },
        WM_MOUSEMOVE => {
            if let Some(((sx, sy), (px, py))) = app.drag {
                let (x, y) = dip_from_lparam(hwnd, lp, false);
                app.pan = (px + x - sx, py + y - sy);
                app.render_photo()?;
                app.gfx()?.commit()?;
            }
            done
        }
        WM_LBUTTONDOWN => {
            if app.zoom.is_some() {
                app.drag = Some((dip_from_lparam(hwnd, lp, false), app.pan));
                unsafe { SetCapture(hwnd) };
            }
            done
        }
        WM_LBUTTONUP => {
            if app.drag.take().is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            done
        }
        WM_MOUSEWHEEL => {
            let notches = f64::from(((wp.0 >> 16) & 0xffff) as i16) / 120.0;
            let at = dip_from_lparam(hwnd, lp, true);
            app.zoom_at(1.15f64.powf(notches), at)?;
            done
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => unsafe { DestroyWindow(hwnd)? },
                VK_RIGHT => app.step(1)?,
                VK_LEFT => app.step(-1)?,
                // Until settings have a UI: F switches frost and clear (saved).
                VK_F => app.toggle_backdrop()?,
                _ => {}
            }
            done
        }
        WM_TIMER if wp.0 == TIMER_SETTLE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SETTLE);
            }
            if let Some(c) = &mut app.current {
                c.settled = true;
            }
            app.render_photo()?;
            app.gfx()?.commit()?;
            done
        }
        WM_PAINT => {
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            done
        }
        WM_ERASEBKGND => Ok(Some(LRESULT(1))),
        _ => Ok(None),
    }
}
