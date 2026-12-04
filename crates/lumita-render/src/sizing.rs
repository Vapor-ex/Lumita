//! How large a photo is shown: natural size, the screen cap, the minimum display size and the
//! zoom range (design §5.1, docs/design.md#51-photo-size).
//!
//! A **zoom** is physical pixels per photo pixel: 1.0 is natural size (one photo pixel on one
//! screen pixel). Sizes are in effective pixels (DIP): physical pixels divided by the scale factor.

/// A width and height, in DIP unless stated otherwise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

impl Size {
    pub const fn new(w: f64, h: f64) -> Self {
        Self { w, h }
    }

    fn short(self) -> f64 {
        self.w.min(self.h)
    }
}

/// The monitor a photo opens on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    /// Windows scale factor: 1.0 at 100%, 1.5 at 150%.
    pub scale: f64,
    /// Work area (screen minus taskbar), in DIP.
    pub work_area: Size,
}

/// Tunable constants; [`Rules::default`] holds the design's values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rules {
    /// A photo opens no larger than this fraction of the work area (0.5–0.7).
    pub cap: f64,
    /// Minimum display size: a short side of at least this many DIP …
    pub min_short_dip: f64,
    /// … or this fraction of the work area's short side, whichever is larger.
    pub min_short_fraction: f64,
    /// Zooming in stops at this zoom (8.0 = 800%).
    pub max_zoom: f64,
    /// Enlargements beyond this zoom use nearest-neighbor filtering (crisp pixels).
    pub nearest_above: f64,
    /// Zooming snaps to "fit" and "100%" within this relative distance.
    pub snap: f64,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            cap: 0.65,
            min_short_dip: 160.0,
            min_short_fraction: 0.25,
            max_zoom: 8.0,
            nearest_above: 4.0,
            snap: 0.03,
        }
    }
}

/// How the photo's pixels are filtered when drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    HighQuality,
    Nearest,
}

/// Sizing for one photo of a given pixel size on one display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizing {
    px: Size,
    display: Display,
    rules: Rules,
}

impl Sizing {
    pub fn new(width_px: u32, height_px: u32, display: Display, rules: Rules) -> Self {
        let px = Size::new(f64::from(width_px.max(1)), f64::from(height_px.max(1)));
        Self { px, display, rules }
    }

    /// The zoom at which the photo fits in `area` (DIP).
    pub fn fit_zoom(&self, area: Size) -> f64 {
        let s = self.display.scale;
        (area.w * s / self.px.w).min(area.h * s / self.px.h)
    }

    /// The largest zoom allowed on open: the photo fits in `cap` × the work area.
    fn cap_zoom(&self) -> f64 {
        let a = self.display.work_area;
        self.fit_zoom(Size::new(a.w * self.rules.cap, a.h * self.rules.cap))
    }

    /// The zoom that gives the minimum display size.
    pub fn min_display_zoom(&self) -> f64 {
        let r = &self.rules;
        let short_dip = r
            .min_short_dip
            .max(r.min_short_fraction * self.display.work_area.short());
        short_dip * self.display.scale / self.px.short()
    }

    /// The zoom a photo opens at: natural size, enlarged to the minimum display size, scaled down
    /// to the cap. The cap wins over the minimum, so extreme panoramas still fit on screen.
    pub fn initial_zoom(&self) -> f64 {
        1.0_f64.max(self.min_display_zoom()).min(self.cap_zoom())
    }

    /// The photo's size in DIP at `zoom`.
    pub fn size_at(&self, zoom: f64) -> Size {
        let k = zoom / self.display.scale;
        Size::new(self.px.w * k, self.px.h * k)
    }

    /// The zoom range `(lowest, highest)` in a viewer area of `viewport` DIP.
    ///
    /// Zooming out stops at the opening size or "fit", whichever is smaller, and never below the
    /// minimum display size unless the window itself is smaller. Zooming in goes to 800%, or
    /// further when the minimum display size already needs more (tiny images).
    pub fn zoom_range(&self, viewport: Size) -> (f64, f64) {
        let fit = self.fit_zoom(viewport);
        let lower = self
            .initial_zoom()
            .min(fit)
            .max(self.min_display_zoom().min(fit));
        (lower, self.rules.max_zoom.max(lower))
    }

    /// Clamp a requested zoom to the range, snapping to "fit" and "100%" when close.
    pub fn clamp_zoom(&self, zoom: f64, viewport: Size) -> f64 {
        let (lo, hi) = self.zoom_range(viewport);
        let fit = self.fit_zoom(viewport);
        let z = [fit, 1.0]
            .into_iter()
            .find(|t| (zoom / t - 1.0).abs() <= self.rules.snap)
            .unwrap_or(zoom);
        z.clamp(lo, hi)
    }

