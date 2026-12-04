//! EXIF orientation (tag 274), applied before the first frame (design §5.2).

/// How the stored pixels must be turned to show the photo upright. Values follow EXIF 1–8.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Normal = 1,
    MirrorHorizontal = 2,
    Rotate180 = 3,
    MirrorVertical = 4,
    Transpose = 5,
    Rotate90 = 6,
    Transverse = 7,
    Rotate270 = 8,
}

impl Orientation {
    /// From the EXIF value; anything out of range is treated as upright.
    pub fn from_exif(v: u16) -> Self {
        match v {
            2 => Self::MirrorHorizontal,
            3 => Self::Rotate180,
            4 => Self::MirrorVertical,
            5 => Self::Transpose,
            6 => Self::Rotate90,
            7 => Self::Transverse,
            8 => Self::Rotate270,
            _ => Self::Normal,
        }
    }

    pub fn exif(self) -> u16 {
        self as u16
    }

    /// Whether width and height trade places when displayed.
    pub fn swaps_axes(self) -> bool {
        self as u16 >= 5
    }

    /// The displayed size of a photo stored as `w × h`.
    pub fn display_size(self, w: u32, h: u32) -> (u32, u32) {
        if self.swaps_axes() { (h, w) } else { (w, h) }
    }

    /// The affine transform from stored to displayed coordinates for a `w × h` photo, in
    /// Direct2D's layout `[m11, m12, m21, m22, dx, dy]`: `x' = x·m11 + y·m21 + dx`,
    /// `y' = x·m12 + y·m22 + dy`. Coordinates are continuous (pixel edges at integers).
    pub fn matrix(self, w: f64, h: f64) -> [f64; 6] {
        match self {
            Self::Normal => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            Self::MirrorHorizontal => [-1.0, 0.0, 0.0, 1.0, w, 0.0],
            Self::Rotate180 => [-1.0, 0.0, 0.0, -1.0, w, h],
            Self::MirrorVertical => [1.0, 0.0, 0.0, -1.0, 0.0, h],
            Self::Transpose => [0.0, 1.0, 1.0, 0.0, 0.0, 0.0],
            Self::Rotate90 => [0.0, 1.0, -1.0, 0.0, h, 0.0],
            Self::Transverse => [0.0, -1.0, -1.0, 0.0, h, w],
            Self::Rotate270 => [0.0, -1.0, 1.0, 0.0, 0.0, w],
        }
    }

    /// The orientation after rotating the displayed photo a quarter turn clockwise (lossless
    /// rotate, #25).
    pub fn rotated_cw(self) -> Self {
        use Orientation::*;
        match self {
            Normal => Rotate90,
            Rotate90 => Rotate180,
            Rotate180 => Rotate270,
            Rotate270 => Normal,
            MirrorHorizontal => Transverse,
            Transverse => MirrorVertical,
            MirrorVertical => Transpose,
            Transpose => MirrorHorizontal,
        }
    }

    /// The orientation after rotating the displayed photo a quarter turn counter-clockwise.
    pub fn rotated_ccw(self) -> Self {
        self.rotated_cw().rotated_cw().rotated_cw()
    }

    pub const ALL: [Self; 8] = [
        Self::Normal,
        Self::MirrorHorizontal,
        Self::Rotate180,
        Self::MirrorVertical,
        Self::Transpose,
        Self::Rotate90,
        Self::Transverse,
        Self::Rotate270,
    ];
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Where the stored pixel `(x, y)` of a `w × h` photo lands when displayed, from the EXIF
    /// definitions: row 0 / column 0 of the stored image is shown at the named side.
    pub(crate) fn reference(o: Orientation, x: u32, y: u32, w: u32, h: u32) -> (u32, u32) {
        use Orientation::*;
        match o {
            Normal => (x, y),
            MirrorHorizontal => (w - 1 - x, y),
            Rotate180 => (w - 1 - x, h - 1 - y),
            MirrorVertical => (x, h - 1 - y),
            Transpose => (y, x),
            Rotate90 => (h - 1 - y, x),
            Transverse => (h - 1 - y, w - 1 - x),
            Rotate270 => (y, w - 1 - x),
        }
    }

    #[test]
    fn matrix_matches_exif_definitions() {
        let (w, h) = (5u32, 3u32);
        for o in Orientation::ALL {
            let m = o.matrix(w as f64, h as f64);
            for y in 0..h {
                for x in 0..w {
                    let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
                    let px = cx * m[0] + cy * m[2] + m[4];
                    let py = cx * m[1] + cy * m[3] + m[5];
                    let (ex, ey) = reference(o, x, y, w, h);
                    assert_eq!(
                        (px - 0.5, py - 0.5),
                        (ex as f64, ey as f64),
                        "{o:?} ({x},{y})"
                    );
                }
            }
        }
    }

    #[test]
    fn display_size_swaps_for_quarter_turns() {
        assert_eq!(Orientation::Rotate90.display_size(4032, 3024), (3024, 4032));
        assert_eq!(
            Orientation::Rotate180.display_size(4032, 3024),
            (4032, 3024)
        );
    }

    #[test]
    fn exif_round_trip() {
        for o in Orientation::ALL {
            assert_eq!(Orientation::from_exif(o.exif()), o);
        }
        assert_eq!(Orientation::from_exif(0), Orientation::Normal);
        assert_eq!(Orientation::from_exif(99), Orientation::Normal);
    }

    /// Compose two pixel maps: first `a`, then rotate the displayed result a quarter turn
    /// clockwise. Must equal the map of `a.rotated_cw()`.
    #[test]
    fn rotation_composes() {
        let (w, h) = (5u32, 3u32);
        for o in Orientation::ALL {
            let (dw, dh) = o.display_size(w, h);
            for y in 0..h {
                for x in 0..w {
                    let (x1, y1) = reference(o, x, y, w, h);
                    let turned = reference(Orientation::Rotate90, x1, y1, dw, dh);
                    assert_eq!(turned, reference(o.rotated_cw(), x, y, w, h), "{o:?}");
                }
            }
            assert_eq!(o.rotated_cw().rotated_ccw(), o);
        }
    }
}
