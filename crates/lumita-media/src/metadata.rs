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

    /// "37.7749° N, 122.4194° W" (place names come with the library, 0.3).
    pub fn location(&self) -> Option<String> {
        let (lat, lon) = (self.latitude?, self.longitude?);
        Some(format!(
            "{:.4}° {}, {:.4}° {}",
            lat.abs(),
            if lat < 0.0 { 'S' } else { 'N' },
            lon.abs(),
            if lon < 0.0 { 'W' } else { 'E' }
        ))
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
    let t = Tiff::new(tiff)?;
    let date = |e: usize| {
        let s = t.text(e)?;
        (s.len() >= 19 && !s.starts_with("0000") && !s.starts_with(' '))
            .then(|| s[..19].to_string())
    };
    let original = t
        .sub_ifd(t.ifd0, 0x8769)
        .and_then(|exif| t.entry(exif, 0x9003))
        .and_then(date);
    original.or_else(|| t.entry(t.ifd0, 0x0132).and_then(date))
}

/// The details for the info panel from a raw EXIF TIFF block (HEIC, whose metadata WIC cannot
/// read): the same tags [`read_info`] reads through WIC.
pub(crate) fn tiff_info(tiff: &[u8]) -> Info {
    let Some(t) = Tiff::new(tiff) else {
        return Info::default();
    };
    let ifd0 = t.ifd0;
    let exif = t.sub_ifd(ifd0, 0x8769);
    let gps = t.sub_ifd(ifd0, 0x8825);
    let at = |ifd: Option<usize>, tag: u16| ifd.and_then(|i| t.entry(i, tag));
    let gps_degrees = |value: u16, reference: u16, negative: &str| {
        let dms = t.rationals(at(gps, value)?)?;
        let r = at(gps, reference).and_then(|e| t.text(e));
        coordinate(&dms, r.as_deref(), negative)
    };
    Info {
        camera_make: at(Some(ifd0), 0x010F).and_then(|e| t.text(e)),
        camera_model: at(Some(ifd0), 0x0110).and_then(|e| t.text(e)),
        lens: at(exif, 0xA434).and_then(|e| t.text(e)),
        exposure_time: at(exif, 0x829A).and_then(|e| t.number(e)),
        f_number: at(exif, 0x829D).and_then(|e| t.number(e)),
        iso: at(exif, 0x8827).and_then(|e| t.number(e)).map(|x| x as u32),
        focal_length: at(exif, 0x920A).and_then(|e| t.number(e)),
        latitude: gps_degrees(2, 1, "S"),
        longitude: gps_degrees(4, 3, "W"),
    }
}

/// A TIFF structure (EXIF) read directly: entries, text, numbers.
struct Tiff<'a> {
    b: &'a [u8],
    be: bool,
    ifd0: usize,
}

impl<'a> Tiff<'a> {
    fn new(b: &'a [u8]) -> Option<Self> {
        let be = match b.get(0..2)? {
            b"MM" => true,
            b"II" => false,
            _ => return None,
        };
        let mut t = Self { b, be, ifd0: 0 };
        t.ifd0 = t.u32(4)? as usize;
        Some(t)
    }

