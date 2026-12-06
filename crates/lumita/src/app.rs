//! The viewer window: one window, one process (design §3, §4, §5). Startup draws the embedded
//! preview first and cross-fades to the sharp screen-size decode; later double-clicks arrive by
//! `WM_COPYDATA` and replace the photo without resizing the window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lumita_core::settings::{Backdrop, Settings};
use lumita_media::{Codec, Photo};
use lumita_render::chrome::{self, Hit, layout};
use lumita_render::display;
use lumita_render::filmstrip::{self, Budget};
use lumita_render::gfx::{self, Gfx, GpuPhoto, Layer, Parts, color, rect};
use lumita_render::sizing::{Display, Rules, Size, Sizing};
use lumita_render::toolbar::{self, Action, Nav};
use lumita_render::videostrip;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, Result};

use crate::worker::{Kind, Request, Worker, is_video};
use crate::{instance, timing};

/// Posted by the decode worker when results are waiting.
const WM_APP_DECODED: u32 = WM_APP + 1;
/// Clear backdrop: how much of the window is tinted (the user asked for about 10–20 %).
const CLEAR_TINT: f32 = 0.15;
/// Posted when the folder has been sorted by date taken.
const WM_APP_SORTED: u32 = WM_APP + 2;
/// Posted by the video player when the next picture is due.
const WM_APP_VIDEO: u32 = WM_APP + 3;
/// Posted by the library when the grid should refresh (scan or index progress).
const WM_APP_LIBRARY: u32 = WM_APP + 4;
/// Posted when an edit has been saved (or failed to).
const WM_APP_SAVED: u32 = WM_APP + 5;
/// Drives the zoom between a grid tile and the viewer.
const TIMER_ANIM: usize = 3;
/// The slideshow's next photo.
const TIMER_SLIDE: usize = 5;
const SLIDE_MS: u32 = 3500;

/// Commands of the More menu and the library's right-click menu.
const CMD_COPY: u32 = 1;
const CMD_DUPLICATE: u32 = 2;
const CMD_COPY_TO: u32 = 3;
const CMD_SHARE: u32 = 4;
const CMD_WALLPAPER: u32 = 5;
const CMD_LOCK_SCREEN: u32 = 6;
const CMD_PRINT: u32 = 7;
const CMD_SLIDESHOW: u32 = 8;
const CMD_SHOW_IN_FOLDER: u32 = 9;
const CMD_REVERT: u32 = 10;
const CMD_EDIT: u32 = 11;
const CMD_OPEN: u32 = 12;
const CMD_FAVORITE: u32 = 13;
const CMD_UNFAVORITE: u32 = 14;
const CMD_DELETE: u32 = 15;
const CMD_REMOVE_FROM_ALBUM: u32 = 16;
const CMD_NEW_ALBUM: u32 = 17;
const CMD_RENAME_ALBUM: u32 = 18;
const CMD_DELETE_ALBUM: u32 = 19;
const CMD_IMMERSIVE: u32 = 20;
/// "Add to album" entries: this plus the album's place in the list.
const CMD_ALBUM_BASE: u32 = 1000;

/// What a save in the background produced: the saved file and whether it is a copy.
type SaveResult = std::result::Result<(PathBuf, bool), String>;
/// A postponed library refresh.
const TIMER_LIBRARY: usize = 4;
/// How long that zoom takes (design: 250-350 ms).
const ZOOM_SECS: f32 = 0.28;
/// Filmstrip thumbnails: size requested and memory kept.
const THUMB_PX: u32 = 160;
const THUMB_BUDGET: u64 = 64 * 1024 * 1024;

const TIMER_SETTLE: usize = 1;
const TIMER_IDLE: usize = 2;
/// How long the "Deleted" toast offers Undo.
/// How long the Undo toast (and Ctrl+Z) stays after a delete; the same for local and cloud
/// folders (the user asked for 10–30 s).
const TOAST_SECS: f32 = 15.0;
/// How long a notice (a photo that cannot be shown) stays.
const NOTICE_SECS: f32 = 6.0;
/// Cross-fade from the embedded preview to the sharp photo (design §5.2).
const CROSS_FADE: f64 = 0.15;

/// Dragging the video's frame strip (design §5.8).
struct Scrubbing {
    /// Where the drag started (x, DIP) and the video position then.
    start_x: f32,
    start_pos: f64,
    was_playing: bool,
    /// The pointer moved far enough to be a drag rather than a click.
    moved: bool,
    /// The position shown now.
    at: f64,
}

/// The photo on screen.
struct Current {
    path: PathBuf,
    /// The opened photo; `None` until a video or a cloud file has been read by the worker.
    photo: Option<Photo>,
    /// Size as displayed (after orientation). A guess from the thumbnail's shape while
    /// `size_known` is false (videos and cloud files until the worker has read them).
    size: (u32, u32),
    size_known: bool,
    preview: Option<GpuPhoto>,
    sharp: Option<GpuPhoto>,
    /// The cross-fade has finished: the preview is no longer drawn under the sharp photo.
    settled: bool,
    /// The full-resolution decode was asked for (on the first zoom in) or has arrived.
    full_requested: bool,
    /// When the photo was taken (else last modified), as Windows formats dates for the user.
    when: Option<String>,
    /// What the info panel shows, gathered the first time it is shown for this photo.
    details: Option<crate::info::Details>,
}

/// A display size with the thumbnail's shape, large enough to open at the usual size (the real
/// size arrives once the worker has read the file).
fn guess_size(t: &GpuPhoto) -> (u32, u32) {
    let px = unsafe { t.bitmap.GetPixelSize() };
    let (w, h) = t
        .orientation
        .display_size(px.width.max(1), px.height.max(1));
    if w >= h {
        (4032, (4032 * h / w).max(1))
    } else {
        ((4032 * w / h).max(1), 4032)
    }
}

