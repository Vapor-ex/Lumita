//! Lumita Photos: startup, single instance, lifecycle and wiring (docs/plan.md).
//!
//! `Lumita.exe [photo] [--bench-start]`: `--bench-start` (or `LUMITA_TIMING=1`) logs the
//! cold-start timeline to `%TEMP%\Lumita\log.txt`; `--bench-start` also closes after the sharp
//! photo is shown (performance checks, #28). `--register` / `--unregister` add or remove the
//! per-user file-type registration (run by the installer, #27).

#![windows_subsystem = "windows"]

mod actions;
mod app;
mod editor;
mod info;
mod instance;
mod library_view;
mod timing;
mod win;
mod worker;

use std::path::PathBuf;
use std::time::Duration;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};

fn main() -> windows::core::Result<()> {
    timing::mark("main");
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.iter().any(|a| a == "--register") {
        let exe = std::env::current_exe().map_err(|_| windows::core::Error::from(E_FAIL))?;
        return lumita_core::register::register(&exe, &lumita_core::register::Hive::user());
    }
    if args.iter().any(|a| a == "--unregister") {
        return lumita_core::register::unregister(&lumita_core::register::Hive::user());
    }
    let bench = args.iter().any(|a| a == "--bench-start");
    let path = args
        .iter()
        .find(|a| !a.to_string_lossy().starts_with("--"))
        .map(PathBuf::from);

    let _primary = match instance::acquire() {
        Some(p) => Some(p),
        // Lumita is already running: show the photo there. If it does not answer (still starting
        // after 2 s, or hung), open the photo in this process instead.
        None if !bench && instance::hand_off(path.as_deref(), Duration::from_secs(2)) => {
            return Ok(());
        }
        None => None,
    };

    // The GPU device is created in parallel with reading the photo and creating the window.
    let parts = std::thread::spawn(|| {
        let p = lumita_render::gfx::create_parts();
        timing::mark("device_ready");
        p
    });
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let app = app::App::start(path.clone(), parts)?;

    if bench || std::env::var_os("LUMITA_TIMING").is_some() {
        let name = path
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let marks: Vec<String> = timing::marks()
            .iter()
            .map(|(n, t)| format!("{n}={t:.1}"))
            .collect();
        timing::log(&format!("start {name} {}", marks.join(" ")));
    }
    if bench {
        unsafe { DestroyWindow(app.hwnd())? };
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // The window is gone; the process exits (design §3: no resident process).
    drop(app);
    Ok(())
}
