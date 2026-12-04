//! The filmstrip for a photo opened from Explorer: the other photos and videos in its folder
//! (design §3, §5.3). The photo is not added to the library.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// File types Lumita opens, lowercase, without the dot.
pub const EXTENSIONS: &[&str] = &[
    // Photos
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "dib", "tif", "tiff", "webp", "heic", "heif",
    "hif", "avif", "jxr", "wdp", // RAW (embedded previews in 0.1)
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "orf", "rw2", "raf", "pef", "srw", // Videos
    "mp4", "mov", "m4v",
];

/// Whether `path` has a type Lumita opens.
pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// The supported files in `path`'s folder, in filmstrip order, and the index of `path` in it.
///
/// Hidden and system files are skipped, except `path` itself, which is always included so the
/// photo that was double-clicked is always shown. Order is natural by name ("IMG_2" before
/// "IMG_10"); date-taken order arrives with metadata reading (#21).
pub fn listing(path: &Path) -> std::io::Result<(Vec<PathBuf>, usize)> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| !is_hidden(e))
        .map(|e| e.path())
        .filter(|p| is_supported(p))
        .collect();
    if !files.iter().any(|p| same_name(p, path)) {
        files.push(path.to_path_buf());
    }
    files.sort_by(|a, b| natural_cmp(&file_name(a), &file_name(b)));
    let index = files.iter().position(|p| same_name(p, path)).unwrap_or(0);
    Ok((files, index))
}

/// Filmstrip order (design §5.3): by date taken, then by name. `date` gives a sortable date
/// (`"YYYY:MM:DD HH:MM:SS"`, as EXIF writes it); files without one use their modified time, so
/// screenshots and downloads fall between the photos taken around the same time. `current` is
/// the opened photo's index before sorting; its new index is returned.
pub fn sort_by_date(
    files: &mut [PathBuf],
    current: usize,
    mut date: impl FnMut(&Path) -> Option<String>,
) -> usize {
    let opened = files.get(current).cloned();
    let mut keyed: Vec<(String, PathBuf)> = files
        .iter()
        .map(|p| {
            let d = date(p)
                .or_else(|| modified(p))
                .unwrap_or_else(|| "9999".into());
            (d, p.clone())
        })
        .collect();
    keyed.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| natural_cmp(&file_name(&a.1), &file_name(&b.1)))
    });
    for (slot, (_, p)) in files.iter_mut().zip(keyed) {
        *slot = p;
    }
    opened
        .and_then(|o| files.iter().position(|p| *p == o))
        .unwrap_or(0)
}

/// A file's modified time as `"YYYY:MM:DD HH:MM:SS"` (UTC).
fn modified(p: &Path) -> Option<String> {
    let t = std::fs::metadata(p).ok()?.modified().ok()?;
    let secs = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(exif_date(secs))
}

/// Seconds since 1970 as an EXIF-style date (days-to-civil, H. Hinnant's algorithm).
fn exif_date(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}:{m:02}:{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// File names on NTFS compare case-insensitively.
fn same_name(a: &Path, b: &Path) -> bool {
    file_name(a).to_lowercase() == file_name(b).to_lowercase()
}

#[cfg(windows)]
fn is_hidden(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    e.metadata()
        .is_ok_and(|m| m.file_attributes() & (HIDDEN | SYSTEM) != 0)
}

#[cfg(not(windows))]
fn is_hidden(e: &std::fs::DirEntry) -> bool {
    e.file_name().to_string_lossy().starts_with('.')
}

/// Natural, case-insensitive order: runs of digits compare by value ("2" < "10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na = take_digits(&mut a);
                let nb = take_digits(&mut b);
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta
                    .len()
                    .cmp(&tb.len())
                    .then_with(|| ta.cmp(tb))
                    .then_with(|| na.len().cmp(&nb.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
        s.push(c);
        it.next();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec![
            "IMG_10.jpg",
            "img_2.JPG",
            "IMG_1.jpg",
            "IMG_002.jpg",
            "a.png",
            "B.png",
        ];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            [
                "a.png",
                "B.png",
                "IMG_1.jpg",
                "img_2.JPG",
                "IMG_002.jpg",
                "IMG_10.jpg"
            ]
        );
    }

    #[test]
    fn exif_dates_from_seconds() {
        assert_eq!(exif_date(0), "1970:01:01 00:00:00");
        assert_eq!(exif_date(951_782_400), "2000:02:29 00:00:00");
        assert_eq!(exif_date(1_798_761_599), "2026:12:31 23:59:59");
    }

    #[test]
    fn sorted_by_date_then_name_and_current_follows() {
        let mut files: Vec<PathBuf> = ["c.jpg", "a.jpg", "b.jpg", "d.jpg"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let dates = |p: &Path| match p.to_str() {
            Some("a.jpg") => Some("2024:05:01 10:00:00".to_string()),
            Some("b.jpg") => Some("2023:01:01 08:00:00".to_string()),
            Some("c.jpg") | Some("d.jpg") => Some("2024:05:01 10:00:00".to_string()),
            _ => None,
        };
        let current = sort_by_date(&mut files, 0, dates); // "c.jpg" was opened
        let names: Vec<_> = files.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(names, ["b.jpg", "a.jpg", "c.jpg", "d.jpg"]);
        assert_eq!(current, 2);
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        assert_eq!(
            natural_cmp("x99999999999999999999999", "x100000000000000000000000"),
            Ordering::Less
        );
    }

    #[test]
    fn supported_types() {
        assert!(is_supported(Path::new("a.HEIC")));
        assert!(is_supported(Path::new(r"C:\x\clip.mov")));
        assert!(!is_supported(Path::new("notes.txt")));
        assert!(!is_supported(Path::new("noext")));
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("lumita-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn touch(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::write(&p, b"x").unwrap();
            p
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lists_folder_in_order_and_finds_the_photo() {
        let d = TempDir::new("listing");
        for n in ["IMG_10.jpg", "IMG_2.heic", "notes.txt", "clip.mp4"] {
            d.touch(n);
        }
        std::fs::create_dir(d.0.join("sub.jpg")).unwrap();
        let open = d.0.join("img_2.HEIC"); // different case than on disk
        let (files, i) = listing(&open).unwrap();
        let names: Vec<_> = files.iter().map(|p| file_name(p)).collect();
        assert_eq!(names, ["clip.mp4", "IMG_2.heic", "IMG_10.jpg"]);
        assert_eq!(i, 1);
    }

    #[cfg(windows)]
    #[test]
    fn skips_hidden_files_but_keeps_the_opened_one() {
        let d = TempDir::new("hidden");
        let shown = d.touch("a.jpg");
        let hidden = d.touch("b.jpg");
        let status = std::process::Command::new("attrib")
            .arg("+h")
            .arg(&hidden)
            .status()
            .unwrap();
        assert!(status.success());
        let (files, _) = listing(&shown).unwrap();
        assert_eq!(files.len(), 1);
        let (files, i) = listing(&hidden).unwrap();
        assert_eq!(files.len(), 2);
        assert!(same_name(&files[i], &hidden));
    }
}
