//! HEIC / HEIF through the bundled libheif with libde265 (design §9, #18), so iPhone photos open
//! without Microsoft's paid HEVC extension.
//!
//! `heif.dll` is loaded at run time, the first time a HEIC is opened: JPEG cold starts never pay
//! for it, and Lumita still runs (without HEIC) if the DLL is missing. It is looked for next to
//! `Lumita.exe`, then in `LUMITA_NATIVE_BIN`, then (development builds) in the repository's
//! `vcpkg_installed\x64-windows\bin`.

#![deny(clippy::undocumented_unsafe_blocks)] // FFI: every unsafe block states its invariant

use std::ffi::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

use crate::Image;

#[repr(C)]
#[derive(Clone, Copy)]
struct HeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

impl HeifError {
    fn ok(self) -> Result<(), String> {
        if self.code == 0 {
            Ok(())
        } else if self.message.is_null() {
            Err(format!("libheif error {}", self.code))
        } else {
            // SAFETY: libheif documents `message` as always set to a NUL-terminated static
            // string (never null), valid for the program's lifetime.
            Err(unsafe { std::ffi::CStr::from_ptr(self.message) }
                .to_string_lossy()
                .into_owned())
        }
    }
}

type Ptr = *mut c_void;
const COLORSPACE_RGB: c_int = 1;
const CHROMA_RGB: c_int = 10;
const CHROMA_RGBA: c_int = 11;
const CHANNEL_INTERLEAVED: c_int = 10;
const COMPRESSION_HEVC: c_int = 1;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Api { $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl Api {
            unsafe fn load(h: HMODULE) -> Option<Self> {
                // SAFETY: each name resolves to the libheif export of that name, and the
                // signatures below are libheif 1.x's (Lumita ships the heif.dll they match);
                // a missing export makes `load` return `None` instead.
                Some(Self { $($name: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(
                        GetProcAddress(h, PCSTR(concat!(stringify!($name), "\0").as_ptr()))?,
                    )
                },)* })
            }
        }
    };
}

api! {
    heif_init: fn(Ptr) -> HeifError;
    heif_context_alloc: fn() -> Ptr;
    heif_context_free: fn(Ptr);
    heif_context_read_from_memory_without_copy: fn(Ptr, *const u8, usize, Ptr) -> HeifError;
    heif_context_get_primary_image_handle: fn(Ptr, *mut Ptr) -> HeifError;
    heif_image_handle_release: fn(Ptr);
    heif_image_handle_get_width: fn(Ptr) -> c_int;
    heif_image_handle_get_height: fn(Ptr) -> c_int;
    heif_image_handle_get_number_of_thumbnails: fn(Ptr) -> c_int;
    heif_image_handle_get_list_of_thumbnail_IDs: fn(Ptr, *mut u32, c_int) -> c_int;
    heif_image_handle_get_thumbnail: fn(Ptr, u32, *mut Ptr) -> HeifError;
    heif_image_handle_get_raw_color_profile_size: fn(Ptr) -> usize;
    heif_image_handle_get_raw_color_profile: fn(Ptr, *mut c_void) -> HeifError;
    heif_image_handle_get_list_of_metadata_block_IDs: fn(Ptr, *const c_char, *mut u32, c_int) -> c_int;
    heif_image_handle_get_metadata_size: fn(Ptr, u32) -> usize;
    heif_image_handle_get_metadata: fn(Ptr, u32, *mut c_void) -> HeifError;
    heif_decode_image: fn(Ptr, *mut Ptr, c_int, c_int, Ptr) -> HeifError;
    heif_image_get_plane_readonly2: fn(Ptr, c_int, *mut usize) -> *const u8;
    heif_image_get_plane2: fn(Ptr, c_int, *mut usize) -> *mut u8;
    heif_image_release: fn(Ptr);
    heif_image_get_primary_width: fn(Ptr) -> c_int;
    heif_image_get_primary_height: fn(Ptr) -> c_int;
    heif_image_create: fn(c_int, c_int, c_int, c_int, *mut Ptr) -> HeifError;
    heif_image_add_plane: fn(Ptr, c_int, c_int, c_int, c_int) -> HeifError;
    heif_context_get_encoder_for_format: fn(Ptr, c_int, *mut Ptr) -> HeifError;
    heif_encoder_release: fn(Ptr);
    heif_context_encode_image: fn(Ptr, Ptr, Ptr, Ptr, *mut Ptr) -> HeifError;
    heif_context_write_to_file: fn(Ptr, *const c_char) -> HeifError;
    heif_context_write: fn(Ptr, *mut Writer, *mut c_void) -> HeifError;
    heif_encoder_set_lossy_quality: fn(Ptr, c_int) -> HeifError;
    heif_image_set_raw_color_profile: fn(Ptr, *const c_char, *const c_void, usize) -> HeifError;
    heif_context_add_exif_metadata: fn(Ptr, Ptr, *const c_void, c_int) -> HeifError;
}

