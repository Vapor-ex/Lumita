//! Library mode (design §2, §8; 0.2 basic form): a frosted side panel (All photos, Videos,
//! Favorites, Folders; drawn like the rest of the viewer, decision 34) and a grid of square
//! tiles, oldest at the top and opening at the newest. Tiles show their average color until the
//! thumbnail arrives; a month pill floats at the top while scrolling. The first launch shows a
//! card to choose photo folders.

use std::path::{Path, PathBuf};
use std::time::Instant;

use lumita_core::library::{Collection, Kind, Progress, Tile};
use lumita_render::gfx::{Color, GpuPhoto, Rect, color, rect};

/// Side panel and grid geometry (DIP).
pub const PANEL_W: f32 = 220.0;
const PANEL_X: f32 = 12.0;
const TOP: f32 = 52.0;
const GAP: f32 = 2.0;
const ROW_H: f32 = 32.0;
pub const MIN_COLUMNS: usize = 3;
pub const MAX_COLUMNS: usize = 10;

/// What a click in library mode lands on.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Tile(usize),
    Collection(Collection),
    Sources,
    Picker(PickerHit),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PickerHit {
    Toggle(usize),
    Add,
    Start,
}

/// The first-launch card: candidate folders, checked or not.
pub struct Picker {
    pub folders: Vec<(PathBuf, bool)>,
}

impl Picker {
    /// Pictures, and the iCloud Photos folder when it is not inside Pictures; already chosen
    /// folders come checked.
    pub fn new(current: &[PathBuf]) -> Self {
        let mut folders: Vec<(PathBuf, bool)> = current.iter().map(|p| (p.clone(), true)).collect();
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let mut offer = |p: PathBuf, checked: bool| {
            if p.is_dir() && !folders.iter().any(|(f, _)| same(f, &p)) {
                folders.push((p, checked && current.is_empty()));
            }
        };
        if let Some(h) = &home {
            let pictures = h.join("Pictures");
            offer(pictures.clone(), true);
            let icloud = h.join("Pictures").join("iCloud Photos").join("Photos");
            if !icloud.starts_with(&pictures) {
                offer(icloud, true);
            }
        }
        Self { folders }
    }

