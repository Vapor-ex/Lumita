//! Delete to the Recycle Bin, with Undo (design §5.7).
//!
//! Files go through `IFileOperation`, the same operation Explorer uses, so they land in the
//! Recycle Bin with their original location recorded. A progress sink captures each recycled
//! item, so Undo restores exactly those items, not whatever happens to have the same name.

#![allow(clippy::too_many_arguments)] // COM callback signatures

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::CloudFilters::{
    CF_SYNC_PROVIDER_STATUS, CF_SYNC_ROOT_INFO_PROVIDER, CfGetSyncRootInfoByPath,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result};
use windows_core::{ComObject, implement};

/// Whether deleting from this location goes to a Recycle Bin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bin {
    /// Fixed drives, including external hard disks.
    Available,
    /// Network shares and removable media (USB sticks, SD cards): deleting is permanent, so the
    /// viewer asks first.
    Missing,
}

/// Whether `path`'s drive has a Recycle Bin.
pub fn recycle_bin_for(path: &Path) -> Bin {
    let mut root = [0u16; 261];
    unsafe {
        if GetVolumePathNameW(&HSTRING::from(path.as_os_str()), &mut root).is_err() {
            return Bin::Missing;
        }
        if GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_FIXED {
            Bin::Available
        } else {
            Bin::Missing
        }
    }
}

/// The cloud sync app that owns `path` (for example "iCloud" or "OneDrive"), if it lies in a
/// cloud sync root. Deleting there also deletes from the cloud, so the first delete says so once.
pub fn cloud_provider(path: &Path) -> Option<String> {
    // CF_SYNC_ROOT_PROVIDER_INFO: status, provider name (256), provider version (256).
    #[repr(C)]
    struct ProviderInfo {
        status: CF_SYNC_PROVIDER_STATUS,
        name: [u16; 256],
        version: [u16; 256],
    }
    let mut info = ProviderInfo {
        status: CF_SYNC_PROVIDER_STATUS(0),
        name: [0; 256],
        version: [0; 256],
    };
    unsafe {
        CfGetSyncRootInfoByPath(
            &HSTRING::from(path.as_os_str()),
            CF_SYNC_ROOT_INFO_PROVIDER,
            &mut info as *mut _ as *mut _,
            size_of::<ProviderInfo>() as u32,
            None,
        )
        .ok()?;
    }
    let end = info.name.iter().position(|&c| c == 0).unwrap_or(256);
    Some(String::from_utf16_lossy(&info.name[..end])).filter(|n| !n.is_empty())
}

/// The video half of an iPhone Live Photo next to `photo` (same name, `.mov`), if any. Matching
/// by Apple's content identifier comes with metadata reading (0.3); same name covers files
/// copied from an iPhone.
pub fn live_photo_partner(photo: &Path) -> Option<PathBuf> {
    let ext = photo.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "heic" | "heif" | "jpg" | "jpeg") {
        return None;
    }
    let dir = photo.parent()?;
    let stem = photo.file_stem()?;
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .find_map(|e| {
            let p = e.path();
            let is_mov = p
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("mov"));
            let same = p.file_stem().is_some_and(|s| {
                s.to_string_lossy()
                    .eq_ignore_ascii_case(&stem.to_string_lossy())
            });
            (is_mov && same).then_some(p)
        })
}

/// One file sent to the Recycle Bin, as needed to undo it.
pub struct Deleted {
    pub original: PathBuf,
    /// The item inside the Recycle Bin.
    recycled: IShellItem,
}

/// The result of [`delete`]: what went to the Recycle Bin, and what could not be deleted.
pub struct Deletion {
    pub deleted: Vec<Deleted>,
    pub failed: Vec<PathBuf>,
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    deleted: RefCell<Vec<(PathBuf, IShellItem)>>,
    failed: RefCell<Vec<PathBuf>>,
}

fn path_of(item: &IShellItem) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PostDeleteItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        hr: HRESULT,
        recycled: Ref<IShellItem>,
    ) -> Result<()> {
        let original = item.as_ref().and_then(path_of).unwrap_or_default();
        match (hr.is_ok(), recycled.as_ref()) {
            (true, Some(r)) => self.deleted.borrow_mut().push((original, r.clone())),
            // Deleted permanently after the user accepted the warning, or failed.
            (true, None) => {}
            (false, _) => self.failed.borrow_mut().push(original),
        }
        Ok(())
    }
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

fn file_operation(owner: Option<HWND>) -> Result<IFileOperation> {
    unsafe {
        // The shell's file operations want a single-threaded apartment; the UI thread has one.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        if let Some(h) = owner {
            op.SetOwnerWindow(h)?;
        }
        Ok(op)
    }
}

fn item(path: &Path) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) }
}

