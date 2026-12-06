//! Carrying metadata over to an edited photo (design §5.6): the EXIF block (date taken, camera,
//! location, the Live Photo identifier in Apple's maker note), XMP and the color profile are
//! copied from the original, with the parts that would now be wrong fixed: the orientation is
//! reset (the pixels are saved upright), the embedded EXIF thumbnail is dropped (it would show
//! the unedited photo) and the pixel size is updated. Plain byte handling, no unsafe code.

/// The metadata worth keeping from a JPEG.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Carried {
    /// The EXIF TIFF structure (after "Exif\0\0").
    pub exif: Option<Vec<u8>>,
    /// The XMP packet (after its namespace header).
    pub xmp: Option<Vec<u8>>,
    /// The ICC color profile, reassembled from its chunks.
    pub icc: Option<Vec<u8>>,
}

const EXIF_HEADER: &[u8] = b"Exif\0\0";
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ICC_HEADER: &[u8] = b"ICC_PROFILE\0";

/// The marker segments before the image data: (marker, payload without the length).
fn segments(jpeg: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    if jpeg.get(..2) != Some(&[0xFF, 0xD8]) {
        return out;
    }
    let mut i = 2;
    while i + 4 <= jpeg.len() {
        if jpeg[i] != 0xFF {
            break;
        }
        let marker = jpeg[i + 1];
        if marker == 0xFF {
            i += 1; // fill byte
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break; // image data (or the end): no more metadata
        }
        let len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        if len < 2 || i + 2 + len > jpeg.len() {
            break;
        }
        out.push((marker, &jpeg[i + 4..i + 2 + len]));
        i += 2 + len;
    }
    out
}

/// Read the EXIF, XMP and ICC profile of a JPEG.
pub fn from_jpeg(jpeg: &[u8]) -> Carried {
    let mut c = Carried::default();
    let mut icc: Vec<(u8, &[u8])> = Vec::new();
    for (marker, body) in segments(jpeg) {
        match marker {
            0xE1 if body.starts_with(EXIF_HEADER) && c.exif.is_none() => {
                c.exif = Some(body[EXIF_HEADER.len()..].to_vec());
            }
            0xE1 if body.starts_with(XMP_HEADER) && c.xmp.is_none() => {
                c.xmp = Some(body[XMP_HEADER.len()..].to_vec());
            }
            0xE2 if body.starts_with(ICC_HEADER) && body.len() > ICC_HEADER.len() + 2 => {
                let seq = body[ICC_HEADER.len()];
                icc.push((seq, &body[ICC_HEADER.len() + 2..]));
            }
            _ => {}
        }
    }
    if !icc.is_empty() {
        icc.sort_by_key(|(seq, _)| *seq);
        c.icc = Some(
            icc.into_iter()
                .flat_map(|(_, d)| d.iter().copied())
                .collect(),
        );
    }
    c
}

/// Put metadata into a freshly encoded JPEG: its own APP0/APP1/APP2 segments are replaced by
/// the carried EXIF, XMP and ICC profile, right after the start marker (where cameras put them).
pub fn into_jpeg(jpeg: &[u8], m: &Carried) -> Option<Vec<u8>> {
    if jpeg.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut out = vec![0xFF, 0xD8];
    let mut put = |marker: u8, parts: &[&[u8]]| -> Option<()> {
        let len = 2 + parts.iter().map(|p| p.len()).sum::<usize>();
        let len = u16::try_from(len).ok()?;
        out.extend([0xFF, marker]);
        out.extend(len.to_be_bytes());
        for p in parts {
            out.extend_from_slice(p);
        }
        Some(())
    };
    if let Some(exif) = &m.exif {
        // Too large for one segment: drop it rather than write a broken file.
        let _ = put(0xE1, &[EXIF_HEADER, exif]);
    }
    if let Some(xmp) = &m.xmp {
        let _ = put(0xE1, &[XMP_HEADER, xmp]);
    }
    if let Some(icc) = &m.icc {
        const CHUNK: usize = 65_519 - 14;
        let chunks: Vec<&[u8]> = icc.chunks(CHUNK).collect();
        let n = u8::try_from(chunks.len()).ok()?;
        for (k, chunk) in chunks.iter().enumerate() {
            put(0xE2, &[ICC_HEADER, &[k as u8 + 1, n], chunk])?;
        }
    }
    // The encoded file's own segments, minus the ones replaced (JFIF, EXIF, XMP, ICC).
    let mut i = 2;
    while i + 4 <= jpeg.len() && jpeg[i] == 0xFF {
        let marker = jpeg[i + 1];
        if marker == 0xDA {
            break;
        }
        let len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        if len < 2 || i + 2 + len > jpeg.len() {
            return None;
        }
        if !matches!(marker, 0xE0..=0xE2) {
            out.extend_from_slice(&jpeg[i..i + 2 + len]);
        }
        i += 2 + len;
    }
    out.extend_from_slice(&jpeg[i..]);
    Some(out)
}

/// A TIFF structure's byte order.
#[derive(Clone, Copy)]
struct Order(bool); // true: little endian ("II")

