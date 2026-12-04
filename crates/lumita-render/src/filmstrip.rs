//! The filmstrip under the photo (design §5.3): about ten thumbnails, the current one centered and
//! highlighted; the next and previous two photos are decoded ahead, and decoded photos are kept
//! within a GPU memory budget, least recently viewed out first.

use std::collections::HashMap;
use std::hash::Hash;

use crate::gfx::{Rect, rect};

/// Thumbnail size and gap, in DIP.
pub const THUMB: f32 = 54.0;
pub const GAP: f32 = 6.0;
/// Distance from the window's bottom edge to the thumbnails' top.
pub const FROM_BOTTOM: f32 = 72.0;
/// Default GPU memory budget for decoded photos.
pub const BUDGET_BYTES: u64 = 512 * 1024 * 1024;

/// The visible thumbnails of `n` items when position `at` (an index, fractional while scrolling)
/// is centered in a window `width` DIP wide, with thumbnails at `top`. One extra thumbnail is
/// included at each side so items slide in rather than pop.
pub fn layout(n: usize, at: f32, width: f32, top: f32) -> Vec<(usize, Rect)> {
    if n == 0 {
        return Vec::new();
    }
    let step = THUMB + GAP;
    let center = width / 2.0;
    let half = (center / step).ceil() as isize + 1;
    let first = (at.floor() as isize - half).max(0);
    let last = (at.ceil() as isize + half).min(n as isize - 1);
    (first..=last)
        .map(|i| {
            let x = center + (i as f32 - at) * step - THUMB / 2.0;
            (i as usize, rect(x, top, x + THUMB, top + THUMB))
        })
        .filter(|(_, r)| r.right > 0.0 && r.left < width)
        .collect()
}

/// The thumbnail under `(x, y)`, if any.
pub fn hit(n: usize, at: f32, width: f32, top: f32, x: f32, y: f32) -> Option<usize> {
    layout(n, at, width, top)
        .into_iter()
        .find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        .map(|(i, _)| i)
}

/// What to decode, most important first: the current photo, then the next and previous two
/// (forward first, since people mostly move forward).
pub fn prefetch_order(current: usize, n: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(5);
    if current < n {
        out.push(current);
    }
    for d in 1..=2 {
        if current + d < n {
            out.push(current + d);
        }
        if let Some(i) = current.checked_sub(d)
            && i < n
        {
            out.push(i);
        }
    }
    out
}

/// A memory budget for decoded photos: when full, the least recently viewed entries go first,
/// except those the caller is still using (the current photo and its prefetch neighbours).
pub struct Budget<K, V> {
    cap: u64,
    used: u64,
    clock: u64,
    items: HashMap<K, (V, u64, u64)>,
}

impl<K: Eq + Hash + Clone, V> Budget<K, V> {
    pub fn new(cap_bytes: u64) -> Self {
        Self {
            cap: cap_bytes,
            used: 0,
            clock: 0,
            items: HashMap::new(),
        }
    }

