//! File-type registration for the unpackaged install (design §14, #27): the installer runs
//! `Lumita.exe --register` (and `--unregister` on removal). Everything is per user, under
//! `HKEY_CURRENT_USER`, so no administrator rights are needed.
//!
//! What is written:
//! - ProgIDs `Lumita.Image` and `Lumita.Video` with an open command and icon;
//! - each type's `OpenWithProgids`, so Lumita appears in "Open with";
//! - `Applications\Lumita.exe` with its supported types;
//! - `Software\Lumita\Capabilities` and an entry in `RegisteredApplications`, which is what makes
//!   Lumita appear in Settings → Default apps.
//!
//! Lumita never makes itself the default: Windows rightly reserves that for the user (onboarding,
//! #53, opens the Default apps page instead).

use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::{HSTRING, PCWSTR};

/// The name in Settings → Default apps.
pub const APP_NAME: &str = "Lumita Photos";
const APP_DESCRIPTION: &str = "A calm, local photo viewer and library.";
const IMAGE_PROGID: &str = "Lumita.Image";
const VIDEO_PROGID: &str = "Lumita.Video";

/// Photo types offered for "Open with" and Default apps.
pub const IMAGE_TYPES: &[&str] = &[
    ".jpg", ".jpeg", ".jpe", ".jfif", ".png", ".gif", ".bmp", ".tif", ".tiff", ".webp", ".heic",
    ".heif", ".avif", ".dng", ".cr2", ".cr3", ".nef", ".arw", ".orf", ".rw2", ".raf",
];
pub const VIDEO_TYPES: &[&str] = &[".mp4", ".mov", ".m4v"];

/// Where the keys go. [`Hive::user`] is the real location; tests use a scratch key.
pub struct Hive {
    /// `Software\Classes`.
    pub classes: String,
    /// `Software\Lumita`.
    pub app: String,
    /// `Software\RegisteredApplications`.
    pub registered_apps: String,
}

impl Hive {
    pub fn user() -> Self {
        Self {
            classes: r"Software\Classes".into(),
            app: r"Software\Lumita".into(),
            registered_apps: r"Software\RegisteredApplications".into(),
        }
    }

    fn real(&self) -> bool {
        self.classes == r"Software\Classes"
    }
}

fn check(e: WIN32_ERROR) -> windows::core::Result<()> {
    if e == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(e.to_hresult().into())
    }
}

/// Set a string value (`name` empty: the key's default value) under HKCU\`key`.
fn set(key: &str, name: &str, value: &str) -> windows::core::Result<()> {
    let mut data: Vec<u16> = value.encode_utf16().collect();
    data.push(0);
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    let name = HSTRING::from(name);
    unsafe {
        check(RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            if name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(name.as_ptr())
            },
            REG_SZ.0,
            Some(bytes.as_ptr() as *const _),
            bytes.len() as u32,
        ))
    }
}

/// An empty `REG_NONE` value, as `OpenWithProgids` expects.
fn set_none(key: &str, name: &str) -> windows::core::Result<()> {
    unsafe {
        check(RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_NONE.0,
            None,
            0,
        ))
    }
}

fn delete_tree(key: &str) -> windows::core::Result<()> {
    let e = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
    if e == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        check(e)
    }
}

fn delete_value(key: &str, name: &str) -> windows::core::Result<()> {
    let e =
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
    if e == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        check(e)
    }
}

fn progid(ext: &str) -> &'static str {
    if VIDEO_TYPES.contains(&ext) {
        VIDEO_PROGID
    } else {
        IMAGE_PROGID
    }
}

/// Register Lumita at `exe` for its file types.
pub fn register(exe: &Path, hive: &Hive) -> windows::core::Result<()> {
    let exe = exe.display().to_string();
    let open = format!("\"{exe}\" \"%1\"");
    let icon = format!("\"{exe}\",0");
    let c = &hive.classes;
    for (id, friendly) in [
        (IMAGE_PROGID, "Lumita image"),
        (VIDEO_PROGID, "Lumita video"),
    ] {
        set(&format!(r"{c}\{id}"), "", friendly)?;
        set(&format!(r"{c}\{id}"), "FriendlyTypeName", friendly)?;
        set(&format!(r"{c}\{id}\DefaultIcon"), "", &icon)?;
        set(&format!(r"{c}\{id}\shell\open\command"), "", &open)?;
    }
    let apps = format!(r"{c}\Applications\Lumita.exe");
    set(&apps, "FriendlyAppName", APP_NAME)?;
    set(&format!(r"{apps}\DefaultIcon"), "", &icon)?;
    set(&format!(r"{apps}\shell\open\command"), "", &open)?;

    let caps = format!(r"{}\Capabilities", hive.app);
    set(&caps, "ApplicationName", APP_NAME)?;
    set(&caps, "ApplicationDescription", APP_DESCRIPTION)?;
    set(&caps, "ApplicationIcon", &icon)?;
    for ext in IMAGE_TYPES.iter().chain(VIDEO_TYPES) {
        set_none(&format!(r"{c}\{ext}\OpenWithProgids"), progid(ext))?;
        set(&format!(r"{apps}\SupportedTypes"), ext, "")?;
        set(&format!(r"{caps}\FileAssociations"), ext, progid(ext))?;
    }
    set(&hive.registered_apps, APP_NAME, &caps)?;
    if hive.real() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    Ok(())
}