    fn u16(&self, o: usize) -> Option<u16> {
        let b: [u8; 2] = self.b.get(o..o + 2)?.try_into().ok()?;
        Some(if self.be {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32(&self, o: usize) -> Option<u32> {
        let b: [u8; 4] = self.b.get(o..o + 4)?.try_into().ok()?;
        Some(if self.be {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    /// The entry (its offset) for `tag` in the IFD at `ifd`.
    fn entry(&self, ifd: usize, tag: u16) -> Option<usize> {
        let n = usize::from(self.u16(ifd)?);
        (0..n)
            .map(|k| ifd + 2 + k * 12)
            .find(|&e| self.u16(e) == Some(tag))
    }

    /// The IFD an entry points to (Exif, GPS).
    fn sub_ifd(&self, ifd: usize, tag: u16) -> Option<usize> {
        self.entry(ifd, tag)
            .and_then(|e| self.u32(e + 8))
            .map(|o| o as usize)
    }

    /// Where an entry's values are: inline when they fit in 4 bytes.
    fn data(&self, e: usize, size: usize) -> Option<usize> {
        if size <= 4 {
            Some(e + 8)
        } else {
            self.u32(e + 8).map(|o| o as usize)
        }
    }

    /// ASCII (type 2), without the trailing NULs and spaces.
    fn text(&self, e: usize) -> Option<String> {
        let count = self.u32(e + 4)? as usize;
        if self.u16(e + 2)? != 2 || count == 0 {
            return None;
        }
        let at = self.data(e, count)?;
        let raw = self.b.get(at..at + count)?;
        let s = String::from_utf8_lossy(raw);
        let s = s.trim_end_matches(['\0', ' ']).trim();
        (!s.is_empty()).then(|| s.to_string())
    }

    /// The first value of a SHORT, LONG, RATIONAL or SRATIONAL entry.
    fn number(&self, e: usize) -> Option<f64> {
        match self.u16(e + 2)? {
            3 => self.u16(e + 8).map(f64::from),
            4 => self.u32(e + 8).map(f64::from),
            5 | 10 => self.rationals(e)?.first().copied(),
            _ => None,
        }
    }

    /// All values of a RATIONAL entry (GPS degrees, minutes, seconds).
    fn rationals(&self, e: usize) -> Option<Vec<f64>> {
        let kind = self.u16(e + 2)?;
        if kind != 5 && kind != 10 {
            return None;
        }
        let count = self.u32(e + 4)? as usize;
        let at = self.data(e, count * 8)?;
        (0..count)
            .map(|k| {
                let (n, d) = (self.u32(at + k * 8)?, self.u32(at + k * 8 + 4)?);
                let (n, d) = if kind == 10 {
                    (f64::from(n as i32), f64::from(d as i32))
                } else {
                    (f64::from(n), f64::from(d))
                };
                (d != 0.0).then_some(n / d)
            })
            .collect()
    }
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

#[cfg(test)]
mod tiff_info_tests {
    #[test]
    fn camera_exposure_and_place_from_tiff() {
        // Little-endian: IFD0 (Make, Model, ExifIFD, GPSIFD), Exif IFD (FNumber, ISO), GPS IFD
        // (lat ref/lat, lon ref/lon). Offsets are laid out by hand below.
        let mut t = vec![0u8; 400];
        t[..8].copy_from_slice(b"II\x2a\0\x08\0\0\0");
        let put16 =
            |t: &mut Vec<u8>, o: usize, v: u16| t[o..o + 2].copy_from_slice(&v.to_le_bytes());
        let put32 =
            |t: &mut Vec<u8>, o: usize, v: u32| t[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let entry = |t: &mut Vec<u8>, at: usize, tag: u16, kind: u16, count: u32, value: u32| {
            put16(t, at, tag);
            put16(t, at + 2, kind);
            put32(t, at + 4, count);
            put32(t, at + 8, value);
        };
        // IFD0 at 8: 4 entries.
        put16(&mut t, 8, 4);
        entry(&mut t, 10, 0x010F, 2, 6, 200); // "Apple"
        entry(&mut t, 22, 0x0110, 2, 14, 210); // "iPhone 15 Pro"
        entry(&mut t, 34, 0x8769, 4, 1, 100);
        entry(&mut t, 46, 0x8825, 4, 1, 140);
        t[200..206].copy_from_slice(b"Apple\0");
        t[210..224].copy_from_slice(b"iPhone 15 Pro\0");
        // Exif IFD at 100: FNumber 178/100 (rational at 240), ISO 80 (short inline).
        put16(&mut t, 100, 2);
        entry(&mut t, 102, 0x829D, 5, 1, 240);
        entry(&mut t, 114, 0x8827, 3, 1, 80);
        put32(&mut t, 240, 178);
        put32(&mut t, 244, 100);
        // GPS IFD at 140: N 37° 46' 30", W 122° 25' 9".
        put16(&mut t, 140, 4);
        entry(&mut t, 142, 1, 2, 2, u32::from_le_bytes(*b"N\0\0\0"));
        entry(&mut t, 154, 2, 5, 3, 260);
        entry(&mut t, 166, 3, 2, 2, u32::from_le_bytes(*b"W\0\0\0"));
        entry(&mut t, 178, 4, 5, 3, 290);
        for (o, v) in [(260, [37, 1, 46, 1, 30, 1]), (290, [122, 1, 25, 1, 9, 1])] {
            for (k, x) in v.iter().enumerate() {
                put32(&mut t, o + k * 4, *x);
            }
        }
        let i = super::tiff_info(&t);
        assert_eq!(i.camera().as_deref(), Some("Apple iPhone 15 Pro"));
        assert_eq!(i.exposure().as_deref(), Some("ƒ/1.8 · ISO 80"));
        assert_eq!(i.location().as_deref(), Some("37.7750° N, 122.4192° W"));
        assert_eq!(super::tiff_info(b"junk"), super::Info::default());
    }
}