    /// The chosen folders, without any that sit inside another chosen one (they would be
    /// scanned twice).
    pub fn chosen(&self) -> Vec<PathBuf> {
        let picked: Vec<&PathBuf> = self
            .folders
            .iter()
            .filter(|(_, c)| *c)
            .map(|(p, _)| p)
            .collect();
        picked
            .iter()
            .filter(|p| !picked.iter().any(|q| q != *p && p.starts_with(q)))
            .map(|p| (*p).clone())
            .collect()
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

/// A side panel row: label, count, what it opens, indent.
pub type PanelRow = (String, Option<u64>, Hit, f32);

pub struct LibraryView {
    pub collection: Collection,
    pub tiles: Vec<Tile>,
    /// Folders with photos, and the source each belongs to (for display names).
    pub folders: Vec<(PathBuf, u64)>,
    pub sources: Vec<PathBuf>,
    pub columns: usize,
    /// Scroll offset of the grid (DIP from the top of the content).
    pub scroll: f32,
    /// Keep the grid at the newest photo until the user scrolls.
    pub at_end: bool,
    /// Scroll offset of the side panel's folder list.
    pub panel_scroll: f32,
    pub last_scroll: Option<Instant>,
    pub progress: Progress,
    pub picker: Option<Picker>,
}

impl LibraryView {
    pub fn new(collection: Collection) -> Self {
        Self {
            collection,
            tiles: Vec::new(),
            folders: Vec::new(),
            sources: Vec::new(),
            columns: 5,
            scroll: 0.0,
            at_end: true,
            panel_scroll: 0.0,
            last_scroll: None,
            progress: Progress::default(),
            picker: None,
        }
    }

    /// The grid's area in a `w × h` window.
    pub fn grid_area(w: f32, h: f32) -> Rect {
        rect(
            PANEL_X + PANEL_W + 12.0,
            0.0,
            (w - 12.0).max(PANEL_X + PANEL_W + 60.0),
            h,
        )
    }

    /// Tile size for the grid width (square tiles, `columns` across).
    pub fn tile_size(&self, area: &Rect) -> f32 {
        let cols = self.columns as f32;
        ((area.right - area.left - GAP * (cols - 1.0)) / cols).max(24.0)
    }

    fn content_height(&self, area: &Rect) -> f32 {
        let s = self.tile_size(area);
        let rows = self.tiles.len().div_ceil(self.columns.max(1)) as f32;
        TOP + rows * (s + GAP) + 24.0
    }

    pub fn max_scroll(&self, area: &Rect) -> f32 {
        (self.content_height(area) - (area.bottom - area.top)).max(0.0)
    }

    /// Keep the scroll in range (and at the end while `at_end`).
    pub fn clamp(&mut self, area: &Rect) {
        let max = self.max_scroll(area);
        if self.at_end {
            self.scroll = max;
        }
        self.scroll = self.scroll.clamp(0.0, max);
    }

    pub fn scroll_by(&mut self, dy: f32, area: &Rect) {
        self.scroll += dy;
        let max = self.max_scroll(area);
        self.scroll = self.scroll.clamp(0.0, max);
        self.at_end = self.scroll >= max - 1.0;
        self.last_scroll = Some(Instant::now());
    }

    /// Change the number of columns, keeping the tile at the middle of the view in place.
    pub fn zoom(&mut self, more_columns: bool, area: &Rect) {
        let old = self.columns;
        let new = if more_columns {
            old + 1
        } else {
            old.saturating_sub(1)
        }
        .clamp(MIN_COLUMNS, MAX_COLUMNS);
        if new == old {
            return;
        }
        let mid = self.scroll + (area.bottom - area.top) / 2.0 - TOP;
        let s = self.tile_size(area);
        let index = ((mid / (s + GAP)).max(0.0) as usize) * old;
        self.columns = new;
        let s = self.tile_size(area);
        self.scroll = TOP + (index / new) as f32 * (s + GAP) - (area.bottom - area.top) / 2.0;
        self.at_end = false;
        let max = self.max_scroll(area);
        self.scroll = self.scroll.clamp(0.0, max);
        self.at_end = self.scroll >= max - 1.0;
    }

    /// Visible tiles with their rectangles; `margin` rows beyond the view are included (for
    /// loading thumbnails ahead).
    pub fn visible(&self, area: &Rect, margin: usize) -> Vec<(usize, Rect)> {
        let s = self.tile_size(area);
        let step = s + GAP;
        let cols = self.columns.max(1);
        let first_row =
            (((self.scroll - TOP) / step).floor().max(0.0) as usize).saturating_sub(margin);
        let last_row = ((self.scroll + area.bottom - area.top - TOP) / step)
            .ceil()
            .max(0.0) as usize
            + margin;
        let mut out = Vec::new();
        for row in first_row..=last_row {
            for col in 0..cols {
                let i = row * cols + col;
                if i >= self.tiles.len() {
                    return out;
                }
                let x = area.left + col as f32 * step;
                let y = area.top + TOP + row as f32 * step - self.scroll;
                out.push((i, rect(x, y, x + s, y + s)));
            }
        }
        out
    }

    /// Where the tile at `i` is drawn now (for the zoom into the viewer).
    pub fn tile_rect(&self, i: usize, area: &Rect) -> Rect {
        let s = self.tile_size(area);
        let step = s + GAP;
        let cols = self.columns.max(1);
        let (row, col) = (i / cols, i % cols);
        let x = area.left + col as f32 * step;
        let y = area.top + TOP + row as f32 * step - self.scroll;
        rect(x, y, x + s, y + s)
    }

    /// Scroll so that tile `i` is in view (back from the viewer).
    pub fn reveal(&mut self, i: usize, area: &Rect) {
        let r = self.tile_rect(i, area);
        let h = area.bottom - area.top;
        if r.top < area.top + TOP || r.bottom > area.bottom {
            self.scroll += r.top - (area.top + h / 2.0 - (r.bottom - r.top) / 2.0);
        }
        let max = self.max_scroll(area);
        self.scroll = self.scroll.clamp(0.0, max);
        self.at_end = self.scroll >= max - 1.0;
    }

    /// The side panel's rows: (label, count, what it opens, indent).
    pub fn panel_rows(&self) -> Vec<PanelRow> {
        let mut rows = vec![
            (
                "All photos".to_string(),
                None,
                Hit::Collection(Collection::All),
                0.0,
            ),
            (
                "Videos".to_string(),
                None,
                Hit::Collection(Collection::Videos),
                0.0,
            ),
            (
                "Favorites".to_string(),
                None,
                Hit::Collection(Collection::Favorites),
                0.0,
            ),
        ];
        for (folder, count) in &self.folders {
            let source = self.sources.iter().find(|s| folder.starts_with(s));
            let (name, depth) = match source {
                Some(s) => {
                    let rel = folder.strip_prefix(s).unwrap_or(folder);
                    let depth = rel.components().count();
                    let name = if depth == 0 {
                        s.file_name().map_or_else(
                            || s.display().to_string(),
                            |n| n.to_string_lossy().into_owned(),
                        )
                    } else {
                        folder
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    };
                    (name, depth)
                }
                None => (folder.display().to_string(), 0),
            };
            rows.push((
                name,
                Some(*count),
                Hit::Collection(Collection::Folder(folder.clone())),
                depth as f32 * 12.0,
            ));
        }
        rows
    }

    pub fn panel_rect(h: f32) -> Rect {
        rect(PANEL_X, TOP, PANEL_X + PANEL_W, h - 12.0)
    }

    /// Rows of the panel with their rectangles (the folder list scrolls).
    pub fn panel_layout(&self, h: f32) -> Vec<(Rect, PanelRow, bool)> {
        let p = Self::panel_rect(h);
        let mut out = Vec::new();
        let mut y = p.top + 12.0;
        let rows = self.panel_rows();
        let list_bottom = p.bottom - 64.0;
        for (k, row) in rows.into_iter().enumerate() {
            let header_gap = if k == 3 { 30.0 } else { 0.0 };
            y += header_gap;
            let yy = if k >= 3 { y - self.panel_scroll } else { y };
            let r = rect(p.left + 8.0, yy, p.right - 8.0, yy + ROW_H);
            let shown =
                k < 3 || (r.top >= p.top + 12.0 + 3.0 * ROW_H + 30.0 && r.bottom <= list_bottom);
            let selected = row.2 == Hit::Collection(self.collection.clone());
            if shown {
                out.push((r, row, selected));
            }
            y += ROW_H;
        }
        out
    }

    /// The link to change folders, at the bottom of the panel.
    pub fn sources_rect(h: f32) -> Rect {
        let p = Self::panel_rect(h);
        rect(
            p.left + 16.0,
            p.bottom - 34.0,
            p.right - 16.0,
            p.bottom - 10.0,
        )
    }

    pub fn hit(&self, x: f32, y: f32, w: f32, h: f32) -> Option<Hit> {
        let inside = |r: &Rect| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if let Some(picker) = &self.picker {
            let l = picker_layout(picker, w, h);
            for (k, r) in l.rows.iter().enumerate() {
                if inside(r) {
                    return Some(Hit::Picker(PickerHit::Toggle(k)));
                }
            }
            if inside(&l.add) {
                return Some(Hit::Picker(PickerHit::Add));
            }
            if inside(&l.start) {
                return Some(Hit::Picker(PickerHit::Start));
            }
            return None;
        }
        if inside(&Self::panel_rect(h)) {
            if inside(&Self::sources_rect(h)) {
                return Some(Hit::Sources);
            }
            return self
                .panel_layout(h)
                .into_iter()
                .find(|(r, ..)| inside(r))
                .map(|(_, row, _)| row.2);
        }
        let area = Self::grid_area(w, h);
        self.visible(&area, 0)
            .into_iter()
            .find(|(_, r)| inside(r))
            .map(|(i, _)| Hit::Tile(i))
    }
}

pub struct PickerLayout {
    pub card: Rect,
    pub rows: Vec<Rect>,
    pub add: Rect,
    pub start: Rect,
}

pub fn picker_layout(p: &Picker, w: f32, h: f32) -> PickerLayout {
    let cw = 480.0_f32.min(w - 40.0);
    let ch = 190.0 + p.folders.len() as f32 * 36.0;
    let card = rect(
        w / 2.0 - cw / 2.0,
        h / 2.0 - ch / 2.0,
        w / 2.0 + cw / 2.0,
        h / 2.0 + ch / 2.0,
    );
    let mut y = card.top + 92.0;
    let rows = p
        .folders
        .iter()
        .map(|_| {
            let r = rect(card.left + 24.0, y, card.right - 24.0, y + 32.0);
            y += 36.0;
            r
        })
        .collect();
    let add = rect(
        card.left + 24.0,
        card.bottom - 56.0,
        card.left + 170.0,
        card.bottom - 24.0,
    );
    let start = rect(
        card.right - 124.0,
        card.bottom - 60.0,
        card.right - 24.0,
        card.bottom - 20.0,
    );
    PickerLayout {
        card,
        rows,
        add,
        start,
    }
}

/// "February 2024" in the user's language.
pub fn month_label(secs: i64) -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{DATE_YEARMONTH, GetDateFormatEx};
    use windows::core::PCWSTR;
    let (y, m, d, ..) = lumita_core::library::civil(secs);
    let st = SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDay: d as u16,
        ..Default::default()
    };
    let mut buf = [0u16; 64];
    let n = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            DATE_YEARMONTH,
            Some(&st),
            PCWSTR::null(),
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    if n <= 1 {
        return format!("{y}-{m:02}");
    }
    String::from_utf16_lossy(&buf[..n as usize - 1])
}

