//! Photo details for the info panel (design §5.5, #24): camera, lens, exposure and place, read
//! from EXIF through WIC. Values are kept raw (numbers), and formatted for display separately.

use windows::Win32::Graphics::Imaging::IWICMetadataQueryReader;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::*;
use windows::core::HSTRING;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens: Option<String>,
    /// Seconds.
    pub exposure_time: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    /// Millimetres.
    pub focal_length: Option<f64>,
    /// Decimal degrees, north and east positive.
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

/// EXIF paths in a JPEG (APP1) and in TIFF-based files (TIFF, DNG and most RAW).
const ROOTS: [&str; 2] = ["/app1/ifd", "/ifd"];

enum Value {
    Text(String),
    Int(u64),
    Rational(f64),
    Rationals(Vec<f64>),
}

/// A rational packed by WIC into 64 bits: numerator low, denominator high.
fn rational(v: u64) -> Option<f64> {
    let (n, d) = (v as u32, (v >> 32) as u32);
    (d != 0).then(|| f64::from(n) / f64::from(d))
}

fn read(q: &IWICMetadataQueryReader, path: &str) -> Option<Value> {
    unsafe {
        let mut v = PROPVARIANT::default();
        q.GetMetadataByName(&HSTRING::from(path), &mut v).ok()?;
        let raw = &v.Anonymous.Anonymous;
        let vt = raw.vt;
        let a = &raw.Anonymous;
        match vt {
            VT_LPSTR if !a.pszVal.is_null() => {
                let s = a.pszVal.to_string().ok()?;
                let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
                (!s.is_empty()).then(|| Value::Text(s.to_string()))
            }
            VT_UI2 => Some(Value::Int(u64::from(a.uiVal))),
            VT_UI4 => Some(Value::Int(u64::from(a.ulVal))),
            VT_UI8 => rational(a.uhVal).map(Value::Rational),
            v if v.0 == VT_VECTOR.0 | VT_UI8.0 => {
                let c = &a.cauh;
                let items = std::slice::from_raw_parts(c.pElems, c.cElems as usize);
                Some(Value::Rationals(
                    items.iter().filter_map(|&x| rational(x)).collect(),
                ))
            }
            _ => None,
        }
    }
}

fn text(q: &IWICMetadataQueryReader, tag: &str) -> Option<String> {
    ROOTS
        .iter()
        .find_map(|r| match read(q, &format!("{r}{tag}")) {
            Some(Value::Text(s)) => Some(s),
            _ => None,
        })
}

fn number(q: &IWICMetadataQueryReader, tag: &str) -> Option<f64> {
    ROOTS
        .iter()
        .find_map(|r| match read(q, &format!("{r}{tag}")) {
            Some(Value::Rational(x)) => Some(x),
            Some(Value::Int(n)) => Some(n as f64),
            Some(Value::Rationals(v)) => v.first().copied(),
            _ => None,
        })
}

/// Degrees from EXIF's (degrees, minutes, seconds) and a reference letter.
fn coordinate(dms: &[f64], reference: Option<&str>, negative: &str) -> Option<f64> {
    let [d, m, s] = dms else { return None };
    let deg = d + m / 60.0 + s / 3600.0;
    Some(if reference == Some(negative) {
        -deg
    } else {
        deg
    })
}

fn gps(q: &IWICMetadataQueryReader, axis: &str, negative: &str) -> Option<f64> {
    let (ref_tag, val_tag) = if axis == "lat" { (1, 2) } else { (3, 4) };
    ROOTS.iter().find_map(|r| {
        let reference = match read(q, &format!("{r}/gps/{{ushort={ref_tag}}}")) {
            Some(Value::Text(s)) => Some(s),
            _ => None,
        };
        match read(q, &format!("{r}/gps/{{ushort={val_tag}}}")) {
            Some(Value::Rationals(v)) => coordinate(&v, reference.as_deref(), negative),
            _ => None,
        }
    })
}

/// Read the details from a frame's metadata.
pub(crate) fn read_info(q: &IWICMetadataQueryReader) -> Info {
    Info {
        camera_make: text(q, "/{ushort=271}"),
        camera_model: text(q, "/{ushort=272}"),
        lens: text(q, "/exif/{ushort=42036}"),
        exposure_time: number(q, "/exif/{ushort=33434}"),
        f_number: number(q, "/exif/{ushort=33437}"),
        iso: number(q, "/exif/{ushort=34855}").map(|x| x as u32),
        focal_length: number(q, "/exif/{ushort=37386}"),
        latitude: gps(q, "lat", "S"),
        longitude: gps(q, "lon", "W"),
    }
}

impl Info {
    /// "Apple iPhone 15 Pro": the make is left out when the model already names it.
    pub fn camera(&self) -> Option<String> {
        match (&self.camera_make, &self.camera_model) {
            (Some(make), Some(model)) => {
                let brand = make.split_whitespace().next().unwrap_or("");
                if model.to_lowercase().starts_with(&brand.to_lowercase()) {
                    Some(model.clone())
                } else {
                    Some(format!("{make} {model}"))
                }
            }
            (None, Some(m)) | (Some(m), None) => Some(m.clone()),
            (None, None) => None,
        }
    }

