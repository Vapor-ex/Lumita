//! User settings in `%APPDATA%\Lumita\settings.ini` (design §7): plain `key = value` lines, so the
//! file stays readable and a damaged line only loses that one setting.

use std::path::{Path, PathBuf};

/// The viewer's container behind the photo (design §4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    /// Light frost (acrylic), the default.
    Frost,
    /// Fully clear: the desktop shows around the photo.
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub backdrop: Backdrop,
    /// The one-time "deleting here also deletes from the cloud" notice was shown (design §5.7).
    pub cloud_delete_notice_shown: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            backdrop: Backdrop::Frost,
            cloud_delete_notice_shown: false,
        }
    }
}

impl Settings {
    /// `%APPDATA%\Lumita\settings.ini`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join(r"Lumita\settings.ini"))
    }

    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match (k.trim(), v.trim()) {
                ("backdrop", "frost") => s.backdrop = Backdrop::Frost,
                ("backdrop", "clear") => s.backdrop = Backdrop::Clear,
                ("cloud_delete_notice_shown", v) => s.cloud_delete_notice_shown = v == "true",
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let backdrop = match self.backdrop {
            Backdrop::Frost => "frost",
            Backdrop::Clear => "clear",
        };
        format!(
            "# Lumita settings\nbackdrop = {backdrop}\ncloud_delete_notice_shown = {}\n",
            self.cloud_delete_notice_shown
        )
    }

    /// Missing or unreadable file: defaults.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|t| Self::parse(&t))
            .unwrap_or_default()
    }

    /// Written to a temporary file and renamed, so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("ini.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let s = Settings {
            backdrop: Backdrop::Clear,
            cloud_delete_notice_shown: true,
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(
            Settings::parse(
                "garbage\nbackdrop = sparkly\n backdrop=clear \ncloud_delete_notice_shown=true"
            ),
            s
        );
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("lumita-settings-{}", std::process::id()));
        let path = dir.join("settings.ini");
        assert_eq!(Settings::load(&path), Settings::default());
        let s = Settings {
            backdrop: Backdrop::Clear,
            ..Default::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
