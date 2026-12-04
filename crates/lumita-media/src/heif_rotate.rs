//! Lossless HEIC/HEIF rotation (design §5.6): only the image's `irot` (rotation) property
//! changes; the compressed image is never touched. iPhone photos usually have no `irot` yet, so
//! one is added to the item properties (`ipco`) and associated with the primary image and its
//! thumbnails (`ipma`); the boxes that grew get new sizes, and file offsets in `iloc` that point
//! past the grown `meta` box move by the same amount.
//!
//! HEIF applies transformative properties in a fixed order: clean aperture, rotation, mirror.
//! With a mirror after the rotation, turning the final image clockwise means turning the stored
//! rotation the other way (a mirror swaps the sense of rotation).

/// The rotated file, `quarter_turns` clockwise. `None` if the file is not a HEIF this can edit.
pub fn rotate(bytes: &[u8], quarter_turns: i32) -> Option<Vec<u8>> {
    let turns = quarter_turns.rem_euclid(4) as u8;
    let top = boxes(bytes, 0, bytes.len())?;
    let meta = *top.iter().find(|b| &b.kind == b"meta")?;
    let meta_end = meta.start + meta.size;
    let children = boxes(bytes, meta.body() + 4, meta_end)?;
    let find = |k: &[u8; 4]| children.iter().find(|b| &b.kind == k).copied();

    // The primary item and its thumbnails.
    let pitm = find(b"pitm")?;
    let primary = if bytes[pitm.body()] == 0 {
        u32::from(be16(bytes, pitm.body() + 4)?)
    } else {
        be32(bytes, pitm.body() + 4)?
    };
    let mut targets = vec![primary];
    if let Some(iref) = find(b"iref") {
        let wide = bytes[iref.body()] != 0;
        for r in boxes(bytes, iref.body() + 4, iref.start + iref.size)? {
            let mut p = r.body();
            let from = id(bytes, &mut p, wide)?;
            let count = be16(bytes, p)?;
            p += 2;
            for _ in 0..count {
                if &r.kind == b"thmb" && id(bytes, &mut p, wide)? == primary {
                    targets.push(from);
                } else if &r.kind != b"thmb" {
                    id(bytes, &mut p, wide)?;
                }
            }
        }
    }

    // Properties and their associations.
    let iprp = find(b"iprp")?;
    let iprp_children = boxes(bytes, iprp.body(), iprp.start + iprp.size)?;
    let ipco = *iprp_children.iter().find(|b| &b.kind == b"ipco")?;
    let ipma = *iprp_children.iter().find(|b| &b.kind == b"ipma")?;
    let props = boxes(bytes, ipco.body(), ipco.start + ipco.size)?;
    let entries = ipma_entries(bytes, ipma)?;
    let big_index = bytes[ipma.body() + 3] & 1 != 0;

    let mut overwrites: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut new_props: Vec<u8> = Vec::new(); // angles of the irot boxes to add, in order
    let mut assoc_inserts: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut edited_irot: Vec<(usize, u8)> = Vec::new();
    for item in targets {
        let Some(e) = entries.iter().find(|e| e.item == item) else {
            if item == primary {
                return None;
            }
            continue; // a thumbnail without properties: nothing to turn
        };
        let kind = |idx: u16| -> Option<[u8; 4]> {
            props.get(usize::from(idx).checked_sub(1)?).map(|b| b.kind)
        };
        let mirrored = e.assoc.iter().any(|a| kind(a.index) == Some(*b"imir"));
        let irots: Vec<&Assoc> = e
            .assoc
            .iter()
            .filter(|a| kind(a.index) == Some(*b"irot"))
            .collect();
        let step = |angle: u8| -> u8 {
            // `irot` counts quarter turns counter-clockwise.
            if mirrored {
                (angle + turns) % 4
            } else {
                (angle + 4 - turns) % 4
            }
        };
        match irots.as_slice() {
            [a] => {
                let b = props[usize::from(a.index) - 1];
                let new = step(bytes[b.body()] & 3);
                match edited_irot.iter().find(|(pos, _)| *pos == b.body()) {
                    Some((_, v)) if *v != new => return None, // shared, needs two angles
                    Some(_) => {}
                    None => {
                        edited_irot.push((b.body(), new));
                        overwrites.push((b.body(), vec![(bytes[b.body()] & !3) | new]));
                    }
                }
            }
            [] => {
                let new = step(0);
                let k = match new_props.iter().position(|&v| v == new) {
                    Some(k) => k,
                    None => {
                        new_props.push(new);
                        new_props.len() - 1
                    }
                };
                let index = props.len() + 1 + k;
                let assoc = if big_index {
                    (0x8000 | u16::try_from(index).ok().filter(|i| *i < 0x8000)?)
                        .to_be_bytes()
                        .to_vec()
                } else {
                    vec![0x80 | u8::try_from(index).ok().filter(|i| *i < 0x80)?]
                };
                // Before a mirror (the required order), else last.
                let at = e
                    .assoc
                    .iter()
                    .find(|a| kind(a.index) == Some(*b"imir"))
                    .map_or(e.end, |a| a.pos);
                assoc_inserts.push((at, assoc));
                let count = bytes[e.count_pos].checked_add(1)?;
                overwrites.push((e.count_pos, vec![count]));
            }
            _ => return None,
        }
    }

    // Sizes of the boxes that grow, and file offsets past `meta`.
    let props_bytes: Vec<u8> = new_props
        .iter()
        .flat_map(|&a| [0, 0, 0, 9, b'i', b'r', b'o', b't', a])
        .collect();
    let ipma_growth: usize = assoc_inserts.iter().map(|(_, b)| b.len()).sum();
    let growth = props_bytes.len() + ipma_growth;
    if growth > 0 {
        for (b, by) in [
            (meta, growth),
            (iprp, growth),
            (ipco, props_bytes.len()),
            (ipma, ipma_growth),
        ] {
            if by > 0 {
                overwrites.push(b.size_field(b.size + by)?);
            }
        }
        let iloc = find(b"iloc")?;
        overwrites.extend(iloc_shifts(bytes, iloc, meta.start, meta_end, growth)?);
    }

    let mut out = bytes.to_vec();
    for (pos, v) in overwrites {
        out[pos..pos + v.len()].copy_from_slice(&v);
    }
    let mut inserts = assoc_inserts;
    if !props_bytes.is_empty() {
        inserts.push((ipco.start + ipco.size, props_bytes));
    }
    // From the back, so earlier positions stay valid.
    inserts.sort_by_key(|(p, _)| std::cmp::Reverse(*p));
    for (pos, v) in inserts {
        out.splice(pos..pos, v);
    }
    Some(out)
}