/// libheif's `heif_writer`: where an encoded file goes (here, into memory).
#[repr(C)]
struct Writer {
    writer_api_version: c_int,
    write: unsafe extern "C" fn(Ptr, *const c_void, usize, *mut c_void) -> HeifError,
}

/// `heif_writer::write`: append the encoded file to the `Vec<u8>` behind `userdata`.
unsafe extern "C" fn write_to_vec(
    _ctx: Ptr,
    data: *const c_void,
    size: usize,
    userdata: *mut c_void,
) -> HeifError {
    // SAFETY: `userdata` is the `&mut Vec<u8>` that `encode` passed to `heif_context_write`,
    // alive and not otherwise borrowed during that call; libheif hands `size` readable bytes at
    // `data` (null only with size 0).
    unsafe {
        let out = &mut *(userdata as *mut Vec<u8>);
        if size > 0 && !data.is_null() {
            out.extend_from_slice(std::slice::from_raw_parts(data as *const u8, size));
        }
    }
    HeifError {
        code: 0,
        subcode: 0,
        message: c"Success".as_ptr(),
    }
}

// SAFETY: plain function pointers into a DLL that stays loaded for the process's lifetime.
// SAFETY: `Api` holds only function pointers into heif.dll, which stays loaded for the
// process's lifetime (it is never freed); calling them from any thread is allowed by libheif.
unsafe impl Send for Api {}
// SAFETY: as above; the pointers are read-only after loading.
unsafe impl Sync for Api {}

/// Folders searched for native DLLs (libheif, FFmpeg), in order.
pub(crate) fn native_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        out.push(dir);
    }
    if let Some(dir) = std::env::var_os("LUMITA_NATIVE_BIN") {
        out.push(PathBuf::from(dir));
    }
    if cfg!(debug_assertions) {
        out.push(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\vcpkg_installed\x64-windows\bin"),
        );
    }
    out
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let dll = native_dirs()
            .into_iter()
            .map(|d| d.join("heif.dll"))
            .find(|p| p.is_file())?;
        // SAFETY: `dll` is an existing file path; loading it runs its initialisation, which is
        // the point. The search flags keep its dependencies to its own folder and System32.
        unsafe {
            // Load its dependencies (libde265, Kvazaar, dav1d) from the same folder.
            let h = LoadLibraryExW(
                &HSTRING::from(dll.as_os_str()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
            .ok()?;
            let api = Api::load(h)?;
            (api.heif_init)(std::ptr::null_mut()).ok().ok()?;
            Some(api)
        }
    })
    .as_ref()
}

/// Whether HEIC support is available (the DLL was found and loaded).
pub fn available() -> bool {
    api().is_some()
}

/// An opened HEIC/HEIF file: the primary image's handle, nothing decoded yet.
pub struct HeifFile {
    api: &'static Api,
    ctx: Ptr,
    handle: Ptr,
    /// The file's bytes; libheif reads from them without copying.
    _data: Vec<u8>,
}

// SAFETY: a libheif context is used by one thread at a time (the decoder that owns it).
// SAFETY: a libheif context may be used from any thread, just not from two at once; a
// `HeifFile` is owned by one decoder at a time (`&self` methods are not used concurrently:
// `HeifFile` is not `Sync`). The file's bytes it reads from (`_data`) move with it.
unsafe impl Send for HeifFile {}

impl Drop for HeifFile {
    fn drop(&mut self) {
        // SAFETY: `handle` and `ctx` came from libheif in `open` and are released once, here,
        // handle first. `_data` (which the context reads without copying) is dropped after this.
        unsafe {
            (self.api.heif_image_handle_release)(self.handle);
            (self.api.heif_context_free)(self.ctx);
        }
    }
}

