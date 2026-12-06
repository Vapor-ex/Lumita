//! Saving an edited photo (design §5.6): the original is decoded whole and upright in its own
//! color space, the edit is rendered at full resolution ([`crate::edit::render`]), and the result
//! is encoded with the original's metadata carried over ([`crate::exif`]). Crop and adjustments
//! re-encode once, from the original, never from an earlier edit.
//!
//! | Original | Saved as |
//! |---|---|
//! | JPEG | JPEG (quality 0.92) |
//! | HEIC / HEIF | HEIC (Kvazaar) |
//! | PNG | PNG |
//! | anything else (RAW, WebP, TIFF…) | a JPEG copy only |

use std::path::{Path, PathBuf};

use crate::edit::{self, Edit};
use crate::exif::{self, Carried};
use crate::{Codec, Container, Image};

/// What an edit can be saved as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Heic,
    Png,
}

impl Format {
    /// The format a photo is saved in place as, judged by its name; `None` if Lumita cannot
    /// write that format (it is saved as a JPEG copy instead).
    pub fn in_place(path: &Path) -> Option<Format> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "jpe" | "jfif" => Some(Format::Jpeg),
            "heic" | "heif" | "hif" => Some(Format::Heic),
            "png" => Some(Format::Png),
            _ => None,
        }
    }

    /// The format of a copy: the original's if Lumita can write it, else JPEG.
    pub fn for_copy(path: &Path) -> Format {
        Self::in_place(path).unwrap_or(Format::Jpeg)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Jpeg => "jpg",
            Format::Heic => "heic",
            Format::Png => "png",
        }
    }
}

/// An original, ready to save edits from.
pub struct Source {
    /// Every pixel, upright, in the photo's own color space.
    pub image: Image,
    meta: Carried,
}

fn is_heif(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["heic", "heif", "hif"]
            .iter()
            .any(|x| x.eq_ignore_ascii_case(e))
    })
}

/// Read and decode the original at `path` (seconds for a large HEIC; run it off the UI thread).
pub fn load(codec: &Codec, path: &Path) -> Result<Source, String> {
    if is_heif(path) {
        let f = crate::heif::HeifFile::open(path)?;
        let image = f.decode()?;
        return Ok(Source {
            image,
            meta: Carried {
                exif: f.exif(),
                xmp: None,
                icc: f.icc_profile(),
            },
        });
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let photo = codec.open(path).map_err(|e| e.to_string())?;
    let image = codec.decode_original(&photo).map_err(|e| e.to_string())?;
    let meta = if photo.container == Container::Jpeg {
        // A RAW file's pixels come from its embedded JPEG; so does its metadata.
        let jpeg = if crate::raw::is_raw(path) {
            crate::raw::embedded_jpeg(&bytes).unwrap_or_default()
        } else {
            bytes
        };
        let mut m = exif::from_jpeg(&jpeg);
        if m.icc.is_none() {
            m.icc = codec.profile_bytes(&photo);
        }
        m
    } else {
        Carried {
            icc: codec.profile_bytes(&photo),
            ..Carried::default()
        }
    };
    Ok(Source { image, meta })
}

/// The edited photo, encoded as `format` with the original's metadata.
pub fn encode(codec: &Codec, src: &Source, e: &Edit, format: Format) -> Result<Vec<u8>, String> {
    let img = edit::render(&src.image, e, e.crop, u32::MAX, u32::MAX);
    let meta = Carried {
        exif: src
            .meta
            .exif
            .as_deref()
            .and_then(|t| exif::for_edited(t, img.width, img.height)),
        xmp: src.meta.xmp.as_deref().map(exif::xmp_for_edited),
        icc: src.meta.icc.clone(),
    };
    match format {
        Format::Jpeg => {
            let bytes = codec
                .encode(&img, false, 0.92, None)
                .map_err(|e| e.to_string())?;
            exif::into_jpeg(&bytes, &meta).ok_or_else(|| "could not add metadata".to_string())
        }
        Format::Png => codec
            .encode(&img, true, 0.0, meta.icc.as_deref())
            .map_err(|e| e.to_string()),
        Format::Heic => crate::heif::encode(&img, 88, meta.exif.as_deref(), meta.icc.as_deref()),
    }
}

/// Replace the photo at `path` with `bytes`, atomically: a crash or a full disk never leaves a
/// half-written photo.
pub fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::rotate::replace_atomically(path, bytes)
}

/// Write a new file (a copy); fails rather than overwrite an existing one.
pub fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    if written.is_err() {
        drop(f);
        let _ = std::fs::remove_file(path);
    }
    written
}