/// Send `paths` to the Recycle Bin. No confirmation, no progress UI; but if Windows cannot recycle
/// a file (too large for the bin, or no bin), it warns before deleting permanently, so nothing is
/// ever lost silently. `owner` parents that warning.
pub fn delete(paths: &[PathBuf], owner: Option<HWND>) -> Result<Deletion> {
    let op = file_operation(owner)?;
    let sink = ComObject::new(Sink {
        deleted: RefCell::new(Vec::new()),
        failed: RefCell::new(Vec::new()),
    });
    let sink_interface: IFileOperationProgressSink = sink.to_interface();
    unsafe {
        op.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOFX_RECYCLEONDELETE
                | FOF_NOCONFIRMATION
                | FOF_WANTNUKEWARNING
                | FOF_SILENT
                | FOF_NOERRORUI,
        )?;
        let cookie = op.Advise(&sink_interface)?;
        for p in paths {
            op.DeleteItem(&item(p)?, None)?;
        }
        let result = op.PerformOperations();
        let _ = op.Unadvise(cookie);
        // Aborted (for example the user declined a permanent delete): report what happened.
        if let Err(e) = &result
            && e.code() != windows::Win32::Foundation::E_ABORT
            && e.code() != HRESULT::from_win32(windows::Win32::Foundation::ERROR_CANCELLED.0)
        {
            result?;
        }
    }
    let deleted = sink
        .deleted
        .take()
        .into_iter()
        .map(|(original, recycled)| Deleted { original, recycled })
        .collect();
    Ok(Deletion {
        deleted,
        failed: sink.failed.take(),
    })
}

/// Restore files from the Recycle Bin to where they were (the Undo toast).
pub fn undo(deleted: &[Deleted], owner: Option<HWND>) -> Result<()> {
    let op = file_operation(owner)?;
    unsafe {
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI)?;
        for d in deleted {
            let folder = item(d.original.parent().unwrap_or(Path::new(".")))?;
            let name = d
                .original
                .file_name()
                .map(HSTRING::from)
                .unwrap_or_default();
            op.MoveItem(&d.recycled, &folder, &name, None)?;
        }
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() {
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumita-delete-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn recycle_and_undo_restores_the_same_file() {
        let dir = temp("undo");
        let photo = dir.join("IMG_0001.HEIC");
        let video = dir.join("IMG_0001.MOV");
        std::fs::write(&photo, b"photo bytes").unwrap();
        std::fs::write(&video, b"video bytes").unwrap();
        if recycle_bin_for(&photo) == Bin::Missing {
            return; // temp folder not on a fixed drive (unusual CI setup)
        }
        assert_eq!(live_photo_partner(&photo).as_deref(), Some(video.as_path()));

        let r = delete(&[photo.clone(), video.clone()], None).unwrap();
        assert!(r.failed.is_empty());
        assert_eq!(r.deleted.len(), 2);
        assert!(!photo.exists() && !video.exists());
        for d in &r.deleted {
            let inside = path_of(&d.recycled).expect("recycled item has a path");
            assert!(inside.exists(), "{inside:?} should be in the Recycle Bin");
        }

        undo(&r.deleted, None).unwrap();
        assert_eq!(std::fs::read(&photo).unwrap(), b"photo bytes");
        assert_eq!(std::fs::read(&video).unwrap(), b"video bytes");
        for d in &r.deleted {
            let inside = path_of(&d.recycled);
            assert!(
                inside.is_none_or(|p| !p.exists()),
                "left in the Recycle Bin"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(delete(&[PathBuf::from(r"C:\no\such\file.jpg")], None).is_err());
    }

    #[test]
    fn local_temp_is_not_a_cloud_folder() {
        assert_eq!(cloud_provider(&std::env::temp_dir()), None);
    }

    #[test]
    fn system_drive_has_a_recycle_bin() {
        assert_eq!(recycle_bin_for(Path::new(r"C:\Windows")), Bin::Available);
        assert_eq!(
            recycle_bin_for(Path::new(r"\\server\share\x.jpg")),
            Bin::Missing
        );
    }

    #[test]
    fn live_photo_partner_only_for_photos() {
        let dir = temp("pair");
        std::fs::write(dir.join("a.mov"), b"").unwrap();
        std::fs::write(dir.join("a.mp4"), b"").unwrap();
        assert!(live_photo_partner(&dir.join("A.jpg")).is_some());
        assert!(live_photo_partner(&dir.join("a.png")).is_none());
        assert!(live_photo_partner(&dir.join("b.heic")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Prints the cloud provider of the user's iCloud Photos / OneDrive folders, if present.
    #[test]
    #[ignore]
    fn print_cloud_providers() {
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        for p in [
            home.join(r"Pictures\iCloud Photos\Photos"),
            home.join(r"Pictures\iCloud Photos"),
            PathBuf::from(r"E:\iCloudDrive"),
            home.join("OneDrive"),
        ] {
            println!("{p:?}: {:?}", cloud_provider(&p));
        }
    }
}