/// libheif's RGBA → premultiplied BGRA (HEIC photos are opaque, so alpha is usually 255).
fn to_bgra(api: &Api, img: Ptr) -> Option<Image> {
    // SAFETY: `img` is a decoded image from `heif_decode_image` (interleaved RGBA, 8 bits). The
    // plane is null-checked, and every row read is `w * 4` bytes at `y * stride`, inside the
    // plane libheif allocated for that size; nothing is written.
    unsafe {
        let mut stride = 0usize;
        let plane = (api.heif_image_get_plane_readonly2)(img, CHANNEL_INTERLEAVED, &mut stride);
        if plane.is_null() {
            return None;
        }
        // The plane belongs to `img`; its size comes from the image, not the handle.
        let (w, h) = image_size(api, img)?;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            let row = std::slice::from_raw_parts(plane.add(y * stride), w as usize * 4);
            for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                let a = u32::from(px[3]);
                let pre = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
                let o = (y * w as usize + x) * 4;
                pixels[o..o + 4].copy_from_slice(&[pre(px[2]), pre(px[1]), pre(px[0]), px[3]]);
            }
        }
        Some(Image {
            width: w,
            height: h,
            stride: w * 4,
            pixels,
        })
    }
}

fn image_size(api: &Api, img: Ptr) -> Option<(u32, u32)> {
    // SAFETY: `img` is a valid decoded image; these getters only read its header.
    let (w, h) = unsafe {
        (
            (api.heif_image_get_primary_width)(img),
            (api.heif_image_get_primary_height)(img),
        )
    };
    (w > 0 && h > 0).then_some((w as u32, h as u32))
}

impl HeifFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        let api = api().ok_or("HEIC support (heif.dll) is not installed")?;
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        // SAFETY: the context reads `data` without copying, so `data` moves into the returned
        // `HeifFile` (its heap buffer does not move) and lives as long as the context. On every
        // error path the context is freed before returning.
        unsafe {
            let ctx = (api.heif_context_alloc)();
            let fail = |e: String| {
                (api.heif_context_free)(ctx);
                e
            };
            (api.heif_context_read_from_memory_without_copy)(
                ctx,
                data.as_ptr(),
                data.len(),
                std::ptr::null_mut(),
            )
            .ok()
            .map_err(fail)?;
            let mut handle = std::ptr::null_mut();
            (api.heif_context_get_primary_image_handle)(ctx, &mut handle)
                .ok()
                .map_err(fail)?;
            Ok(Self {
                api,
                ctx,
                handle,
                _data: data,
            })
        }
    }

    /// Size as displayed (libheif applies the file's rotation and mirroring).
    pub fn size(&self) -> (u32, u32) {
        // SAFETY: `self.handle` is valid for `self`'s lifetime; the getters only read it.
        unsafe {
            (
                (self.api.heif_image_handle_get_width)(self.handle).max(0) as u32,
                (self.api.heif_image_handle_get_height)(self.handle).max(0) as u32,
            )
        }
    }

    fn decode_handle(&self, handle: Ptr) -> Result<Image, String> {
        // SAFETY: `handle` belongs to this file's context (the primary image or one of its
        // thumbnails). The decoded image is converted, then released exactly once.
        unsafe {
            let mut img = std::ptr::null_mut();
            (self.api.heif_decode_image)(
                handle,
                &mut img,
                COLORSPACE_RGB,
                CHROMA_RGBA,
                std::ptr::null_mut(),
            )
            .ok()?;
            let out = to_bgra(self.api, img);
            (self.api.heif_image_release)(img);
            out.ok_or_else(|| "no pixels".to_string())
        }
    }

    /// The full image, upright, as premultiplied BGRA.
    pub fn decode(&self) -> Result<Image, String> {
        self.decode_handle(self.handle)
    }

    /// The embedded thumbnail (iPhone: about 320 px), if the file has one.
    pub fn thumbnail(&self) -> Option<Image> {
        // SAFETY: at most one thumbnail ID is written into `id` (count 1); the thumbnail handle
        // is released after decoding.
        unsafe {
            if (self.api.heif_image_handle_get_number_of_thumbnails)(self.handle) < 1 {
                return None;
            }
            let mut id = 0u32;
            (self.api.heif_image_handle_get_list_of_thumbnail_IDs)(self.handle, &mut id, 1);
            let mut th = std::ptr::null_mut();
            (self.api.heif_image_handle_get_thumbnail)(self.handle, id, &mut th)
                .ok()
                .ok()?;
            let img = self.decode_handle(th).ok();
            (self.api.heif_image_handle_release)(th);
            img
        }
    }

    /// The EXIF block as a TIFF structure (without HEIF's 4-byte offset prefix), if any.
    pub fn exif(&self) -> Option<Vec<u8>> {
        // SAFETY: at most one block ID is written into `id`; the block is copied into a buffer
        // of exactly the size libheif reports for it.
        unsafe {
            let mut id = 0u32;
            let n = (self.api.heif_image_handle_get_list_of_metadata_block_IDs)(
                self.handle,
                c"Exif".as_ptr(),
                &mut id,
                1,
            );
            if n < 1 {
                return None;
            }
            let size = (self.api.heif_image_handle_get_metadata_size)(self.handle, id);
            let mut buf = vec![0u8; size];
            (self.api.heif_image_handle_get_metadata)(self.handle, id, buf.as_mut_ptr() as _)
                .ok()
                .ok()?;
            // The block starts with the offset of the TIFF header after these 4 bytes.
            let skip = u32::from_be_bytes(buf.get(..4)?.try_into().ok()?) as usize;
            buf.get(4 + skip..).map(<[u8]>::to_vec)
        }
    }

    /// The embedded ICC profile (iPhone: Display P3), if any.
    pub fn icc_profile(&self) -> Option<Vec<u8>> {
        // SAFETY: the profile is copied into a buffer of exactly the size libheif reports.
        unsafe {
            let n = (self.api.heif_image_handle_get_raw_color_profile_size)(self.handle);
            if n == 0 {
                return None;
            }
            let mut buf = vec![0u8; n];
            (self.api.heif_image_handle_get_raw_color_profile)(self.handle, buf.as_mut_ptr() as _)
                .ok()
                .ok()?;
            Some(buf)
        }
    }
}

