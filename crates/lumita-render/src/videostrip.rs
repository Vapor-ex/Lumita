//! The video frame strip in the filmstrip (design §5.8, #71): when the current item is a video,
//! its tile unfolds into frames under a fixed playhead at the filmstrip's center, neighbours stay
//! attached at both ends, and dragging the strip scrubs.

use crate::filmstrip::{GAP, THUMB};
use crate::gfx::{Rect, rect};

/// Seconds one frame tile stands for, before the length cap applies.
pub const SECS_PER_TILE: f64 = 2.0;
pub const MIN_TILES: usize = 4;
pub const MAX_TILES: usize = 40;

/// How many frame tiles a video of `duration` seconds gets.
pub fn tiles(duration: f64) -> usize {
    let n = (duration.max(0.0) / SECS_PER_TILE).ceil() as usize;
    n.clamp(MIN_TILES, MAX_TILES)
}

/// The strip's width (DIP).
pub fn strip_width(duration: f64) -> f32 {
    tiles(duration) as f32 * THUMB
}

/// What is on screen in the filmstrip while a video is current.
#[derive(Debug, PartialEq)]
pub struct Layout {
    /// The whole strip (may extend beyond the window).
    pub strip: Rect,
    /// Visible frame tiles: (time in seconds at the tile's middle, rect).
    pub frames: Vec<(f64, Rect)>,
    /// Visible neighbours: (filmstrip index, rect).
    pub neighbours: Vec<(usize, Rect)>,
    /// The playhead's x (the filmstrip's center).
    pub playhead: f32,
}

/// Lay out the filmstrip for video `current` of `n` items, `duration` seconds long, at playback
/// position `position`, in a window `width` DIP wide with thumbnails at `top`.
pub fn layout(
    n: usize,
    current: usize,
    duration: f64,
    position: f64,
    width: f32,
    top: f32,
) -> Layout {
    let playhead = width / 2.0;
    let w = strip_width(duration);
    let frac = if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let left = playhead - frac as f32 * w;
    let strip = rect(left, top, left + w, top + THUMB);
    let count = tiles(duration);
    let visible = |r: &Rect| r.right > 0.0 && r.left < width;
    let frames = (0..count)
        .map(|i| {
            let x = left + i as f32 * THUMB;
            let t = duration * (i as f64 + 0.5) / count as f64;
            (t, rect(x, top, x + THUMB, top + THUMB))
        })
        .filter(|(_, r)| visible(r))
        .collect();
    let mut neighbours = Vec::new();
    let step = THUMB + GAP;
    // Before the video, leftwards from the strip's start.
    let mut x = left - GAP - THUMB;
    let mut i = current;
    while i > 0 && x + THUMB > 0.0 {
        i -= 1;
        neighbours.push((i, rect(x, top, x + THUMB, top + THUMB)));
        x -= step;
    }
    // After it, rightwards from the strip's end.
    let mut x = left + w + GAP;
    let mut i = current + 1;
    while i < n && x < width {
        neighbours.push((i, rect(x, top, x + THUMB, top + THUMB)));
        x += step;
        i += 1;
    }
    neighbours.retain(|(_, r)| visible(r));
    neighbours.sort_by_key(|(i, _)| *i);
    Layout {
        strip,
        frames,
        neighbours,
        playhead,
    }
}

/// The result of dragging the strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scrub {
    /// Seek the video to this position (seconds).
    Seek(f64),
    /// Dragged past the start or end by more than half a tile: go to the neighbouring item.
    Previous,
    Next,
}

/// Dragging the strip by `dx` DIP (right is positive: the strip moves right, so time goes back)
/// from playback position `from`.
pub fn scrub(from: f64, dx: f32, duration: f64) -> Scrub {
    if duration <= 0.0 {
        return Scrub::Seek(0.0);
    }
    let secs_per_dip = duration / f64::from(strip_width(duration));
    let to = from - f64::from(dx) * secs_per_dip;
    let overshoot = f64::from(THUMB / 2.0) * secs_per_dip;
    if to < -overshoot {
        Scrub::Previous
    } else if to > duration + overshoot {
        Scrub::Next
    } else {
        Scrub::Seek(to.clamp(0.0, duration))
    }
}

