//! The library side panel as WinUI 3 content, attached to the existing window on demand (#6).
//! Its background is transparent: the frosted panel behind it is drawn by Lumita's renderer.

use std::time::Instant;

use windows::core::{Result, HSTRING};
use windows::Graphics::RectInt32;
use windows::Win32::Foundation::HWND;
use windows_core::h;
use winui3::bootstrap::PackageDependency;
use winui3::Microsoft::UI::Dispatching::DispatcherQueueController;
use winui3::Microsoft::UI::Xaml::Controls::{StackPanel, TextBlock, TextBox, XamlControlsResources};
use winui3::Microsoft::UI::Xaml::Hosting::{DesktopWindowXamlSource, WindowsXamlManager};
use winui3::Microsoft::UI::Xaml::{Application, LaunchActivatedEventArgs, Thickness};
use winui3::{XamlApp, XamlAppOverrides};

struct App;
impl XamlAppOverrides for App {
    fn OnLaunched(&self, _base: &Application, _args: Option<&LaunchActivatedEventArgs>) -> Result<()> {
        Ok(())
    }
}

pub struct Panel {
    _dep: PackageDependency,
    _dq: DispatcherQueueController,
    _app: Application,
    _mgr: WindowsXamlManager,
    source: DesktopWindowXamlSource,
}

impl Panel {
    /// Load WinUI and create the panel. Returns it with the load time in ms.
    pub fn load(hwnd: HWND) -> Result<(Self, f64)> {
        let t0 = Instant::now();
        let dep = PackageDependency::initialize()?;
        let dq = DispatcherQueueController::CreateOnCurrentThread()?;
        let app = XamlApp::compose(App)?;
        let mgr = WindowsXamlManager::InitializeForCurrentThread()?;
        app.Resources()?.MergedDictionaries()?.Append(&XamlControlsResources::new()?)?;
        let source = DesktopWindowXamlSource::new()?;
        source.Initialize(unsafe { winui3::interop::GetWindowIdFromWindow(hwnd)? })?;

        let panel = StackPanel::new()?;
        panel.SetSpacing(14.0)?;
        panel.SetPadding(Thickness { Left: 18.0, Top: 18.0, Right: 18.0, Bottom: 18.0 })?;
        let search = TextBox::new()?;
        search.SetPlaceholderText(h!("Search photos"))?;
        panel.Children()?.Append(&search)?;
        for (text, size) in [("Library", 13.0), ("Years", 15.0), ("Months", 15.0), ("All photos", 15.0), ("Collections", 13.0), ("Pinned", 15.0), ("Albums", 15.0), ("Recents", 15.0), ("Travel", 15.0), ("Folders", 15.0)] {
            let t = TextBlock::new()?;
            t.SetText(&HSTRING::from(text))?;
            t.SetFontSize(size)?;
            if size < 14.0 {
                t.SetOpacity(0.6)?;
            }
            panel.Children()?.Append(&t)?;
        }
        source.SetContent(&panel)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        Ok((Panel { _dep: dep, _dq: dq, _app: app, _mgr: mgr, source }, ms))
    }

    /// Place the panel (physical pixels, client coordinates) and show or hide it.
    pub fn place(&self, x: i32, y: i32, w: i32, h: i32, visible: bool) -> Result<()> {
        let bridge = self.source.SiteBridge()?;
        bridge.MoveAndResize(RectInt32 { X: x, Y: y, Width: w, Height: h })?;
        if visible {
            bridge.Show()
        } else {
            bridge.Hide()
        }
    }
}