#[derive(Clone, Copy, Debug)]
struct Bx {
    start: usize,
    header: usize,
    size: usize,
    kind: [u8; 4],
}

impl Bx {
    fn body(&self) -> usize {
        self.start + self.header
    }

    /// The new size, written in the header's own width.
    fn size_field(&self, size: usize) -> Option<(usize, Vec<u8>)> {
        if self.header == 16 {
            Some((self.start + 8, (size as u64).to_be_bytes().to_vec()))
        } else {
            Some((self.start, u32::try_from(size).ok()?.to_be_bytes().to_vec()))
        }
    }
}

fn be16(b: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(p..p + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(p..p + 4)?.try_into().ok()?))
}

fn uint(b: &[u8], p: usize, n: usize) -> Option<u64> {
    b.get(p..p + n)?
        .iter()
        .try_fold(0u64, |v, &x| Some((v << 8) | u64::from(x)))
}

fn id(b: &[u8], p: &mut usize, wide: bool) -> Option<u32> {
    let v = if wide {
        be32(b, *p)?
    } else {
        u32::from(be16(b, *p)?)
    };
    *p += if wide { 4 } else { 2 };
    Some(v)
}

/// The boxes in `from..to`.
fn boxes(b: &[u8], from: usize, to: usize) -> Option<Vec<Bx>> {
    let mut out = Vec::new();
    let mut i = from;
    while i + 8 <= to {
        let kind: [u8; 4] = b.get(i + 4..i + 8)?.try_into().ok()?;
        let (size, header) = match be32(b, i)? {
            1 => (usize::try_from(uint(b, i + 8, 8)?).ok()?, 16),
            0 => (to - i, 8),
            s => (s as usize, 8),
        };
        if size < header || i + size > to {
            return None;
        }
        out.push(Bx {
            start: i,
            header,
            size,
            kind,
        });
        i += size;
    }
    Some(out)
}