    /// "ƒ/1.8 · 1/120 s · ISO 50 · 6.9 mm", from what is known.
    pub fn exposure(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(f) = self.f_number {
            parts.push(format!("ƒ/{}", trim(f, 1)));
        }
        if let Some(t) = self.exposure_time {
            parts.push(if t >= 1.0 || t <= 0.0 {
                format!("{} s", trim(t, 1))
            } else {
                format!("1/{} s", (1.0 / t).round())
            });
        }
        if let Some(iso) = self.iso {
            parts.push(format!("ISO {iso}"));
        }
        if let Some(mm) = self.focal_length {
            parts.push(format!("{} mm", trim(mm, 1)));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// A number with at most `decimals` decimals and no trailing zeros.
fn trim(x: f64, decimals: usize) -> String {
    let s = format!("{x:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rationals_unpack() {
        assert_eq!(rational((10u64 << 32) | 18), Some(1.8));
        assert_eq!(rational(5), None);
    }

    #[test]
    fn coordinates() {
        let v = coordinate(&[35.0, 0.0, 36.0], Some("N"), "S").unwrap();
        assert!((v - 35.01).abs() < 1e-9);
        assert!(coordinate(&[122.0, 30.0, 0.0], Some("W"), "W").unwrap() < 0.0);
        assert_eq!(coordinate(&[1.0, 2.0], Some("N"), "S"), None);
    }

    #[test]
    fn display_strings() {
        let i = Info {
            camera_make: Some("Apple".into()),
            camera_model: Some("iPhone 15 Pro".into()),
            f_number: Some(1.78),
            exposure_time: Some(1.0 / 120.0),
            iso: Some(50),
            focal_length: Some(6.86),
            ..Default::default()
        };
        assert_eq!(i.camera().as_deref(), Some("Apple iPhone 15 Pro"));
        assert_eq!(
            i.exposure().as_deref(),
            Some("ƒ/1.8 · 1/120 s · ISO 50 · 6.9 mm")
        );
        let canon = Info {
            camera_make: Some("Canon".into()),
            camera_model: Some("Canon EOS R6".into()),
            exposure_time: Some(2.0),
            ..Default::default()
        };
        assert_eq!(canon.camera().as_deref(), Some("Canon EOS R6"));
        assert_eq!(canon.exposure().as_deref(), Some("2 s"));
        assert_eq!(Info::default().exposure(), None);
    }
}

/// The date taken (`"YYYY:MM:DD HH:MM:SS"`) from a raw EXIF TIFF block, such as HEIC's: Exif
/// DateTimeOriginal, else the IFD0 DateTime.
pub(crate) fn tiff_date_taken(tiff: &[u8]) -> Option<String> {
    let be = match tiff.get(0..2)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(o..o + 2)?.try_into().ok()?;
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
    // (tag → entry offset) in the IFD at `ifd`.
    let entry = |ifd: usize, tag: u16| -> Option<usize> {
        let n = usize::from(u16_at(ifd)?);
        (0..n)
            .map(|k| ifd + 2 + k * 12)
            .find(|&e| u16_at(e) == Some(tag))
    };
    let ascii = |e: usize| -> Option<String> {
        let count = u32_at(e + 4)? as usize;
        if u16_at(e + 2)? != 2 || count < 19 {
            return None;
        }
        let at = u32_at(e + 8)? as usize;
        let s = std::str::from_utf8(tiff.get(at..at + 19)?).ok()?;
        (!s.starts_with("0000") && !s.starts_with(' ')).then(|| s.to_string())
    };
    let ifd0 = u32_at(4)? as usize;
    let original = entry(ifd0, 0x8769)
        .and_then(|e| u32_at(e + 8))
        .and_then(|exif| entry(exif as usize, 0x9003))
        .and_then(ascii);
    original.or_else(|| entry(ifd0, 0x0132).and_then(ascii))
}

#[cfg(test)]
mod tiff_date_tests {
    #[test]
    fn date_from_exif_ifd() {
        // Big-endian: IFD0 at 8 with one entry (ExifIFD → 26); Exif IFD with DateTimeOriginal
        // pointing at the string at 44.
        let mut t = b"MM\0\x2a\0\0\0\x08".to_vec();
        t.extend([0, 1, 0x87, 0x69, 0, 4, 0, 0, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0]);
        t.extend([0, 1, 0x90, 0x03, 0, 2, 0, 0, 0, 20, 0, 0, 0, 44, 0, 0, 0, 0]);
        t.extend(b"2024:08:03 14:32:05\0");
        assert_eq!(
            super::tiff_date_taken(&t).as_deref(),
            Some("2024:08:03 14:32:05")
        );
        assert_eq!(super::tiff_date_taken(b"junk"), None);
    }
}