    pub fn used(&self) -> u64 {
        self.used
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn contains(&self, k: &K) -> bool {
        self.items.contains_key(k)
    }

    /// Look up an entry and mark it as just viewed.
    pub fn get(&mut self, k: &K) -> Option<&V> {
        self.clock += 1;
        let now = self.clock;
        self.items.get_mut(k).map(|e| {
            e.2 = now;
            &e.0
        })
    }

    /// Add an entry of `bytes` and evict least recently viewed entries until the budget holds,
    /// never evicting `k` itself or anything in `keep`. Returns the evicted keys.
    pub fn insert(&mut self, k: K, v: V, bytes: u64, keep: &[K]) -> Vec<K> {
        self.clock += 1;
        if let Some((_, old, _)) = self.items.insert(k.clone(), (v, bytes, self.clock)) {
            self.used -= old;
        }
        self.used += bytes;
        let mut evicted = Vec::new();
        while self.used > self.cap {
            let victim = self
                .items
                .iter()
                .filter(|(key, _)| **key != k && !keep.contains(key))
                .min_by_key(|(_, e)| e.2)
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else { break };
            if let Some((_, b, _)) = self.items.remove(&victim) {
                self.used -= b;
            }
            evicted.push(victim);
        }
        evicted
    }

    pub fn remove(&mut self, k: &K) -> Option<V> {
        self.items.remove(k).map(|(v, b, _)| {
            self.used -= b;
            v
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_ten_thumbnails_and_the_current_one_centered() {
        let l = layout(1000, 500.0, 640.0, 400.0);
        let current = l.iter().find(|(i, _)| *i == 500).unwrap().1;
        assert!(((current.left + current.right) / 2.0 - 320.0).abs() < 1e-3);
        let fully_visible = l
            .iter()
            .filter(|(_, r)| r.left >= 0.0 && r.right <= 640.0)
            .count();
        assert!((9..=11).contains(&fully_visible), "{fully_visible}");
    }

    #[test]
    fn edges_of_the_folder() {
        let l = layout(3, 0.0, 640.0, 0.0);
        assert_eq!(l.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(layout(0, 0.0, 640.0, 0.0).is_empty());
        let l = layout(5, 4.0, 640.0, 0.0);
        assert_eq!(l.last().unwrap().0, 4);
    }

    #[test]
    fn fractional_scroll_slides() {
        let a = layout(100, 10.0, 640.0, 0.0);
        let b = layout(100, 10.5, 640.0, 0.0);
        let xa = a.iter().find(|(i, _)| *i == 10).unwrap().1.left;
        let xb = b.iter().find(|(i, _)| *i == 10).unwrap().1.left;
        assert!((xa - xb - (THUMB + GAP) / 2.0).abs() < 1e-3);
    }

    #[test]
    fn hit_finds_the_thumbnail() {
        assert_eq!(hit(100, 50.0, 640.0, 10.0, 320.0, 30.0), Some(50));
        assert_eq!(
            hit(100, 50.0, 640.0, 10.0, 320.0 + THUMB + GAP, 30.0),
            Some(51)
        );
        assert_eq!(hit(100, 50.0, 640.0, 10.0, 320.0, 200.0), None);
    }

    #[test]
    fn prefetch_forward_first() {
        assert_eq!(prefetch_order(5, 10), [5, 6, 4, 7, 3]);
        assert_eq!(prefetch_order(0, 10), [0, 1, 2]);
        assert_eq!(prefetch_order(9, 10), [9, 8, 7]);
        assert_eq!(prefetch_order(0, 1), [0]);
        assert!(prefetch_order(3, 0).is_empty());
    }

    #[test]
    fn budget_evicts_least_recently_viewed_but_keeps_neighbours() {
        let mut b: Budget<usize, ()> = Budget::new(300);
        assert!(b.insert(1, (), 100, &[]).is_empty());
        assert!(b.insert(2, (), 100, &[]).is_empty());
        assert!(b.insert(3, (), 100, &[]).is_empty());
        b.get(&1); // 1 viewed recently; 2 is now the oldest
        assert_eq!(b.insert(4, (), 100, &[]), [2]);
        // 3 is the oldest but is a neighbour of the current photo: 1 goes instead.
        assert_eq!(b.insert(5, (), 100, &[3]), [1]);
        assert_eq!(b.used(), 300);
        assert!(b.contains(&3) && b.contains(&4) && b.contains(&5));
    }

    #[test]
    fn budget_never_evicts_what_is_needed() {
        let mut b: Budget<usize, ()> = Budget::new(100);
        b.insert(1, (), 80, &[]);
        // Both needed: over budget rather than dropping the current photo.
        assert!(b.insert(2, (), 80, &[1]).is_empty());
        assert_eq!(b.used(), 160);
        // Replacing an entry updates the size.
        b.insert(2, (), 10, &[1]);
        assert_eq!(b.used(), 90);
        assert_eq!(b.remove(&1), Some(()));
        assert_eq!(b.used(), 10);
        assert_eq!(b.len(), 1);
    }
}
