//! Facts about the monitor a window is on: its color profile (design §9, #17).

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, GetMonitorInfoW, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::ColorSystem::GetICMProfileW;
use windows::core::{PCWSTR, PWSTR};

/// The ICC profile Windows assigns to `monitor`, or `None` when it is sRGB (or unknown), so the
/// decoder can skip color conversion. Call again on `WM_DPICHANGED` / `WM_DISPLAYCHANGE` and when
/// the window moves to another monitor.
pub fn color_profile(monitor: HMONITOR) -> Option<PathBuf> {
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let device = PCWSTR(info.szDevice.as_ptr());
        let hdc = CreateDCW(device, device, PCWSTR::null(), None);
        if hdc.is_invalid() {
            return None;
        }
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = GetICMProfileW(hdc, &mut len, Some(PWSTR(buf.as_mut_ptr()))).as_bool();
        let _ = DeleteDC(hdc);
        if !ok {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = PathBuf::from(OsString::from_wide(&buf[..end]));
        (!is_srgb(&path)).then_some(path)
    }
}

/// Windows' own sRGB profile needs no conversion.
fn is_srgb(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("sRGB Color Space Profile.icm"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};

    #[test]
    fn primary_monitor_profile_does_not_fail() {
        let m = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        if let Some(p) = color_profile(m) {
            assert!(p.exists(), "{p:?}");
            println!("display profile: {p:?}");
        }
    }

    #[test]
    fn srgb_is_recognized() {
        assert!(is_srgb(std::path::Path::new(
            r"C:\Windows\System32\spool\drivers\color\sRGB Color Space Profile.icm"
        )));
        assert!(!is_srgb(std::path::Path::new(
            "TrueColor_DisplayP3_6500.icm"
        )));
    }
}