/// A free name next to `path` for an edited copy: `IMG_1234 (edited).jpg`, then
/// `IMG_1234 (edited 2).jpg` and so on.
pub fn copy_name(path: &Path, format: Format, label: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let dir = path.parent().unwrap_or(Path::new("."));
    let ext = format.extension();
    let first = dir.join(format!("{stem} ({label}).{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem} ({label} {n}).{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Crop;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumita-export-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn gradient(w: u32, h: u32) -> Image {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend([(x * 255 / w) as u8, (y * 255 / h) as u8, 128, 255]);
            }
        }
        Image {
            width: w,
            height: h,
            stride: w * 4,
            pixels,
        }
    }

    fn p3() -> Vec<u8> {
        crate::color::matrix_profile("Display P3", crate::color::DISPLAY_P3, 2.2)
    }

    fn half_crop() -> Edit {
        Edit {
            crop: Crop {
                x: 0.0,
                y: 0.0,
                w: 0.5,
                h: 1.0,
            },
            ..Edit::default()
        }
    }

    #[test]
    fn names_of_copies() {
        let d = temp("names");
        let p = d.join("IMG_1.HEIC");
        assert_eq!(
            copy_name(&p, Format::Jpeg, "edited"),
            d.join("IMG_1 (edited).jpg")
        );
        std::fs::write(d.join("IMG_1 (edited).jpg"), b"x").unwrap();
        assert_eq!(
            copy_name(&p, Format::Jpeg, "edited"),
            d.join("IMG_1 (edited 2).jpg")
        );
        assert_eq!(Format::in_place(&p), Some(Format::Heic));
        assert_eq!(Format::in_place(Path::new("a.cr3")), None);
        assert_eq!(Format::for_copy(Path::new("a.webp")), Format::Jpeg);
        assert!(write_new(&d.join("IMG_1 (edited).jpg"), b"y").is_err());
        assert_eq!(std::fs::read(d.join("IMG_1 (edited).jpg")).unwrap(), b"x");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A camera-like JPEG (EXIF with orientation 6 and a date, a P3 profile) is cropped and saved
    /// in place: the pixels come out upright, the date and profile survive, the orientation is 1.
    #[test]
    fn jpeg_edit_keeps_metadata_and_saves_upright() {
        let d = temp("jpeg");
        let c = Codec::new().unwrap();
        let encoded = c.encode(&gradient(64, 48), false, 0.95, None).unwrap();
        let m = Carried {
            exif: Some(crate::exif::tests::sample_exif(true)),
            xmp: None,
            icc: Some(p3()),
        };
        let path = d.join("cam.jpg");
        std::fs::write(&path, exif::into_jpeg(&encoded, &m).unwrap()).unwrap();

        let src = load(&c, &path).unwrap();
        // Orientation 6: stored 64 × 48, upright 48 × 64.
        assert_eq!((src.image.width, src.image.height), (48, 64));
        let out = encode(&c, &src, &half_crop(), Format::Jpeg).unwrap();
        replace(&path, &out).unwrap();

        let p = c.open(&path).unwrap();
        assert_eq!(p.orientation, crate::Orientation::Normal);
        assert_eq!((p.width, p.height), (24, 64));
        assert_eq!(p.date_taken().as_deref(), Some("2024:06:01 12:34:56"));
        let back = exif::from_jpeg(&std::fs::read(&path).unwrap());
        assert_eq!(back.icc, Some(p3()), "the profile is carried");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn png_edit_keeps_its_profile() {
        let d = temp("png");
        let c = Codec::new().unwrap();
        let path = d.join("shot.png");
        std::fs::write(
            &path,
            c.encode(&gradient(40, 30), true, 0.0, Some(&p3())).unwrap(),
        )
        .unwrap();
        assert!(
            c.open(&path).unwrap().has_profile(),
            "the test PNG has a profile"
        );
        let src = load(&c, &path).unwrap();
        let mut e = Edit::default();
        e.rotate_left();
        let out = encode(&c, &src, &e, Format::Png).unwrap();
        replace(&path, &out).unwrap();
        let p = c.open(&path).unwrap();
        assert_eq!((p.width, p.height), (30, 40));
        assert!(p.has_profile());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn heic_edit_keeps_metadata() {
        if !crate::heif::available() {
            eprintln!("heif.dll not found: HEIC test skipped");
            return;
        }
        let d = temp("heic");
        let c = Codec::new().unwrap();
        let path = d.join("IMG_0001.HEIC");
        let exif_block = crate::exif::tests::sample_exif(false);
        let bytes =
            crate::heif::encode(&gradient(64, 48), 90, Some(&exif_block), Some(&p3())).unwrap();
        std::fs::write(&path, bytes).unwrap();

        let src = load(&c, &path).unwrap();
        assert_eq!((src.image.width, src.image.height), (64, 48));
        let out = encode(&c, &src, &half_crop(), Format::Heic).unwrap();
        replace(&path, &out).unwrap();

        let f = crate::heif::HeifFile::open(&path).unwrap();
        assert_eq!(f.size(), (32, 48));
        assert_eq!(f.icc_profile(), Some(p3()));
        let tiff = f.exif().unwrap();
        assert_eq!(
            crate::metadata::tiff_date_taken(&tiff).as_deref(),
            Some("2024:06:01 12:34:56")
        );
        drop(f);
        let p = c.open(&path).unwrap();
        assert_eq!(p.date_taken().as_deref(), Some("2024:06:01 12:34:56"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