    /// The filter to draw with at `zoom`.
    pub fn filter(&self, zoom: f64) -> Filter {
        if zoom > self.rules.nearest_above {
            Filter::Nearest
        } else {
            Filter::HighQuality
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2560 × 1440 physical screen with a 48 px taskbar, at the given scaling.
    fn laptop(scale: f64) -> Display {
        Display {
            scale,
            work_area: Size::new(2560.0 / scale, (1440.0 - 48.0) / scale),
        }
    }

    fn sizing(w: u32, h: u32, scale: f64) -> Sizing {
        Sizing::new(w, h, laptop(scale), Rules::default())
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    const SCALES: [f64; 3] = [1.0, 1.5, 2.0];

    #[test]
    fn natural_size_keeps_physical_size() {
        for s in SCALES {
            let z = sizing(800, 600, s);
            assert!(close(z.initial_zoom(), 1.0), "{s}");
            let d = z.size_at(1.0);
            assert!(close(d.w, 800.0 / s) && close(d.h, 600.0 / s));
        }
    }

    #[test]
    fn large_photo_fits_the_cap() {
        for s in SCALES {
            let z = sizing(4032, 3024, s);
            let d = z.size_at(z.initial_zoom());
            let a = laptop(s).work_area;
            assert!(d.w <= a.w * 0.65 + 1e-6 && d.h <= a.h * 0.65 + 1e-6);
            assert!(close(d.h, a.h * 0.65), "height limits at {s}");
        }
    }

    #[test]
    fn small_photo_is_enlarged_to_the_minimum() {
        for s in SCALES {
            let z = sizing(200, 150, s);
            let d = z.size_at(z.initial_zoom());
            let min_short = 160f64.max(0.25 * laptop(s).work_area.short());
            assert!(close(d.h, min_short), "{s}: {d:?}");
            assert_eq!(z.filter(z.initial_zoom()), Filter::HighQuality);
        }
    }

    #[test]
    fn tiny_image_is_not_a_dot_and_uses_nearest() {
        for s in SCALES {
            let z = sizing(32, 32, s);
            let d = z.size_at(z.initial_zoom());
            assert!(d.w >= 160.0, "{s}: {d:?}");
            assert_eq!(z.filter(z.initial_zoom()), Filter::Nearest);
            let (lo, hi) = z.zoom_range(Size::new(1200.0, 800.0));
            assert!(
                hi >= lo && hi > 8.0,
                "zoom-in limit never below the opening size"
            );
        }
    }

    #[test]
    fn minimum_tracks_screen_size_on_large_screens() {
        // 4K at 200%: work area 1920 × 1056 DIP, so the minimum short side is 264 DIP, not 160.
        let d = Display {
            scale: 2.0,
            work_area: Size::new(1920.0, 1056.0),
        };
        let z = Sizing::new(64, 64, d, Rules::default());
        assert!(close(z.size_at(z.initial_zoom()).w, 264.0));
    }

    #[test]
    fn extreme_panorama_stays_on_screen() {
        for s in SCALES {
            let z = sizing(20000, 500, s);
            let d = z.size_at(z.initial_zoom());
            assert!(close(d.w, laptop(s).work_area.w * 0.65), "{s}: {d:?}");
        }
        // A thin strip: the minimum would make it enormous, so the cap wins.
        let z = sizing(4000, 10, 1.5);
        assert!(z.size_at(z.initial_zoom()).w <= laptop(1.5).work_area.w * 0.65 + 1e-6);
    }

    #[test]
    fn extreme_portrait_stays_on_screen() {
        for s in SCALES {
            let z = sizing(300, 6000, s);
            let d = z.size_at(z.initial_zoom());
            assert!(close(d.h, laptop(s).work_area.h * 0.65), "{s}: {d:?}");
        }
    }

    #[test]
    fn zoom_range_for_large_photos() {
        let z = sizing(6000, 4000, 1.5);
        let view = Size::new(1200.0, 700.0);
        let (lo, hi) = z.zoom_range(view);
        assert!(close(lo, z.fit_zoom(view).min(z.initial_zoom())));
        assert!(close(hi, 8.0));
        assert!(close(z.clamp_zoom(0.01, view), lo));
        assert!(close(z.clamp_zoom(100.0, view), 8.0));
    }

    #[test]
    fn zoom_out_returns_to_opening_size_for_small_photos() {
        // A photo smaller than the window can always go back to the size it opened at.
        let z = sizing(800, 600, 1.0);
        assert!(close(z.zoom_range(Size::new(1600.0, 900.0)).0, 1.0));
    }

    #[test]
    fn zoom_out_never_below_minimum_in_normal_windows() {
        let z = sizing(200, 150, 1.5);
        let (lo, _) = z.zoom_range(Size::new(1400.0, 800.0));
        assert!(lo >= z.min_display_zoom() - 1e-9);
    }

    #[test]
    fn tiny_window_still_fits() {
        let z = sizing(200, 150, 1.0);
        let view = Size::new(120.0, 90.0);
        assert!(close(z.zoom_range(view).0, z.fit_zoom(view)));
    }

    #[test]
    fn snaps_to_natural_size() {
        let z = sizing(4000, 3000, 1.0);
        let view = Size::new(1600.0, 1000.0);
        assert!(close(z.clamp_zoom(1.02, view), 1.0));
        assert!(close(z.clamp_zoom(1.5, view), 1.5));
    }

    #[test]
    fn snaps_to_fit() {
        // Window larger than the opening size, so "fit" lies inside the zoom range.
        let z = sizing(4000, 3000, 1.0);
        let view = Size::new(2400.0, 1300.0);
        let fit = z.fit_zoom(view);
        assert!(fit > z.zoom_range(view).0);
        assert!(close(z.clamp_zoom(fit * 1.02, view), fit));
    }

    #[test]
    fn nearest_only_above_four_times() {
        let z = sizing(1000, 1000, 1.0);
        assert_eq!(z.filter(4.0), Filter::HighQuality);
        assert_eq!(z.filter(4.01), Filter::Nearest);
    }

    #[test]
    fn zero_sized_input_does_not_panic() {
        let z = sizing(0, 0, 1.0);
        assert!(z.initial_zoom().is_finite() && z.initial_zoom() > 0.0);
    }
}