/// The photo's date taken (EXIF; local time as the camera wrote it), else the file's modified
/// time in local time, formatted with the user's long date and short time formats.
fn when_taken(photo: Option<&Photo>, path: &Path) -> Option<String> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{
        DATE_LONGDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS,
    };
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let st = if let Some(d) = photo.and_then(Photo::date_taken) {
        // "YYYY:MM:DD HH:MM:SS"
        let n = |r: std::ops::Range<usize>| d.get(r)?.parse::<u16>().ok();
        SYSTEMTIME {
            wYear: n(0..4)?,
            wMonth: n(5..7)?,
            wDay: n(8..10)?,
            wHour: n(11..13)?,
            wMinute: n(14..16)?,
            wSecond: n(17..19)?,
            ..Default::default()
        }
    } else {
        let t = std::fs::metadata(path).ok()?.modified().ok()?;
        let unix = t.duration_since(std::time::UNIX_EPOCH).ok()?;
        let ticks =
            (unix.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(unix.subsec_nanos() / 100);
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        unsafe {
            FileTimeToSystemTime(&ft, &mut utc).ok()?;
            SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
        }
        local
    };
    let mut date = [0u16; 128];
    let mut time = [0u16; 64];
    unsafe {
        let nd = GetDateFormatEx(
            PCWSTR::null(),
            DATE_LONGDATE,
            Some(&st),
            PCWSTR::null(),
            Some(&mut date),
            PCWSTR::null(),
        );
        let nt = GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(&st),
            PCWSTR::null(),
            Some(&mut time),
        );
        if nd <= 1 {
            return None;
        }
        let date = String::from_utf16_lossy(&date[..nd as usize - 1]);
        if nt <= 1 {
            return Some(date);
        }
        Some(format!(
            "{date}  ·  {}",
            String::from_utf16_lossy(&time[..nt as usize - 1])
        ))
    }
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
    /// Horizontal two-finger scrolling at rest, summed until it counts as a swipe (#22).
    swipe: (f32, std::time::Instant),
    hover: Option<Hit>,
    pressed: Option<Hit>,
    worker: Option<Worker>,
    /// Sharp screen-size photos on the GPU (design §5.3: 512 MB, least recently viewed out).
    sharp_cache: Budget<PathBuf, GpuPhoto>,
    thumbs: Budget<PathBuf, GpuPhoto>,
    /// Thumbnails already requested, so scrolling doesn't ask twice.
    /// Thumbnails asked for, with the generation that asked (stale requests are dropped by the
    /// worker, so a thumbnail still visible is asked for again in the new generation).
    thumbs_requested: HashMap<PathBuf, u64>,
    /// The filmstrip in date-taken order, delivered by a background pass (design §5.3).
    sorted: std::sync::Arc<std::sync::Mutex<Option<Vec<PathBuf>>>>,
    last_move: std::time::Instant,
    controls_shown: bool,
    immersive: bool,
    /// The last delete, for Undo (toast or Ctrl+Z), and when it happened.
    /// What the last delete removed, when, and the cloud it was deleted from (named in the toast).
    undo: Option<(
        Vec<lumita_core::delete::Deleted>,
        std::time::Instant,
        Option<String>,
    )>,
    /// A short message in the toast's place (a photo that cannot be shown), and when.
    notice: Option<(String, std::time::Instant)>,
    /// The filmstrip and position before the last delete, put back as they were by Undo.
    undo_strip: Option<(Vec<PathBuf>, usize)>,
    /// Playback of the video on screen (design §5.8).
    player: Option<lumita_media::player::Player>,
    /// The next `open` comes from a double-click: a video starts playing.
    autoplay: bool,
    /// The video's frame strip: one picture per tile, as the worker delivers them (#71, #72).
    strip_frames: Vec<Option<GpuPhoto>>,
    /// Dragging the frame strip (scrubbing), if under way.
    scrub: Option<Scrubbing>,
    /// The info panel is open (design §5.5); it stays open from photo to photo.
    info_open: bool,
    /// Whether the toolbar last showed the video as playing (refreshed when playback stops).
    shown_playing: bool,
    /// The library (opened at launch from Start, or on first use from the viewer).
    library: Option<lumita_core::library::Library>,
    /// Library mode is on screen (design §2).
    library_mode: bool,
    lib: crate::library_view::LibraryView,
    grid_thumbs: crate::library_view::Thumbs,
    grid_requested: HashMap<(i64, u64), u64>,
    /// The library changed; the grid refreshes at most every half second.
    lib_refreshed: std::time::Instant,
    /// The viewer was opened from this grid tile (to return to it).
    from_tile: Option<usize>,
    /// The zoom out of a tile into the viewer: where it started, and when.
    anim: Option<(gfx::Rect, std::time::Instant)>,
    /// The photo on screen is a favorite: (asset, favorite), looked up once per photo.
    favorite: Option<(PathBuf, Option<i64>, bool)>,
    originals: Option<lumita_core::originals::Originals>,
    /// The editor, while it is open (design §5.6).
    editor: Option<crate::editor::Editor>,
    editor_hover: Option<crate::editor::Control>,
    /// A save under way delivers its result here.
    saved: std::sync::Arc<std::sync::Mutex<Option<SaveResult>>>,
    /// The slideshow is running.
    slideshow: bool,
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
        // Videos and cloud files are opened by the worker instead (reading a cloud file
        // downloads it; it must not hold up the window).
        let opened = path
            .as_deref()
            .filter(|p| !is_video(p) && !lumita_media::shell::is_cloud_only(p))
            .and_then(|p| codec.open(p).ok());
        // A video's size comes from its header (FFmpeg loads here: videos are not the cold-start
        // case photos are), so its window opens at the right size.
        let video_size = path
            .as_deref()
            .filter(|p| is_video(p) && !lumita_media::shell::is_cloud_only(p))
            .and_then(|p| lumita_media::video::VideoFile::open(p).ok())
            .map(|v| v.info().display_size());
        timing::mark("header");

        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let disp = display_of(monitor);
            let size = opened.as_ref().map(Photo::display_size).or(video_size);
            let photo_dip = size.map_or((800.0, 600.0), |(w, h)| {
                let s = Sizing::new(w, h, disp, Rules::default());
                let d = s.size_at(s.initial_zoom());
                (d.w as f32, d.h as f32)
            });
            let wa = (disp.work_area.w as f32, disp.work_area.h as f32);
            // Launched from Start: the library gets most of the screen.
            let (ww, wh) = if path.is_none() {
                (wa.0 * 0.78, wa.1 * 0.82)
            } else {
                chrome::initial_window(photo_dip, wa)
            };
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
                // The app icon (resource 1, lumita.rc) for the taskbar, Alt+Tab and Task View.
                hIcon: LoadIconW(Some(hinst), PCWSTR(1 as _)).unwrap_or_default(),
                hIconSm: LoadImageW(
                    Some(hinst),
                    PCWSTR(1 as _),
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_DEFAULTCOLOR,
                )
                .map(|h| HICON(h.0))
                .unwrap_or_default(),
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
                swipe: (0.0, std::time::Instant::now()),
                hover: None,
                pressed: None,
                worker: None,
                sharp_cache: Budget::new(filmstrip::BUDGET_BYTES),
                thumbs: Budget::new(THUMB_BUDGET),
                thumbs_requested: HashMap::new(),
                sorted: Default::default(),
                last_move: std::time::Instant::now(),
                controls_shown: true,
                immersive: false,
                undo: None,
                undo_strip: None,
                player: None,
                autoplay: true,
                strip_frames: Vec::new(),
                scrub: None,
                info_open: false,
                shown_playing: false,
                library: None,
                library_mode: false,
                lib: crate::library_view::LibraryView::new(lumita_core::library::Collection::All),
                grid_thumbs: crate::library_view::Thumbs::new(320 * 1024 * 1024),
                grid_requested: HashMap::new(),
                lib_refreshed: std::time::Instant::now(),
                from_tile: None,
                anim: None,
                favorite: None,
                notice: None,
                originals: lumita_core::originals::Originals::default_dir()
                    .and_then(|d| lumita_core::originals::Originals::new(d).ok()),
                editor: None,
                editor_hover: None,
                saved: Default::default(),
                slideshow: false,
            });
            crate::actions::dark_menus();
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
            if let (Some(p), Some(path)) = (opened, path.clone()) {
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
                let size = p.display_size();
                app.current = Some(Current {
                    path,
                    photo: Some(p),
                    size,
                    size_known: true,
                    preview,
                    sharp: None,
                    settled: false,
                    full_requested: false,
                    when: None,
                    details: None,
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
            if let Some(c) = &mut app.current {
                c.when = when_taken(c.photo.as_ref(), &c.path);
            }
            app.render_overlay()?;
            app.gfx()?.commit()?;

            // From here on, decoding runs on the worker: neighbours and thumbnails.
            let target = hwnd.0 as isize;
            app.worker = Some(Worker::start(move || {
                let _ = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_DECODED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }));
            if let Some(w) = &app.worker {
                w.set_display_profile(display::color_profile(monitor));
            }
            // A video, a cloud file or a photo that failed: open it through the worker.
            if app.current.is_none()
                && let Some(p) = path.as_deref()
            {
                app.files = lumita_core::folder::listing(p)
                    .map(|(f, i)| {
                        app.index = i;
                        f
                    })
                    .unwrap_or_else(|_| vec![p.to_path_buf()]);
                app.open(p)?;
            }
            // Launched from Start (no photo): the library is home.
            if path.is_none() {
                app.enter_library()?;
            }
            // From here on, moving to a video shows its first frame and waits (design §5.8).
            app.autoplay = false;
            app.request_neighbours_and_thumbs();
            app.sort_by_date();
            SetTimer(Some(hwnd), TIMER_IDLE, 250, None);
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
        self.render_scene()?;
        self.render_overlay()?;
        self.gfx()?.commit()
    }

    fn sizing(&self) -> Option<Sizing> {
        let c = self.current.as_ref()?;
        let (w, h) = c.size;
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
        let r = rect(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0);
        // Zooming out of a grid tile: from the tile's square to the photo's place.
        if let Some((from, start)) = self.anim {
            let t = (start.elapsed().as_secs_f32() / ZOOM_SECS).min(1.0);
            let e = 1.0 - (1.0 - t).powi(3);
            let mix = |a: f32, b: f32| a + (b - a) * e;
            return Some(rect(
                mix(from.left, r.left),
                mix(from.top, r.top),
                mix(from.right, r.right),
                mix(from.bottom, r.bottom),
            ));
        }
        Some(r)
    }

    fn render_all(&mut self) -> Result<()> {
        self.render_scene()?;
        if self.editor.is_some() {
            self.render_editor()?;
        } else if self.library_mode {
            self.render_library()?;
        } else {
            self.render_photo()?;
            self.render_overlay()?;
        }
        self.gfx()?.commit()
    }

    /// The window's own surface. Frost: nothing (DWM draws the backdrop). Clear: a faint tint
    /// and hairline, so the window's extent stays visible over any background.
    fn render_scene(&mut self) -> Result<()> {
        let clear = self.settings.backdrop == Backdrop::Clear;
        let maximized = crate::win::is_maximized(self.hwnd);
        let g = self.gfx()?;
        // DWM rounds the corners only with a backdrop; in clear mode a photo zoomed edge to edge
        // would otherwise square them.
        g.set_corner_radius(if clear && !maximized {
            layout::RADIUS
        } else {
            0.0
        })?;
        if !clear {
            return g.clear(Layer::Scene);
        }
        let (w, h) = g.size_dip();
        g.begin(Layer::Scene)?;
        let r = rect(0.0, 0.0, w, h);
        g.fill_round(r, layout::RADIUS, color(0x202020, CLEAR_TINT))?;
        g.stroke_round(
            rect(0.5, 0.5, w - 0.5, h - 0.5),
            layout::RADIUS,
            color(0xffffff, 0.14),
            1.0,
        )?;
        g.end(Layer::Scene)
    }

    fn render_photo(&mut self) -> Result<()> {
        if self.editor.is_some() || self.library_mode {
            return Ok(()); // they draw the photo layer themselves
        }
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
        if self.editor.is_some() {
            return self.render_editor();
        }
        if self.library_mode {
            return self.render_library();
        }
        let frost = self.settings.backdrop == Backdrop::Frost;
        let hover = self.hover;
        let n = self.files.len();
        let index = self.index;
        let undo_toast = self
            .undo
            .as_ref()
            .is_some_and(|(_, t, _)| t.elapsed().as_secs_f32() < TOAST_SECS);
        // The Undo toast, else a notice (a photo that cannot be shown), in the same place.
        let toast_text = if undo_toast {
            Some(
                match self.undo.as_ref().and_then(|(_, _, c)| c.as_deref()) {
                    Some(cloud) => format!("Deleted from {cloud}  ·  Undo"),
                    None => "Deleted  ·  Undo".to_string(),
                },
            )
        } else {
            self.notice.as_ref().map(|(text, _)| text.clone())
        };
        let toast = toast_text.is_some();
        let self_has_photo = self.current.is_some();
        let video = self.showing_video();
        // The info panel's contents (gathered once per photo), taken out while drawing.
        if self.info_open {
            self.ensure_details();
        }
        let details = if self.info_open {
            self.current.as_mut().and_then(|c| c.details.take())
        } else {
            None
        };
        let playing = self.player.as_ref().is_some_and(|p| p.is_playing());
        let muted = self.player.as_ref().is_some_and(|p| p.muted());
        let favorite = self.current_favorite().1;
        let when = self.current.as_ref().and_then(|c| c.when.clone());
        let (ww0, wh0) = self
            .gfx
            .as_ref()
            .map(|g| g.size_dip())
            .unwrap_or((0.0, 0.0));
        let top = wh0 - filmstrip::FROM_BOTTOM;
        // A video's filmstrip is its frame strip, with the neighbours attached (design §5.8).
        let vstrip = self.strip_state().map(|(duration, position)| {
            let l = videostrip::layout(n, index, duration, position, ww0, top);
            let count = self.strip_frames.len().max(1);
            let poster = self
                .current
                .as_ref()
                .and_then(|c| self.thumbs.get(&c.path).cloned());
            let frames: Vec<(gfx::Rect, Option<GpuPhoto>)> = l
                .frames
                .iter()
                .map(|(t, r)| {
                    let i = ((t / duration.max(1e-9)) * count as f64 - 0.5).round() as usize;
                    let pic = self.strip_frames.get(i).cloned().flatten();
                    (*r, pic.or_else(|| poster.clone()))
                })
                .collect();
            let label = videostrip::time_label(position, duration);
            (l.strip, frames, l.playhead, label)
        });
        let strip: Vec<(usize, gfx::Rect, Option<GpuPhoto>)> = match self.strip_state() {
            Some((duration, position)) => {
                videostrip::layout(n, index, duration, position, ww0, top).neighbours
            }
            None => filmstrip::layout(n, index as f32, ww0, top),
        }
        .into_iter()
        .map(|(i, r)| (i, r, self.thumbs.get(&self.files[i]).cloned()))
        .collect();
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
        // The Library button, top left (design §2).
        let lb = library_button();
        g.fill_round(lb, 16.0, patch)?;
        g.icon(
            toolbar::GLYPH_LIBRARY,
            lb,
            14.0,
            color(0xffffff, 0.92),
            false,
        )?;
        // A video's frame strip: frames edge to edge, a fixed playhead, the time above it.
        if let Some((band, frames, playhead, label)) = &vstrip {
            g.push_clip_round(*band, layout::RADIUS_SMALL)?;
            for (r, pic) in frames {
                match pic {
                    Some(t) => g.draw_photo(
                        t,
                        *r,
                        0.0,
                        false,
                        true,
                        lumita_render::sizing::Filter::HighQuality,
                    )?,
                    None => g.fill_round(*r, 0.0, color(0x3a3a3a, 0.9))?,
                }
            }
            g.pop_clip();
            let (t, b) = (band.top - 4.0, band.bottom + 4.0);
            g.fill_round(
                gfx::rect(playhead - 1.5, t, playhead + 1.5, b),
                1.5,
                color(0xffffff, 0.95),
            )?;
            let tw = g.text_width(label, 12.0)? + 16.0;
            let pill = gfx::rect(playhead - tw / 2.0, t - 18.0, playhead + tw / 2.0, t - 2.0);
            g.fill_round(pill, 8.0, color(0x202020, 0.75))?;
            g.text(label, pill, 12.0, color(0xffffff, 0.95))?;
        }
        // Filmstrip (design §5.3): the current photo ringed; placeholders until thumbnails land.
        if n > 1 || vstrip.is_some() {
            for (i, r, thumb) in &strip {
                if *i == index {
                    let ring = gfx::rect(r.left - 3.0, r.top - 3.0, r.right + 3.0, r.bottom + 3.0);
                    g.fill_round(ring, 6.0, color(0xffffff, 0.9))?;
                }
                match thumb {
                    Some(t) => g.draw_photo(
                        t,
                        *r,
                        layout::RADIUS_SMALL,
                        false,
                        true,
                        lumita_render::sizing::Filter::HighQuality,
                    )?,
                    None => g.fill_round(*r, layout::RADIUS_SMALL, color(0x3a3a3a, 0.9))?,
                }
            }
        }
        // Floating toolbar (design §5.4): rotate left/right, delete, info, immersive.
        let (_, wh) = g.size_dip();
        if self_has_photo {
            g.fill_round(toolbar::bar(ww, wh, video), toolbar::BUTTON / 2.0, patch)?;
            let fg = color(0xffffff, 0.9);
            for (a, r) in toolbar::buttons(ww, wh, video) {
                let (glyph, mirror) = match a {
                    Action::PlayPause if playing => (toolbar::GLYPH_PAUSE, false),
                    Action::Mute if muted => (toolbar::GLYPH_MUTED, false),
                    Action::Favorite if favorite => (toolbar::GLYPH_HEART_FILLED, false),
                    _ => toolbar::glyph(a),
                };
                g.icon(glyph, r, 16.0, fg, mirror)?;
            }
            // Previous and next at the sides (none at the ends of the folder).
            for (nav, r) in toolbar::nav_buttons(ww, wh) {
                let (show, glyph) = match nav {
                    Nav::Previous => (index > 0, toolbar::CHEVRON_LEFT),
                    Nav::Next => (index + 1 < n, toolbar::CHEVRON_RIGHT),
                };
                if show {
                    g.fill_round(r, toolbar::BUTTON / 2.0, patch)?;
                    g.icon(glyph, r, 14.0, fg, false)?;
                }
            }
        }
        // When the photo was taken, in a pill like the toolbar's, at the top.
        // (The Undo toast takes its place while it shows.)
        if let Some(when) = when.as_ref().filter(|_| !toast) {
            let tw = g.text_width(when, 13.0)?;
            let w = tw + 32.0;
            let top = layout::PATCH_PAD;
            let r = rect(
                ww / 2.0 - w / 2.0,
                top,
                ww / 2.0 + w / 2.0,
                top + layout::BUTTON_H,
            );
            // Not over the caption buttons in a narrow window.
            if r.right < chrome::caption_patch(ww).left - 8.0 {
                g.fill_round(r, layout::BUTTON_H / 2.0, patch)?;
                g.text(when, r, 13.0, color(0xffffff, 0.9))?;
            }
        }
        // "Deleted · Undo" toast (design §5.7).
        if let Some(text) = &toast_text {
            let t = toast_rect(ww);
            let w = (g.text_width(text, 14.0)? + 48.0).max(t.right - t.left);
            let t = rect(ww / 2.0 - w / 2.0, t.top, ww / 2.0 + w / 2.0, t.bottom);
            g.fill_round(t, 18.0, color(0x202020, 0.88))?;
            g.text(text, t, 14.0, color(0xffffff, 0.95))?;
        }
        if let Some(d) = &details {
            let l = crate::info::layout(d, ww);
            crate::info::draw(g, d, &l, false)?;
        }
        let ended = g.end(Layer::Overlay);
        if let (Some(d), Some(c)) = (details, &mut self.current) {
            c.details = Some(d);
        }
        ended
    }

    /// Gather what the info panel shows for the photo on screen, once.
    fn ensure_details(&mut self) {
        let video = self
            .player
            .as_ref()
            .map(|p| (p.info().clone(), p.has_sound()));
        if let Some(c) = &mut self.current
            && c.details.is_none()
        {
            c.details = Some(crate::info::gather(
                &c.path,
                c.photo.as_ref(),
                c.size,
                c.when.as_deref(),
                video.as_ref().map(|(v, s)| (v, *s)),
            ));
        }
    }

    /// The info panel's parts on screen, while it is open.
    fn panel_layout(&self) -> Option<crate::info::Layout> {
        if !self.info_open {
            return None;
        }
        let (ww, _) = self.gfx.as_ref()?.size_dip();
        let d = self.current.as_ref()?.details.as_ref()?;
        Some(crate::info::layout(d, ww))
    }

    fn toggle_info(&mut self) -> Result<()> {
        self.info_open = !self.info_open;
        self.render_overlay()?;
        self.gfx()?.commit()?;
        self.update_controls()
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
        let Some(photo) = &c.photo else {
            return Ok(());
        };
        let img = self.codec.decode_screen(photo, w.max(1), h.max(1))?;
        let orientation = photo.orientation;
        let sharp = self.gfx()?.upload(&img, orientation)?;
        if let Some(c) = &mut self.current {
            let bytes = u64::from(img.width) * u64::from(img.height) * 4;
            self.sharp_cache
                .insert(c.path.clone(), sharp.clone(), bytes, &[]);
            c.sharp = Some(sharp);
        }
        self.render_photo()?;
        let g = self.gfx()?;
        g.fade(Layer::Sharp, 0.0, 1.0, CROSS_FADE)?;
        g.commit()?;
        crate::win::set_timer(self.hwnd, TIMER_SETTLE, (CROSS_FADE * 1000.0) as u32 + 50);
        Ok(())
    }

    /// The decode box for screen-size photos (physical pixels): the photo area.
    fn screen_box(&self) -> (u32, u32) {
        match (self.viewport(), self.gfx.as_ref()) {
            (Some((_, v)), Some(g)) => {
                let s = f64::from(g.scale());
                ((v.w * s) as u32, (v.h * s) as u32)
            }
            _ => (1920, 1080),
        }
    }

    /// Show another photo in the same window, which keeps its size (design §3). A prefetched
    /// photo appears at once; otherwise its thumbnail stands in until the worker delivers.
    fn open(&mut self, path: &Path) -> Result<()> {
        // Leaving a video stops it.
        self.player = None;
        self.strip_frames.clear();
        self.scrub = None;
        let autoplay = std::mem::take(&mut self.autoplay);
        let key = path.to_path_buf();
        let cached = self.sharp_cache.get(&key).cloned();
        let preview = self.thumbs.get(&key).cloned();
        // Videos and cloud files are read by the worker (a cloud file downloads first): until
        // then the thumbnail stands in, and its shape gives the size.
        let lazy = is_video(path) || lumita_media::shell::is_cloud_only(path);
        let photo = if lazy {
            None
        } else {
            Some(self.codec.open(path)?)
        };
        let (size, size_known) = match (&photo, &preview) {
            (Some(p), _) => (p.display_size(), true),
            (None, Some(t)) => (guess_size(t), false),
            (None, None) => ((4032, 3024), false),
        };
        let when = when_taken(photo.as_ref(), path);
        let instant = cached.is_some();
        self.current = Some(Current {
            path: key.clone(),
            photo,
            size,
            size_known,
            preview,
            sharp: cached,
            settled: instant,
            full_requested: false,
            when,
            details: None,
        });
        self.zoom = None;
        self.pan = (0.0, 0.0);
        self.gfx()?
            .set_opacity(Layer::Sharp, if instant { 1.0 } else { 0.0 })?;
        if let Some(w) = &self.worker {
            let generation = w.next_generation();
            if !instant {
                let (bw, bh) = self.screen_box();
                // A local video's pictures come from its player; the preview is the poster.
                let local_video = is_video(path) && !lumita_media::shell::is_cloud_only(path);
                let kinds: &[Kind] = if local_video {
                    &[Kind::Preview]
                } else {
                    &[Kind::Preview, Kind::Screen(bw, bh)]
                };
                for kind in kinds.iter().cloned() {
                    w.request(Request {
                        generation,
                        path: key.clone(),
                        kind,
                    });
                }
            }
        }
        if is_video(path) && !lumita_media::shell::is_cloud_only(path) {
            self.start_player(autoplay)?;
        }
        self.render_all()?;
        self.request_neighbours_and_thumbs();
        Ok(())
    }

    /// Start playback of the video on screen (paused unless `play`).
    fn start_player(&mut self, play: bool) -> Result<()> {
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return Ok(());
        };
        let (bw, bh) = self.screen_box();
        let target = self.hwnd.0 as isize;
        let wake = move || crate::win::post(target, WM_APP_VIDEO);
        match lumita_media::player::Player::open(&path, bw, bh, wake) {
            Ok(p) => {
                if let Some(c) = &mut self.current {
                    c.size = p.info().display_size();
                    c.size_known = true;
                }
                timing::log(&format!(
                    "video {}: {:?}, {}",
                    path.display(),
                    p.info(),
                    if p.has_sound() { "sound" } else { "no sound" }
                ));
                if play {
                    p.play();
                }
                // The frame strip's pictures (keyframes, so they come quickly).
                let tiles = videostrip::tiles(p.info().duration);
                self.strip_frames = vec![None; tiles];
                if let Some(w) = &self.worker {
                    w.request(Request {
                        generation: w.generation(),
                        path: path.clone(),
                        kind: Kind::Strip {
                            tiles,
                            px: THUMB_PX,
                        },
                    });
                }
                self.player = Some(p);
                self.render_overlay()?;
            }
            Err(e) => {
                timing::log(&format!("video {}: {e}", path.display()));
                self.notice = Some((
                    "Lumita can't play this video".to_string(),
                    std::time::Instant::now(),
                ));
                self.render_overlay()?;
            }
        }
        Ok(())
    }

    /// The player says a picture is due: show it.
    fn on_video_frame(&mut self) -> Result<()> {
        let Some(p) = &self.player else { return Ok(()) };
        let Some(frame) = p.take_frame() else {
            return Ok(());
        };
        let orientation = p.orientation();
        let reuse = self.current.as_ref().and_then(|c| c.sharp.clone());
        let gpu = self
            .gfx()?
            .upload_reuse(reuse.as_ref(), &frame.image, orientation)?;
        let first = self.current.as_ref().is_some_and(|c| !c.settled);
        if let Some(c) = &mut self.current {
            c.sharp = Some(gpu);
            c.settled = true;
        }
        if first {
            self.gfx()?.set_opacity(Layer::Sharp, 1.0)?;
        }
        self.render_photo()?;
        // The frame strip slides under the playhead (only while the controls show).
        if self.controls_shown {
            self.render_overlay()?;
        }
        self.gfx()?.commit()
    }

    /// Play or pause the video on screen.
    fn toggle_play(&mut self) -> Result<()> {
        if let Some(p) = &self.player {
            if p.is_playing() {
                p.pause();
            } else {
                p.play();
            }
            self.render_overlay()?;
            self.gfx()?.commit()?;
        }
        Ok(())
    }

    fn toggle_mute(&mut self) -> Result<()> {
        if let Some(p) = &self.player {
            p.set_muted(!p.muted());
            self.render_overlay()?;
            self.gfx()?.commit()?;
        }
        Ok(())
    }

    /// Whether the item on screen is a video (its toolbar has playback buttons).
    fn showing_video(&self) -> bool {
        self.current.as_ref().is_some_and(|c| is_video(&c.path))
    }

    /// Decode the next and previous two photos ahead, and the visible filmstrip thumbnails.
    fn request_neighbours_and_thumbs(&mut self) {
        let Some(w) = &self.worker else { return };
        let generation = w.generation();
        let (bw, bh) = self.screen_box();
        for i in filmstrip::prefetch_order(self.index, self.files.len())
            .into_iter()
            .skip(1)
        {
            let path = self.files[i].clone();
            if !self.sharp_cache.contains(&path) {
                w.request(Request {
                    generation,
                    path,
                    kind: Kind::Screen(bw, bh),
                });
            }
        }
        let (ww, wh) = self
            .gfx
            .as_ref()
            .map(|g| g.size_dip())
            .unwrap_or((0.0, 0.0));
        let top = wh - filmstrip::FROM_BOTTOM;
        for (i, _) in filmstrip::layout(self.files.len(), self.index as f32, ww, top) {
            let path = self.files[i].clone();
            if !self.thumbs.contains(&path) && self.thumbs_requested.get(&path) != Some(&generation)
            {
                self.thumbs_requested.insert(path.clone(), generation);
                w.request(Request {
                    generation,
                    path,
                    kind: Kind::Thumb(THUMB_PX),
                });
            }
        }
    }

    /// Results from the decode worker.
    fn on_decoded(&mut self) -> Result<()> {
        let (mut photo_changed, mut strip_changed, mut fade_in) = (false, false, false);
        let mut start_player = false;
        let mut grid_changed = false;
        while let Some(outcome) = self.worker.as_ref().and_then(|w| w.results.try_recv().ok()) {
            let d = match outcome {
                Ok(d) => d,
                Err(f) => {
                    self.on_failed(&f)?;
                    continue;
                }
            };
            let gpu = self.gfx()?.upload(&d.image, d.orientation)?;
            let bytes = u64::from(d.image.width) * u64::from(d.image.height) * 4;
            let is_current = self.current.as_ref().is_some_and(|c| c.path == d.path);
            // The real size, once the worker has read a video or a cloud file; until then the
            // thumbnail's shape.
            if is_current
                && let Some(c) = &mut self.current
                && !c.size_known
            {
                match d.size {
                    Some(size) => {
                        c.size = size;
                        c.size_known = true;
                    }
                    None => c.size = guess_size(&gpu),
                }
                photo_changed = true;
                // A cloud video is on this PC now: play it from here.
                if is_video(&c.path) && self.player.is_none() && c.size_known {
                    start_player = true;
                }
                // A cloud photo is on this PC now: open it for its date and later zooming.
                if c.photo.is_none() && !is_video(&c.path) && c.size_known {
                    c.photo = self.codec.open(&c.path).ok();
                    c.when = when_taken(c.photo.as_ref(), &c.path);
                    strip_changed = true;
                }
            }
            match d.kind {
                Kind::Packed { id, offset, .. } => {
                    self.grid_thumbs.insert((id, offset), gpu, bytes, &[]);
                    grid_changed = true;
                }
                Kind::Thumb(_) => {
                    self.thumbs.insert(d.path.clone(), gpu.clone(), bytes, &[]);
                    strip_changed = true;
                    if is_current
                        && let Some(c) = &mut self.current
                        && c.preview.is_none()
                        && c.sharp.is_none()
                    {
                        c.preview = Some(gpu);
                        photo_changed = true;
                    }
                }
                Kind::Preview => {
                    if is_current
                        && let Some(c) = &mut self.current
                        && c.sharp.is_none()
                    {
                        c.preview = Some(gpu);
                        photo_changed = true;
                    }
                }
                // Full resolution for zooming: replaces the screen-size photo of the current
                // photo only (too large for the prefetch cache).
                Kind::Full => {
                    if is_current && let Some(c) = &mut self.current {
                        // Arriving before the screen-size photo: fade in like it would have.
                        fade_in |= c.sharp.is_none();
                        c.sharp = Some(gpu);
                        photo_changed = true;
                    }
                }
                // One picture of the video's frame strip.
                Kind::StripFrame { i, of, .. } => {
                    if is_current && self.strip_frames.len() == of && i < of {
                        self.strip_frames[i] = Some(gpu);
                        strip_changed = true;
                    }
                }
                Kind::Strip { .. } => {}
                Kind::Screen(..) => {
                    let keep: Vec<PathBuf> =
                        filmstrip::prefetch_order(self.index, self.files.len())
                            .into_iter()
                            .map(|i| self.files[i].clone())
                            .collect();
                    self.sharp_cache
                        .insert(d.path.clone(), gpu.clone(), bytes, &keep);
                    if is_current
                        && let Some(c) = &mut self.current
                        && c.sharp.is_none()
                    {
                        c.sharp = Some(gpu);
                        photo_changed = true;
                        fade_in = true;
                    }
                }
            }
        }
        if photo_changed {
            self.render_photo()?;
        }
        if strip_changed {
            self.render_overlay()?;
        }
        if fade_in {
            self.gfx()?.fade(Layer::Sharp, 0.0, 1.0, CROSS_FADE)?;
            crate::win::set_timer(self.hwnd, TIMER_SETTLE, (CROSS_FADE * 1000.0) as u32 + 50);
        }
        if photo_changed || strip_changed {
            self.gfx()?.commit()?;
        }
        if start_player {
            self.start_player(false)?;
        }
        if grid_changed && self.library_mode {
            self.render_library()?;
            self.gfx()?.commit()?;
        }
        Ok(())
    }

    /// A request the worker could not serve: for the photo on screen, say why.
    fn on_failed(&mut self, f: &crate::worker::Failed) -> Result<()> {
        timing::log(&format!(
            "decode {:?} {}: {}",
            f.kind,
            f.path.display(),
            f.error
        ));
        // A library thumbnail that cannot be read: the library makes it again.
        if let Kind::Packed { id, .. } = f.kind {
            if let Some(l) = &self.library {
                l.reindex(vec![id]);
            }
            return Ok(());
        }
        let on_screen = self.current.as_ref().is_some_and(|c| c.path == f.path);
        if !on_screen || !matches!(f.kind, Kind::Screen(..)) {
            return Ok(());
        }
        let text = match lumita_core::delete::cloud_provider(&f.path) {
            Some(cloud) if lumita_media::shell::is_cloud_only(&f.path) => {
                format!("Can't download this from {cloud} right now")
            }
            _ if is_video(&f.path) => "Lumita can't play this video".to_string(),
            _ => "Lumita can't open this file".to_string(),
        };
        self.notice = Some((text, std::time::Instant::now()));
        self.render_overlay()?;
        self.gfx()?.commit()
    }

    /// A photo handed over by a later double-click (single instance, #13).
    fn open_from_handoff(&mut self, path: Option<PathBuf>) -> Result<()> {
        if let Some(p) = path {
            if let Ok((files, i)) = lumita_core::folder::listing(&p) {
                self.files = files;
                self.index = i;
            }
            // A double-click: a video starts playing.
            self.autoplay = true;
            self.open(&p)?;
            self.sort_by_date();
        }
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
        Ok(())
    }

    fn act(&mut self, a: Action) -> Result<()> {
        match a {
            Action::RotateLeft => self.rotate(-1),
            Action::RotateRight => self.rotate(1),
            Action::Delete => self.delete_current(),
            Action::Info => self.toggle_info(),
            Action::Immersive => {
                self.immersive = !self.immersive;
                self.update_controls()
            }
            Action::Favorite => self.toggle_favorite(),
            Action::PlayPause => self.toggle_play(),
            Action::Mute => self.toggle_mute(),
            Action::Edit => self.enter_editor(),
            Action::More => {
                let (ww, wh) = self.gfx()?.size_dip();
                let at = toolbar::buttons(ww, wh, self.showing_video())
                    .into_iter()
                    .find(|(a, _)| *a == Action::More)
                    .map_or((ww / 2.0, wh / 2.0), |(_, r)| (r.left, r.top));
                self.more_menu(at)
            }
        }
    }

    /// Lossless rotate, saved in place; the original is kept for 30 days (design §5.6).
    fn rotate(&mut self, quarter_turns: i32) -> Result<()> {
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return Ok(());
        };
        let Some(originals) = &self.originals else {
            return Ok(());
        };
        match lumita_core::originals::rotate(originals, &path, quarter_turns) {
            Ok(_) => {
                self.sharp_cache.remove(&path);
                self.thumbs.remove(&path);
                self.thumbs_requested.remove(&path);
                self.open(&path)
            }
            Err(e) => {
                // HEIC (until #18), RAW and video cannot be rotated losslessly yet.
                timing::log(&format!("rotate {}: {e:?}", path.display()));
                Ok(())
            }
        }
    }

    fn ask(&self, text: &str) -> bool {
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(text),
                &HSTRING::from("Lumita"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        }
    }

    /// OK to go ahead; Cancel or closing the box means no.
    fn confirm(&self, text: &str) -> bool {
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(text),
                &HSTRING::from("Lumita"),
                MB_OKCANCEL | MB_ICONINFORMATION,
            ) == IDOK
        }
    }

    /// Delete to the Recycle Bin with the Live Photo partner; no confirmation, an Undo toast
    /// instead; ask only where there is no Recycle Bin (design §5.7).
    fn delete_current(&mut self) -> Result<()> {
        use lumita_core::delete::{self, Bin};
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return Ok(());
        };
        if delete::recycle_bin_for(&path) == Bin::Missing
            && !self.ask(
                "This drive has no Recycle Bin, so the photo will be deleted permanently.\n\nDelete it?",
            )
        {
            return Ok(());
        }
        // Looked up before deleting: it needs the file to exist.
        let cloud = delete::cloud_provider(&path);
        if !self.settings.cloud_delete_notice_shown
            && let Some(provider) = cloud.as_deref()
        {
            // Shown once; closing it or Cancel keeps the photo (and the notice comes back).
            if !self.confirm(&format!(
                "This photo is in a {provider} folder. Deleting it here also deletes it from \
                 {provider} and your other devices.\n\nYou can restore it from the Recycle Bin."
            )) {
                return Ok(());
            }
            self.settings.cloud_delete_notice_shown = true;
            if let Some(p) = &self.settings_path {
                let _ = self.settings.save(p);
            }
        }
        let mut paths = vec![path.clone()];
        if let Some(partner) = delete::live_photo_partner(&path) {
            paths.push(partner);
        }
        let result = delete::delete(&paths, Some(self.hwnd))?;
        if result.deleted.is_empty() {
            return Ok(()); // declined or failed: nothing changed
        }
        self.undo_strip = Some((self.files.clone(), self.index));
        for p in &paths {
            self.sharp_cache.remove(p);
            self.thumbs.remove(p);
            // So the thumbnail is asked for again if Undo brings the photo back.
            self.thumbs_requested.remove(p);
        }
        self.files.retain(|f| !paths.contains(f));
        self.undo = Some((result.deleted, std::time::Instant::now(), cloud));
        if self.files.is_empty() {
            self.current = None;
            return self.render_all();
        }
        // The viewer moves on straight away: the next photo, or the previous at the end.
        self.index = self.index.min(self.files.len() - 1);
        let next = self.files[self.index].clone();
        self.open(&next)
    }

    fn undo_delete(&mut self) -> Result<()> {
        let Some((deleted, ..)) = self.undo.take() else {
            return Ok(());
        };
        lumita_core::delete::undo(&deleted, Some(self.hwnd))?;
        let Some(first) = deleted.first().map(|d| d.original.clone()) else {
            return Ok(());
        };
        // The filmstrip as it was, in the same order, at the same place.
        match self.undo_strip.take() {
            Some((files, index)) if files.get(index) == Some(&first) => {
                self.files = files;
                self.index = index;
            }
            _ => {
                if let Ok((files, i)) = lumita_core::folder::listing(&first) {
                    self.files = files;
                    self.index = i;
                }
                self.sort_by_date();
            }
        }
        self.open(&first)
    }

    /// Read every file's date taken in the background and re-order the filmstrip by it (then by
    /// name). The folder shows in name order meanwhile; the current photo stays put.
    fn sort_by_date(&self) {
        if self.files.len() < 2 {
            return;
        }
        let mut files = self.files.clone();
        let slot = self.sorted.clone();
        let target = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let Ok(codec) = lumita_media::Codec::new() else {
                return;
            };
            lumita_core::folder::sort_by_date(&mut files, 0, |p| codec.date_taken_of(p));
            if let Ok(mut s) = slot.lock() {
                *s = Some(files);
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_SORTED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    /// Take the date order if it is still for the folder on screen.
    fn on_sorted(&mut self) -> Result<()> {
        let Some(sorted) = self.sorted.lock().ok().and_then(|mut s| s.take()) else {
            return Ok(());
        };
        let same_folder =
            sorted.len() == self.files.len() && sorted.iter().all(|p| self.files.contains(p));
        if !same_folder || sorted == self.files {
            return Ok(());
        }
        let current = self.files.get(self.index).cloned();
        self.files = sorted;
        if let Some(i) = current.and_then(|c| self.files.iter().position(|p| *p == c)) {
            self.index = i;
        }
        self.render_overlay()?;
        self.gfx()?.commit()?;
        self.request_neighbours_and_thumbs();
        Ok(())
    }

    fn pointer_moved(&mut self) -> Result<()> {
        self.last_move = std::time::Instant::now();
        self.immersive = false;
        self.update_controls()
    }

    fn idle_tick(&mut self) -> Result<()> {
        // A long video that reached its end stops: show Play again.
        let playing = self.player.as_ref().is_some_and(|p| p.is_playing());
        if playing != self.shown_playing {
            self.shown_playing = playing;
            self.render_overlay()?;
            self.gfx()?.commit()?;
        }
        if self
            .undo
            .as_ref()
            .is_some_and(|(_, t, _)| t.elapsed().as_secs_f32() >= TOAST_SECS)
        {
            self.undo = None;
            self.render_overlay()?;
            self.gfx()?.commit()?;
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed().as_secs_f32() >= NOTICE_SECS)
        {
            self.notice = None;
            self.render_overlay()?;
            self.gfx()?.commit()?;
        }
        self.update_controls()
    }

    /// Fade the controls in or out (auto-hide after 2 s, immersive mode; design §5.4).
    fn update_controls(&mut self) -> Result<()> {
        let over = {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(self.hwnd, &mut pt);
            }
            let s = self.gfx.as_ref().map(|g| g.scale()).unwrap_or(1.0);
            let (x, y) = (pt.x as f32 / s, pt.y as f32 / s);
            let (ww, _) = self
                .gfx
                .as_ref()
                .map(|g| g.size_dip())
                .unwrap_or((0.0, 0.0));
            let inside = |r: gfx::Rect| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
            self.hover.is_some()
                || inside(chrome::caption_patch(ww))
                || self.interactive_areas().into_iter().any(inside)
        };
        let idle = self.last_move.elapsed().as_secs_f32();
        let show = toolbar::controls_visible(idle, over, self.immersive)
            || self.undo.is_some()
            || self.info_open
            || self.library_mode
            || self.editor.is_some();
        if show != self.controls_shown {
            self.controls_shown = show;
            let (a, b) = if show { (0.0, 1.0) } else { (1.0, 0.0) };
            self.gfx()?.fade(Layer::Overlay, a, b, 0.25)?;
            self.gfx()?.commit()?;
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
        let profile = display::color_profile(m);
        self.codec.set_display_profile(profile.as_deref())?;
        if let Some(w) = &self.worker {
            w.set_display_profile(profile);
        }
        // Decoded pixels were converted for the old display.
        self.sharp_cache = Budget::new(filmstrip::BUDGET_BYTES);
        self.thumbs = Budget::new(THUMB_BUDGET);
        self.thumbs_requested.clear();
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
            self.request_full();
        }
        self.render_photo()?;
        self.gfx()?.commit()
    }

    /// Zooming in: decode the photo at full resolution once, if the screen-size decode is smaller.
    fn request_full(&mut self) {
        let (bw, bh) = self.screen_box();
        let Some(c) = &mut self.current else { return };
        let (w, h) = c.size;
        if c.full_requested || !c.size_known || is_video(&c.path) || (w <= bw && h <= bh) {
            return;
        }
        c.full_requested = true;
        if let Some(wk) = &self.worker {
            wk.request(Request {
                generation: wk.generation(),
                path: c.path.clone(),
                kind: Kind::Full,
            });
        }
    }

    /// Move a zoomed photo by `(dx, dy)` DIP (two-finger scrolling).
    fn pan_by(&mut self, dx: f32, dy: f32) -> Result<()> {
        self.pan.0 += dx;
        self.pan.1 += dy;
        self.render_photo()?;
        self.gfx()?.commit()
    }

    /// Horizontal two-finger scrolling at rest: a swipe to the next or previous photo, one photo
    /// per swipe (the touchpad keeps sending deltas as the swipe coasts out).
    fn swipe(&mut self, delta: f32) -> Result<()> {
        const THRESHOLD: f32 = 180.0;
        const PAUSE: std::time::Duration = std::time::Duration::from_millis(450);
        let (sum, last) = self.swipe;
        let now = std::time::Instant::now();
        let gap = now.duration_since(last);
        if sum.abs() >= THRESHOLD && gap < PAUSE {
            // Already stepped for this swipe: wait until it coasts out.
            self.swipe = (sum, now);
            return Ok(());
        }
        let sum = if gap >= PAUSE { delta } else { sum + delta };
        self.swipe = (sum, now);
        if sum.abs() >= THRESHOLD {
            // Fingers moving left scroll right (positive): the next photo.
            self.step(if sum > 0.0 { 1 } else { -1 })?;
        }
        Ok(())
    }

    /// The video's duration and the position its frame strip shows, while a video is current.
    fn strip_state(&self) -> Option<(f64, f64)> {
        let p = self.player.as_ref()?;
        let duration = p.info().duration;
        let position = match &self.scrub {
            Some(s) if s.moved => s.at,
            _ => p.position(),
        };
        (duration > 0.0).then_some((duration, position.clamp(0.0, duration)))
    }

    /// Whether `(x, y)` is on the filmstrip while a video's frame strip shows.
    fn on_video_strip(&self, y: f32) -> bool {
        self.strip_state().is_some()
            && self
                .gfx
                .as_ref()
                .map(|g| g.size_dip().1 - filmstrip::FROM_BOTTOM)
                .is_some_and(|top| y >= top - 6.0 && y < top + filmstrip::THUMB + 6.0)
    }

    fn scrub_start(&mut self, x: f32) {
        let Some(p) = &self.player else { return };
        let pos = p.position();
        self.scrub = Some(Scrubbing {
            start_x: x,
            start_pos: pos,
            was_playing: p.is_playing(),
            moved: false,
            at: pos,
        });
    }

    /// Dragging the strip: the video follows (nearest keyframe while moving).
    fn scrub_move(&mut self, x: f32) -> Result<()> {
        let (Some(s), Some(p)) = (&mut self.scrub, &self.player) else {
            return Ok(());
        };
        let dx = x - s.start_x;
        if !s.moved && dx.abs() < 4.0 {
            return Ok(());
        }
        if !s.moved {
            s.moved = true;
            p.pause();
        }
        match videostrip::scrub(s.start_pos, dx, p.info().duration) {
            videostrip::Scrub::Seek(t) => {
                if (t - s.at).abs() > 0.02 {
                    s.at = t;
                    p.seek(t, false);
                }
                self.render_overlay()?;
                self.gfx()?.commit()
            }
            to @ (videostrip::Scrub::Previous | videostrip::Scrub::Next) => {
                self.scrub = None;
                crate::win::release_capture();
                self.step(if to == videostrip::Scrub::Next { 1 } else { -1 })
            }
        }
    }

    /// The drag ends: the exact frame, and playback resumes if it was playing. A click without a
    /// drag goes to the frame or the neighbour under the pointer.
    fn scrub_end(&mut self, x: f32, y: f32) -> Result<()> {
        let Some(s) = self.scrub.take() else {
            return Ok(());
        };
        let Some(p) = &self.player else { return Ok(()) };
        if s.moved {
            p.seek(s.at, true);
            if s.was_playing {
                p.play();
            }
            self.render_overlay()?;
            return self.gfx()?.commit();
        }
        let (ww, wh) = self
            .gfx
            .as_ref()
            .map(|g| g.size_dip())
            .unwrap_or((0.0, 0.0));
        let Some((duration, position)) = self.strip_state() else {
            return Ok(());
        };
        let l = videostrip::layout(
            self.files.len(),
            self.index,
            duration,
            position,
            ww,
            wh - filmstrip::FROM_BOTTOM,
        );
        let inside = |r: &gfx::Rect| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if let Some((i, _)) = l.neighbours.iter().find(|(_, r)| inside(r)) {
            self.index = *i;
            let path = self.files[*i].clone();
            return self.open(&path);
        }
        if inside(&l.strip) {
            let t = position
                + f64::from(x - l.playhead) * duration / f64::from(l.strip.right - l.strip.left);
            if let Some(p) = &self.player {
                p.seek(t.clamp(0.0, duration), true);
            }
            self.render_overlay()?;
            self.gfx()?.commit()?;
        }
        Ok(())
    }

    /// Open the library on first use (from Start, or the Library button).
    fn open_library(&mut self) {
        if self.library.is_some() {
            return;
        }
        let Some(dir) = lumita_core::library::Library::default_dir() else {
            return;
        };
        let target = self.hwnd.0 as isize;
        let wake = move || crate::win::post(target, WM_APP_LIBRARY);
        match lumita_core::library::Library::open(&dir, wake) {
            Ok(l) => {
                if l.sources().is_empty() {
                    self.lib.picker = Some(crate::library_view::Picker::new(&[]));
                }
                self.library = Some(l);
            }
            Err(e) => timing::log(&format!("library: {e}")),
        }
    }

    /// Read the grid's contents again (collection, folders, progress).
    fn refresh_library(&mut self) {
        let Some(l) = &self.library else { return };
        self.lib.tiles = l.tiles(&self.lib.source_collection());
        self.lib.albums = l.albums();
        // An album that was deleted: back to all photos.
        if let lumita_core::library::Collection::Album(id) = self.lib.collection
            && !self.lib.albums.iter().any(|a| a.id == id)
        {
            self.lib.collection = lumita_core::library::Collection::All;
            self.lib.tiles = l.tiles(&self.lib.collection);
        }
        let ids: std::collections::HashSet<i64> = self.lib.tiles.iter().map(|t| t.id).collect();
        self.lib.selected.retain(|id| ids.contains(id));
        self.lib.cards = match self.lib.mode {
            crate::library_view::Mode::Grid => Vec::new(),
            crate::library_view::Mode::Years => {
                crate::library_view::cards(&self.lib.tiles, false, |_, y, _| y.to_string())
            }
            crate::library_view::Mode::Months => {
                crate::library_view::cards(&self.lib.tiles, true, |t, _, _| {
                    crate::library_view::month_label(t)
                })
            }
        };
        self.lib.folders = l.folders();
        self.lib.sources = l.sources();
        self.lib.progress = l.progress();
        self.lib_refreshed = std::time::Instant::now();
        if let Some(g) = &self.gfx {
            let (w, h) = g.size_dip();
            let area = crate::library_view::LibraryView::grid_area(w, h);
            self.lib.clamp(&area);
        }
    }

    /// Show the library; the photo on screen is scrolled into view (design §2).
    fn enter_library(&mut self) -> Result<()> {
        self.open_library();
        if self.library.is_none() {
            return Ok(());
        }
        if let Some(p) = &self.player {
            p.pause();
        }
        self.info_open = false;
        self.refresh_library();
        let current = self.current.as_ref().map(|c| c.path.clone());
        if let (Some(path), Some(g)) = (current, &self.gfx) {
            let (w, h) = g.size_dip();
            let area = crate::library_view::LibraryView::grid_area(w, h);
            let i = match self.from_tile {
                Some(i) if self.lib.tiles.get(i).is_some_and(|t| t.path == path) => Some(i),
                _ => self.lib.tiles.iter().position(|t| t.path == path),
            };
            if let Some(i) = i {
                self.lib.reveal(i, &area);
            }
        }
        self.library_mode = true;
        self.gfx()?.set_opacity(Layer::Sharp, 0.0)?;
        self.gfx()?.clear(Layer::Sharp)?;
        self.render_all()
    }

    /// Open tile `i` in the viewer: the collection becomes the filmstrip, and the photo zooms
    /// out of its tile.
    fn open_tile(&mut self, i: usize) -> Result<()> {
        let Some(tile) = self.lib.tiles.get(i).cloned() else {
            return Ok(());
        };
        let (w, h) = self.gfx()?.size_dip();
        let area = crate::library_view::LibraryView::grid_area(w, h);
        let from = self.lib.tile_rect(i, &area);
        self.files = self.lib.tiles.iter().map(|t| t.path.clone()).collect();
        self.index = i;
        self.from_tile = Some(i);
        self.library_mode = false;
        self.gfx()?.clear(Layer::Photo)?;
        // The grid's thumbnail stands in until the photo is decoded.
        if let Some(t) = crate::library_view::thumb_key(&tile)
            .and_then(|k| self.grid_thumbs.get(&k))
            .cloned()
        {
            self.thumbs.insert(tile.path.clone(), t, 256 * 256 * 4, &[]);
        }
        self.anim = Some((from, std::time::Instant::now()));
        crate::win::set_timer(self.hwnd, TIMER_ANIM, 8);
        self.open(&tile.path)
    }

    /// The library changed (scan or index progress): refresh, at most twice a second.
    fn on_library_changed(&mut self) -> Result<()> {
        if !self.library_mode {
            return Ok(());
        }
        if self.lib_refreshed.elapsed() < std::time::Duration::from_millis(500) {
            // Too soon: refresh when the half second is up (the last change is never lost).
            crate::win::set_timer(self.hwnd, TIMER_LIBRARY, 500);
            return Ok(());
        }
        self.refresh_library();
        self.render_library()?;
        self.gfx()?.commit()
    }

    fn library_click(&mut self, x: f32, y: f32) -> Result<()> {
        use crate::library_view::{Hit as L, PickerHit};
        let (w, h) = self.gfx()?.size_dip();
        let area = crate::library_view::LibraryView::grid_area(w, h);
        match self.lib.hit(x, y, w, h) {
            Some(L::Tile(i)) => {
                let ctrl = crate::win::key_down(VK_CONTROL);
                let shift = crate::win::key_down(VK_SHIFT);
                if ctrl || shift {
                    self.lib.select(i, shift);
                } else {
                    self.lib.clear_selection();
                    return self.open_tile(i);
                }
            }
            Some(L::Card(i)) => {
                use crate::library_view::Mode;
                let Some(card) = self.lib.cards.get(i).cloned() else {
                    return Ok(());
                };
                match self.lib.mode {
                    Mode::Years => {
                        // Into the months, at that year's first.
                        self.lib.mode = Mode::Months;
                        self.lib.at_end = false;
                        self.refresh_library();
                        if let Some(k) = self.lib.cards.iter().position(|c| c.year == card.year) {
                            self.lib.scroll_to_top(k, &area);
                        }
                    }
                    _ => {
                        // Into all photos, at that month's first.
                        self.lib.mode = Mode::Grid;
                        self.lib.collection = lumita_core::library::Collection::All;
                        self.lib.at_end = false;
                        self.refresh_library();
                        self.lib.scroll_to_top(card.first, &area);
                    }
                }
            }
            Some(L::Mode(m)) => {
                if m != self.lib.mode {
                    self.lib.mode = m;
                    self.lib.at_end = true;
                    self.lib.clear_selection();
                    self.refresh_library();
                }
            }
            Some(L::NewAlbum) => {
                let ids: Vec<i64> = self.lib.selection().iter().map(|t| t.id).collect();
                self.new_album(ids);
            }
            Some(L::Collection(c)) => {
                if c != self.lib.collection || self.lib.mode != crate::library_view::Mode::Grid {
                    self.lib.collection = c;
                    self.lib.mode = crate::library_view::Mode::Grid;
                    self.lib.at_end = true;
                    self.lib.clear_selection();
                    self.refresh_library();
                }
            }
            Some(L::Sources) => {
                let current = self.lib.sources.clone();
                self.lib.picker = Some(crate::library_view::Picker::new(&current));
            }
            Some(L::Picker(PickerHit::Toggle(k))) => {
                if let Some(p) = &mut self.lib.picker
                    && let Some(f) = p.folders.get_mut(k)
                {
                    f.1 = !f.1;
                }
            }
            Some(L::Picker(PickerHit::Add)) => {
                if let Some(folder) = pick_folder(self.hwnd)
                    && let Some(p) = &mut self.lib.picker
                {
                    p.folders.push((folder, true));
                }
            }
            Some(L::Picker(PickerHit::Start)) => {
                if let Some(p) = self.lib.picker.take()
                    && let Some(l) = &self.library
                {
                    let chosen = p.chosen();
                    if chosen.is_empty() {
                        self.lib.picker = Some(p);
                    } else {
                        l.set_sources(chosen);
                    }
                }
            }
            None => {}
        }
        self.render_library()?;
        self.gfx()?.commit()
    }

    fn library_wheel(&mut self, delta: f32, ctrl: bool, x: f32) -> Result<()> {
        let (w, h) = self.gfx()?.size_dip();
        let area = crate::library_view::LibraryView::grid_area(w, h);
        if ctrl {
            // Ctrl + wheel or a pinch: bigger or smaller tiles.
            self.lib.zoom(delta < 0.0, &area);
        } else if x < area.left {
            self.lib.panel_scroll = (self.lib.panel_scroll - delta).max(0.0);
        } else {
            self.lib.scroll_by(-delta * 1.2, &area);
        }
        self.render_library()?;
        self.gfx()?.commit()
    }

    fn library_key(&mut self, key: VIRTUAL_KEY) -> Result<()> {
        let (w, h) = self.gfx()?.size_dip();
        let area = crate::library_view::LibraryView::grid_area(w, h);
        let page = area.bottom - area.top - 80.0;
        match key {
            VK_ESCAPE if !self.lib.selected.is_empty() => self.lib.clear_selection(),
            VK_A if crate::win::key_down(VK_CONTROL)
                && self.lib.mode == crate::library_view::Mode::Grid =>
            {
                self.lib.selected = self.lib.tiles.iter().map(|t| t.id).collect();
            }
            VK_C if crate::win::key_down(VK_CONTROL) && !self.lib.selected.is_empty() => {
                let targets = self.library_targets(None);
                return self.run_command(CMD_COPY, targets, None);
            }
            VK_DELETE if !self.lib.selected.is_empty() => {
                let targets = self.library_targets(None);
                return self.run_command(CMD_DELETE, targets, None);
            }
            VK_ESCAPE if self.current.is_some() => {
                // Back to the photo that was on screen.
                self.library_mode = false;
                self.gfx()?.clear(Layer::Photo)?;
                return self.render_all();
            }
            VK_PRIOR => self.lib.scroll_by(-page, &area),
            VK_NEXT => self.lib.scroll_by(page, &area),
            VK_HOME => self.lib.scroll_by(-1e9, &area),
            VK_END => self.lib.scroll_by(1e9, &area),
            _ => return Ok(()),
        }
        self.render_library()?;
        self.gfx()?.commit()
    }

    /// Draw library mode: the grid on the photo layer; the panel, month pill, caption buttons
    /// and first-launch card on the overlay. Thumbnails in and near view are requested.
    fn render_library(&mut self) -> Result<()> {
        let (w, h) = self.gfx()?.size_dip();
        let area = crate::library_view::LibraryView::grid_area(w, h);
        self.lib.clamp(&area);
        let cards = self.lib.mode != crate::library_view::Mode::Grid;
        // The tile behind each visible cell: itself, or a card's hero.
        let tile_of = |lib: &crate::library_view::LibraryView, i: usize| -> Option<usize> {
            if cards {
                lib.cards.get(i).map(|c| c.hero)
            } else {
                Some(i)
            }
        };
        // Thumbnails to load: on screen and two rows around.
        if let (Some(wk), Some(l)) = (&self.worker, &self.library) {
            let generation = wk.generation();
            for (i, _) in self.lib.visible(&area, 2) {
                let Some(t) = tile_of(&self.lib, i).and_then(|k| self.lib.tiles.get(k)) else {
                    continue;
                };
                let Some(key) = crate::library_view::thumb_key(t) else {
                    continue;
                };
                if self.grid_thumbs.contains(&key)
                    || self.grid_requested.get(&key) == Some(&generation)
                {
                    continue;
                }
                if let Some((pack, offset, len)) = t.thumb {
                    self.grid_requested.insert(key, generation);
                    wk.request(Request {
                        generation,
                        path: l.pack_path(pack),
                        kind: Kind::Packed {
                            id: t.id,
                            offset,
                            len,
                        },
                    });
                }
            }
        }
        // (where, thumbnail, placeholder, video length, selected, card label and count)
        type Cell = (
            gfx::Rect,
            Option<GpuPhoto>,
            gfx::Color,
            Option<String>,
            bool,
            Option<(String, String)>,
        );
        let tiles: Vec<Cell> = self
            .lib
            .visible(&area, 0)
            .into_iter()
            .filter_map(|(i, r)| {
                let t = &self.lib.tiles[tile_of(&self.lib, i)?];
                let video = (!cards && crate::library_view::is_video(t))
                    .then(|| crate::library_view::short_duration(t.duration.unwrap_or(0.0)));
                let label = if cards {
                    self.lib.cards.get(i).map(|c| {
                        let n = if c.count == 1 {
                            "1 item".to_string()
                        } else {
                            format!("{} items", c.count)
                        };
                        (c.label.clone(), n)
                    })
                } else {
                    None
                };
                Some((
                    r,
                    crate::library_view::thumb_key(t)
                        .and_then(|k| self.grid_thumbs.get(&k))
                        .cloned(),
                    crate::library_view::placeholder(t),
                    video,
                    self.lib.selected.contains(&t.id),
                    label,
                ))
            })
            .collect();
        let pill = if !self.lib.selected.is_empty() {
            let n = self.lib.selected.len();
            Some(if n == 1 {
                "1 selected  ·  right-click for actions".to_string()
            } else {
                format!("{n} selected  ·  right-click for actions")
            })
        } else {
            self.lib
                .last_scroll
                .filter(|s| s.elapsed().as_secs_f32() < 1.2 && !cards)
                .and_then(|_| {
                    self.lib
                        .visible(&area, 0)
                        .first()
                        .map(|(i, _)| crate::library_view::month_label(self.lib.tiles[*i].taken))
                })
        };
        let notice = self.notice.as_ref().map(|(t, _)| t.clone());
        let years = self.lib.mode == crate::library_view::Mode::Years;
        let rows = self.lib.panel_layout(h);
        let progress = self.lib.progress;
        let picker = self.lib.picker.as_ref().map(|p| {
            (
                crate::library_view::picker_layout(p, w, h),
                p.folders.clone(),
            )
        });
        let empty = self.lib.tiles.is_empty() && picker.is_none();
        let hover = self.hover;
        let frost = self.settings.backdrop == Backdrop::Frost;
        let g = self.gfx()?;
        // The grid.
        g.begin(Layer::Photo)?;
        g.push_clip_round(area, 0.0)?;
        for (r, thumb, placeholder, video, selected, label) in &tiles {
            let radius = if cards { 10.0 } else { 0.0 };
            match thumb {
                Some(t) => g.draw_photo(
                    t,
                    *r,
                    radius,
                    false,
                    true,
                    lumita_render::sizing::Filter::HighQuality,
                )?,
                None => g.fill_round(*r, radius, *placeholder)?,
            }
            if let Some((name, count)) = label {
                // The year or month over a darkened band at the bottom of the card.
                let big = years;
                let band = gfx::rect(
                    r.left,
                    r.bottom - if big { 64.0 } else { 48.0 },
                    r.right,
                    r.bottom,
                );
                g.push_clip_round(*r, radius)?;
                g.fill_round(band, 0.0, color(0x000000, 0.42))?;
                g.pop_clip();
                let size = if big { 22.0 } else { 15.0 };
                let tr = gfx::rect(
                    band.left + 14.0,
                    band.top + 6.0,
                    band.right - 10.0,
                    band.top + 8.0 + size * 1.4,
                );
                g.text_left(name, tr, size, color(0xffffff, 0.97), true)?;
                let cr = gfx::rect(tr.left, tr.bottom - 2.0, tr.right, band.bottom - 4.0);
                g.text_left(count, cr, 11.0, color(0xffffff, 0.75), false)?;
            }
            if *selected {
                let inset = gfx::rect(r.left + 2.0, r.top + 2.0, r.right - 2.0, r.bottom - 2.0);
                g.stroke_round(inset, 0.0, color(0x60cdff, 1.0), 4.0)?;
                let dot = gfx::rect(r.right - 26.0, r.top + 6.0, r.right - 6.0, r.top + 26.0);
                g.fill_round(dot, 10.0, color(0x60cdff, 1.0))?;
                g.icon('\u{E73E}', dot, 11.0, color(0x000000, 0.9), false)?;
            }
            if let Some(d) = video {
                let tr = gfx::rect(
                    r.right - 52.0,
                    r.bottom - 22.0,
                    r.right - 4.0,
                    r.bottom - 4.0,
                );
                g.text(d, tr, 11.0, color(0xffffff, 0.95))?;
            }
        }
        g.pop_clip();
        g.end(Layer::Photo)?;
        // Panel, pill, caption buttons, picker.
        g.begin(Layer::Overlay)?;
        let patch = if frost {
            color(0x2b2b2b, 0.35)
        } else {
            color(0x202020, 0.78)
        };
        draw_caption(g, w, hover, patch)?;
        let panel = crate::library_view::LibraryView::panel_rect(h);
        g.fill_round(panel, 12.0, color(0x202020, 0.80))?;
        g.stroke_round(
            gfx::rect(
                panel.left + 0.5,
                panel.top + 0.5,
                panel.right - 0.5,
                panel.bottom - 0.5,
            ),
            12.0,
            color(0xffffff, 0.10),
            1.0,
        )?;
        let white = color(0xffffff, 0.92);
        let muted = color(0xffffff, 0.55);
        for (r, row, selected) in rows.iter() {
            if row.hit.is_none() {
                // A section heading.
                let hr = gfx::rect(r.left + 12.0, r.top + 8.0, r.right, r.bottom);
                g.text_left(&row.label, hr, 11.0, muted, false)?;
                continue;
            }
            if *selected {
                g.fill_round(*r, 6.0, color(0xffffff, 0.10))?;
            }
            let lr = gfx::rect(r.left + 12.0 + row.indent, r.top, r.right - 44.0, r.bottom);
            let fg = if row.hit == Some(crate::library_view::Hit::NewAlbum) {
                color(0x60cdff, 0.95)
            } else {
                white
            };
            g.text_left(&row.label, lr, 13.0, fg, *selected)?;
            if let Some(n) = row.count {
                let nr = gfx::rect(r.right - 48.0, r.top, r.right - 10.0, r.bottom);
                g.text(&n.to_string(), nr, 11.0, muted)?;
            }
        }
        let status = if progress.total > progress.indexed {
            format!("Indexing {} of {}", progress.indexed, progress.total)
        } else if progress.total > 0 {
            format!("{} items", progress.total)
        } else {
            String::new()
        };
        let sr = crate::library_view::LibraryView::sources_rect(h);
        g.text_left(
            &status,
            gfx::rect(sr.left, sr.top - 24.0, sr.right, sr.top - 2.0),
            11.0,
            muted,
            false,
        )?;
        g.text_left("Photo folders…", sr, 12.0, color(0x60cdff, 0.95), false)?;
        if let Some(label) = notice.as_ref().or(pill.as_ref()) {
            let tw = g.text_width(label, 13.0)? + 32.0;
            let cx = (area.left + area.right) / 2.0;
            let r = gfx::rect(cx - tw / 2.0, 8.0, cx + tw / 2.0, 8.0 + layout::BUTTON_H);
            let fill = if notice.is_some() {
                color(0x202020, 0.9)
            } else {
                patch
            };
            g.fill_round(r, layout::BUTTON_H / 2.0, fill)?;
            g.text(label, r, 13.0, white)?;
        }
        if empty {
            let msg = if progress.scanning || progress.total > progress.indexed {
                "Finding your photos…"
            } else {
                "No photos here yet"
            };
            g.text(msg, area, 15.0, muted)?;
        }
        if let Some((l, folders)) = &picker {
            g.fill_round(l.card, 14.0, color(0x262626, 0.97))?;
            let t = gfx::rect(
                l.card.left + 24.0,
                l.card.top + 22.0,
                l.card.right - 24.0,
                l.card.top + 50.0,
            );
            g.text_left("Where are your photos?", t, 18.0, white, true)?;
            let s = gfx::rect(t.left, t.bottom + 2.0, t.right, t.bottom + 24.0);
            g.text_left(
                "Lumita shows the photos in these folders. Nothing is moved or uploaded.",
                s,
                12.0,
                muted,
                false,
            )?;
            for ((path, on), r) in folders.iter().zip(&l.rows) {
                let bx = gfx::rect(r.left, r.top + 7.0, r.left + 18.0, r.top + 25.0);
                if *on {
                    g.fill_round(bx, 4.0, color(0x60cdff, 1.0))?;
                    g.icon('\u{E73E}', bx, 11.0, color(0x000000, 0.9), false)?;
                } else {
                    g.stroke_round(bx, 4.0, color(0xffffff, 0.6), 1.0)?;
                }
                let tr = gfx::rect(r.left + 30.0, r.top, r.right, r.bottom);
                g.text_left(&path.display().to_string(), tr, 13.0, white, false)?;
            }
            g.text_left("Add a folder…", l.add, 13.0, color(0x60cdff, 0.95), false)?;
            g.fill_round(l.start, 6.0, color(0x60cdff, 1.0))?;
            g.text("Start", l.start, 13.0, color(0x000000, 0.9))?;
        }
        g.end(Layer::Overlay)?;
        g.set_opacity(Layer::Overlay, 1.0)
    }

    /// The photo on screen's favorite state: (asset, favorite).
    fn current_favorite(&mut self) -> (Option<i64>, bool) {
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return (None, false);
        };
        if let Some((p, id, fav)) = &self.favorite
            && *p == path
        {
            return (*id, *fav);
        }
        let id = self.library.as_ref().and_then(|l| l.find(&path));
        let fav = id.is_some_and(|i| self.library.as_ref().is_some_and(|l| l.is_favorite(i)));
        self.favorite = Some((path, id, fav));
        (id, fav)
    }

    fn toggle_favorite(&mut self) -> Result<()> {
        self.open_library();
        self.favorite = None;
        let (id, fav) = self.current_favorite();
        let Some(id) = id else {
            // Not in the library's folders: say so instead of doing nothing.
            self.notice = Some((
                "Add this folder in the library to keep favorites".to_string(),
                std::time::Instant::now(),
            ));
            self.render_overlay()?;
            return self.gfx()?.commit();
        };
        if let Some(l) = &self.library {
            l.set_favorite(id, !fav);
        }
        if let Some(f) = &mut self.favorite {
            f.2 = !fav;
        }
        self.render_overlay()?;
        self.gfx()?.commit()
    }

    fn filmstrip_band(&self) -> Option<gfx::Rect> {
        let (ww, wh) = self.gfx.as_ref()?.size_dip();
        let top = wh - filmstrip::FROM_BOTTOM;
        (self.files.len() > 1 || self.player.is_some())
            .then(|| gfx::rect(0.0, top, ww, top + filmstrip::THUMB))
    }

    fn interactive_areas(&self) -> Vec<gfx::Rect> {
        if self.library_mode || self.editor.is_some() {
            // Everything below the caption row takes the mouse (the top drags the window).
            let (ww, wh) = self
                .gfx
                .as_ref()
                .map(|g| g.size_dip())
                .unwrap_or((0.0, 0.0));
            return vec![
                gfx::rect(0.0, 44.0, ww, wh),
                crate::library_view::LibraryView::panel_rect(wh),
            ];
        }
        let mut lb = vec![library_button()];
        lb.extend(self.interactive_areas_viewer());
        lb
    }

    fn interactive_areas_viewer(&self) -> Vec<gfx::Rect> {
        // The filmstrip takes clicks. A zoomed photo is dragged to pan; at rest, the photo drags
        // the window like the backdrop.
        let mut out: Vec<gfx::Rect> = self.filmstrip_band().into_iter().collect();
        if let Some(g) = &self.gfx {
            let (ww, wh) = g.size_dip();
            out.push(toolbar::bar(ww, wh, self.showing_video()));
            out.extend(toolbar::nav_buttons(ww, wh).map(|(_, r)| r));
            if self.undo.is_some() {
                out.push(toast_rect(ww));
            }
        }
        if let Some(l) = self.panel_layout() {
            out.push(l.panel);
        }
        // A zoomed photo is dragged to pan; a video is clicked to play or pause.
        if (self.zoom.is_some() || self.player.is_some())
            && let Some(r) = self.photo_rect()
        {
            out.push(r);
        }
        out
    }

    /// Whether `(x, y)` is on a button (Library, toolbar, previous/next), the info panel, the
    /// filmstrip or the toast: clicks there are clicks, not drags of a zoomed photo.
    fn over_control(&self, x: f32, y: f32) -> bool {
        let Some((ww, wh)) = self.gfx.as_ref().map(|g| g.size_dip()) else {
            return false;
        };
        let inside = |r: gfx::Rect| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        inside(library_button())
            || self
                .panel_layout()
                .is_some_and(|l| crate::info::inside(&l.panel, x, y))
            || toolbar::hit(ww, wh, self.showing_video(), x, y).is_some()
            || toolbar::nav_hit(ww, wh, x, y).is_some()
            || self.filmstrip_band().is_some_and(inside)
            || (self.undo.is_some() && inside(toast_rect(ww)))
    }

    fn click(&mut self, x: f32, y: f32) -> Result<()> {
        if self.library_mode {
            return self.library_click(x, y);
        }
        if crate::info::inside(&library_button(), x, y) {
            return self.enter_library();
        }
        let (ww, wh) = self
            .gfx
            .as_ref()
            .map(|g| g.size_dip())
            .unwrap_or((0.0, 0.0));
        if let Some(l) = self.panel_layout() {
            if crate::info::inside(&l.close, x, y) {
                return self.toggle_info();
            }
            if crate::info::inside(&l.show_in_folder, x, y)
                && let Some(c) = &self.current
            {
                crate::info::show_in_folder(&c.path);
                return Ok(());
            }
            if crate::info::inside(&l.panel, x, y) {
                return Ok(());
            }
        }
        if let Some(a) = toolbar::hit(ww, wh, self.showing_video(), x, y) {
            return self.act(a);
        }
        if let Some(nav) = toolbar::nav_hit(ww, wh, x, y) {
            return self.step(if nav == Nav::Next { 1 } else { -1 });
        }
        let t = toast_rect(ww);
        if self.undo.is_some() && x >= t.left && x < t.right && y >= t.top && y < t.bottom {
            return self.undo_delete();
        }
        let top = wh - filmstrip::FROM_BOTTOM;
        if self.strip_state().is_none()
            && let Some(i) = filmstrip::hit(self.files.len(), self.index as f32, ww, top, x, y)
            && i != self.index
        {
            self.index = i;
            let p = self.files[i].clone();
            self.open(&p)?;
            return Ok(());
        }
        // A click on a video plays or pauses it.
        if self.player.is_some()
            && let Some(r) = self.photo_rect()
            && x >= r.left
            && x < r.right
            && y >= r.top
            && y < r.bottom
        {
            return self.toggle_play();
        }
        Ok(())
    }

    /// Say something briefly (a pill at the top of the viewer, library or editor).
    fn say(&mut self, text: impl Into<String>) -> Result<()> {
        self.notice = Some((text.into(), std::time::Instant::now()));
        self.render_overlay()?;
        self.gfx()?.commit()
    }

    /// Open the editor on the photo on screen (design §5.6).
    fn enter_editor(&mut self) -> Result<()> {
        if self.editor.is_some() {
            return Ok(());
        }
        let Some(c) = &self.current else {
            return Ok(());
        };
        if is_video(&c.path) {
            return Ok(());
        }
        if c.photo.is_none() {
            return self.say("Wait until the photo has downloaded, then edit it");
        }
        let path = c.path.clone();
        let (ww, wh) = self.gfx()?.size_dip();
        let s = self.gfx()?.scale();
        let Some(photo) = self.current.as_ref().and_then(|c| c.photo.as_ref()) else {
            return Ok(());
        };
        // The preview box: the editor's photo area, in pixels.
        let (bw, bh) = (
            ((ww - 360.0).max(200.0) * s) as u32,
            ((wh - 80.0).max(200.0) * s) as u32,
        );
        let o = photo.orientation;
        let screen = self.codec.decode_screen(photo, bw, bh)?;
        let small = self.codec.decode_scaled(photo, 200, 200)?;
        let src = crate::editor::upright(&screen, o);
        let small = crate::editor::upright(&small, o);
        let can_revert = self.originals.as_ref().is_some_and(|x| x.has(&path));
        let g = self
            .gfx
            .as_ref()
            .ok_or(windows::core::Error::from(E_FAIL))?;
        let ed = crate::editor::Editor::new(path, src, &small, can_revert, g);
        if let Some(p) = &self.player {
            p.pause();
        }
        self.info_open = false;
        self.slideshow = false;
        self.editor = Some(ed);
        self.editor_hover = None;
        self.gfx()?.set_opacity(Layer::Sharp, 0.0)?;
        self.gfx()?.clear(Layer::Sharp)?;
        self.gfx()?.set_opacity(Layer::Overlay, 1.0)?;
        self.controls_shown = true;
        self.render_all()
    }

    /// Draw the editor: the preview on the photo layer, the panel and crop box on the overlay.
    fn render_editor(&mut self) -> Result<()> {
        let frost = self.settings.backdrop == Backdrop::Frost;
        let hover = self.hover;
        let ehover = self.editor_hover;
        let notice = self.notice.as_ref().map(|(t, _)| t.clone());
        let Some(mut ed) = self.editor.take() else {
            return Ok(());
        };
        let result = (|| -> Result<()> {
            let g = self
                .gfx
                .as_mut()
                .ok_or(windows::core::Error::from(E_FAIL))?;
            let (ww, wh) = g.size_dip();
            let l = ed.layout(ww, wh);
            let s = g.scale();
            let a = l.area;
            let max = (
                ((a.right - a.left) * s) as u32,
                ((a.bottom - a.top) * s) as u32,
            );
            ed.refresh(g, max)?;
            g.begin(Layer::Photo)?;
            if let (Some(p), Some(r)) = (&ed.gpu, ed.photo_rect(&l)) {
                g.shadow(r, layout::RADIUS_SMALL)?;
                g.draw_photo(
                    p,
                    r,
                    layout::RADIUS_SMALL,
                    false,
                    false,
                    lumita_render::sizing::Filter::HighQuality,
                )?;
            }
            g.end(Layer::Photo)?;
            g.begin(Layer::Overlay)?;
            let patch = if frost {
                color(0x2b2b2b, 0.35)
            } else {
                color(0x202020, 0.78)
            };
            draw_caption(g, ww, hover, patch)?;
            ed.draw_overlay(g, &l, ehover)?;
            if let Some(text) = &notice {
                let w = g.text_width(text, 13.0)? + 32.0;
                let cx = (a.left + a.right) / 2.0;
                let r = rect(cx - w / 2.0, 12.0, cx + w / 2.0, 12.0 + layout::BUTTON_H);
                g.fill_round(r, layout::BUTTON_H / 2.0, color(0x202020, 0.9))?;
                g.text(text, r, 13.0, color(0xffffff, 0.95))?;
            }
            g.end(Layer::Overlay)
        })();
        self.editor = Some(ed);
        result
    }

    /// Redraw the editor and show it.
    fn editor_changed(&mut self) -> Result<()> {
        self.render_editor()?;
        self.gfx()?.commit()
    }

    fn editor_layout(&self) -> Option<crate::editor::Layout> {
        let (ww, wh) = self.gfx.as_ref()?.size_dip();
        Some(self.editor.as_ref()?.layout(ww, wh))
    }

    /// The button goes down in the editor: start dragging a slider or the crop box.
    fn editor_down(&mut self, x: f32, y: f32) -> Result<bool> {
        use crate::editor::{Control, Drag, Editor};
        let Some(l) = self.editor_layout() else {
            return Ok(false);
        };
        let Some(ed) = self.editor.as_mut() else {
            return Ok(false);
        };
        if ed.saving {
            return Ok(true);
        }
        if let Some(Control::Slider(sl)) = ed.hit(&l, x, y)
            && let Some((_, _, row, track)) = l.sliders.iter().find(|(k, ..)| *k == sl)
        {
            // The name resets the slider; the track sets it.
            if y < row.top + 18.0 {
                ed.reset_slider(sl);
            } else {
                ed.set_slider(sl, Editor::slider_value(sl, track, x));
                ed.drag = Some(Drag::Slider(sl));
            }
            self.editor_changed()?;
            return Ok(true);
        }
        if let Some(h) = ed.crop_handle(&l, x, y) {
            ed.drag = Some(Drag::Crop(h, ed.edit.crop, (x, y)));
            return Ok(true);
        }
        Ok(false)
    }

    fn editor_move(&mut self, x: f32, y: f32) -> Result<()> {
        use crate::editor::{Drag, Editor};
        let Some(l) = self.editor_layout() else {
            return Ok(());
        };
        let Some(ed) = self.editor.as_mut() else {
            return Ok(());
        };
        match ed.drag {
            Some(Drag::Slider(sl)) => {
                if let Some((_, _, _, track)) = l.sliders.iter().find(|(k, ..)| *k == sl) {
                    ed.set_slider(sl, Editor::slider_value(sl, track, x));
                    return self.editor_changed();
                }
            }
            Some(Drag::Crop(h, start, from)) => {
                ed.drag_crop(&l, h, start, from, (x, y));
                return self.editor_changed();
            }
            None => {
                let hover = ed.hit(&l, x, y);
                if hover != self.editor_hover {
                    self.editor_hover = hover;
                    return self.editor_changed();
                }
            }
        }
        Ok(())
    }

    /// The button comes up: the end of a drag, or a click on the panel.
    fn editor_up(&mut self, x: f32, y: f32) -> Result<()> {
        use crate::editor::Control;
        let Some(l) = self.editor_layout() else {
            return Ok(());
        };
        let Some(ed) = self.editor.as_mut() else {
            return Ok(());
        };
        if ed.drag.take().is_some() {
            return self.editor_changed();
        }
        if ed.saving {
            return Ok(());
        }
        match ed.hit(&l, x, y) {
            Some(Control::Tab(t)) => ed.set_tab(t),
            Some(Control::RotateLeft) => ed.rotate_left(),
            Some(Control::Mirror) => ed.mirror(),
            Some(Control::Aspect(a)) => ed.set_aspect(a),
            Some(Control::Portrait(p)) => {
                use crate::editor::Aspect;
                if !matches!(ed.aspect, Aspect::Free | Aspect::Square) {
                    ed.set_portrait(p);
                }
            }
            Some(Control::ResetCrop) => ed.reset_crop(),
            Some(Control::ResetAll) => ed.reset_all(),
            Some(Control::Look(look)) => ed.set_look(look),
            Some(Control::Save) => {
                let copy = !ed.in_place;
                return self.editor_save(copy);
            }
            Some(Control::SaveCopy) => return self.editor_save(true),
            Some(Control::Cancel) => return self.close_editor(false).map(|_| ()),
            Some(Control::Revert) => return self.revert_current(),
            Some(Control::Slider(_)) | None => return Ok(()),
        }
        self.editor_changed()
    }

    /// Leave the editor; with unsaved changes, ask first (unless `force`).
    fn close_editor(&mut self, force: bool) -> Result<bool> {
        let Some(ed) = &self.editor else {
            return Ok(true);
        };
        if ed.saving {
            return Ok(false);
        }
        if !force && !ed.edit.is_identity() && !self.confirm("Discard your edits?") {
            return Ok(false);
        }
        self.editor = None;
        self.editor_hover = None;
        if self.current.as_ref().is_some_and(|c| c.sharp.is_some()) {
            self.gfx()?.set_opacity(Layer::Sharp, 1.0)?;
        }
        self.gfx()?.clear(Layer::Photo)?;
        self.render_all()?;
        Ok(true)
    }

    /// Save the edit in the background: in place (the original kept for 30 days), or as a copy
    /// next to it.
    fn editor_save(&mut self, copy: bool) -> Result<()> {
        use lumita_media::export::{self, Format};
        let Some(ed) = self.editor.as_mut() else {
            return Ok(());
        };
        if ed.saving || ed.edit.is_identity() {
            return Ok(());
        }
        let format = if copy {
            Format::for_copy(&ed.path)
        } else {
            match Format::in_place(&ed.path) {
                Some(f) => f,
                None => return Ok(()),
            }
        };
        ed.saving = true;
        let (path, edit) = (ed.path.clone(), ed.edit);
        let slot = self.saved.clone();
        let target = self.hwnd.0 as isize;
        // Only turned: saved without re-encoding where the format allows (like the toolbar).
        let only_turned = edit
            == lumita_media::edit::Edit {
                turns: edit.turns,
                ..lumita_media::edit::Edit::default()
            };
        std::thread::spawn(move || {
            let result = (|| -> SaveResult {
                let originals = || {
                    lumita_core::originals::Originals::default_dir()
                        .and_then(|d| lumita_core::originals::Originals::new(d).ok())
                        .ok_or("no place to keep the original")
                };
                if only_turned
                    && !copy
                    && lumita_core::originals::rotate(&originals()?, &path, i32::from(edit.turns))
                        .is_ok()
                {
                    return Ok((path, false));
                }
                let codec = lumita_media::Codec::new().map_err(|e| e.to_string())?;
                let src = export::load(&codec, &path)?;
                let bytes = export::encode(&codec, &src, &edit, format)?;
                if copy {
                    let dest = export::copy_name(&path, format, "edited");
                    export::write_new(&dest, &bytes).map_err(|e| e.to_string())?;
                    Ok((dest, true))
                } else {
                    lumita_core::originals::save_in_place(&originals()?, &path, &bytes)
                        .map_err(|e| e.to_string())?;
                    Ok((path, false))
                }
            })();
            if let Ok(mut s) = slot.lock() {
                *s = Some(result);
            }
            crate::win::post(target, WM_APP_SAVED);
        });
        self.editor_changed()
    }

    /// Forget everything cached for a file that changed on disk.
    fn forget_cached(&mut self, path: &Path) {
        self.sharp_cache.remove(&path.to_path_buf());
        self.thumbs.remove(&path.to_path_buf());
        self.thumbs_requested.remove(path);
        self.favorite = None;
    }

    fn on_saved(&mut self) -> Result<()> {
        let Some(result) = self.saved.lock().ok().and_then(|mut s| s.take()) else {
            return Ok(());
        };
        match result {
            Ok((dest, copy)) => {
                let original = self.editor.as_ref().map(|e| e.path.clone());
                self.editor = None;
                self.editor_hover = None;
                self.forget_cached(&dest);
                if copy {
                    // The copy goes next to the photo in the filmstrip, and is shown.
                    let at = original
                        .and_then(|o| self.files.iter().position(|f| *f == o))
                        .map_or(self.files.len(), |i| i + 1);
                    self.files.insert(at.min(self.files.len()), dest.clone());
                    self.index = at.min(self.files.len() - 1);
                }
                self.gfx()?.clear(Layer::Photo)?;
                self.open(&dest)?;
                if let Some(l) = &self.library {
                    l.rescan();
                }
                let name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.say(if copy {
                    format!("Saved as {name}")
                } else {
                    "Saved  ·  the original is kept for 30 days".to_string()
                })
            }
            Err(e) => {
                timing::log(&format!("save: {e}"));
                if let Some(ed) = self.editor.as_mut() {
                    ed.saving = false;
                }
                self.say(format!("Couldn't save: {e}"))
            }
        }
    }

    /// Put the original back (the editor's "Revert to original", or the More menu).
    fn revert_current(&mut self) -> Result<()> {
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return Ok(());
        };
        let Some(o) = &self.originals else {
            return Ok(());
        };
        if !self.confirm("Put back the original photo? Your edits to it will be lost.") {
            return Ok(());
        }
        if let Err(e) = o.revert(&path) {
            return self.say(format!("Couldn't revert: {e}"));
        }
        self.editor = None;
        self.editor_hover = None;
        self.forget_cached(&path);
        self.gfx()?.clear(Layer::Photo)?;
        self.open(&path)?;
        if let Some(l) = &self.library {
            l.rescan();
        }
        self.say("Reverted to the original")
    }

    /// The "Add to album" submenu: every album, then New album.
    fn album_menu(&mut self) -> crate::actions::Item {
        use crate::actions::Item;
        self.open_library();
        let albums = self
            .library
            .as_ref()
            .map(|l| l.albums())
            .unwrap_or_default();
        let mut items: Vec<Item> = albums
            .iter()
            .take(200)
            .enumerate()
            .map(|(k, a)| Item::Command(CMD_ALBUM_BASE + k as u32, a.name.clone(), true, false))
            .collect();
        if !items.is_empty() {
            items.push(Item::Separator);
        }
        items.push(Item::Command(
            CMD_NEW_ALBUM,
            "New album…".into(),
            true,
            false,
        ));
        Item::Sub("Add to album".into(), items)
    }

    /// The photo on screen as a command target: (asset, path).
    fn viewer_targets(&mut self) -> Vec<(Option<i64>, PathBuf)> {
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return Vec::new();
        };
        self.open_library();
        let id = self.library.as_ref().and_then(|l| l.find(&path));
        vec![(id, path)]
    }

    /// The selected tiles, or the tile right-clicked when it is not part of the selection.
    fn library_targets(&self, clicked: Option<usize>) -> Vec<(Option<i64>, PathBuf)> {
        if let Some(i) = clicked
            && let Some(t) = self.lib.tiles.get(i)
            && !self.lib.selected.contains(&t.id)
        {
            return vec![(Some(t.id), t.path.clone())];
        }
        self.lib
            .selection()
            .into_iter()
            .map(|t| (Some(t.id), t.path.clone()))
            .collect()
    }

    /// The viewer's More menu (toolbar or right-click), at `at` (DIP).
    fn more_menu(&mut self, at: (f32, f32)) -> Result<()> {
        use crate::actions::Item;
        let Some(path) = self.current.as_ref().map(|c| c.path.clone()) else {
            return Ok(());
        };
        let video = is_video(&path);
        let kept = self.originals.as_ref().is_some_and(|o| o.has(&path));
        let albums = self.album_menu();
        let mut items = Vec::new();
        if !video {
            items.push(Item::Command(CMD_EDIT, "Edit\tE".into(), true, false));
        }
        items.extend([
            Item::Command(CMD_COPY, "Copy\tCtrl+C".into(), true, false),
            Item::Command(CMD_DUPLICATE, "Duplicate".into(), true, false),
            Item::Command(CMD_COPY_TO, "Copy to folder…".into(), true, false),
            Item::Command(CMD_SHARE, "Share…".into(), true, false),
            Item::Separator,
            albums,
            Item::Separator,
            Item::Command(
                CMD_SLIDESHOW,
                "Slideshow".into(),
                self.files.len() > 1,
                false,
            ),
        ]);
        if !video {
            items.extend([
                Item::Command(
                    CMD_WALLPAPER,
                    "Set as desktop background".into(),
                    true,
                    false,
                ),
                Item::Command(CMD_LOCK_SCREEN, "Set as lock screen".into(), true, false),
                Item::Command(CMD_PRINT, "Print…\tCtrl+P".into(), true, false),
            ]);
        }
        items.extend([
            Item::Separator,
            Item::Command(CMD_SHOW_IN_FOLDER, "Show in folder".into(), true, false),
        ]);
        if kept {
            items.push(Item::Command(
                CMD_REVERT,
                "Revert to original".into(),
                true,
                false,
            ));
        }
        let Some(cmd) = crate::actions::popup(self.hwnd, &items, at.0, at.1) else {
            return Ok(());
        };
        let targets = self.viewer_targets();
        self.run_command(cmd, targets, None)
    }

    /// Right-click in the library: on a tile (with the selection), or on an album in the panel.
    fn library_menu(&mut self, x: f32, y: f32) -> Result<()> {
        use crate::actions::Item;
        use crate::library_view::Hit as L;
        use lumita_core::library::Collection;
        let (w, h) = self.gfx()?.size_dip();
        match self.lib.hit(x, y, w, h) {
            Some(L::Collection(Collection::Album(id))) => {
                let items = [
                    Item::Command(CMD_RENAME_ALBUM, "Rename album…".into(), true, false),
                    Item::Command(CMD_DELETE_ALBUM, "Delete album".into(), true, false),
                ];
                let Some(cmd) = crate::actions::popup(self.hwnd, &items, x, y) else {
                    return Ok(());
                };
                self.run_command(cmd, Vec::new(), Some(id))
            }
            Some(L::Tile(i)) => {
                let targets = self.library_targets(Some(i));
                if targets.len() == 1 && !self.lib.selected.contains(&self.lib.tiles[i].id) {
                    self.lib.clear_selection();
                }
                let n = targets.len();
                let favorites = targets.iter().all(|(id, _)| {
                    id.is_some_and(|id| self.library.as_ref().is_some_and(|l| l.is_favorite(id)))
                });
                let album = match self.lib.collection {
                    Collection::Album(a) if self.lib.mode == crate::library_view::Mode::Grid => {
                        Some(a)
                    }
                    _ => None,
                };
                let albums = self.album_menu();
                let mut items = Vec::new();
                if n == 1 {
                    items.push(Item::Command(CMD_OPEN, "Open".into(), true, false));
                }
                items.push(albums);
                if album.is_some() {
                    items.push(Item::Command(
                        CMD_REMOVE_FROM_ALBUM,
                        "Remove from album".into(),
                        true,
                        false,
                    ));
                }
                items.extend([
                    Item::Command(
                        if favorites {
                            CMD_UNFAVORITE
                        } else {
                            CMD_FAVORITE
                        },
                        if favorites {
                            "Remove from favorites".into()
                        } else {
                            "Add to favorites".into()
                        },
                        true,
                        false,
                    ),
                    Item::Separator,
                    Item::Command(CMD_COPY, "Copy\tCtrl+C".into(), true, false),
                    Item::Command(CMD_COPY_TO, "Copy to folder…".into(), true, false),
                    Item::Command(CMD_SHARE, "Share…".into(), true, false),
                    Item::Command(CMD_SHOW_IN_FOLDER, "Show in folder".into(), n == 1, false),
                    Item::Separator,
                    Item::Command(
                        CMD_DELETE,
                        if n == 1 {
                            "Delete\tDel".into()
                        } else {
                            format!("Delete {n} items\tDel")
                        },
                        true,
                        false,
                    ),
                ]);
                let Some(cmd) = crate::actions::popup(self.hwnd, &items, x, y) else {
                    return self.render_all();
                };
                if cmd == CMD_OPEN {
                    return self.open_tile(i);
                }
                self.run_command(cmd, targets, album)
            }
            _ => Ok(()),
        }
    }

    /// Ask for a name and make an album holding `ids`.
    fn new_album(&mut self, ids: Vec<i64>) {
        self.open_library();
        if let Some(name) = crate::actions::ask_text(self.hwnd, "New album", "Album name", "")
            && let Some(l) = &self.library
        {
            l.new_album(&name, ids);
            self.lib.clear_selection();
        }
    }

    /// Carry out a menu command on `targets` (asset, path); `album` is the album it concerns.
    fn run_command(
        &mut self,
        cmd: u32,
        targets: Vec<(Option<i64>, PathBuf)>,
        album: Option<i64>,
    ) -> Result<()> {
        let paths: Vec<PathBuf> = targets.iter().map(|(_, p)| p.clone()).collect();
        let ids: Vec<i64> = targets.iter().filter_map(|(id, _)| *id).collect();
        let first = paths.first().cloned();
        let name_of = |p: &Path| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        match cmd {
            CMD_EDIT => self.enter_editor(),
            CMD_IMMERSIVE => self.act(Action::Immersive),
            CMD_COPY => {
                // One photo also goes on the clipboard as a picture.
                let image = match paths.as_slice() {
                    [one] if !is_video(one) && !lumita_media::shell::is_cloud_only(one) => {
                        self.codec.open(one).ok().and_then(|p| {
                            let img = self.codec.decode_scaled(&p, 4096, 4096).ok()?;
                            Some(crate::editor::upright(&img, p.orientation))
                        })
                    }
                    _ => None,
                };
                match crate::actions::copy_to_clipboard(self.hwnd, &paths, image.as_ref()) {
                    Ok(()) if paths.len() == 1 => self.say("Copied"),
                    Ok(()) => self.say(format!("Copied {} items", paths.len())),
                    Err(e) => self.say(format!("Couldn't copy: {e}")),
                }
            }
            CMD_DUPLICATE => {
                let Some(p) = first else { return Ok(()) };
                let dir = p.parent().unwrap_or(Path::new(".")).to_path_buf();
                let dest = crate::actions::free_name(&dir, &p, true);
                if let Err(e) = std::fs::copy(&p, &dest) {
                    return self.say(format!("Couldn't duplicate: {e}"));
                }
                if !self.library_mode
                    && let Some(i) = self.files.iter().position(|f| *f == p)
                {
                    self.files.insert(i + 1, dest.clone());
                }
                if let Some(l) = &self.library {
                    l.rescan();
                }
                self.say(format!("Duplicated as {}", name_of(&dest)))
            }
            CMD_COPY_TO => {
                let Some(folder) = pick_folder(self.hwnd) else {
                    return Ok(());
                };
                let mut done = 0;
                for p in &paths {
                    let dest = crate::actions::free_name(&folder, p, false);
                    if std::fs::copy(p, &dest).is_ok() {
                        done += 1;
                    }
                }
                let to = name_of(&folder);
                if done == paths.len() {
                    self.say(if done == 1 {
                        format!("Copied to {to}")
                    } else {
                        format!("Copied {done} items to {to}")
                    })
                } else {
                    self.say(format!("Copied {done} of {} items to {to}", paths.len()))
                }
            }
            CMD_SHARE => match crate::actions::share(self.hwnd, &paths) {
                Ok(()) => Ok(()),
                Err(e) => self.say(format!("Couldn't open Share: {}", e.message())),
            },
            CMD_WALLPAPER | CMD_LOCK_SCREEN => {
                let Some(p) = first else { return Ok(()) };
                let jpeg = match crate::actions::upright_jpeg(&p) {
                    Ok(j) => j,
                    Err(e) => return self.say(format!("Couldn't use this photo: {e}")),
                };
                let (r, done) = if cmd == CMD_WALLPAPER {
                    (
                        crate::actions::set_wallpaper(&jpeg),
                        "Set as desktop background",
                    )
                } else {
                    (crate::actions::set_lock_screen(&jpeg), "Set as lock screen")
                };
                match r {
                    Ok(()) => self.say(done),
                    Err(e) => self.say(format!("Windows said no: {}", e.message())),
                }
            }
            CMD_PRINT => {
                let Some(p) = first else { return Ok(()) };
                // Windows prints JPEG, PNG and the like itself; others go through an upright JPEG.
                let plain = p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    ["jpg", "jpeg", "png", "bmp", "gif", "tif", "tiff"]
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(e))
                });
                let file = if plain {
                    p
                } else {
                    match crate::actions::upright_jpeg(&p) {
                        Ok(j) => j,
                        Err(e) => return self.say(format!("Couldn't print: {e}")),
                    }
                };
                if crate::actions::print(self.hwnd, &file) {
                    Ok(())
                } else {
                    self.say("Windows can't print this file")
                }
            }
            CMD_SLIDESHOW => self.start_slideshow(),
            CMD_SHOW_IN_FOLDER => {
                if let Some(p) = first {
                    crate::info::show_in_folder(&p);
                }
                Ok(())
            }
            CMD_REVERT => self.revert_current(),
            CMD_FAVORITE | CMD_UNFAVORITE => {
                if let Some(l) = &self.library {
                    for id in &ids {
                        l.set_favorite(*id, cmd == CMD_FAVORITE);
                    }
                }
                self.favorite = None;
                self.render_all()
            }
            CMD_DELETE => {
                if paths.is_empty() {
                    return Ok(());
                }
                if paths.len() > 1
                    && !self.confirm(&format!("Move {} items to the Recycle Bin?", paths.len()))
                {
                    return Ok(());
                }
                let mut all = paths.clone();
                for p in &paths {
                    if let Some(partner) = lumita_core::delete::live_photo_partner(p) {
                        all.push(partner);
                    }
                }
                lumita_core::delete::delete(&all, Some(self.hwnd))?;
                self.lib.clear_selection();
                if let Some(l) = &self.library {
                    l.rescan();
                }
                Ok(())
            }
            CMD_REMOVE_FROM_ALBUM => {
                if let (Some(l), Some(a)) = (&self.library, album) {
                    l.remove_from_album(a, ids);
                }
                self.lib.clear_selection();
                Ok(())
            }
            CMD_NEW_ALBUM => {
                if ids.is_empty() && !paths.is_empty() {
                    return self.say("Add this folder in the library to use albums");
                }
                self.new_album(ids);
                Ok(())
            }
            CMD_RENAME_ALBUM => {
                let Some(a) = album else { return Ok(()) };
                let old = self
                    .lib
                    .albums
                    .iter()
                    .find(|x| x.id == a)
                    .map(|x| x.name.clone())
                    .unwrap_or_default();
                if let Some(name) =
                    crate::actions::ask_text(self.hwnd, "Rename album", "Album name", &old)
                    && let Some(l) = &self.library
                {
                    l.rename_album(a, &name);
                }
                Ok(())
            }
            CMD_DELETE_ALBUM => {
                let Some(a) = album else { return Ok(()) };
                if self.confirm("Delete this album? The photos stay in your library.")
                    && let Some(l) = &self.library
                {
                    l.delete_album(a);
                }
                Ok(())
            }
            c if c >= CMD_ALBUM_BASE => {
                if ids.is_empty() {
                    return self.say("Add this folder in the library to use albums");
                }
                let albums = self
                    .library
                    .as_ref()
                    .map(|l| l.albums())
                    .unwrap_or_default();
                let Some(a) = albums.get((c - CMD_ALBUM_BASE) as usize) else {
                    return Ok(());
                };
                if let Some(l) = &self.library {
                    l.add_to_album(a.id, ids.clone());
                }
                self.lib.clear_selection();
                let name = a.name.clone();
                self.say(if ids.len() == 1 {
                    format!("Added to {name}")
                } else {
                    format!("Added {} items to {name}", ids.len())
                })
            }
            _ => Ok(()),
        }
    }

    /// Show the folder's photos one after another, full window, until a key or click.
    fn start_slideshow(&mut self) -> Result<()> {
        if self.files.len() < 2 {
            return Ok(());
        }
        self.slideshow = true;
        self.immersive = true;
        self.info_open = false;
        crate::win::set_timer(self.hwnd, TIMER_SLIDE, SLIDE_MS);
        self.update_controls()
    }

    fn stop_slideshow(&mut self) -> Result<()> {
        if !self.slideshow {
            return Ok(());
        }
        self.slideshow = false;
        self.immersive = false;
        crate::win::kill_timer(self.hwnd, TIMER_SLIDE);
        self.update_controls()
    }

    /// The next photo in the slideshow (videos skipped), from the start again at the end.
    fn slide(&mut self) -> Result<()> {
        if !self.slideshow || self.editor.is_some() || self.library_mode {
            return self.stop_slideshow();
        }
        let n = self.files.len();
        for k in 1..=n {
            let i = (self.index + k) % n;
            if !is_video(&self.files[i]) {
                self.index = i;
                let p = self.files[i].clone();
                return self.open(&p);
            }
        }
        Ok(())
    }

    fn hit(&self, x: f32, y: f32) -> Hit {
        let (w, h) = self
            .gfx
            .as_ref()
            .map(|g| g.size_dip())
            .unwrap_or((0.0, 0.0));
        let maximized = crate::win::is_maximized(self.hwnd);
        chrome::hit_test(x, y, w, h, maximized, &self.interactive_areas())
    }
}

