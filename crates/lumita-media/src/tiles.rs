//! Full-resolution tiles: when zoomed past screen size, only the 512 × 512 tiles around the
//! visible area are decoded, so a 48-megapixel photo is never in memory at once (design §5.2).

/// A rectangle in stored (not rotated) photo pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }
}

pub const TILE: u32 = 512;

/// The tiles of a `width × height` photo that intersect `visible`, plus `margin` rings of tiles
/// around it for prefetch, in rows from the top. Edge tiles are cut to the photo's size.
pub fn tiles(width: u32, height: u32, visible: Rect, margin: u32) -> Vec<Rect> {
    if width == 0 || height == 0 || visible.w == 0 || visible.h == 0 {
        return Vec::new();
    }
    let cols = width.div_ceil(TILE);
    let rows = height.div_ceil(TILE);
    let c0 = (visible.x / TILE).saturating_sub(margin).min(cols - 1);
    let r0 = (visible.y / TILE).saturating_sub(margin).min(rows - 1);
    let c1 = ((visible.x.saturating_add(visible.w) - 1) / TILE + margin).min(cols - 1);
    let r1 = ((visible.y.saturating_add(visible.h) - 1) / TILE + margin).min(rows - 1);
    let mut out = Vec::with_capacity(((r1 - r0 + 1) * (c1 - c0 + 1)) as usize);
    for r in r0..=r1 {
        for c in c0..=c1 {
            let (x, y) = (c * TILE, r * TILE);
            out.push(Rect::new(x, y, TILE.min(width - x), TILE.min(height - y)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_area_inside_one_tile() {
        assert_eq!(
            tiles(4000, 3000, Rect::new(10, 10, 100, 100), 0),
            [Rect::new(0, 0, 512, 512)]
        );
    }

    #[test]
    fn edges_are_cut_to_the_photo() {
        let t = tiles(1000, 600, Rect::new(0, 0, 1000, 600), 0);
        assert_eq!(
            t,
            [
                Rect::new(0, 0, 512, 512),
                Rect::new(512, 0, 488, 512),
                Rect::new(0, 512, 512, 88),
                Rect::new(512, 512, 488, 88),
            ]
        );
        let area: u32 = t.iter().map(|r| r.w * r.h).sum();
        assert_eq!(area, 1000 * 600);
    }

    #[test]
    fn margin_adds_a_ring_but_stays_inside() {
        let t = tiles(8000, 6000, Rect::new(2048, 2048, 512, 512), 1);
        assert_eq!(t.len(), 9);
        assert_eq!(t[0], Rect::new(1536, 1536, 512, 512));
        let t = tiles(8000, 6000, Rect::new(0, 0, 100, 100), 1);
        assert_eq!(t.len(), 4);
    }

    #[test]
    fn boundary_exactly_on_tile_edge() {
        // Visible area ends exactly at x = 512: only the first column.
        assert_eq!(tiles(2000, 512, Rect::new(0, 0, 512, 512), 0).len(), 1);
    }

    #[test]
    fn visible_beyond_photo_is_clamped_and_empty_is_empty() {
        assert_eq!(
            tiles(600, 600, Rect::new(5000, 5000, 100, 100), 0),
            [Rect::new(512, 512, 88, 88)]
        );
        assert!(tiles(600, 600, Rect::new(0, 0, 0, 10), 0).is_empty());
        assert!(tiles(0, 600, Rect::new(0, 0, 10, 10), 0).is_empty());
    }
}
