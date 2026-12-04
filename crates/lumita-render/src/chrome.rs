//! Window chrome (design §4.1): Lumita draws its own caption buttons on a small frosted patch in
//! the top-right corner and answers `WM_NCHITTEST` itself, so Windows still provides dragging,
//! resizing, snapping and snap layouts (on hover over maximize).
//!
//! Layout and hit-testing are pure functions of the window size, so they are unit-tested.

use crate::gfx::{Rect, rect};

/// Viewer layout, in DIP.
pub mod layout {
    /// Space above the photo (caption buttons, library button).
    pub const TOP: f32 = 56.0;
    /// Space below the photo (toolbar and filmstrip).
    pub const BOTTOM: f32 = 150.0;
    pub const SIDE: f32 = 40.0;
    /// Smallest window.
    pub const MIN_W: f32 = 640.0;
    pub const MIN_H: f32 = 480.0;
    /// Photo corner radius (Windows 11 window radius) and small elements.
    pub const RADIUS: f32 = 8.0;
    pub const RADIUS_SMALL: f32 = 4.0;

    pub const BUTTON_W: f32 = 46.0;
    pub const BUTTON_H: f32 = 32.0;
    pub const PATCH_PAD: f32 = 8.0;
    /// Resize border inside the window edge.
    pub const RESIZE: f32 = 6.0;
}

/// Where a point in the window is, in `WM_NCHITTEST` terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Client,
    Caption,
    Minimize,
    Maximize,
    Close,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Hit {
    /// The `HT*` code for `WM_NCHITTEST`.
    pub fn code(self) -> u32 {
        use windows::Win32::UI::WindowsAndMessaging::*;
        match self {
            Hit::Client => HTCLIENT,
            Hit::Caption => HTCAPTION,
            Hit::Minimize => HTMINBUTTON,
            Hit::Maximize => HTMAXBUTTON,
            Hit::Close => HTCLOSE,
            Hit::Left => HTLEFT,
            Hit::Right => HTRIGHT,
            Hit::Top => HTTOP,
            Hit::Bottom => HTBOTTOM,
            Hit::TopLeft => HTTOPLEFT,
            Hit::TopRight => HTTOPRIGHT,
            Hit::BottomLeft => HTBOTTOMLEFT,
            Hit::BottomRight => HTBOTTOMRIGHT,
        }
    }

    pub fn is_button(self) -> bool {
        matches!(self, Hit::Minimize | Hit::Maximize | Hit::Close)
    }

    pub fn from_code(code: u32) -> Option<Self> {
        [Hit::Minimize, Hit::Maximize, Hit::Close]
            .into_iter()
            .find(|h| h.code() == code)
    }
}

/// Minimize, maximize and close buttons, left to right, for a window `width` DIP wide.
pub fn caption_buttons(width: f32) -> [Rect; 3] {
    use layout::*;
    let right = width - PATCH_PAD;
    std::array::from_fn(|k| {
        let r = right - (2 - k) as f32 * BUTTON_W;
        rect(r - BUTTON_W, PATCH_PAD, r, PATCH_PAD + BUTTON_H)
    })
}

/// The frosted patch behind the caption buttons.
pub fn caption_patch(width: f32) -> Rect {
    let b = caption_buttons(width);
    rect(b[0].left, b[0].top, b[2].right, b[2].bottom)
}

