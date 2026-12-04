//! Cloud files (iCloud, OneDrive) that are not on this PC: Lumita never reads them just to show a
//! thumbnail (reading downloads the whole file). Windows asks the cloud provider for a thumbnail
//! instead, the same one Explorer shows.

use std::os::windows::fs::MetadataExt;
use std::path::Path;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
};
use windows::core::{HSTRING, Result};

use crate::Image;

// FILE_ATTRIBUTE_OFFLINE, _RECALL_ON_OPEN, _RECALL_ON_DATA_ACCESS.
const NOT_LOCAL: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

/// Whether the file's content is in the cloud only (reading it would download it).
pub fn is_cloud_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & NOT_LOCAL != 0)
}

/// The shell's thumbnail for `path`, about `px` on its longer side, upright, as premultiplied
/// BGRA. Never an icon: fails if Windows has no thumbnail.
pub fn thumbnail(path: &Path, px: u32) -> Result<Image> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // The shell's parser wants backslashes.
        let name = path.to_string_lossy().replace('/', "\\");
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(name), None)?;
        let size = SIZE {
            cx: px as i32,
            cy: px as i32,
        };
        let hbm = factory.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)?;
        let obj = HGDIOBJ(hbm.0);
        let result = (|| {
            let mut bm = BITMAP::default();
            if GetObjectW(
                obj,
                size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut _),
            ) == 0
            {
                return Err(windows::core::Error::from_thread());
            }
            let (w, h) = (bm.bmWidth.unsigned_abs(), bm.bmHeight.unsigned_abs());
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let dc = GetDC(None);
            let lines = GetDIBits(
                dc,
                hbm,
                0,
                h,
                Some(pixels.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            if lines == 0 {
                return Err(windows::core::Error::from_thread());
            }
            // Thumbnails of photos are opaque; some providers leave alpha at 0.
            if pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                for p in pixels.as_chunks_mut::<4>().0 {
                    p[3] = 255;
                }
            }
            Ok(Image {
                width: w,
                height: h,
                stride: w * 4,
                pixels,
            })
        })();
        let _ = DeleteObject(obj);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_files_are_not_cloud_only_and_have_shell_thumbnails() {
        let d = crate::decode::tests::TempDir::new("shell-thumb");
        let p = d.0.join("photo.jpg");
        crate::decode::tests::write_test_photo(&p, 400, 300, 1, true);
        assert!(!is_cloud_only(&p));
        assert!(!is_cloud_only(&d.0.join("missing.jpg")));
        let t = thumbnail(&p, 128).unwrap();
        assert!(
            t.width >= 64 && t.width <= 400,
            "{} × {}",
            t.width,
            t.height
        );
        assert!(t.width > t.height, "landscape kept");
    }
}