/// Encode an (opaque, premultiplied BGRA) image as HEIC with Kvazaar, in memory, at `quality`
/// (0-100), with an EXIF block (a TIFF structure) and an ICC profile if given: saving an edit.
pub fn encode(
    img: &Image,
    quality: u8,
    exif: Option<&[u8]>,
    icc: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let api = api().ok_or("HEIC support (heif.dll) is not installed")?;
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 || img.pixels.len() < img.stride as usize * (h - 1) + w * 4 {
        return Err("empty image".into());
    }
    let mut out: Vec<u8> = Vec::new();
    // SAFETY: the image's plane is allocated by libheif for `w × h` interleaved RGB with a stride
    // of at least `w * 3`, null-checked; each row written is `w * 3` bytes, built from a source
    // row sliced (bounds-checked) out of `img`. Profile and EXIF pointers come from live slices
    // with their own lengths. `out` outlives the write call that appends to it through the
    // writer. The encoder, image and context are released on every path.
    unsafe {
        let ctx = (api.heif_context_alloc)();
        let mut him = std::ptr::null_mut();
        let result = (|| {
            (api.heif_image_create)(w as c_int, h as c_int, COLORSPACE_RGB, CHROMA_RGB, &mut him)
                .ok()?;
            (api.heif_image_add_plane)(him, CHANNEL_INTERLEAVED, w as c_int, h as c_int, 8).ok()?;
            let mut stride = 0usize;
            let plane = (api.heif_image_get_plane2)(him, CHANNEL_INTERLEAVED, &mut stride);
            if plane.is_null() || stride < w * 3 {
                return Err("no plane".to_string());
            }
            for y in 0..h {
                let src = &img.pixels[y * img.stride as usize..][..w * 4];
                let dst = std::slice::from_raw_parts_mut(plane.add(y * stride), w * 3);
                for (d, s) in dst
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0)
                {
                    *d = [s[2], s[1], s[0]];
                }
            }
            if let Some(p) = icc {
                (api.heif_image_set_raw_color_profile)(
                    him,
                    c"prof".as_ptr(),
                    p.as_ptr() as *const c_void,
                    p.len(),
                )
                .ok()?;
            }
            let mut enc = std::ptr::null_mut();
            (api.heif_context_get_encoder_for_format)(ctx, COMPRESSION_HEVC, &mut enc).ok()?;
            let _ = (api.heif_encoder_set_lossy_quality)(enc, c_int::from(quality.min(100)));
            let mut handle = std::ptr::null_mut();
            let r =
                (api.heif_context_encode_image)(ctx, him, enc, std::ptr::null_mut(), &mut handle);
            (api.heif_encoder_release)(enc);
            r.ok()?;
            if let Some(e) = exif.filter(|e| e.len() < i32::MAX as usize) {
                let _ = (api.heif_context_add_exif_metadata)(
                    ctx,
                    handle,
                    e.as_ptr() as *const c_void,
                    e.len() as c_int,
                );
            }
            if !handle.is_null() {
                (api.heif_image_handle_release)(handle);
            }
            let mut writer = Writer {
                writer_api_version: 1,
                write: write_to_vec,
            };
            (api.heif_context_write)(ctx, &mut writer, &mut out as *mut Vec<u8> as *mut c_void).ok()
        })();
        if !him.is_null() {
            (api.heif_image_release)(him);
        }
        (api.heif_context_free)(ctx);
        result?;
    }
    Ok(out)
}