struct Assoc {
    index: u16,
    /// Where this association starts in the file.
    pos: usize,
}

struct Entry {
    item: u32,
    count_pos: usize,
    assoc: Vec<Assoc>,
    /// Just past the last association.
    end: usize,
}

fn ipma_entries(b: &[u8], ipma: Bx) -> Option<Vec<Entry>> {
    let version = b[ipma.body()];
    let big = b[ipma.body() + 3] & 1 != 0;
    let mut p = ipma.body() + 4;
    let n = be32(b, p)?;
    p += 4;
    let mut out = Vec::new();
    for _ in 0..n {
        let item = id(b, &mut p, version >= 1)?;
        let count_pos = p;
        let count = *b.get(p)?;
        p += 1;
        let mut assoc = Vec::new();
        for _ in 0..count {
            let (index, len) = if big {
                (be16(b, p)? & 0x7fff, 2)
            } else {
                (u16::from(*b.get(p)? & 0x7f), 1)
            };
            assoc.push(Assoc { index, pos: p });
            p += len;
        }
        out.push(Entry {
            item,
            count_pos,
            assoc,
            end: p,
        });
    }
    (p <= ipma.start + ipma.size).then_some(out)
}

/// Overwrites moving every file offset (construction method 0) at or past `meta_end` by
/// `growth`. `None` if an offset points inside `meta` itself (not expected; refuse to guess).
fn iloc_shifts(
    b: &[u8],
    iloc: Bx,
    meta_start: usize,
    meta_end: usize,
    growth: usize,
) -> Option<Vec<(usize, Vec<u8>)>> {
    let version = b[iloc.body()];
    let mut p = iloc.body() + 4;
    let sizes = *b.get(p)?;
    let (offset_size, length_size) = (usize::from(sizes >> 4), usize::from(sizes & 15));
    let more = *b.get(p + 1)?;
    let base_size = usize::from(more >> 4);
    let index_size = if version == 1 || version == 2 {
        usize::from(more & 15)
    } else {
        0
    };
    p += 2;
    let count = if version < 2 {
        u32::from(be16(b, p)?)
    } else {
        be32(b, p)?
    };
    p += if version < 2 { 2 } else { 4 };
    let (meta_start, meta_end) = (meta_start as u64, meta_end as u64);
    let moved = |v: u64| -> Option<Option<u64>> {
        if v >= meta_end {
            Some(Some(v + growth as u64))
        } else if v >= meta_start {
            None
        } else {
            Some(None)
        }
    };
    let write = |pos: usize, v: u64, n: usize| -> Option<(usize, Vec<u8>)> {
        if n < 8 && v >> (8 * n) != 0 {
            return None; // does not fit the field
        }
        Some((pos, v.to_be_bytes()[8 - n..].to_vec()))
    };
    let mut out = Vec::new();
    for _ in 0..count {
        id(b, &mut p, version >= 2)?;
        let method = if version == 1 || version == 2 {
            let m = be16(b, p)? & 15;
            p += 2;
            m
        } else {
            0
        };
        let data_ref = be16(b, p)?;
        p += 2;
        let base_pos = p;
        let base = uint(b, p, base_size)?;
        p += base_size;
        let extents = be16(b, p)?;
        p += 2;
        let in_file = method == 0 && data_ref == 0;
        let base_moves = in_file && base_size > 0 && base >= meta_end;
        if in_file && base_size > 0 && base >= meta_start && base < meta_end {
            return None;
        }
        if base_moves {
            out.push(write(base_pos, base + growth as u64, base_size)?);
        }
        for _ in 0..extents {
            p += index_size;
            let off_pos = p;
            let off = uint(b, p, offset_size)?;
            p += offset_size + length_size;
            if in_file
                && !base_moves
                && offset_size > 0
                && let Some(v) = moved(base + off)?
            {
                out.push(write(off_pos, v - base, offset_size)?);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heif::{HeifFile, available, encode_rgb};

    fn sample(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("cam.heic");
        let (w, h) = (128u32, 64u32);
        // Left half red, right half blue: shows which way the photo turned.
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                if i % w < w / 2 {
                    [220, 30, 30]
                } else {
                    [30, 30, 220]
                }
            })
            .collect();
        encode_rgb(&path, w, h, &rgb).unwrap();
        path
    }

    #[test]
    fn heic_rotation_adds_and_then_edits_irot() {
        if !available() {
            eprintln!("heif.dll not found: HEIC rotation test skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("lumita-heif-rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = sample(&dir);
        let original = std::fs::read(&path).unwrap();

        // A quarter turn clockwise: 64 × 128, red (the old left) now on top.
        let once = rotate(&original, 1).unwrap();
        assert_eq!(once.len(), original.len() + 9 + 1);
        std::fs::write(&path, &once).unwrap();
        let f = HeifFile::open(&path).unwrap();
        assert_eq!(f.size(), (64, 128));
        let img = f.decode().unwrap();
        let [b, _, r, _] = img.pixel(32, 10);
        assert!(r > 150 && b < 100, "top should be red: r={r} b={b}");
        let [b, _, r, _] = img.pixel(32, 118);
        assert!(b > 150 && r < 100, "bottom should be blue: r={r} b={b}");
        drop(f);

        // Further turns only change the irot byte; four in all give the original pixels back.
        let twice = rotate(&once, 1).unwrap();
        assert_eq!(twice.len(), once.len());
        let diff = once.iter().zip(&twice).filter(|(a, b)| a != b).count();
        assert_eq!(diff, 1);
        let back = rotate(&rotate(&twice, 1).unwrap(), 1).unwrap();
        std::fs::write(&path, &back).unwrap();
        let f = HeifFile::open(&path).unwrap();
        assert_eq!(f.size(), (128, 64));
        let [b, _, r, _] = f.decode().unwrap().pixel(10, 32);
        assert!(r > 150 && b < 100, "left should be red again");
        drop(f);

        // Counter-clockwise.
        let ccw = rotate(&original, -1).unwrap();
        std::fs::write(&path, &ccw).unwrap();
        let f = HeifFile::open(&path).unwrap();
        let [b, _, r, _] = f.decode().unwrap().pixel(32, 118);
        assert!(r > 150 && b < 100, "ccw: bottom should be red");
        drop(f);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// With `LUMITA_TEST_HEIC=<path to an iPhone HEIC>`: a copy turns and decodes (grid images,
    /// thumbnails and EXIF items included).
    #[test]
    fn real_heic_if_given() {
        let Some(src) = std::env::var_os("LUMITA_TEST_HEIC") else {
            return;
        };
        let original = std::fs::read(&src).unwrap();
        let dir = std::env::temp_dir().join(format!("lumita-heif-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("real.heic");
        std::fs::write(&path, &original).unwrap();
        let (w, h) = HeifFile::open(&path).unwrap().size();
        let turned = rotate(&original, 1).unwrap();
        std::fs::write(&path, &turned).unwrap();
        let f = HeifFile::open(&path).unwrap();
        assert_eq!(f.size(), (h, w));
        let img = f.decode().unwrap();
        assert_eq!((img.width, img.height), (h, w));
        if let Some(t) = f.thumbnail() {
            assert_eq!(t.width > t.height, h > w, "thumbnail turned too");
        }
        drop(f);
        let back = (0..3).fold(turned, |b, _| rotate(&b, 1).unwrap());
        std::fs::write(&path, &back).unwrap();
        assert_eq!(HeifFile::open(&path).unwrap().size(), (w, h));
        println!("{w} × {h}: ok");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn not_heif() {
        assert!(rotate(b"definitely not a heif file", 1).is_none());
        assert!(rotate(&[0, 0, 0, 8, b'f', b't', b'y', b'p'], 1).is_none());
    }
}
