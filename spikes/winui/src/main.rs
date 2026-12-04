//! Spike #6: attach WinUI 3 content to an existing Win32 window on demand, from Rust (winui3-rs,
//! Windows App SDK 2.7). The window starts as plain Win32 (striped background, like Lumita's own
//! drawing); pressing W (or after --auto ms) loads WinUI and shows a panel with a TextBox.
//! The panel's background is transparent, so the stripes should show through around the controls.
//!
//!   spike-winui [--auto <ms>] [--exit-after <ms>]
//! Timings go to %TEMP%\lumita-spike\log.txt
#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::time::Instant;

use windows::core::{w, Result, HSTRING};
use windows::Graphics::RectInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use winui3::bootstrap::PackageDependency;
use winui3::Microsoft::UI::Dispatching::DispatcherQueueController;
use winui3::Microsoft::UI::Xaml::Controls::{Button, StackPanel, TextBlock, TextBox, XamlControlsResources};
use winui3::Microsoft::UI::Xaml::Hosting::{DesktopWindowXamlSource, WindowsXamlManager};
use winui3::Microsoft::UI::Xaml::{Application, LaunchActivatedEventArgs, Thickness};
use winui3::{XamlApp, XamlAppOverrides};

struct App;
impl XamlAppOverrides for App {
    fn OnLaunched(&self, _base: &Application, _args: Option<&LaunchActivatedEventArgs>) -> Result<()> {
        Ok(())
    }
}

/// Everything WinUI that must stay alive while the panel is shown.
struct WinUi {
    _dep: PackageDependency,
    _dq: DispatcherQueueController,
    _app: Application,
    _mgr: WindowsXamlManager,
    source: DesktopWindowXamlSource,
}

thread_local! {
    static UI: RefCell<Option<WinUi>> = const { RefCell::new(None) };
    static START: Instant = Instant::now();
}

fn log(line: &str) {
    use std::io::Write;
    let dir = std::env::temp_dir().join("lumita-spike");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("log.txt")) {
        let _ = writeln!(f, "{line}");
    }
}

fn load_winui(hwnd: HWND) -> Result<()> {
    if UI.with(|u| u.borrow().is_some()) {
        return Ok(());
    }
    let t0 = Instant::now();
    let mut steps = Vec::new();
    let mut step = |name: &str| steps.push(format!("{name}={:.1}", t0.elapsed().as_secs_f64() * 1000.0));

    let dep = PackageDependency::initialize()?;
    step("runtime");
    let dq = DispatcherQueueController::CreateOnCurrentThread()?;
    step("dispatcher");
    let app = XamlApp::compose(App)?;
    step("app");
    let mgr = WindowsXamlManager::InitializeForCurrentThread()?;
    step("xaml");
    app.Resources()?.MergedDictionaries()?.Append(&XamlControlsResources::new()?)?;
    step("styles");

    let source = DesktopWindowXamlSource::new()?;
    source.Initialize(unsafe { winui3::interop::GetWindowIdFromWindow(hwnd)? })?;
    let panel = StackPanel::new()?;
    panel.SetSpacing(12.0)?;
    panel.SetPadding(Thickness { Left: 24.0, Top: 24.0, Right: 24.0, Bottom: 24.0 })?;
    let title = TextBlock::new()?;
    title.SetText(&HSTRING::from(format!("WinUI loaded on demand in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0)))?;
    title.SetFontSize(20.0)?;
    let text = TextBox::new()?;
    text.SetPlaceholderText(windows_core::h!("Type here, try Chinese Pinyin (IME)"))?;
    text.SetWidth(360.0)?;
    let button = Button::new()?;
    let label = TextBlock::new()?;
    label.SetText(windows_core::h!("A WinUI button"))?;
    button.SetContent(&label)?;
    panel.Children()?.Append(&title)?;
    panel.Children()?.Append(&text)?;
    panel.Children()?.Append(&button)?;
    source.SetContent(&panel)?;
    step("content");

    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    let bridge = source.SiteBridge()?;
    bridge.MoveAndResize(RectInt32 { X: (60.0 * dpi) as i32, Y: (80.0 * dpi) as i32, Width: (440.0 * dpi) as i32, Height: (260.0 * dpi) as i32 })?;
    bridge.Show()?;
    step("shown");
    let _ = text.Focus(winui3::Microsoft::UI::Xaml::FocusState::Programmatic);

    log(&format!("winui on-demand load: {}", steps.join(" ")));
    UI.with(|u| *u.borrow_mut() = Some(WinUi { _dep: dep, _dq: dq, _app: app, _mgr: mgr, source }));
    Ok(())
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                // Stripes stand in for Lumita's own GPU drawing behind the WinUI panel.
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let colors = [0x3030d0u32, 0x30a0e0, 0xd08030, 0x40b040];
                let mut x = 0;
                let mut i = 0;
                while x < rc.right {
                    let b = CreateSolidBrush(COLORREF(colors[i % 4]));
                    let _ = FillRect(hdc, &RECT { left: x, top: 0, right: x + 40, bottom: rc.bottom }, b);
                    let _ = DeleteObject(b.into());
                    x += 40;
                    i += 1;
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_KEYDOWN if VIRTUAL_KEY(wp.0 as u16) == VK_W => {
                if let Err(e) = load_winui(hwnd) {
                    log(&format!("winui load failed: {e}"));
                }
                LRESULT(0)
            }
            WM_TIMER => {
                let _ = KillTimer(Some(hwnd), wp.0);
                if wp.0 == 1 {
                    if let Err(e) = load_winui(hwnd) {
                        log(&format!("winui load failed: {e}"));
                    }
                } else {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let _ = InvalidateRect(Some(hwnd), None, true);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn main() -> Result<()> {
    START.with(|_| {});
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse::<u32>().ok());
    winui3::init_apartment(winui3::ApartmentType::SingleThreaded)?;
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("Lumita.SpikeWinUI");
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Lumita spike: WinUI on demand"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            900,
            560,
            None,
            None,
            Some(hinst),
            None,
        )?;
        let shown = START.with(|s| s.elapsed().as_secs_f64() * 1000.0);
        log(&format!("winui spike: plain window shown at {shown:.0} ms (no WinUI loaded)"));
        if let Some(ms) = arg("--auto") {
            SetTimer(Some(hwnd), 1, ms, None);
        }
        if let Some(ms) = arg("--exit-after") {
            SetTimer(Some(hwnd), 2, ms, None);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // Let WinUI shut down its dispatcher before the process exits.
    UI.with(|u| {
        if let Some(ui) = u.borrow_mut().take() {
            let _ = ui.source.Close();
        }
    });
    Ok(())
}