/// The time pill's text: `0:12 / 1:05`, with hours when needed.
pub fn time_label(position: f64, duration: f64) -> String {
    fn fmt(s: f64, hours: bool) -> String {
        let s = s.max(0.0).floor() as u64;
        if hours {
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        }
    }
    let hours = duration >= 3600.0;
    format!("{} / {}", fmt(position, hours), fmt(duration, hours))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_length_follows_duration() {
        assert_eq!(tiles(1.5), MIN_TILES); // Live Photo motion
        assert_eq!(tiles(6.0), MIN_TILES);
        assert_eq!(tiles(30.0), 15);
        assert_eq!(tiles(80.0), 40);
        assert_eq!(tiles(600.0), MAX_TILES);
        assert_eq!(strip_width(30.0), 15.0 * THUMB);
    }

    #[test]
    fn at_the_start_previous_photos_stay_visible() {
        let l = layout(20, 10, 30.0, 0.0, 640.0, 0.0);
        assert_eq!(l.strip.left, 320.0);
        assert!(
            l.neighbours.iter().all(|(i, _)| *i < 10),
            "{:?}",
            l.neighbours
        );
        assert!(l.neighbours.len() >= 4);
        assert!(l.frames.iter().all(|(_, r)| r.left >= 320.0));
    }

    #[test]
    fn halfway_through_a_long_video_only_frames_show() {
        let l = layout(20, 10, 600.0, 300.0, 640.0, 0.0);
        assert!(l.neighbours.is_empty());
        let covered: f32 = l
            .frames
            .iter()
            .map(|(_, r)| r.right.min(640.0) - r.left.max(0.0))
            .sum();
        assert!((covered - 640.0).abs() < 1e-3);
    }

    #[test]
    fn short_clip_keeps_neighbours_on_both_sides() {
        let l = layout(20, 10, 6.0, 3.0, 640.0, 0.0);
        assert!(l.neighbours.iter().any(|(i, _)| *i < 10));
        assert!(l.neighbours.iter().any(|(i, _)| *i > 10));
        assert_eq!(l.frames.len(), MIN_TILES);
    }

    #[test]
    fn near_the_end_next_photos_come_in() {
        let l = layout(20, 10, 30.0, 29.0, 640.0, 0.0);
        assert!(l.neighbours.iter().any(|(i, _)| *i == 11));
        assert!(!l.neighbours.iter().any(|(i, _)| *i < 10));
    }

    #[test]
    fn edges_of_the_folder() {
        let l = layout(1, 0, 30.0, 0.0, 640.0, 0.0);
        assert!(l.neighbours.is_empty());
    }

    #[test]
    fn scrubbing() {
        // 30 s over 15 tiles: 2 s per tile, so dragging left by one tile moves 2 s forward.
        assert_eq!(scrub(10.0, -THUMB, 30.0), Scrub::Seek(12.0));
        assert_eq!(scrub(10.0, THUMB, 30.0), Scrub::Seek(8.0));
        // A little past the end clamps; further snaps to the neighbour.
        assert_eq!(scrub(29.0, -THUMB / 4.0, 30.0), Scrub::Seek(29.5));
        assert_eq!(scrub(29.5, -THUMB / 2.0, 30.0), Scrub::Seek(30.0));
        assert_eq!(scrub(29.0, -2.0 * THUMB, 30.0), Scrub::Next);
        assert_eq!(scrub(0.5, 2.0 * THUMB, 30.0), Scrub::Previous);
        assert_eq!(scrub(0.0, 10.0, 0.0), Scrub::Seek(0.0));
    }

    #[test]
    fn labels() {
        assert_eq!(time_label(12.4, 65.0), "0:12 / 1:05");
        assert_eq!(time_label(0.0, 3725.0), "0:00:00 / 1:02:05");
    }
}
