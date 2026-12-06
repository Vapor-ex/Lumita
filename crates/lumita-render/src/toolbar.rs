//! The floating toolbar above the filmstrip and the auto-hide rule for controls (design §5.4).

use crate::gfx::{Rect, rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    RotateLeft,
    RotateRight,
    Delete,
    Info,
    Immersive,
    /// Videos: play or pause, and sound on or off (in place of the rotate buttons).
    PlayPause,
    Mute,
    /// Mark the photo as a favorite (or not).
    Favorite,
    /// Open the editor (photos only).
    Edit,
    /// Everything else: copy, share, albums, background, print, slideshow…
    More,
}

/// The toolbar's buttons: for a video, play/pause and mute replace rotate (design §5.8), and
/// there is no editor.
pub fn actions(video: bool) -> Vec<Action> {
    if video {
        vec![
            Action::PlayPause,
            Action::Mute,
            Action::Favorite,
            Action::Delete,
            Action::Info,
            Action::Immersive,
            Action::More,
        ]
    } else {
        vec![
            Action::RotateLeft,
            Action::RotateRight,
            Action::Edit,
            Action::Favorite,
            Action::Delete,
            Action::Info,
            Action::Immersive,
            Action::More,
        ]
    }
}

/// Playback icons: play or pause, sound or muted.
pub const GLYPH_PLAY: char = '\u{E768}';
pub const GLYPH_PAUSE: char = '\u{E769}';
pub const GLYPH_SOUND: char = '\u{E767}';
pub const GLYPH_MUTED: char = '\u{E74F}';
/// Favorite: outline and filled heart.
pub const GLYPH_HEART: char = '\u{EB51}';
pub const GLYPH_HEART_FILLED: char = '\u{EB52}';
/// The viewer's Library button.
pub const GLYPH_LIBRARY: char = '\u{E8A9}';

/// Button size and the toolbar's distance from the window bottom (DIP).
pub const BUTTON: f32 = 40.0;
pub const FROM_BOTTOM: f32 = 138.0;
/// Controls fade out after this long without pointer movement.
pub const IDLE_SECS: f32 = 2.0;

/// The icon for each action (Segoe Fluent Icons code points) and whether it is drawn mirrored:
/// rotate left is the rotate-right arrow flipped.
pub fn glyph(a: Action) -> (char, bool) {
    match a {
        Action::RotateLeft => ('\u{E7AD}', true),
        Action::RotateRight => ('\u{E7AD}', false),
        Action::Delete => ('\u{E74D}', false),
        Action::Info => ('\u{E946}', false),
        Action::Immersive => ('\u{E740}', false),
        Action::PlayPause => (GLYPH_PLAY, false),
        Action::Mute => (GLYPH_SOUND, false),
        Action::Favorite => (GLYPH_HEART, false),
        Action::Edit => ('\u{E70F}', false),
        Action::More => ('\u{E712}', false),
    }
}

/// Previous and next: round buttons at the left and right edges, vertically centered on the
/// photo area, shown with the other controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Previous,
    Next,
}

pub const CHEVRON_LEFT: char = '\u{E76B}';
pub const CHEVRON_RIGHT: char = '\u{E76C}';

/// The previous and next buttons (DIP).
pub fn nav_buttons(width: f32, height: f32) -> [(Nav, Rect); 2] {
    let a = crate::chrome::photo_area(width, height);
    let cy = (a.top + a.bottom) / 2.0;
    let (inset, r) = (12.0, BUTTON / 2.0);
    [
        (Nav::Previous, rect(inset, cy - r, inset + BUTTON, cy + r)),
        (
            Nav::Next,
            rect(width - inset - BUTTON, cy - r, width - inset, cy + r),
        ),
    ]
}

/// The previous or next button under `(x, y)`.
pub fn nav_hit(width: f32, height: f32, x: f32, y: f32) -> Option<Nav> {
    nav_buttons(width, height)
        .into_iter()
        .find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        .map(|(n, _)| n)
}

/// The toolbar's pill (DIP).
pub fn bar(width: f32, height: f32, video: bool) -> Rect {
    let w = BUTTON * actions(video).len() as f32 + 20.0;
    let top = height - FROM_BOTTOM;
    rect(
        width / 2.0 - w / 2.0,
        top,
        width / 2.0 + w / 2.0,
        top + BUTTON,
    )
}

/// Each button's rectangle (DIP).
pub fn buttons(width: f32, height: f32, video: bool) -> Vec<(Action, Rect)> {
    let b = bar(width, height, video);
    actions(video)
        .into_iter()
        .enumerate()
        .map(|(k, a)| {
            let x = b.left + 10.0 + k as f32 * BUTTON;
            (a, rect(x, b.top, x + BUTTON, b.bottom))
        })
        .collect()
}

/// The button under `(x, y)`.
pub fn hit(width: f32, height: f32, video: bool, x: f32, y: f32) -> Option<Action> {
    buttons(width, height, video)
        .into_iter()
        .find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        .map(|(a, _)| a)
}

/// Whether controls should be visible: shown while the pointer moved recently or rests on a
/// control; hidden in immersive mode until the pointer moves again.
pub fn controls_visible(idle_secs: f32, over_control: bool, immersive: bool) -> bool {
    !immersive && (over_control || idle_secs < IDLE_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_is_centered_above_the_filmstrip() {
        let b = bar(1000.0, 800.0, false);
        assert!(((b.left + b.right) / 2.0 - 500.0).abs() < 1e-3);
        assert!(b.bottom <= 800.0 - crate::filmstrip::FROM_BOTTOM);
    }

    #[test]
    fn hit_each_button() {
        for (a, r) in buttons(1000.0, 800.0, false) {
            let (x, y) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
            assert_eq!(hit(1000.0, 800.0, false, x, y), Some(a));
        }
        assert_eq!(hit(1000.0, 800.0, false, 10.0, 10.0), None);
        assert!(
            !actions(true).contains(&Action::Edit),
            "no editor for videos"
        );
        let width = |b: Rect| b.right - b.left;
        assert!(width(bar(1000.0, 800.0, true)) < width(bar(1000.0, 800.0, false)));
    }

    #[test]
    fn nav_buttons_sit_at_the_sides() {
        let [(p, l), (n, r)] = nav_buttons(1000.0, 800.0);
        assert_eq!((p, n), (Nav::Previous, Nav::Next));
        assert!(l.right < 100.0 && r.left > 900.0);
        let mid = |r: Rect| ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        assert_eq!(
            nav_hit(1000.0, 800.0, mid(l).0, mid(l).1),
            Some(Nav::Previous)
        );
        assert_eq!(nav_hit(1000.0, 800.0, mid(r).0, mid(r).1), Some(Nav::Next));
        assert_eq!(nav_hit(1000.0, 800.0, 500.0, 400.0), None);
    }

    #[test]
    fn auto_hide_rule() {
        assert!(controls_visible(0.5, false, false));
        assert!(!controls_visible(2.5, false, false));
        assert!(controls_visible(9.0, true, false));
        assert!(!controls_visible(0.0, true, true));
    }
}
