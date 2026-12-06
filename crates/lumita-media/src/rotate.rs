//! Lossless rotation (design §5.6): JPEG changes only its EXIF orientation value, never the
//! compressed image; PNG is rotated pixel for pixel (PNG is lossless, and many apps ignore PNG
//! orientation tags). HEIC changes only its rotation property (see `heif_rotate`).

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use crate::Orientation;

/// Where a JPEG's EXIF orientation value lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegOrientation {
    /// Byte offset of the 2-byte value in the file.
    pub offset: usize,
    pub big_endian: bool,
    pub value: Orientation,
}

/// Find the orientation tag (0x0112) in IFD0 of a JPEG's EXIF segment.
pub fn find_jpeg_orientation(bytes: &[u8]) -> Option<JpegOrientation> {
    if bytes.get(0..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        let marker = bytes[i + 1];
        if marker == 0xFF {
            i += 1; // fill byte
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            return None; // image data starts: no EXIF before it
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        let seg = bytes.get(i + 4..i + 2 + len)?;
        if marker == 0xE1 && seg.starts_with(b"Exif\0\0") {
            return ifd0_orientation(&seg[6..]).map(|(off, be, v)| JpegOrientation {
                offset: i + 4 + 6 + off,
                big_endian: be,
                value: v,
            });
        }
        i += 2 + len;
    }
    None
}

/// In a TIFF block: offset of the orientation value, byte order and value.
/// The orientation in a TIFF block's first IFD (TIFF-based RAW files start with one).
pub(crate) fn tiff_ifd0_orientation(tiff: &[u8]) -> Option<Orientation> {
    ifd0_orientation(tiff).map(|(_, _, o)| o)
}

fn ifd0_orientation(tiff: &[u8]) -> Option<(usize, bool, Orientation)> {
    let be = match tiff.get(0..2)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b = [*tiff.get(o)?, *tiff.get(o + 1)?];
        Some(if be {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(o..o + 4)?.try_into().ok()?;
        Some(if be {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for k in 0..count {
        let e = ifd + 2 + k * 12;
        // Tag 0x0112, type SHORT (3), count 1: the value sits in the entry itself.
        if u16_at(e)? == 0x0112 && u16_at(e + 2)? == 3 && u32_at(e + 4)? == 1 {
            return Some((e + 8, be, Orientation::from_exif(u16_at(e + 8)?)));
        }
    }
    None
}

/// Why a file cannot be rotated losslessly (yet).
#[derive(Debug)]
pub enum RotateError {
    /// A JPEG whose EXIF has no orientation tag, an unusual HEIF, RAW, video.
    Unsupported,
    Io(std::io::Error),
    Codec(windows::core::Error),
}

impl From<std::io::Error> for RotateError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<windows::core::Error> for RotateError {
    fn from(e: windows::core::Error) -> Self {
        Self::Codec(e)
    }
}

/// Whether [`rotate`] can turn this file without loss.
pub fn can_rotate(path: &Path) -> bool {
    match ext(path).as_deref() {
        Some("jpg" | "jpeg" | "jpe" | "jfif") => std::fs::read(path).ok().is_some_and(|b| {
            find_jpeg_orientation(&b).is_some()
                || add_jpeg_orientation(&b, Orientation::Normal).is_some()
        }),
        Some("png") => true,
        Some("heic" | "heif" | "hif") => {
            std::fs::read(path).is_ok_and(|b| crate::heif_rotate::rotate(&b, 1).is_some())
        }
        _ => false,
    }
}

fn ext(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// Rotate the photo at `path` by `quarter_turns` clockwise (negative: counter-clockwise), in
/// place. Call only after the original is safe in the revert cache.
///
/// - **JPEG:** the 2-byte orientation value is overwritten in place. A write that small cannot be
///   torn, and the file keeps its identity (NTFS file ID), so nothing else changes.
/// - **PNG:** decoded, turned and encoded again (lossless), written to a temporary file in the
///   same folder and swapped in atomically.
pub fn rotate(path: &Path, quarter_turns: i32) -> Result<Orientation, RotateError> {
    let turns = quarter_turns.rem_euclid(4);
    match ext(path).as_deref() {
        Some("jpg" | "jpeg" | "jpe" | "jfif") => {
            let bytes = std::fs::read(path)?;
            let Some(found) = find_jpeg_orientation(&bytes) else {
                // No orientation tag yet: add one (still lossless; the image data is untouched).
                let o = (0..turns).fold(Orientation::Normal, |o, _| o.rotated_cw());
                let with_tag = add_jpeg_orientation(&bytes, o).ok_or(RotateError::Unsupported)?;
                replace_atomically(path, &with_tag)?;
                return Ok(o);
            };
            let mut o = found.value;
            for _ in 0..turns {
                o = o.rotated_cw();
            }
            let v = o.exif();
            let raw = if found.big_endian {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            };
            let mut f = OpenOptions::new().write(true).open(path)?;
            f.seek(SeekFrom::Start(found.offset as u64))?;
            f.write_all(&raw)?;
            f.sync_all()?;
            Ok(o)
        }
        Some("png") => {
            rotate_png(path, turns as u32)?;
            Ok(Orientation::Normal)
        }
        // libheif applies the rotation when decoding, so the photo reads as upright.
        Some("heic" | "heif" | "hif") => {
            let bytes = std::fs::read(path)?;
            let turned =
                crate::heif_rotate::rotate(&bytes, turns).ok_or(RotateError::Unsupported)?;
            replace_atomically(path, &turned)?;
            Ok(Orientation::Normal)
        }
        _ => Err(RotateError::Unsupported),
    }
}

/// A JPEG without EXIF, with a minimal EXIF segment holding only `o` added after SOI (and after
/// a JFIF APP0, which must come first). `None` if the file already has EXIF (without an
/// orientation tag: adding one to an existing IFD means rewriting it, not supported yet) or is not
/// a JPEG.
pub fn add_jpeg_orientation(bytes: &[u8], o: Orientation) -> Option<Vec<u8>> {
    if bytes.get(0..2)? != [0xFF, 0xD8] {
        return None;
    }
    // Walk the header segments: refuse if EXIF exists; insert after APP0 if that comes first.
    let mut insert_at = 2;
    let mut i = 2;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        let marker = bytes[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        let seg = bytes.get(i + 4..i + 2 + len)?;
        if marker == 0xE1 && seg.starts_with(b"Exif\0\0") {
            return None;
        }
        if marker == 0xE0 && i == 2 {
            insert_at = i + 2 + len;
        }
        i += 2 + len;
    }
    let v = o.exif().to_be_bytes();
    #[rustfmt::skip]
    let app1: [u8; 36] = [
        0xFF, 0xE1, 0x00, 34,
        b'E', b'x', b'i', b'f', 0, 0,
        b'M', b'M', 0x00, 0x2A, 0, 0, 0, 8, // TIFF header, big-endian, IFD0 at 8
        0x00, 0x01,                          // one entry
        0x01, 0x12, 0x00, 0x03, 0, 0, 0, 1, v[0], v[1], 0, 0, // Orientation, SHORT, 1
        0, 0, 0, 0,                          // no next IFD
    ];
    let mut out = Vec::with_capacity(bytes.len() + app1.len());
    out.extend_from_slice(&bytes[..insert_at]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&bytes[insert_at..]);
    Some(out)
}

/// Write `bytes` to a temporary file next to `path` and swap it in atomically.
pub(crate) fn replace_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW};
    use windows::core::{HSTRING, PCWSTR};
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.lumita-tmp"));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let swapped = unsafe {
        ReplaceFileW(
            &HSTRING::from(path.as_os_str()),
            &HSTRING::from(tmp.as_os_str()),
            PCWSTR::null(),
            REPLACEFILE_WRITE_THROUGH,
            None,
            None,
        )
    };
    if let Err(e) = swapped {
        let _ = std::fs::remove_file(&tmp);
        return Err(std::io::Error::other(e));
    }
    Ok(())
}

/// Turn a PNG's pixels and swap the result in atomically. The color profile is kept.
fn rotate_png(path: &Path, turns: u32) -> windows::core::Result<()> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::{HSTRING, Interface, PCWSTR};

    let options = match turns {
        1 => WICBitmapTransformRotate90,
        2 => WICBitmapTransformRotate180,
        3 => WICBitmapTransformRotate270,
        _ => return Ok(()),
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.lumita-tmp"));
    let written = (|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = f.CreateDecoderFromFilename(
            &HSTRING::from(path.as_os_str()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnLoad,
        )?;
        let frame = dec.GetFrame(0)?;
        let mut count = 0;
        frame.GetColorContexts(&mut [], &mut count)?;
        let mut contexts: Vec<Option<IWICColorContext>> =
            (0..count).map(|_| f.CreateColorContext().ok()).collect();
        if count > 0 {
            frame.GetColorContexts(&mut contexts, &mut count)?;
        }
        let rot = f.CreateBitmapFlipRotator()?;
        rot.Initialize(&frame, options)?;
        let (mut w, mut h) = (0, 0);
        rot.GetSize(&mut w, &mut h)?;
        let mut format = frame.GetPixelFormat()?;

        let stream = f.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(tmp.as_os_str()), 0x4000_0000)?; // GENERIC_WRITE
        let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut out = None;
        enc.CreateNewFrame(&mut out, std::ptr::null_mut())?;
        let out = out.ok_or(windows::Win32::Foundation::E_FAIL)?;
        out.Initialize(None)?;
        out.SetSize(w, h)?;
        out.SetPixelFormat(&mut format)?;
        if count > 0 {
            let _ = out.SetColorContexts(&contexts[..count as usize]);
        }
        out.WriteSource(&rot.cast::<IWICBitmapSource>()?, std::ptr::null())?;
        out.Commit()?;
        enc.Commit()?;
        stream.Commit(windows::Win32::System::Com::STGC_DEFAULT)?;
        Ok::<_, windows::core::Error>(())
        // Decoder and stream are released here, before the swap.
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    unsafe {
        let swapped = ReplaceFileW(
            &HSTRING::from(path.as_os_str()),
            &HSTRING::from(tmp.as_os_str()),
            PCWSTR::null(),
            REPLACEFILE_WRITE_THROUGH,
            None,
            None,
        );
        if swapped.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        swapped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::{TempDir, write_test_photo};
    use crate::{Codec, Orientation};

    #[test]
    fn jpeg_rotation_changes_only_two_bytes() {
        let d = TempDir::new("rotate-jpeg");
        let path = d.0.join("cam.jpg");
        write_test_photo(&path, 400, 300, 1, true);
        let before = std::fs::read(&path).unwrap();
        let found = find_jpeg_orientation(&before).unwrap();
        assert_eq!(found.value, Orientation::Normal);
        assert!(can_rotate(&path));

        assert_eq!(rotate(&path, 1).unwrap(), Orientation::Rotate90);
        let after = std::fs::read(&path).unwrap();
        assert_eq!(before.len(), after.len());
        let diff: Vec<usize> = (0..before.len())
            .filter(|&i| before[i] != after[i])
            .collect();
        assert!(
            diff.iter()
                .all(|&i| i == found.offset || i == found.offset + 1),
            "{diff:?}"
        );

        // WIC reads the new orientation; a full turn returns to the original bytes.
        let c = Codec::new().unwrap();
        assert_eq!(c.open(&path).unwrap().orientation, Orientation::Rotate90);
        assert_eq!(rotate(&path, -1).unwrap(), Orientation::Normal);
        rotate(&path, 4).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn jpeg_rotation_composes_with_existing_orientation() {
        let d = TempDir::new("rotate-compose");
        let path = d.0.join("cam.jpg");
        write_test_photo(&path, 40, 30, 6, false);
        assert_eq!(rotate(&path, 1).unwrap(), Orientation::Rotate180);
        assert_eq!(rotate(&path, 2).unwrap(), Orientation::Normal);
    }

    #[test]
    fn jpeg_without_exif_gets_an_orientation_tag() {
        let d = TempDir::new("rotate-noexif");
        let path = d.0.join("edited.jpg");
        write_test_photo(&path, 400, 300, 6, true);
        // Strip the EXIF segment, as many editors and screenshot tools write JPEGs.
        let with_exif = std::fs::read(&path).unwrap();
        let found = find_jpeg_orientation(&with_exif).unwrap();
        let mut i = 2;
        let stripped = loop {
            let len = u16::from_be_bytes([with_exif[i + 2], with_exif[i + 3]]) as usize;
            if (i..i + 2 + len).contains(&found.offset) {
                break [&with_exif[..i], &with_exif[i + 2 + len..]].concat();
            }
            i += 2 + len;
        };
        std::fs::write(&path, &stripped).unwrap();
        assert!(find_jpeg_orientation(&stripped).is_none());
        assert!(can_rotate(&path));

        assert_eq!(rotate(&path, 1).unwrap(), Orientation::Rotate90);
        let c = Codec::new().unwrap();
        assert_eq!(c.open(&path).unwrap().orientation, Orientation::Rotate90);
        let after = std::fs::read(&path).unwrap();
        // Exactly one 36-byte segment was inserted; everything else is unchanged.
        assert_eq!(after.len(), stripped.len() + 36);
        let k = (0..stripped.len())
            .find(|&k| after[k] != stripped[k])
            .unwrap();
        assert_eq!(&after[k + 36..], &stripped[k..], "image data untouched");
        // From now on, the two-byte path applies.
        assert_eq!(rotate(&path, 1).unwrap(), Orientation::Rotate180);
        assert_eq!(std::fs::read(&path).unwrap().len(), after.len());
    }

    #[test]
    fn png_rotates_pixels_losslessly() {
        let d = TempDir::new("rotate-png");
        let path = d.0.join("shot.png");
        write_test_photo(&path, 300, 200, 1, false);
        let c = Codec::new().unwrap();
        let before = {
            let p = c.open(&path).unwrap();
            c.decode_scaled(&p, 300, 200).unwrap()
        };
        rotate(&path, 1).unwrap();
        let p = c.open(&path).unwrap();
        assert_eq!((p.width, p.height), (200, 300));
        let after = c.decode_scaled(&p, 200, 300).unwrap();
        // Quarter turn clockwise: stored (x, y) lands at (h - 1 - y, x).
        for (x, y) in [(0, 0), (299, 0), (150, 100), (299, 199)] {
            assert_eq!(after.pixel(199 - y, x), before.pixel(x, y), "({x},{y})");
        }
        assert!(!d.0.read_dir().unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .contains("lumita-tmp")
        }));
    }

    #[test]
    fn unsupported_types() {
        let d = TempDir::new("rotate-unsupported");
        let path = d.0.join("broken.jpg");
        std::fs::write(&path, b"not a jpeg at all").unwrap();
        assert!(!can_rotate(&path));
        assert!(matches!(rotate(&path, 1), Err(RotateError::Unsupported)));
        assert!(matches!(
            rotate(&d.0.join("clip.mp4"), 1),
            Err(RotateError::Unsupported)
        ));
    }

    #[test]
    fn parser_handles_both_byte_orders_and_garbage() {
        // Minimal big-endian TIFF with one entry: orientation 8.
        let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        tiff.extend([0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 8, 0, 0]);
        tiff.extend([0, 0, 0, 0]);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let len = (2 + 6 + tiff.len()) as u16;
        jpeg.extend(len.to_be_bytes());
        jpeg.extend(b"Exif\0\0");
        jpeg.extend(&tiff);
        jpeg.extend([0xFF, 0xD9]);
        let f = find_jpeg_orientation(&jpeg).unwrap();
        assert!(f.big_endian);
        assert_eq!(f.value, Orientation::Rotate270);
        assert_eq!(&jpeg[f.offset..f.offset + 2], &[0, 8]);
        for cut in 0..jpeg.len() {
            let _ = find_jpeg_orientation(&jpeg[..cut]); // never panics
        }
        assert!(find_jpeg_orientation(b"not a jpeg").is_none());
    }
}
