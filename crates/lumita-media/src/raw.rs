//! RAW files (design §9, #19): in 0.1 Lumita shows the JPEG preview every camera embeds, which is
//! usually full size; full RAW decoding with LibRaw comes later. LibRaw (`raw_r.dll`, the
//! thread-safe build) is loaded at run time like libheif and FFmpeg.

#![deny(clippy::undocumented_unsafe_blocks)] // FFI: every unsafe block states its invariant

use std::ffi::{c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

use crate::Orientation;

/// RAW extensions, lowercase.
pub const EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "orf", "rw2", "raf", "pef", "srw",
];

pub fn is_raw(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

type P = *mut c_void;
const LIBRAW_IMAGE_JPEG: c_int = 1;

struct Api {
    init: unsafe extern "C" fn(u32) -> P,
    open_buffer: unsafe extern "C" fn(P, *const c_void, usize) -> c_int,
    unpack_thumb: unsafe extern "C" fn(P) -> c_int,
    make_mem_thumb: unsafe extern "C" fn(P, *mut c_int) -> *mut u8,
    clear_mem: unsafe extern "C" fn(*mut u8),
    close: unsafe extern "C" fn(P),
}

// SAFETY: `Api` holds only function pointers into raw_r.dll (LibRaw's thread-safe build), which
// is never unloaded; each LibRaw handle is created and used by one call of `embedded_jpeg`.
unsafe impl Send for Api {}
// SAFETY: as above; the pointers are read-only after loading.
unsafe impl Sync for Api {}

// The transmute targets are the field types of `Api` right below.
#[allow(clippy::missing_transmute_annotations)]
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    // SAFETY: loads raw_r.dll from Lumita's folder and resolves the six exports used, with the
    // signatures of LibRaw's C API (libraw.h); a missing export leaves RAW support off.
    API.get_or_init(|| unsafe {
        let dll = crate::heif::native_dirs()
            .into_iter()
            .map(|d| d.join("raw_r.dll"))
            .find(|p| p.is_file())?;
        let h = LoadLibraryExW(
            &HSTRING::from(dll.as_os_str()),
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
        .ok()?;
        let f = |name: &str| GetProcAddress(h, PCSTR(name.as_ptr()));
        Some(Api {
            init: std::mem::transmute(f("libraw_init\0")?),
            open_buffer: std::mem::transmute(f("libraw_open_buffer\0")?),
            unpack_thumb: std::mem::transmute(f("libraw_unpack_thumb\0")?),
            make_mem_thumb: std::mem::transmute(f("libraw_dcraw_make_mem_thumb\0")?),
            clear_mem: std::mem::transmute(f("libraw_dcraw_clear_mem\0")?),
            close: std::mem::transmute(f("libraw_close\0")?),
        })
    })
    .as_ref()
}

pub fn available() -> bool {
    api().is_some()
}

/// The camera's embedded JPEG preview, as JPEG bytes (decoded by WIC like any JPEG).
pub fn embedded_jpeg(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let api = api().ok_or("RAW support (LibRaw) is not installed")?;
    // SAFETY: the handle lives only inside this block and is closed on every path. `bytes`
    // outlives `open_buffer`'s use of it (LibRaw reads it before `close`). The processed image
    // is read with LibRaw's `libraw_processed_image_t` layout (int type; ushort height, width,
    // colors, bits; uint data_size; data at offset 16), unaligned, and copied out before
    // `clear_mem` frees it.
    unsafe {
        let lr = (api.init)(0);
        if lr.is_null() {
            return Err("LibRaw init failed".into());
        }
        let result = (|| {
            let r = (api.open_buffer)(lr, bytes.as_ptr() as *const c_void, bytes.len());
            if r != 0 {
                return Err(format!("not a RAW file LibRaw can read ({r})"));
            }
            let r = (api.unpack_thumb)(lr);
            if r != 0 {
                return Err(format!("no embedded preview ({r})"));
            }
            let mut err = 0;
            let img = (api.make_mem_thumb)(lr, &mut err);
            if img.is_null() {
                return Err(format!("preview not readable ({err})"));
            }
            // libraw_processed_image_t: type (i32), height, width, colors, bits (u16 each),
            // data_size (u32), then the data.
            let kind = std::ptr::read_unaligned(img as *const c_int);
            let size = std::ptr::read_unaligned(img.add(12) as *const u32) as usize;
            let out = if kind == LIBRAW_IMAGE_JPEG {
                Ok(std::slice::from_raw_parts(img.add(16), size).to_vec())
            } else {
                // A few old cameras embed an uncompressed bitmap; rare enough to skip in 0.1.
                Err("embedded preview is not a JPEG".into())
            };
            (api.clear_mem)(img);
            out
        })();
        (api.close)(lr);
        result
    }
}

/// The orientation of a TIFF-based RAW (DNG, CR2, NEF, ARW, ORF, RW2, PEF, SRW) from its first
/// IFD. The embedded JPEG usually has none of its own. `None` for other containers (CR3, RAF).
pub fn tiff_orientation(bytes: &[u8]) -> Option<Orientation> {
    // Olympus (IIRO) and Panasonic (IIU\0) use their own magic numbers in the TIFF header.
    let mut head = bytes.get(..bytes.len().min(1 << 16))?.to_vec();
    if head.len() >= 4 && (&head[..4] == b"IIRO" || &head[..4] == b"IIU\0") {
        head[2] = 42;
        head[3] = 0;
    }
    crate::rotate::tiff_ifd0_orientation(&head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_extensions() {
        assert!(is_raw(Path::new("IMG_1.CR3")));
        assert!(is_raw(Path::new("x.dng")));
        assert!(!is_raw(Path::new("x.jpg")));
    }

    #[test]
    fn tiff_orientation_from_header() {
        // Little-endian TIFF, IFD0 with orientation 6.
        let mut t = b"II\x2a\0\x08\0\0\0\x01\0".to_vec();
        t.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(tiff_orientation(&t), Some(Orientation::Rotate90));
        let mut rw2 = t.clone();
        rw2[..4].copy_from_slice(b"IIU\0");
        assert_eq!(tiff_orientation(&rw2), Some(Orientation::Rotate90));
        assert_eq!(tiff_orientation(b"ftypcrx "), None);
    }

    #[test]
    fn not_a_raw_file() {
        if !available() {
            eprintln!("raw_r.dll not found: RAW test skipped");
            return;
        }
        assert!(embedded_jpeg(b"definitely not a raw file").is_err());
    }

    /// With `LUMITA_TEST_RAW=<path to a camera RAW>`: the preview decodes through the codec.
    #[test]
    fn real_raw_file_if_given() {
        let Some(path) = std::env::var_os("LUMITA_TEST_RAW") else {
            return;
        };
        let c = crate::Codec::new().unwrap();
        let p = c.open(Path::new(&path)).unwrap();
        println!("{} × {}, {:?}", p.width, p.height, p.orientation);
        let img = c.decode_screen(&p, 1600, 1200).unwrap();
        assert!(img.width >= 400);
    }
}