impl Order {
    fn u16(self, b: &[u8], at: usize) -> Option<u16> {
        let s: [u8; 2] = b.get(at..at + 2)?.try_into().ok()?;
        Some(if self.0 {
            u16::from_le_bytes(s)
        } else {
            u16::from_be_bytes(s)
        })
    }
    fn u32(self, b: &[u8], at: usize) -> Option<u32> {
        let s: [u8; 4] = b.get(at..at + 4)?.try_into().ok()?;
        Some(if self.0 {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    }
    fn put16(self, b: &mut [u8], at: usize, v: u16) -> Option<()> {
        let bytes = if self.0 {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        };
        b.get_mut(at..at + 2)?.copy_from_slice(&bytes);
        Some(())
    }
    fn put32(self, b: &mut [u8], at: usize, v: u32) -> Option<()> {
        let bytes = if self.0 {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        };
        b.get_mut(at..at + 4)?.copy_from_slice(&bytes);
        Some(())
    }
}

const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;

/// The entries of the IFD at `at`: (entry offset, tag, type), and the offset of its
/// next-IFD link.
/// One IFD entry: (its offset, tag, type).
type Entry = (usize, u16, u16);

fn entries(b: &[u8], o: Order, at: usize) -> Option<(Vec<Entry>, usize)> {
    let n = usize::from(o.u16(b, at)?);
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        let e = at + 2 + k * 12;
        out.push((e, o.u16(b, e)?, o.u16(b, e + 2)?));
    }
    let next = at + 2 + n * 12;
    b.get(next..next + 4)?;
    Some((out, next))
}

/// Set a one-value SHORT or LONG entry.
fn set_number(b: &mut [u8], o: Order, entry: usize, kind: u16, v: u32) -> Option<()> {
    match kind {
        TYPE_SHORT => o.put16(b, entry + 8, u16::try_from(v).ok()?),
        TYPE_LONG => o.put32(b, entry + 8, v),
        _ => None,
    }
}

/// The EXIF block for an edited photo of `width × height` upright pixels: orientation 1, no
/// embedded thumbnail, the new pixel size. `None` if the block is not a TIFF structure.
pub fn for_edited(tiff: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut b = tiff.to_vec();
    let o = match b.get(..2)? {
        b"II" => Order(true),
        b"MM" => Order(false),
        _ => return None,
    };
    if o.u16(&b, 2)? != 42 {
        return None;
    }
    let ifd0 = o.u32(&b, 4)? as usize;
    let (list, next) = entries(&b, o, ifd0)?;
    let mut exif_ifd = None;
    for (e, tag, kind) in list {
        match tag {
            0x0112 => {
                set_number(&mut b, o, e, kind, 1);
            }
            0x8769 => exif_ifd = o.u32(&b, e + 8).map(|v| v as usize),
            _ => {}
        }
    }
    // Unlink IFD1, the thumbnail of the unedited photo.
    o.put32(&mut b, next, 0)?;
    if let Some(at) = exif_ifd
        && let Some((list, _)) = entries(&b, o, at)
    {
        for (e, tag, kind) in list {
            match tag {
                0xA002 => {
                    set_number(&mut b, o, e, kind, width);
                }
                0xA003 => {
                    set_number(&mut b, o, e, kind, height);
                }
                _ => {}
            }
        }
    }
    Some(b)
}

/// XMP can carry an orientation too (`tiff:Orientation`): reset it to 1.
pub fn xmp_for_edited(xmp: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(xmp) else {
        return xmp.to_vec();
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("tiff:Orientation") {
        let (head, tail) = rest.split_at(i + "tiff:Orientation".len());
        out.push_str(head);
        // Attribute form `tiff:Orientation="6"` or element form `<tiff:Orientation>6<`.
        let mut chars = tail.char_indices();
        let value_at = match chars.next() {
            Some((_, '=')) => tail.find(['"', '\'']).map(|q| q + 1),
            Some((_, '>')) => Some(1),
            _ => None,
        };
        match value_at {
            Some(v) if tail[v..].starts_with(|c: char| c.is_ascii_digit()) => {
                out.push_str(&tail[..v]);
                out.push('1');
                let digits = tail[v..].chars().take_while(char::is_ascii_digit).count();
                rest = &tail[v + digits..];
            }
            _ => rest = tail,
        }
    }
    out.push_str(rest);
    out.into_bytes()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A little EXIF block: IFD0 with orientation 6 and an Exif IFD with pixel sizes and a date,
    /// plus an IFD1 link.
    pub(crate) fn sample_exif(little: bool) -> Vec<u8> {
        let o = Order(little);
        let mut b = vec![0u8; 8];
        b[..2].copy_from_slice(if little { b"II" } else { b"MM" });
        o.put16(&mut b, 2, 42).unwrap();
        o.put32(&mut b, 4, 8).unwrap();
        // IFD0 at 8: 2 entries.
        let ifd0 = 8;
        b.resize(ifd0 + 2 + 2 * 12 + 4, 0);
        o.put16(&mut b, ifd0, 2).unwrap();
        let e = ifd0 + 2;
        o.put16(&mut b, e, 0x0112).unwrap();
        o.put16(&mut b, e + 2, TYPE_SHORT).unwrap();
        o.put32(&mut b, e + 4, 1).unwrap();
        o.put16(&mut b, e + 8, 6).unwrap();
        let exif_at = b.len();
        let e2 = e + 12;
        o.put16(&mut b, e2, 0x8769).unwrap();
        o.put16(&mut b, e2 + 2, TYPE_LONG).unwrap();
        o.put32(&mut b, e2 + 4, 1).unwrap();
        o.put32(&mut b, e2 + 8, exif_at as u32).unwrap();
        o.put32(&mut b, ifd0 + 2 + 24, 999).unwrap(); // IFD1 link
        // Exif IFD: PixelXDimension (LONG), PixelYDimension (SHORT), DateTimeOriginal.
        b.resize(exif_at + 2 + 3 * 12 + 4, 0);
        o.put16(&mut b, exif_at, 3).unwrap();
        let date_at = b.len();
        for (k, (tag, kind, v)) in [
            (0xA002u16, TYPE_LONG, 4032u32),
            (0xA003, TYPE_SHORT, 3024),
            (0x9003, 2, date_at as u32),
        ]
        .into_iter()
        .enumerate()
        {
            let e = exif_at + 2 + k * 12;
            o.put16(&mut b, e, tag).unwrap();
            o.put16(&mut b, e + 2, kind).unwrap();
            o.put32(&mut b, e + 4, if kind == 2 { 20 } else { 1 })
                .unwrap();
            if kind == TYPE_SHORT {
                o.put16(&mut b, e + 8, v as u16).unwrap();
            } else {
                o.put32(&mut b, e + 8, v).unwrap();
            }
        }
        b.extend(b"2024:06:01 12:34:56\0");
        b
    }

    #[test]
    fn edited_exif_is_upright_without_thumbnail_and_resized() {
        for little in [true, false] {
            let src = sample_exif(little);
            let out = for_edited(&src, 1200, 900).unwrap();
            let o = Order(little);
            let (list, next) = entries(&out, o, 8).unwrap();
            assert_eq!(o.u16(&out, list[0].0 + 8), Some(1), "orientation reset");
            assert_eq!(o.u32(&out, next), Some(0), "thumbnail unlinked");
            let exif_at = o.u32(&out, list[1].0 + 8).unwrap() as usize;
            let (list, _) = entries(&out, o, exif_at).unwrap();
            assert_eq!(o.u32(&out, list[0].0 + 8), Some(1200));
            assert_eq!(o.u16(&out, list[1].0 + 8), Some(900));
            // The date is untouched.
            assert!(out.windows(19).any(|w| w == b"2024:06:01 12:34:56"));
            assert_eq!(out.len(), src.len());
        }
        assert!(for_edited(b"not tiff", 1, 1).is_none());
        assert!(for_edited(b"II\x2a\0\xff\xff\0\0", 1, 1).is_none());
    }

    #[test]
    fn metadata_moves_into_a_new_jpeg() {
        // A "camera" JPEG with EXIF, XMP and a two-chunk ICC profile.
        let icc: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let m = Carried {
            exif: Some(sample_exif(true)),
            xmp: Some(b"<x tiff:Orientation=\"6\"/>".to_vec()),
            icc: Some(icc.clone()),
        };
        // A bare "encoded" JPEG: SOI, JFIF APP0, DQT, SOS + data, EOI.
        let mut fresh = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 6, b'J', b'F', b'I', b'F'];
        fresh.extend([0xFF, 0xDB, 0, 4, 1, 2]);
        fresh.extend([0xFF, 0xDA, 0, 3, 9, 0x11, 0x22, 0xFF, 0xD9]);
        let out = into_jpeg(&fresh, &m).unwrap();
        let back = from_jpeg(&out);
        assert_eq!(
            back, m,
            "everything carried, the profile reassembled in order"
        );
        let segs = segments(&out);
        assert_eq!(segs[0].0, 0xE1, "EXIF first");
        assert!(!segs.iter().any(|(mk, _)| *mk == 0xE0), "JFIF dropped");
        assert!(segs.iter().any(|(mk, b)| *mk == 0xDB && *b == [1, 2]));
        assert!(out.ends_with(&[0xFF, 0xDA, 0, 3, 9, 0x11, 0x22, 0xFF, 0xD9]));
        assert!(into_jpeg(b"nope", &m).is_none());
    }

    #[test]
    fn xmp_orientation_is_reset() {
        assert_eq!(
            xmp_for_edited(b"<a tiff:Orientation=\"6\" b='1'/>"),
            b"<a tiff:Orientation=\"1\" b='1'/>"
        );
        assert_eq!(
            xmp_for_edited(b"<tiff:Orientation>8</tiff:Orientation>"),
            b"<tiff:Orientation>1</tiff:Orientation>"
        );
        assert_eq!(xmp_for_edited(b"<no orientation/>"), b"<no orientation/>");
    }
}
