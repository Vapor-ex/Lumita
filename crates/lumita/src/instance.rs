//! Single instance (design §3): the first process owns the window; a later double-click hands its
//! path to that window with `WM_COPYDATA` and exits. A per-session named mutex decides who is
//! first, which costs well under a millisecond on the cold-start path.

#![allow(dead_code)] // The receiving side is wired into the window shell in #14.

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::{HSTRING, PCWSTR};

/// Window class of Lumita's main window; the handoff finds the running instance by it.
pub const WINDOW_CLASS: &str = "Lumita.Window";
const MUTEX: &str = r"Local\Lumita.SingleInstance";
/// Identifies Lumita's "open this path" message among `WM_COPYDATA` messages ("LMOP").
pub const COPYDATA_OPEN: usize = 0x4C4D_4F50;

/// Held by the first instance for its lifetime.
pub struct Primary(HANDLE);

impl Drop for Primary {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Become the primary instance, or learn that one is already running.
pub fn acquire() -> Option<Primary> {
    acquire_named(MUTEX)
}

fn acquire_named(name: &str) -> Option<Primary> {
    unsafe {
        let h = CreateMutexW(None, false, &HSTRING::from(name)).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            None
        } else {
            Some(Primary(h))
        }
    }
}

/// Hand `path` to the running instance. Waits up to `wait` for its window to appear (it may still
/// be starting). Returns false if no instance answered, so the caller can open the photo itself.
pub fn hand_off(path: Option<&Path>, wait: Duration) -> bool {
    hand_off_to(WINDOW_CLASS, path, wait)
}

fn hand_off_to(class: &str, path: Option<&Path>, wait: Duration) -> bool {
    let class = HSTRING::from(class);
    let start = Instant::now();
    let hwnd = loop {
        if let Ok(h) = unsafe { FindWindowW(&class, PCWSTR::null()) } {
            break h;
        }
        if start.elapsed() >= wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut wide: Vec<u16> = path
        .map(|p| p.as_os_str().encode_wide().collect())
        .unwrap_or_default();
    wide.push(0);
    let data = COPYDATASTRUCT {
        dwData: COPYDATA_OPEN,
        cbData: (wide.len() * 2) as u32,
        lpData: wide.as_ptr() as *mut _,
    };
    unsafe {
        // We were started by the user's double-click, so we may pass on the right to come forward.
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        let mut result = 0;
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
        .0 != 0
            && result != 0
    }
}

/// What a received `WM_COPYDATA` asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    /// Show this photo (or just come forward when `None`, e.g. started from the Start menu).
    Open(Option<PathBuf>),
}

/// Decode a `WM_COPYDATA` message's `lparam`. Returns `None` for messages that are not ours.
///
/// # Safety
/// `lparam` must be the `lparam` of a `WM_COPYDATA` message being handled.
pub unsafe fn decode(lparam: LPARAM) -> Option<Request> {
    let data = unsafe { (lparam.0 as *const COPYDATASTRUCT).as_ref()? };
    if data.dwData != COPYDATA_OPEN || data.lpData.is_null() || data.cbData % 2 != 0 {
        return None;
    }
    let units =
        unsafe { std::slice::from_raw_parts(data.lpData as *const u16, data.cbData as usize / 2) };
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let path = (end > 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&units[..end])));
    Some(Request::Open(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostQuitMessage,
        RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
    };

    static TX: std::sync::Mutex<Option<mpsc::Sender<Request>>> = std::sync::Mutex::new(None);

    extern "system" fn wndproc(
        h: HWND,
        m: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        if m == WM_COPYDATA
            && let Some(r) = unsafe { decode(l) }
        {
            TX.lock().unwrap().as_ref().unwrap().send(r).unwrap();
            unsafe { PostQuitMessage(0) };
            return windows::Win32::Foundation::LRESULT(1);
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    #[test]
    fn mutex_decides_who_is_first() {
        let name = format!(r"Local\Lumita.Test.{}", std::process::id());
        let first = acquire_named(&name);
        assert!(first.is_some());
        assert!(acquire_named(&name).is_none());
        drop(first);
        assert!(acquire_named(&name).is_some());
    }

    #[test]
    fn hand_off_reaches_a_window_that_appears_late() {
        let class = format!("Lumita.Test.{}", std::process::id());
        let (tx, rx) = mpsc::channel();
        *TX.lock().unwrap() = Some(tx);
        let c = class.clone();
        let window = std::thread::spawn(move || unsafe {
            std::thread::sleep(Duration::from_millis(150)); // the primary is still starting
            let inst = GetModuleHandleW(None).unwrap();
            let cls = HSTRING::from(c.as_str());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
            // Hidden top-level window: nothing appears on screen.
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                &cls,
                &cls,
                WS_OVERLAPPED,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        });
        let photo = PathBuf::from(r"C:\Photos\Été 2026\IMG_0001.HEIC");
        assert!(hand_off_to(&class, Some(&photo), Duration::from_secs(5)));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Request::Open(Some(photo))
        );
        window.join().unwrap();
    }

    #[test]
    fn hand_off_gives_up_without_an_instance() {
        assert!(!hand_off_to(
            "Lumita.Test.NoSuchWindow",
            None,
            Duration::from_millis(30)
        ));
    }
}