fn inside(r: Rect, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// What lies under `(x, y)` (DIP) in a window of `w × h` DIP. `interactive` lists areas that take
/// the mouse themselves (controls, a zoomed photo that can be dragged); everything else drags the
/// window, as the viewer has no title bar.
pub fn hit_test(x: f32, y: f32, w: f32, h: f32, maximized: bool, interactive: &[Rect]) -> Hit {
    if !maximized {
        let e = layout::RESIZE;
        let (l, r, t, b) = (x < e, x >= w - e, y < e, y >= h - e);
        match (l, r, t, b) {
            (true, _, true, _) => return Hit::TopLeft,
            (_, true, true, _) => return Hit::TopRight,
            (true, _, _, true) => return Hit::BottomLeft,
            (_, true, _, true) => return Hit::BottomRight,
            (true, ..) => return Hit::Left,
            (_, true, ..) => return Hit::Right,
            (_, _, true, _) => return Hit::Top,
            (.., true) => return Hit::Bottom,
            _ => {}
        }
    }
    let buttons = caption_buttons(w);
    for (r, hit) in buttons
        .iter()
        .zip([Hit::Minimize, Hit::Maximize, Hit::Close])
    {
        if inside(*r, x, y) {
            return hit;
        }
    }
    if interactive.iter().any(|r| inside(*r, x, y)) {
        Hit::Client
    } else {
        Hit::Caption
    }
}

/// The window size on open (DIP): the photo plus room for the controls, within the work area and
/// no smaller than the minimum window (design §5.1, point 5).
pub fn initial_window(photo: (f32, f32), work_area: (f32, f32)) -> (f32, f32) {
    use layout::*;
    let w = (photo.0 + 2.0 * SIDE).max(MIN_W).min(work_area.0);
    let h = (photo.1 + TOP + BOTTOM).max(MIN_H).min(work_area.1);
    (w, h)
}

/// The area the photo is laid out in (DIP).
pub fn photo_area(w: f32, h: f32) -> Rect {
    use layout::*;
    rect(SIDE, TOP, (w - SIDE).max(SIDE), (h - BOTTOM).max(TOP))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_sit_in_the_top_right_corner() {
        let b = caption_buttons(1000.0);
        assert_eq!(b[2].right, 1000.0 - layout::PATCH_PAD);
        assert_eq!(b[0].right, b[1].left);
        assert_eq!(b[1].right, b[2].left);
        assert_eq!(caption_patch(1000.0).left, b[0].left);
    }

    #[test]
    fn hit_test_regions() {
        let (w, h) = (1000.0, 700.0);
        let b = caption_buttons(w);
        let mid = |r: Rect| ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        for (r, hit) in b.iter().zip([Hit::Minimize, Hit::Maximize, Hit::Close]) {
            let (x, y) = mid(*r);
            assert_eq!(hit_test(x, y, w, h, false, &[]), hit);
        }
        assert_eq!(hit_test(500.0, 300.0, w, h, false, &[]), Hit::Caption);
        let photo = rect(100.0, 100.0, 900.0, 500.0);
        assert_eq!(hit_test(500.0, 300.0, w, h, false, &[photo]), Hit::Client);
        assert_eq!(hit_test(1.0, 1.0, w, h, false, &[]), Hit::TopLeft);
        assert_eq!(hit_test(999.0, 699.0, w, h, false, &[]), Hit::BottomRight);
        assert_eq!(hit_test(1.0, 300.0, w, h, false, &[]), Hit::Left);
        assert_eq!(hit_test(500.0, 699.5, w, h, false, &[]), Hit::Bottom);
    }

    #[test]
    fn no_resize_borders_when_maximized() {
        assert_eq!(hit_test(1.0, 300.0, 1000.0, 700.0, true, &[]), Hit::Caption);
        // The close button reaches the corner area but resize wins when not maximized.
        assert_eq!(
            hit_test(999.0, 2.0, 1000.0, 700.0, false, &[]),
            Hit::TopRight
        );
    }

    #[test]
    fn codes_round_trip_for_buttons() {
        for h in [Hit::Minimize, Hit::Maximize, Hit::Close] {
            assert_eq!(Hit::from_code(h.code()), Some(h));
            assert!(h.is_button());
        }
        assert_eq!(Hit::from_code(Hit::Caption.code()), None);
    }

    #[test]
    fn initial_window_fits_photo_and_screen() {
        assert_eq!(
            initial_window((800.0, 600.0), (2560.0, 1392.0)),
            (880.0, 806.0)
        );
        // Small photo: minimum window.
        assert_eq!(
            initial_window((200.0, 150.0), (2560.0, 1392.0)),
            (640.0, 480.0)
        );
        // Never larger than the work area.
        let (w, h) = initial_window((1700.0, 905.0), (1706.0, 928.0));
        assert!(w <= 1706.0 && h <= 928.0);
    }

    #[test]
    fn photo_area_never_inverts() {
        let a = photo_area(50.0, 50.0);
        assert!(a.right >= a.left && a.bottom >= a.top);
    }
}
