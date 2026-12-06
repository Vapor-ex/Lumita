//! Library mode (design §2, §8): a frosted side panel (Years, Months, All photos, Videos,
//! Favorites, Albums, Folders; drawn like the rest of the viewer, decision 34) and the content:
//! a grid of square tiles (oldest at the top, opening at the newest), or year and month cards.
//! Tiles show their average color until the thumbnail arrives; a month pill floats at the top
//! while scrolling. The first launch shows a card to choose photo folders.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use lumita_core::library::{Album, Collection, Kind, Progress, Tile};
use lumita_render::gfx::{Color, GpuPhoto, Rect, color, rect};

/// Side panel and grid geometry (DIP).
pub const PANEL_W: f32 = 220.0;
const PANEL_X: f32 = 12.0;
const TOP: f32 = 52.0;
const GAP: f32 = 2.0;
/// Space between year and month cards.
const CARD_GAP: f32 = 12.0;
const ROW_H: f32 = 32.0;
/// Rows of the panel that never scroll (Years … Favorites).
const FIXED_ROWS: usize = 5;
pub const MIN_COLUMNS: usize = 3;
pub const MAX_COLUMNS: usize = 10;

/// What the content shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Tiles of the current collection.
    Grid,
    /// One card per year.
    Years,
    /// One card per month.
    Months,
}

/// What a click in library mode lands on.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Tile(usize),
    Card(usize),
    Mode(Mode),
    Collection(Collection),
    NewAlbum,
    Sources,
    Picker(PickerHit),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PickerHit {
    Toggle(usize),
    Add,
    Start,
}

/// A year or a month: its photos are `tiles[first..end]`, `hero` the one shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub label: String,
    pub count: usize,
    pub first: usize,
    pub hero: usize,
    pub year: i64,
    pub month: u32,
}

/// Year or month cards for tiles in date order. The hero is a favorite-free, stable choice: the
/// photo in the middle of the period (design §8.4: until photos are scored).
pub fn cards(tiles: &[Tile], by_month: bool, label: impl Fn(i64, i64, u32) -> String) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::new();
    let mut start = 0;
    let key = |t: &Tile| {
        let (y, m, ..) = lumita_core::library::civil(t.taken);
        (y, if by_month { m } else { 0 })
    };
    for i in 0..=tiles.len() {
        let boundary = i == tiles.len() || (i > start && key(&tiles[i]) != key(&tiles[start]));
        if boundary && i > start {
            let (y, m) = key(&tiles[start]);
            let count = i - start;
            // Prefer a photo over a video for the hero.
            let mid = start + count / 2;
            let hero = (start..i)
                .min_by_key(|&k| (tiles[k].kind == Kind::Video, k.abs_diff(mid)))
                .unwrap_or(mid);
            out.push(Card {
                label: label(tiles[start].taken, y, m),
                count,
                first: start,
                hero,
                year: y,
                month: m,
            });
            start = i;
        }
    }
    out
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

/// A side panel row.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelRow {
    pub label: String,
    pub count: Option<u64>,
    /// What it opens; `None` for a section heading.
    pub hit: Option<Hit>,
    pub indent: f32,
}

impl PanelRow {
    fn item(label: &str, hit: Hit) -> Self {
        Self {
            label: label.to_string(),
            count: None,
            hit: Some(hit),
            indent: 0.0,
        }
    }

    fn heading(label: &str) -> Self {
        Self {
            label: label.to_string(),
            count: None,
            hit: None,
            indent: 0.0,
        }
    }
}

pub struct LibraryView {
    pub mode: Mode,
    pub collection: Collection,
    pub tiles: Vec<Tile>,
    /// Year or month cards (in those modes), over `tiles` (all photos).
    pub cards: Vec<Card>,
    /// Folders with photos, and the source each belongs to (for display names).
    pub folders: Vec<(PathBuf, u64)>,
    pub sources: Vec<PathBuf>,
    pub albums: Vec<Album>,
    pub columns: usize,
    /// Scroll offset of the content (DIP from the top of the content).
    pub scroll: f32,
    /// Keep the content at the newest photo until the user scrolls.
    pub at_end: bool,
    /// Scroll offset of the side panel's album and folder list.
    pub panel_scroll: f32,
    pub last_scroll: Option<Instant>,
    pub progress: Progress,
    pub picker: Option<Picker>,
    /// Selected tiles (asset ids), for actions on several photos at once.
    pub selected: HashSet<i64>,
    /// Where a Shift+click range starts.
    pub anchor: Option<usize>,
}

