//! The revert cache (design §5.6): before Lumita writes to a photo, the untouched original is
//! copied to `%LOCALAPPDATA%\Lumita\originals`. "Revert to original" puts it back; originals older
//! than 30 days are purged.
//!
//! Each original is stored as `<key>.orig` with `<key>.path` holding the photo's path, where the
//! key is a hash of the lowercased path. Only the first original is kept: after several edits,
//! revert still returns to the photo as it was before Lumita first touched it.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long originals are kept.
pub const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct Originals {
    dir: PathBuf,
}

impl Originals {
    /// `originals` in Lumita's data folder ([`crate::data_dir`]).
    pub fn default_dir() -> Option<PathBuf> {
        crate::data_dir().map(|d| d.join("originals"))
    }

    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn key(path: &Path) -> String {
        // FNV-1a, 64 bit: stable across runs and Rust versions (unlike `DefaultHasher`).
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in path.to_string_lossy().to_lowercase().bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("{h:016x}")
    }

    fn files(&self, path: &Path) -> (PathBuf, PathBuf) {
        let k = Self::key(path);
        (
            self.dir.join(format!("{k}.orig")),
            self.dir.join(format!("{k}.path")),
        )
    }

    /// Whether an original of `path` is kept.
    pub fn has(&self, path: &Path) -> bool {
        self.files(path).0.is_file()
    }

    /// Keep the original of `path` before it is changed. Does nothing if one is already kept.
    pub fn keep(&self, path: &Path) -> io::Result<()> {
        let (orig, meta) = self.files(path);
        if orig.is_file() {
            return Ok(());
        }
        let tmp = orig.with_extension("orig-tmp");
        std::fs::copy(path, &tmp)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)?
            .sync_all()?;
        std::fs::rename(&tmp, &orig)?;
        std::fs::write(&meta, path.to_string_lossy().as_bytes())?;
        Ok(())
    }

    /// Put the original back in place of the edited photo, then forget it. The swap goes through
    /// a temporary file in the photo's folder, so the photo is never half-written.
    pub fn revert(&self, path: &Path) -> io::Result<()> {
        let (orig, meta) = self.files(path);
        if !orig.is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no original kept"));
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let tmp = path.with_file_name(format!(".{name}.lumita-tmp"));
        std::fs::copy(&orig, &tmp)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)?
            .sync_all()?;
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        std::fs::remove_file(&orig)?;
        let _ = std::fs::remove_file(&meta);
        Ok(())
    }

    /// Remove originals kept longer than `age`. Returns how many were removed.
    pub fn purge(&self, age: Duration) -> io::Result<usize> {
        let now = SystemTime::now();
        let mut removed = 0;
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "path") {
                continue;
            }
            let kept_at = e.metadata()?.modified()?;
            if now.duration_since(kept_at).unwrap_or_default() > age {
                let _ = std::fs::remove_file(p.with_extension("orig"));
                std::fs::remove_file(&p)?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Disk space used, for settings.
    pub fn bytes_used(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }
}

/// Save an edit in place (`bytes`, the whole new file), keeping the original first.
pub fn save_in_place(originals: &Originals, path: &Path, bytes: &[u8]) -> io::Result<()> {
    originals.keep(path)?;
    lumita_media::export::replace(path, bytes)
}

/// Rotate a photo losslessly by `quarter_turns` clockwise, keeping its original first.
pub fn rotate(
    originals: &Originals,
    path: &Path,
    quarter_turns: i32,
) -> Result<lumita_media::Orientation, lumita_media::rotate::RotateError> {
    if !lumita_media::rotate::can_rotate(path) {
        return Err(lumita_media::rotate::RotateError::Unsupported);
    }
    originals.keep(path)?;
    lumita_media::rotate::rotate(path, quarter_turns)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("lumita-originals-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn keep_first_original_and_revert() {
        let d = temp("revert");
        let cache = Originals::new(d.join("cache")).unwrap();
        let photo = d.join("IMG_1.jpg");
        std::fs::write(&photo, b"original").unwrap();

        cache.keep(&photo).unwrap();
        std::fs::write(&photo, b"edit 1").unwrap();
        cache.keep(&photo).unwrap(); // second edit: the first original stays
        std::fs::write(&photo, b"edit 2").unwrap();
        assert!(cache.has(&photo));
        assert!(
            cache.has(&d.join("img_1.JPG")),
            "paths compare case-insensitively"
        );

        cache.revert(&photo).unwrap();
        assert_eq!(std::fs::read(&photo).unwrap(), b"original");
        assert!(!cache.has(&photo));
        assert!(cache.revert(&photo).is_err());
        assert_eq!(cache.bytes_used(), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn purge_removes_only_old_originals() {
        let d = temp("purge");
        let cache = Originals::new(d.join("cache")).unwrap();
        let photo = d.join("a.jpg");
        std::fs::write(&photo, b"x").unwrap();
        cache.keep(&photo).unwrap();
        assert_eq!(cache.purge(KEEP_FOR).unwrap(), 0);
        assert!(cache.has(&photo));
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(cache.purge(Duration::from_millis(1)).unwrap(), 1);
        assert!(!cache.has(&photo));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rotate_keeps_original_and_revert_restores_it() {
        let d = temp("rotate");
        let cache = Originals::new(d.join("cache")).unwrap();
        // A minimal JPEG with an EXIF orientation tag (little-endian, value 1).
        let mut tiff = b"II\x2a\0\x08\0\0\0\x01\0".to_vec();
        tiff.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
        tiff.extend([0, 0, 0, 0]);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
        jpeg.extend(b"Exif\0\0");
        jpeg.extend(&tiff);
        jpeg.extend([0xFF, 0xD9]);
        let photo = d.join("cam.jpg");
        std::fs::write(&photo, &jpeg).unwrap();

        let o = rotate(&cache, &photo, 1).unwrap();
        assert_eq!(o, lumita_media::Orientation::Rotate90);
        assert_ne!(std::fs::read(&photo).unwrap(), jpeg);
        cache.revert(&photo).unwrap();
        assert_eq!(std::fs::read(&photo).unwrap(), jpeg);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unsupported_file_is_not_copied() {
        let d = temp("unsupported");
        let cache = Originals::new(d.join("cache")).unwrap();
        let raw = d.join("x.cr3");
        std::fs::write(&raw, b"raw").unwrap();
        assert!(rotate(&cache, &raw, 1).is_err());
        assert!(!cache.has(&raw));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
