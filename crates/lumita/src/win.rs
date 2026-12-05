//! Small safe wrappers over the Win32 calls the window code makes most often. They take window
//! handles Lumita created (or messages it defines); Windows validates handles, so a stale one
//! makes the call fail instead of touching memory, which is why these can be safe functions.

#![deny(clippy::undocumented_unsafe_blocks)]

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{IsZoomed, KillTimer, PostMessageW, SetTimer};

/// Start (or restart) timer `id` on `hwnd`, firing every `ms` milliseconds as WM_TIMER.
pub fn set_timer(hwnd: HWND, id: usize, ms: u32) {
    // SAFETY: no pointers are passed; Windows validates `hwnd` (a stale handle just fails).
    unsafe {
        SetTimer(Some(hwnd), id, ms, None);
    }
}

pub fn kill_timer(hwnd: HWND, id: usize) {
    // SAFETY: as for `set_timer`.
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
}

/// Post `msg` (no parameters) to the window whose handle value is `hwnd`, from any thread.
/// Background threads keep the handle as an integer, which is `Send`.
pub fn post(hwnd: isize, msg: u32) {
    // SAFETY: posting copies two integers into the window's queue; Windows validates the
    // handle, so posting to a window that has closed only fails.
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
    }
}

/// Route mouse input to `hwnd` until [`release_capture`] (drags that leave the window).
pub fn capture(hwnd: HWND) {
    // SAFETY: no pointers; Windows validates `hwnd`.
    unsafe {
        SetCapture(hwnd);
    }
}

pub fn release_capture() {
    // SAFETY: releases this thread's capture, if any; no arguments.
    unsafe {
        let _ = ReleaseCapture();
    }
}

/// Whether `key` is held down right now (for modifiers: Shift, Ctrl).
pub fn key_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: reads this thread's keyboard state; no pointers.
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

pub fn is_maximized(hwnd: HWND) -> bool {
    // SAFETY: no pointers; Windows validates `hwnd`.
    unsafe { IsZoomed(hwnd).as_bool() }
}