/// Remove everything [`register`] wrote. Other apps' entries for the same types are untouched.
pub fn unregister(hive: &Hive) -> windows::core::Result<()> {
    let c = &hive.classes;
    for ext in IMAGE_TYPES.iter().chain(VIDEO_TYPES) {
        delete_value(&format!(r"{c}\{ext}\OpenWithProgids"), progid(ext))?;
    }
    delete_tree(&format!(r"{c}\{IMAGE_PROGID}"))?;
    delete_tree(&format!(r"{c}\{VIDEO_PROGID}"))?;
    delete_tree(&format!(r"{c}\Applications\Lumita.exe"))?;
    delete_tree(&format!(r"{}\Capabilities", hive.app))?;
    delete_value(&hive.registered_apps, APP_NAME)?;
    if hive.real() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    Ok(())
}

/// The Settings page where the user makes Lumita the default for each type (onboarding, #53).
pub fn default_apps_uri() -> String {
    format!(
        "ms-settings:defaultapps?registeredAppUser={}",
        APP_NAME.replace(' ', "%20")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(key: &str, name: &str) -> Option<String> {
        let mut buf = [0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let name = HSTRING::from(name);
        let e = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                if name.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(name.as_ptr())
                },
                RRF_RT_REG_SZ | RRF_RT_REG_NONE,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut len),
            )
        };
        (e == ERROR_SUCCESS).then(|| {
            let n = (len as usize / 2).saturating_sub(1);
            String::from_utf16_lossy(&buf[..n.min(buf.len())])
        })
    }

    /// A scratch hive under HKCU\Software\LumitaTest-<pid>, deleted afterwards.
    struct Scratch(String, Hive);
    impl Scratch {
        fn new() -> Self {
            let root = format!(r"Software\LumitaTest-{}", std::process::id());
            let hive = Hive {
                classes: format!(r"{root}\Classes"),
                app: format!(r"{root}\Lumita"),
                registered_apps: format!(r"{root}\RegisteredApplications"),
            };
            Self(root, hive)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = delete_tree(&self.0);
        }
    }

    #[test]
    fn register_and_unregister() {
        let s = Scratch::new();
        let h = &s.1;
        // Another app's entry for .jpg must survive.
        set_none(&format!(r"{}\.jpg\OpenWithProgids", h.classes), "Other.App").unwrap();

        register(Path::new(r"C:\Program Files\Lumita\Lumita.exe"), h).unwrap();
        let cmd = read(
            &format!(r"{}\Lumita.Image\shell\open\command", h.classes),
            "",
        );
        assert_eq!(
            cmd.as_deref(),
            Some(r#""C:\Program Files\Lumita\Lumita.exe" "%1""#)
        );
        assert_eq!(
            read(
                &format!(r"{}\Capabilities\FileAssociations", h.app),
                ".heic"
            )
            .as_deref(),
            Some("Lumita.Image")
        );
        assert_eq!(
            read(&format!(r"{}\Capabilities\FileAssociations", h.app), ".mov").as_deref(),
            Some("Lumita.Video")
        );
        assert_eq!(
            read(&h.registered_apps, APP_NAME).as_deref(),
            Some(format!(r"{}\Capabilities", h.app).as_str())
        );
        assert!(
            read(
                &format!(r"{}\.jpg\OpenWithProgids", h.classes),
                "Lumita.Image"
            )
            .is_some()
        );

        // Registering twice is harmless.
        register(Path::new(r"C:\Program Files\Lumita\Lumita.exe"), h).unwrap();

        unregister(h).unwrap();
        assert!(
            read(
                &format!(r"{}\Lumita.Image\shell\open\command", h.classes),
                ""
            )
            .is_none()
        );
        assert!(read(&h.registered_apps, APP_NAME).is_none());
        assert!(
            read(
                &format!(r"{}\.jpg\OpenWithProgids", h.classes),
                "Lumita.Image"
            )
            .is_none()
        );
        assert!(read(&format!(r"{}\.jpg\OpenWithProgids", h.classes), "Other.App").is_some());
        // Unregistering twice is harmless too.
        unregister(h).unwrap();
    }

    #[test]
    fn default_apps_link() {
        assert_eq!(
            default_apps_uri(),
            "ms-settings:defaultapps?registeredAppUser=Lumita%20Photos"
        );
    }

    #[test]
    fn types_match_the_folder_filter() {
        for ext in IMAGE_TYPES.iter().chain(VIDEO_TYPES) {
            let p = std::path::PathBuf::from(format!("x{ext}"));
            assert!(crate::folder::is_supported(&p), "{ext}");
        }
    }
}
