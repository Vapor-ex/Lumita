//! Milliseconds since the process was created, for the cold-start budget (design §12). Logged to
//! `%TEMP%\Lumita\log.txt` only when timing is on (`--bench-start` or `LUMITA_TIMING=1`).

use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

fn created() -> u64 {
    static CREATED: OnceLock<u64> = OnceLock::new();
    *CREATED.get_or_init(|| unsafe {
        let (mut c, mut e, mut k, mut u) = Default::default();
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        ft(c)
    })
}

/// Milliseconds since the OS created this process.
pub fn now_ms() -> f64 {
    let now = unsafe { ft(GetSystemTimePreciseAsFileTime()) };
    now.saturating_sub(created()) as f64 / 10_000.0
}

static MARKS: Mutex<Vec<(&'static str, f64)>> = Mutex::new(Vec::new());

pub fn mark(name: &'static str) {
    MARKS.lock().unwrap().push((name, now_ms()));
}

pub fn marks() -> Vec<(&'static str, f64)> {
    MARKS.lock().unwrap().clone()
}

/// Append a line to %TEMP%\Lumita\log.txt.
pub fn log(line: &str) {
    use std::io::Write;
    let dir = std::env::temp_dir().join("Lumita");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("log.txt"))
    {
        let _ = writeln!(f, "{line}");
    }
}