/// Encode RGB pixels as a HEIC file with Kvazaar (tests). `path` must be ASCII.
pub fn encode_rgb(path: &Path, width: u32, height: u32, rgb: &[u8]) -> Result<(), String> {
    let api = api().ok_or("heif.dll not found")?;
    let c_path = std::ffi::CString::new(path.to_str().ok_or("path")?).map_err(|e| e.to_string())?;
    // SAFETY: the image's plane is allocated by libheif for `width × height` RGB with a stride
    // of at least `width * 3`; each row copied is `width * 3` bytes, sliced from `rgb` with
    // bounds checks (a short buffer panics, it is never over-read). The encoder, image and
    // context are released on every path that returns.
    unsafe {
        let ctx = (api.heif_context_alloc)();
        let mut img = std::ptr::null_mut();
        let result = (|| {
            (api.heif_image_create)(
                width as c_int,
                height as c_int,
                COLORSPACE_RGB,
                CHROMA_RGB,
                &mut img,
            )
            .ok()?;
            (api.heif_image_add_plane)(
                img,
                CHANNEL_INTERLEAVED,
                width as c_int,
                height as c_int,
                8,
            )
            .ok()?;
            let mut stride = 0usize;
            let plane = (api.heif_image_get_plane2)(img, CHANNEL_INTERLEAVED, &mut stride);
            for y in 0..height as usize {
                let src = &rgb[y * width as usize * 3..(y + 1) * width as usize * 3];
                std::ptr::copy_nonoverlapping(src.as_ptr(), plane.add(y * stride), src.len());
            }
            let mut enc = std::ptr::null_mut();
            (api.heif_context_get_encoder_for_format)(ctx, COMPRESSION_HEVC, &mut enc).ok()?;
            let r = (api.heif_context_encode_image)(
                ctx,
                img,
                enc,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            (api.heif_encoder_release)(enc);
            r.ok()?;
            (api.heif_context_write_to_file)(ctx, c_path.as_ptr()).ok()
        })();
        if !img.is_null() {
            (api.heif_image_release)(img);
        }
        (api.heif_context_free)(ctx);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heic_round_trip_with_kvazaar_and_libde265() {
        if !available() {
            eprintln!("heif.dll not found: HEIC test skipped (see docs/plan.md, Native libraries)");
            return;
        }
        let dir = std::env::temp_dir().join(format!("lumita-heif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.heic");
        let (w, h) = (256u32, 192u32);
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                rgb[i..i + 3].copy_from_slice(&[
                    (x * 255 / (w - 1)) as u8,
                    (y * 255 / (h - 1)) as u8,
                    96,
                ]);
            }
        }
        encode_rgb(&path, w, h, &rgb).unwrap();

        let f = HeifFile::open(&path).unwrap();
        assert_eq!(f.size(), (w, h));
        let img = f.decode().unwrap();
        assert_eq!((img.width, img.height), (w, h));
        // Lossy HEVC: colors close to the source gradient (BGRA order).
        let [b, g, r, a] = img.pixel(128, 96);
        assert_eq!(a, 255);
        let near = |v: u8, e: u32| (i32::from(v) - e as i32).abs() <= 16;
        assert!(
            near(r, 128 * 255 / 255) && near(g, 96 * 255 / 191) && near(b, 96),
            "{r} {g} {b}"
        );
        assert!(
            f.thumbnail().is_none(),
            "the encoder writes no thumbnail by default"
        );
        drop(f);

        // Through the codec, like any photo: header, screen-size decode, a tile.
        let c = crate::Codec::new().unwrap();
        let p = c.open(&path).unwrap();
        assert_eq!(
            (p.width, p.height, p.container),
            (w, h, crate::Container::Heif)
        );
        let scr = c.decode_scaled(&p, 128, 128).unwrap();
        assert_eq!((scr.width, scr.height), (128, 96));
        let tile = c
            .decode_region(&p, crate::tiles::Rect::new(0, 0, 64, 64))
            .unwrap();
        assert_eq!((tile.width, tile.height), (64, 64));
        assert!(HeifFile::open(&dir.join("missing.heic")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