/// The viewer's round Library button, top left (design §2).
fn library_button() -> gfx::Rect {
    gfx::rect(12.0, 8.0, 44.0, 40.0)
}

/// Minimize, maximize and close on their frosted patch (library mode; the viewer draws them in
/// its overlay).
fn draw_caption(g: &mut Gfx, ww: f32, hover: Option<Hit>, patch: gfx::Color) -> Result<()> {
    let buttons = chrome::caption_buttons(ww);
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
    Ok(())
}

/// The Windows folder picker.
fn pick_folder(owner: HWND) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    unsafe {
        let d: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS).ok()?;
        d.Show(Some(owner)).ok()?;
        let item = d.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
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

fn handle(app: &mut App, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Result<Option<LRESULT>> {
    let done = Ok(Some(LRESULT(0)));
    match msg {
        WM_NCHITTEST => {
            let (x, y) = dip_from_lparam(hwnd, lp, true);
            Ok(Some(LRESULT(app.hit(x, y).code() as isize)))
        }
        WM_NCMOUSEMOVE => {
            app.pointer_moved()?;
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
                let (bw, bh) = app.screen_box();
                if let Some(p) = &app.player {
                    p.set_size(bw, bh);
                }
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
        WM_MOUSEMOVE if app.editor.is_some() => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            app.editor_move(x, y)?;
            done
        }
        WM_LBUTTONDOWN if app.editor.is_some() => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            if app.editor_down(x, y)? {
                crate::win::capture(hwnd);
            }
            done
        }
        WM_LBUTTONUP if app.editor.is_some() => {
            crate::win::release_capture();
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            app.editor_up(x, y)?;
            done
        }
        WM_RBUTTONUP if app.library_mode && app.editor.is_none() => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            app.library_menu(x, y)?;
            done
        }
        WM_RBUTTONUP if app.editor.is_none() && app.current.is_some() => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            app.stop_slideshow()?;
            app.more_menu((x, y))?;
            done
        }
        WM_APP_SAVED => {
            app.on_saved()?;
            done
        }
        WM_TIMER if wp.0 == TIMER_SLIDE => {
            app.slide()?;
            done
        }
        WM_MOUSEMOVE => {
            app.pointer_moved()?;
            if let Some(((sx, sy), (px, py))) = app.drag {
                let (x, y) = dip_from_lparam(hwnd, lp, false);
                app.pan = (px + x - sx, py + y - sy);
                app.render_photo()?;
                app.gfx()?.commit()?;
            }
            if app.scrub.is_some() {
                let (x, _) = dip_from_lparam(hwnd, lp, false);
                app.scrub_move(x)?;
            }
            done
        }
        WM_LBUTTONDOWN => {
            let (x, y) = dip_from_lparam(hwnd, lp, false);
            if app.on_video_strip(y) {
                app.scrub_start(x);
                crate::win::capture(hwnd);
            } else if app.zoom.is_some() && !app.over_control(x, y) {
                app.drag = Some((dip_from_lparam(hwnd, lp, false), app.pan));
                crate::win::capture(hwnd);
            }
            done
        }
        WM_LBUTTONUP => {
            if app.scrub.is_some() {
                crate::win::release_capture();
                let (x, y) = dip_from_lparam(hwnd, lp, false);
                app.scrub_end(x, y)?;
            } else if app.drag.take().is_some() {
                crate::win::release_capture();
            } else {
                let (x, y) = dip_from_lparam(hwnd, lp, false);
                if app.slideshow {
                    app.stop_slideshow()?;
                } else {
                    app.click(x, y)?;
                }
            }
            done
        }
        WM_APP_LIBRARY => {
            app.on_library_changed()?;
            done
        }
        WM_TIMER if wp.0 == TIMER_LIBRARY => {
            crate::win::kill_timer(hwnd, TIMER_LIBRARY);
            app.lib_refreshed = std::time::Instant::now() - std::time::Duration::from_secs(1);
            app.on_library_changed()?;
            done
        }
        WM_TIMER if wp.0 == TIMER_ANIM => {
            let done_anim = app
                .anim
                .is_some_and(|(_, s)| s.elapsed().as_secs_f32() >= ZOOM_SECS);
            if done_anim {
                app.anim = None;
                crate::win::kill_timer(hwnd, TIMER_ANIM);
            }
            app.render_photo()?;
            app.gfx()?.commit()?;
            done
        }
        WM_APP_VIDEO => {
            app.on_video_frame()?;
            done
        }
        WM_APP_SORTED => {
            app.on_sorted()?;
            done
        }
        WM_APP_DECODED => {
            app.on_decoded()?;
            done
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if app.editor.is_some() => done,
        WM_KEYDOWN if app.editor.is_some() => {
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => {
                    app.close_editor(false)?;
                }
                VK_S if crate::win::key_down(VK_CONTROL) => {
                    let copy = app.editor.as_ref().is_some_and(|e| !e.in_place)
                        || crate::win::key_down(VK_SHIFT);
                    app.editor_save(copy)?;
                }
                _ => {}
            }
            done
        }
        WM_KEYDOWN if app.slideshow && !app.library_mode => {
            app.stop_slideshow()?;
            done
        }
        WM_MOUSEWHEEL if app.library_mode => {
            let delta = f32::from(((wp.0 >> 16) & 0xffff) as i16);
            let ctrl = wp.0 & 0x8 != 0;
            let (x, _) = dip_from_lparam(hwnd, lp, true);
            app.library_wheel(delta, ctrl, x)?;
            done
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16;
            // A touchpad pinch arrives as Ctrl + wheel; Ctrl + wheel on a mouse zooms too.
            let ctrl = wp.0 & 0x8 != 0; // MK_CONTROL
            // Touchpads scroll in small steps; mouse wheels in whole notches (120).
            let smooth = delta % 120 != 0;
            let (_, py) = dip_from_lparam(hwnd, lp, true);
            if !ctrl
                && app.on_video_strip(py)
                && let (Some(p), Some((duration, position))) = (&app.player, app.strip_state())
            {
                // One notch: one tile of the strip.
                let per_tile = duration / videostrip::tiles(duration) as f64;
                p.seek(position - f64::from(delta) / 120.0 * per_tile, true);
                app.render_overlay()?;
                app.gfx()?.commit()?;
            } else if !ctrl && smooth && app.zoom.is_some() {
                app.pan_by(0.0, f32::from(delta) / 2.0)?;
            } else {
                let at = dip_from_lparam(hwnd, lp, true);
                app.zoom_at(1.15f64.powf(f64::from(delta) / 120.0), at)?;
            }
            done
        }
        WM_MOUSEHWHEEL => {
            let delta = f32::from(((wp.0 >> 16) & 0xffff) as i16);
            if app.zoom.is_some() {
                app.pan_by(-delta / 2.0, 0.0)?;
            } else {
                app.swipe(delta)?;
            }
            done
        }
        // Alt+Enter: the info panel (Properties, as in Explorer).
        WM_SYSKEYDOWN if VIRTUAL_KEY(wp.0 as u16) == VK_RETURN => {
            app.toggle_info()?;
            done
        }
        WM_KEYDOWN if app.library_mode => {
            app.library_key(VIRTUAL_KEY(wp.0 as u16))?;
            done
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE if app.info_open => app.toggle_info()?,
                VK_ESCAPE => unsafe { DestroyWindow(hwnd)? },
                VK_RIGHT => app.step(1)?,
                VK_LEFT => app.step(-1)?,
                // Until settings have a UI: F switches frost and clear (saved).
                VK_F => app.toggle_backdrop()?,
                VK_R => {
                    let shift = crate::win::key_down(VK_SHIFT);
                    app.act(if shift {
                        Action::RotateLeft
                    } else {
                        Action::RotateRight
                    })?
                }
                VK_DELETE => app.act(Action::Delete)?,
                VK_E => app.act(Action::Edit)?,
                VK_C if crate::win::key_down(VK_CONTROL) => {
                    let targets = app.viewer_targets();
                    app.run_command(CMD_COPY, targets, None)?
                }
                VK_P if crate::win::key_down(VK_CONTROL) => {
                    let targets = app.viewer_targets();
                    app.run_command(CMD_PRINT, targets, None)?
                }
                VK_I => app.act(Action::Immersive)?,
                VK_L => app.enter_library()?,
                VK_SPACE => app.toggle_play()?,
                VK_M => app.toggle_mute()?,
                VK_Z if crate::win::key_down(VK_CONTROL) => app.undo_delete()?,
                _ => {}
            }
            done
        }
        WM_TIMER if wp.0 == TIMER_IDLE => {
            app.idle_tick()?;
            done
        }
        WM_TIMER if wp.0 == TIMER_SETTLE => {
            crate::win::kill_timer(hwnd, TIMER_SETTLE);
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

/// The "Deleted · Undo" toast, top center (DIP).
fn toast_rect(width: f32) -> gfx::Rect {
    gfx::rect(width / 2.0 - 140.0, 8.0, width / 2.0 + 140.0, 44.0)
}