impl LibraryView {
    pub fn new(collection: Collection) -> Self {
        Self {
            mode: Mode::Grid,
            collection,
            tiles: Vec::new(),
            cards: Vec::new(),
            folders: Vec::new(),
            sources: Vec::new(),
            albums: Vec::new(),
            columns: 5,
            scroll: 0.0,
            at_end: true,
            panel_scroll: 0.0,
            last_scroll: None,
            progress: Progress::default(),
            picker: None,
            selected: HashSet::new(),
            anchor: None,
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

    /// The collection the tiles come from: all photos for the year and month cards.
    pub fn source_collection(&self) -> Collection {
        match self.mode {
            Mode::Grid => self.collection.clone(),
            Mode::Years | Mode::Months => Collection::All,
        }
    }

    fn gap(&self) -> f32 {
        if self.mode == Mode::Grid {
            GAP
        } else {
            CARD_GAP
        }
    }

    /// Columns across for the content width.
    fn cols(&self, area: &Rect) -> usize {
        let w = area.right - area.left;
        match self.mode {
            Mode::Grid => self.columns.max(1),
            Mode::Years => ((w / 440.0).round() as usize).clamp(1, 4),
            Mode::Months => ((w / 250.0).round() as usize).clamp(2, 6),
        }
    }

    /// One cell's width and height.
    fn cell(&self, area: &Rect) -> (f32, f32) {
        let cols = self.cols(area) as f32;
        let w = ((area.right - area.left - self.gap() * (cols - 1.0)) / cols).max(24.0);
        match self.mode {
            Mode::Years => (w, w * 0.62),
            _ => (w, w),
        }
    }

    fn count(&self) -> usize {
        match self.mode {
            Mode::Grid => self.tiles.len(),
            _ => self.cards.len(),
        }
    }

    /// Tile size for the grid width (square tiles, `columns` across).
    pub fn tile_size(&self, area: &Rect) -> f32 {
        self.cell(area).0
    }

    fn content_height(&self, area: &Rect) -> f32 {
        let (_, h) = self.cell(area);
        let rows = self.count().div_ceil(self.cols(area)) as f32;
        TOP + rows * (h + self.gap()) + 24.0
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
        if self.mode != Mode::Grid {
            return;
        }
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

    /// Visible cells (tiles, or cards) with their rectangles; `margin` rows beyond the view are
    /// included (for loading thumbnails ahead).
    pub fn visible(&self, area: &Rect, margin: usize) -> Vec<(usize, Rect)> {
        let (_, h) = self.cell(area);
        let gap = self.gap();
        let cols = self.cols(area);
        let first_row =
            (((self.scroll - TOP) / (h + gap)).floor().max(0.0) as usize).saturating_sub(margin);
        let last_row = ((self.scroll + area.bottom - area.top - TOP) / (h + gap))
            .ceil()
            .max(0.0) as usize
            + margin;
        let mut out = Vec::new();
        for row in first_row..=last_row {
            for col in 0..cols {
                let i = row * cols + col;
                if i >= self.count() {
                    return out;
                }
                out.push((i, self.tile_rect(i, area)));
            }
        }
        out
    }

    /// Where cell `i` is drawn now.
    pub fn tile_rect(&self, i: usize, area: &Rect) -> Rect {
        let (w, h) = self.cell(area);
        let gap = self.gap();
        let cols = self.cols(area);
        let (row, col) = (i / cols, i % cols);
        let x = area.left + col as f32 * (w + gap);
        let y = area.top + TOP + row as f32 * (h + gap) - self.scroll;
        rect(x, y, x + w, y + h)
    }

    /// Scroll so that cell `i` is in view (back from the viewer).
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

    /// Scroll so that cell `i`'s row is at the top.
    pub fn scroll_to_top(&mut self, i: usize, area: &Rect) {
        let r = self.tile_rect(i, area);
        self.scroll += r.top - (area.top + TOP);
        let max = self.max_scroll(area);
        self.scroll = self.scroll.clamp(0.0, max);
        self.at_end = self.scroll >= max - 1.0;
    }

    /// Click on tile `i` with Ctrl (toggle) or Shift (range from the last one).
    pub fn select(&mut self, i: usize, range: bool) {
        let Some(id) = self.tiles.get(i).map(|t| t.id) else {
            return;
        };
        match (range, self.anchor) {
            (true, Some(a)) => {
                let (lo, hi) = if a <= i { (a, i) } else { (i, a) };
                for t in &self.tiles[lo..=hi.min(self.tiles.len() - 1)] {
                    self.selected.insert(t.id);
                }
            }
            _ => {
                if !self.selected.remove(&id) {
                    self.selected.insert(id);
                }
                self.anchor = Some(i);
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// The selected tiles, in grid order.
    pub fn selection(&self) -> Vec<&Tile> {
        self.tiles
            .iter()
            .filter(|t| self.selected.contains(&t.id))
            .collect()
    }

    /// The side panel's rows: the fixed views first, then albums and folders (which scroll).
    pub fn panel_rows(&self) -> Vec<PanelRow> {
        let mut rows = vec![
            PanelRow::item("Years", Hit::Mode(Mode::Years)),
            PanelRow::item("Months", Hit::Mode(Mode::Months)),
            PanelRow::item("All photos", Hit::Collection(Collection::All)),
            PanelRow::item("Videos", Hit::Collection(Collection::Videos)),
            PanelRow::item("Favorites", Hit::Collection(Collection::Favorites)),
            PanelRow::heading("Albums"),
        ];
        for a in &self.albums {
            rows.push(PanelRow {
                label: a.name.clone(),
                count: Some(a.count),
                hit: Some(Hit::Collection(Collection::Album(a.id))),
                indent: 0.0,
            });
        }
        rows.push(PanelRow::item("New album…", Hit::NewAlbum));
        rows.push(PanelRow::heading("Folders"));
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
            rows.push(PanelRow {
                label: name,
                count: Some(*count),
                hit: Some(Hit::Collection(Collection::Folder(folder.clone()))),
                indent: depth as f32 * 12.0,
            });
        }
        rows
    }

    pub fn panel_rect(h: f32) -> Rect {
        rect(PANEL_X, TOP, PANEL_X + PANEL_W, h - 12.0)
    }

    /// Whether a row is the view on screen.
    fn is_current(&self, hit: &Option<Hit>) -> bool {
        match (hit, self.mode) {
            (Some(Hit::Mode(m)), mode) => *m == mode,
            (Some(Hit::Collection(c)), Mode::Grid) => *c == self.collection,
            _ => false,
        }
    }

    /// Rows of the panel with their rectangles (albums and folders scroll).
    pub fn panel_layout(&self, h: f32) -> Vec<(Rect, PanelRow, bool)> {
        let p = Self::panel_rect(h);
        let mut out = Vec::new();
        let mut y = p.top + 12.0;
        let list_top = p.top + 12.0 + FIXED_ROWS as f32 * ROW_H + 8.0;
        let list_bottom = p.bottom - 64.0;
        for (k, row) in self.panel_rows().into_iter().enumerate() {
            if k == FIXED_ROWS {
                y += 8.0;
            }
            let yy = if k >= FIXED_ROWS {
                y - self.panel_scroll
            } else {
                y
            };
            let r = rect(p.left + 8.0, yy, p.right - 8.0, yy + ROW_H);
            let shown = k < FIXED_ROWS || (r.top >= list_top && r.bottom <= list_bottom);
            let selected = self.is_current(&row.hit);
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
                .and_then(|(_, row, _)| row.hit);
        }
        let area = Self::grid_area(w, h);
        let cell = self
            .visible(&area, 0)
            .into_iter()
            .find(|(_, r)| inside(r))
            .map(|(i, _)| i)?;
        Some(if self.mode == Mode::Grid {
            Hit::Tile(cell)
        } else {
            Hit::Card(cell)
        })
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

/// The key a grid thumbnail is kept under: the asset and where its thumbnail is, so a photo
/// edited (and indexed again) never shows its old thumbnail.
pub fn thumb_key(t: &Tile) -> Option<(i64, u64)> {
    t.thumb.map(|(_, offset, _)| (t.id, offset))
}

/// Thumbnails drawn in the grid, by [`thumb_key`].
pub type Thumbs = lumita_render::filmstrip::Budget<(i64, u64), GpuPhoto>;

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

    /// Seconds for a local date (noon).
    fn at(y: i64, m: u32, d: u32) -> i64 {
        // Days from 1970 by counting: good enough for test dates after 2000.
        let mut days = 0i64;
        for yy in 1970..y {
            days += if (yy % 4 == 0 && yy % 100 != 0) || yy % 400 == 0 {
                366
            } else {
                365
            };
        }
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let len = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        days += len[..(m - 1) as usize].iter().sum::<i64>() + i64::from(d) - 1;
        days * 86_400 + 12 * 3600
    }

    #[test]
    fn years_and_months_group_in_order() {
        let dates = [
            (2023, 12, 31),
            (2024, 1, 1),
            (2024, 1, 15),
            (2024, 1, 20),
            (2024, 3, 2),
        ];
        let tiles: Vec<Tile> = dates
            .iter()
            .enumerate()
            .map(|(i, &(y, m, d))| Tile {
                taken: at(y, m, d),
                ..tile(i as i64)
            })
            .collect();
        let label = |_, y: i64, m: u32| format!("{y}-{m}");
        let years = cards(&tiles, false, label);
        assert_eq!(
            years
                .iter()
                .map(|c| (c.year, c.count, c.first))
                .collect::<Vec<_>>(),
            [(2023, 1, 0), (2024, 4, 1)]
        );
        assert_eq!(years[1].hero, 3, "the middle of the year");
        let months = cards(&tiles, true, label);
        assert_eq!(
            months.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
            ["2023-12", "2024-1", "2024-3"]
        );
        assert_eq!(months[1].count, 3);
        assert!(cards(&[], true, label).is_empty());
    }

    #[test]
    fn cards_lay_out_in_columns_and_hit() {
        let mut v = LibraryView::new(Collection::All);
        v.mode = Mode::Months;
        v.tiles = (0..40).map(tile).collect();
        v.cards = (0..30)
            .map(|i| Card {
                label: String::new(),
                count: 1,
                first: i,
                hero: i,
                year: 2024,
                month: 1,
            })
            .collect();
        let (w, h) = (1400.0, 900.0);
        let area = LibraryView::grid_area(w, h);
        v.at_end = false;
        v.clamp(&area);
        let r = v.tile_rect(0, &area);
        assert_eq!(
            v.hit((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0, w, h),
            Some(Hit::Card(0))
        );
        v.scroll_to_top(12, &area);
        assert!(v.visible(&area, 0).iter().any(|(i, _)| *i == 12));
    }

    #[test]
    fn selection_toggles_and_ranges() {
        let mut v = LibraryView::new(Collection::All);
        v.tiles = (0..10).map(tile).collect();
        v.select(2, false);
        v.select(5, true);
        assert_eq!(
            v.selection().iter().map(|t| t.id).collect::<Vec<_>>(),
            [2, 3, 4, 5]
        );
        v.select(3, false);
        assert_eq!(v.selected.len(), 3);
        v.clear_selection();
        assert!(v.selection().is_empty());
    }

    #[test]
    fn panel_lists_views_albums_and_folders() {
        let mut v = LibraryView::new(Collection::All);
        v.albums = vec![Album {
            id: 7,
            name: "Trip".into(),
            count: 3,
        }];
        let rows = v.panel_rows();
        assert_eq!(rows[0].hit, Some(Hit::Mode(Mode::Years)));
        assert!(
            rows.iter()
                .any(|r| r.hit == Some(Hit::Collection(Collection::Album(7))))
        );
        assert!(rows.iter().any(|r| r.hit == Some(Hit::NewAlbum)));
        let l = v.panel_layout(900.0);
        assert!(l.iter().any(|(_, r, sel)| r.label == "All photos" && *sel));
        v.mode = Mode::Years;
        let l = v.panel_layout(900.0);
        assert!(l.iter().any(|(_, r, sel)| r.label == "Years" && *sel));
        assert!(!l.iter().any(|(_, r, sel)| r.label == "All photos" && *sel));
    }
}
