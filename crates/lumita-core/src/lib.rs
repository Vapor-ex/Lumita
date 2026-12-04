//! Library model: database, identity, change detection and scheduling. No UI (docs/plan.md).

pub mod delete;
pub mod folder;
pub mod library;
pub mod originals;
pub mod register;
pub mod settings;

/// Where Lumita keeps its data (library index, thumbnails, the originals cache):
/// `LUMITA_DATA` if set; else a `data` folder next to `Lumita.exe` when there is one (the
/// installer creates it when Lumita is installed outside the usual place, for example on another
/// drive, so the data stays with the app); else `%LOCALAPPDATA%\Lumita`.
pub fn data_dir() -> Option<std::path::PathBuf> {
    if let Some(d) = std::env::var_os("LUMITA_DATA") {
        return Some(std::path::PathBuf::from(d));
    }
    if let Some(local) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join("data")))
        .filter(|d| d.is_dir())
    {
        return Some(local);
    }
    std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Lumita"))
}
