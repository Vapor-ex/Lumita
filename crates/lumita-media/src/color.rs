//! Color management (design §9): photos with an embedded profile, such as iPhone's Display P3,
//! are converted to the display's profile. Photos without a profile are treated as sRGB; when
//! the display is sRGB too, no conversion runs at all.

use std::path::Path;

use windows::Win32::Graphics::Imaging::*;
use windows::core::{HSTRING, Result};

/// EXIF color space value for sRGB.
const EXIF_SRGB: u32 = 1;

/// The embedded ICC profile of a frame, if it has one. EXIF "sRGB" tags count as no profile.
pub(crate) fn embedded_profile(
    f: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Option<IWICColorContext> {
    unsafe {
        let mut count = 0;
        frame.GetColorContexts(&mut [], &mut count).ok()?;
        if count == 0 {
            return None;
        }
        let mut ctxs: Vec<Option<IWICColorContext>> =
            (0..count).map(|_| f.CreateColorContext().ok()).collect();
        frame.GetColorContexts(&mut ctxs, &mut count).ok()?;
        ctxs.into_iter()
            .flatten()
            .find(|c| c.GetType().is_ok_and(|t| t == WICColorContextProfile))
    }
}

/// sRGB, the assumed color space of photos without a profile.
pub(crate) fn srgb(f: &IWICImagingFactory) -> Result<IWICColorContext> {
    unsafe {
        let c = f.CreateColorContext()?;
        c.InitializeFromExifColorSpace(EXIF_SRGB)?;
        Ok(c)
    }
}

/// A display profile from an ICC file (as Windows reports it for a monitor).
pub(crate) fn from_file(f: &IWICImagingFactory, path: &Path) -> Result<IWICColorContext> {
    unsafe {
        let c = f.CreateColorContext()?;
        c.InitializeFromFilename(&HSTRING::from(path.as_os_str()))?;
        Ok(c)
    }
}

/// A display profile from ICC bytes.
pub(crate) fn from_bytes(f: &IWICImagingFactory, icc: &[u8]) -> Result<IWICColorContext> {
    unsafe {
        let c = f.CreateColorContext()?;
        c.InitializeFromMemory(icc)?;
        Ok(c)
    }
}

/// Build a minimal ICC v2 RGB display profile (matrix + gamma curves), for tests and for
/// well-known spaces such as Display P3 when no profile file is at hand.
///
/// `colorants` are the red, green and blue XYZ columns adapted to D50.
pub fn matrix_profile(description: &str, colorants: [[f64; 3]; 3], gamma: f64) -> Vec<u8> {
    let mut desc = b"desc\0\0\0\0".to_vec();
    desc.extend((description.len() as u32 + 1).to_be_bytes());
    desc.extend(description.as_bytes());
    desc.push(0);
    desc.extend([0u8; 4 + 4 + 2 + 1 + 67]); // no Unicode or ScriptCode description
    let curv = {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend(1u32.to_be_bytes());
        t.extend(((gamma * 256.0).round() as u16).to_be_bytes());
        t
    };
    assemble(&[
        (b"desc", desc),
        (b"wtpt", xyz(D50)),
        (b"rXYZ", xyz(colorants[0])),
        (b"gXYZ", xyz(colorants[1])),
        (b"bXYZ", xyz(colorants[2])),
        (b"rTRC", curv.clone()),
        (b"gTRC", curv.clone()),
        (b"bTRC", curv),
        (b"cprt", b"text\0\0\0\0none\0".to_vec()),
    ])
}

/// The D50 white point of the profile connection space.
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// An ICC s15Fixed16 number.
fn s15(v: f64) -> [u8; 4] {
    ((v * 65536.0).round() as i32).to_be_bytes()
}

/// An ICC XYZ tag.
fn xyz(v: [f64; 3]) -> Vec<u8> {
    let mut t = b"XYZ \0\0\0\0".to_vec();
    for c in v {
        t.extend(s15(c));
    }
    t
}

/// Lay out a version 2.1 RGB display profile: 128-byte header, tag table, padded tag data.
fn assemble(tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let table_len = 4 + 12 * tags.len();
    let mut offset = 128 + table_len;
    let mut table = (tags.len() as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    for (sig, body) in tags {
        let padded = body.len().next_multiple_of(4);
        table.extend(*sig);
        table.extend((offset as u32).to_be_bytes());
        table.extend((body.len() as u32).to_be_bytes());
        data.extend(body);
        data.resize(data.len() + padded - body.len(), 0);
        offset += padded;
    }
    let size = 128 + table.len() + data.len();
    let mut h = Vec::with_capacity(size);
    h.extend((size as u32).to_be_bytes());
    h.extend([0u8; 4]); // CMM
    h.extend(0x0210_0000u32.to_be_bytes()); // version 2.1
    h.extend(b"mntrRGB XYZ ");
    h.extend([0u8; 12]); // date
    h.extend(b"acsp");
    h.extend([0u8; 4 + 4 + 4 + 4 + 8]); // platform, flags, manufacturer, model, attributes
    h.extend(0u32.to_be_bytes()); // perceptual intent
    for c in D50 {
        h.extend(s15(c));
    }
    h.extend([0u8; 4 + 16 + 28]); // creator, id, reserved
    debug_assert_eq!(h.len(), 128);
    h.extend(table);
    h.extend(data);
    h
}

/// Display P3 colorants (D50-adapted), as in Apple's profile; with gamma 2.2 standing in for
/// the sRGB curve, close enough for tests.
pub const DISPLAY_P3: [[f64; 3]; 3] = [
    [0.5151, 0.2412, -0.0011],
    [0.2920, 0.6922, 0.0419],
    [0.1571, 0.0666, 0.7841],
];

/// sRGB colorants (D50-adapted).
pub const SRGB: [[f64; 3]; 3] = [
    [0.4361, 0.2225, 0.0139],
    [0.3851, 0.7169, 0.0971],
    [0.1431, 0.0606, 0.7141],
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::TempDir;
    use crate::{Codec, Image};
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};

    /// Write a solid-color PNG or JPEG, optionally with an embedded ICC profile.
    fn write_solid(path: &Path, rgb: [u8; 3], icc: Option<&[u8]>) {
        write_solid_sized(path, rgb, icc, 64, 48);
    }

    fn write_solid_sized(path: &Path, rgb: [u8; 3], icc: Option<&[u8]>, w: u32, h: u32) {
        let _codec = Codec::new().unwrap(); // initializes COM on this thread
        unsafe {
            let f: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let png = path.extension().is_some_and(|e| e == "png");
            let stream = f.CreateStream().unwrap();
            stream
                .InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)
                .unwrap();
            let fmt = if png {
                GUID_ContainerFormatPng
            } else {
                GUID_ContainerFormatJpeg
            };
            let enc = f.CreateEncoder(&fmt, std::ptr::null()).unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())
                .unwrap();
            let frame = frame.unwrap();
            frame.Initialize(None).unwrap();
            frame.SetSize(w, h).unwrap();
            let mut pf = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut pf).unwrap();
            if let Some(icc) = icc {
                let c = from_bytes(&f, icc).unwrap();
                frame.SetColorContexts(&[Some(c)]).unwrap();
            }
            let stride = (w * 3).next_multiple_of(4);
            let mut buf = vec![0u8; (stride * h) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = (y * stride + x * 3) as usize;
                    buf[i..i + 3].copy_from_slice(&[rgb[2], rgb[1], rgb[0]]);
                }
            }
            frame.WritePixels(h, stride, &buf).unwrap();
            frame.Commit().unwrap();
            enc.Commit().unwrap();
        }
    }

    fn center_rgb(img: &Image) -> [i32; 3] {
        let [b, g, r, _] = img.pixel(img.width / 2, img.height / 2);
        [r as i32, g as i32, b as i32]
    }

    fn decode(c: &Codec, path: &Path) -> (bool, [i32; 3]) {
        let p = c.open(path).unwrap();
        let img = c.decode_scaled(&p, 64, 48).unwrap();
        (p.has_profile(), center_rgb(&img))
    }

    fn p3() -> Vec<u8> {
        matrix_profile("Display P3 (test)", DISPLAY_P3, 2.2)
    }

    /// Shaped like the compact sRGB profile some Apple apps embed in PNGs: a version 2.1
    /// header, but a version 4 'mluc' description and 'para' tone curves (one curve shared by
    /// all three channels). Windows' color engine rejects it as invalid.
    fn v2_header_with_v4_tags() -> Vec<u8> {
        let text: Vec<u8> = "sRGB".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut desc = b"mluc\0\0\0\0".to_vec();
        desc.extend(1u32.to_be_bytes()); // one record
        desc.extend(12u32.to_be_bytes()); // record size
        desc.extend(b"enUS");
        desc.extend((text.len() as u32).to_be_bytes());
        desc.extend(28u32.to_be_bytes()); // text offset from the start of the tag
        desc.extend(text);
        let mut para = b"para\0\0\0\0".to_vec();
        para.extend(3u16.to_be_bytes()); // sRGB-shaped: (aX + b)^g above d, else cX
        para.extend([0u8; 2]);
        for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
            para.extend(s15(v));
        }
        assemble(&[
            (b"desc", desc),
            (b"cprt", b"text\0\0\0\0none\0".to_vec()),
            (b"wtpt", xyz(D50)),
            (b"rXYZ", xyz(SRGB[0])),
            (b"gXYZ", xyz(SRGB[1])),
            (b"bXYZ", xyz(SRGB[2])),
            (b"rTRC", para.clone()),
            (b"gTRC", para.clone()),
            (b"bTRC", para),
        ])
    }

    #[test]
    fn profile_windows_rejects_still_shows_as_srgb() {
        let d = TempDir::new("v2v4");
        let path = d.0.join("apple-app.png");
        write_solid(&path, [200, 100, 50], Some(&v2_header_with_v4_tags()));
        let c = Codec::new().unwrap();
        let p = c.open(&path).unwrap();
        assert!(p.has_profile());
        for img in [
            c.decode_scaled(&p, 64, 48).unwrap(),
            c.decode_screen(&p, 64, 48).unwrap(),
        ] {
            let [r, g, b] = center_rgb(&img);
            assert!(
                (r - 200).abs() <= 3 && (g - 100).abs() <= 3 && (b - 50).abs() <= 3,
                "{r} {g} {b}"
            );
        }
    }

    #[test]
    fn display_p3_photo_on_srgb_display() {
        let d = TempDir::new("p3");
        let path = d.0.join("iphone.png");
        write_solid(&path, [200, 100, 50], Some(&p3()));
        let c = Codec::new().unwrap();
        let (has, [r, g, b]) = decode(&c, &path);
        assert!(has);
        // P3 (200, 100, 50) is a more saturated orange than sRGB can show: about (215, 95, 27).
        assert!((208..=222).contains(&r), "{r} {g} {b}");
        assert!((88..=102).contains(&g), "{r} {g} {b}");
        assert!(b < 45, "{r} {g} {b}");
    }

    #[test]
    fn grey_stays_grey() {
        let d = TempDir::new("grey");
        let path = d.0.join("grey.png");
        write_solid(&path, [128, 128, 128], Some(&p3()));
        let (_, [r, g, b]) = decode(&Codec::new().unwrap(), &path);
        assert!((r - g).abs() <= 3 && (g - b).abs() <= 3, "{r} {g} {b}");
    }

    #[test]
    fn srgb_photo_on_srgb_display_is_untouched() {
        let d = TempDir::new("srgb");
        let path = d.0.join("plain.png");
        write_solid(&path, [200, 100, 50], None);
        let (has, rgb) = decode(&Codec::new().unwrap(), &path);
        assert!(!has);
        assert_eq!(rgb, [200, 100, 50]);
    }

    #[test]
    fn srgb_photo_on_wide_gamut_display() {
        let d = TempDir::new("widedisplay");
        let path = d.0.join("plain.png");
        write_solid(&path, [200, 100, 50], None);
        let mut c = Codec::new().unwrap();
        c.set_display_profile_bytes(Some(&p3())).unwrap();
        let (_, [r, g, _]) = decode(&c, &path);
        // On a P3 display, the same sRGB orange needs less saturated values.
        assert!(r < 200 && g > 100, "{r} {g}");
    }

    #[test]
    fn jpeg_carries_its_profile() {
        let d = TempDir::new("p3jpeg");
        let path = d.0.join("iphone.jpg");
        write_solid(&path, [200, 100, 50], Some(&p3()));
        let (has, [r, _, _]) = decode(&Codec::new().unwrap(), &path);
        assert!(has);
        assert!(r > 205, "{r}");
    }

    #[test]
    fn display_profile_from_windows_srgb_file() {
        let file =
            Path::new(r"C:\Windows\System32\spool\drivers\color\sRGB Color Space Profile.icm");
        if !file.exists() {
            return;
        }
        let d = TempDir::new("srgbfile");
        let path = d.0.join("iphone.png");
        write_solid(&path, [200, 100, 50], Some(&p3()));
        let mut c = Codec::new().unwrap();
        c.set_display_profile(Some(file)).unwrap();
        let (_, [r, g, _]) = decode(&c, &path);
        assert!(
            (208..=222).contains(&r) && (88..=102).contains(&g),
            "{r} {g}"
        );
    }

    /// Timing check, run by hand: `cargo test -p lumita-media --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn color_conversion_cost() {
        let d = TempDir::new("p3bench");
        let (p3_path, plain) = (d.0.join("p3.jpg"), d.0.join("plain.jpg"));
        write_solid_sized(&p3_path, [200, 100, 50], Some(&p3()), 4032, 3024);
        write_solid_sized(&plain, [200, 100, 50], None, 4032, 3024);
        let c = Codec::new().unwrap();
        let time = |path: &Path| {
            let p = c.open(path).unwrap();
            let t = std::time::Instant::now();
            for _ in 0..5 {
                drop(c.decode_screen(&p, 1664, 1248).unwrap());
            }
            t.elapsed().as_secs_f64() * 1000.0 / 5.0
        };
        let (a, b) = (time(&plain), time(&p3_path));
        println!("decode_screen 12 MP: sRGB {a:.1} ms, Display P3 -> sRGB {b:.1} ms");
    }

    #[test]
    fn generated_profile_is_well_formed() {
        let icc = matrix_profile("x", SRGB, 2.2);
        assert_eq!(
            u32::from_be_bytes(icc[0..4].try_into().unwrap()) as usize,
            icc.len()
        );
        assert_eq!(&icc[36..40], b"acsp");
        assert_eq!(icc.len() % 4, 0);
    }
}
