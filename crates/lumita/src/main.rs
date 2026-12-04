//! Lumita Photos: startup, single instance, lifecycle and wiring (docs/plan.md).

#![windows_subsystem = "windows"]

mod instance;

use std::path::PathBuf;
use std::time::Duration;

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let _primary = match instance::acquire() {
        Some(p) => Some(p),
        // Lumita is already running: show the photo there. If it does not answer (still
        // starting after 2 s, or hung), open the photo in this process instead.
        None if instance::hand_off(path.as_deref(), Duration::from_secs(2)) => return,
        None => None,
    };
    // The filmstrip for a photo opened from Explorer is its folder (design §3).
    let _filmstrip = path
        .as_deref()
        .and_then(|p| lumita_core::folder::listing(p).ok());
    // The window shell arrives with #14.
}