/// A video's length on its tile: "0:21".
pub fn short_duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn placeholder(t: &Tile) -> Color {
    match t.color {
        Some(c) => {
            let (r, g, b) = ((c >> 16) & 255, (c >> 8) & 255, c & 255);
            color(r << 16 | g << 8 | b, 1.0)
        }
        None => color(0x3a3a3a, 1.0),
    }
}

pub fn is_video(t: &Tile) -> bool {
    t.kind == Kind::Video
}

/// Thumbnails drawn in the grid, by asset id.
pub type Thumbs = lumita_render::filmstrip::Budget<i64, GpuPhoto>;

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(id: i64) -> Tile {
        Tile {
            id,
            taken: 0,
            width: 4,
            height: 3,
            kind: Kind::Photo,
            color: None,
            thumb: None,
            path: PathBuf::new(),
            duration: None,
        }
    }

    #[test]
    fn grid_opens_at_the_end_and_shows_what_fits() {
        let mut v = LibraryView::new(Collection::All);
        v.tiles = (0..100).map(tile).collect();
        let area = LibraryView::grid_area(1200.0, 800.0);
        v.clamp(&area);
        assert_eq!(v.scroll, v.max_scroll(&area));
        let vis = v.visible(&area, 0);
        assert!(vis.iter().any(|(i, _)| *i == 99), "the newest is visible");
        assert!(!vis.iter().any(|(i, _)| *i == 0));
        // Scrolling up leaves the end; zooming keeps a tile count per row in range.
        v.scroll_by(-500.0, &area);
        assert!(!v.at_end);
        v.zoom(true, &area);
        assert_eq!(v.columns, 6);
        for _ in 0..10 {
            v.zoom(true, &area);
        }
        assert_eq!(v.columns, MAX_COLUMNS);
    }

    #[test]
    fn nested_sources_are_chosen_once() {
        let p = Picker {
            folders: vec![
                (PathBuf::from(r"C:\Users\a\Pictures"), true),
                (
                    PathBuf::from(r"C:\Users\a\Pictures\iCloud Photos\Photos"),
                    true,
                ),
                (PathBuf::from(r"D:\Camera"), true),
                (PathBuf::from(r"E:\Old"), false),
            ],
        };
        assert_eq!(
            p.chosen(),
            vec![
                PathBuf::from(r"C:\Users\a\Pictures"),
                PathBuf::from(r"D:\Camera")
            ]
        );
    }
}
