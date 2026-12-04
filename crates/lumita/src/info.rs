//! The info panel (design §5.5, #24): a frosted panel on the right with when the photo was taken,
//! camera and lens, exposure, size, location and folder, with "Show in folder". Drawn with the
//! rest of the viewer (no WinUI), so it opens instantly. Place names come with the library (0.3).

use std::path::Path;

use lumita_media::Photo;
use lumita_media::video::VideoInfo;
use lumita_render::gfx::{self, Gfx, Rect, color, rect};

/// Panel width and its distance from the window's right and top edges (DIP).
const WIDTH: f32 = 300.0;
const MARGIN: f32 = 16.0;
const TOP: f32 = 56.0;
const PAD: f32 = 18.0;

/// What the panel says about one photo or video, gathered once when it opens.
pub struct Details {
    /// When it was taken (as the date pill shows it).
    heading: Option<String>,
    file: String,
    /// (label, value, second line).
    rows: Vec<(&'static str, String, Option<String>)>,
    folder: String,
}

/// The panel's parts on screen.
pub struct Layout {
    pub panel: Rect,
    pub close: Rect,
    pub show_in_folder: Rect,
}

fn file_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.0} KB", (b / 1e3).max(1.0))
    }
}

fn duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn gather(
    path: &Path,
    photo: Option<&Photo>,
    size: (u32, u32),
    when: Option<&str>,
    video: Option<(&VideoInfo, bool)>,
) -> Details {
    let mut rows = Vec::new();
    let info = photo.map(Photo::info).unwrap_or_default();
    if let Some(camera) = info.camera() {
        rows.push(("Camera", camera, info.lens.clone()));
    }
    if let Some(exposure) = info.exposure() {
        rows.push(("Exposure", exposure, None));
    }
    let format = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    let bytes = std::fs::metadata(path).map(|m| m.len()).ok();
    let detail = match bytes {
        Some(b) => format!("{format} · {}", file_size(b)),
        None => format,
    };
    match video {
        Some((v, sound)) => {
            let (w, h) = v.display_size();
            let mut line = duration(v.duration);
            if let Some(fps) = v.fps {
                line.push_str(&format!(" · {} fps", fps.round()));
            }
            line.push_str(if sound { " · sound" } else { " · no sound" });
            rows.push(("Video", line, Some(format!("{w} × {h} · {detail}"))));
        }
        None => {
            let (w, h) = size;
            let mp = f64::from(w) * f64::from(h) / 1e6;
            let mp = if mp >= 1.0 {
                format!(" · {mp:.1} MP")
            } else {
                String::new()
            };
            rows.push(("Size", format!("{w} × {h}{mp}"), Some(detail)));
        }
    }
    if let Some(place) = info.location() {
        rows.push(("Location", place, None));
    }
    Details {
        heading: when.map(str::to_string),
        file: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        rows,
        folder: path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    }
}

/// Heights of the panel's lines (DIP).
const HEADING: f32 = 24.0;
const FILE: f32 = 18.0;
const LABEL: f32 = 16.0;
const VALUE: f32 = 20.0;
const SECOND: f32 = 18.0;
const GAP: f32 = 10.0;
const LINK: f32 = 24.0;

pub fn layout(d: &Details, window_w: f32) -> Layout {
    let mut h = PAD + FILE + GAP;
    if d.heading.is_some() {
        h += HEADING;
    }
    for (_, _, second) in &d.rows {
        h += LABEL + VALUE + if second.is_some() { SECOND } else { 0.0 } + GAP;
    }
    h += LABEL + SECOND + LINK + PAD;
    let left = window_w - MARGIN - WIDTH;
    let panel = rect(left, TOP, left + WIDTH, TOP + h);
    let close = rect(panel.right - 36.0, TOP + 8.0, panel.right - 8.0, TOP + 36.0);
    let link_top = panel.bottom - PAD - LINK;
    let show_in_folder = rect(left + PAD, link_top, left + PAD + 110.0, link_top + LINK);
    Layout {
        panel,
        close,
        show_in_folder,
    }
}

pub fn draw(g: &mut Gfx, d: &Details, l: &Layout, hover_link: bool) -> windows::core::Result<()> {
    let white = color(0xffffff, 0.95);
    let muted = color(0xffffff, 0.6);
    let accent = color(0x60cdff, if hover_link { 1.0 } else { 0.9 });
    let p = l.panel;
    g.fill_round(p, 12.0, color(0x202020, 0.82))?;
    g.stroke_round(
        rect(p.left + 0.5, p.top + 0.5, p.right - 0.5, p.bottom - 0.5),
        12.0,
        color(0xffffff, 0.10),
        1.0,
    )?;
    g.icon('\u{E711}', l.close, 11.0, muted, false)?;
    let (x, w) = (p.left + PAD, WIDTH - 2.0 * PAD);
    let line = |y: f32, h: f32, right_pad: f32| rect(x, y, x + w - right_pad, y + h);
    let mut y = p.top + PAD;
    if let Some(heading) = &d.heading {
        g.text_left(heading, line(y, HEADING, 24.0), 14.0, white, true)?;
        y += HEADING;
    }
    g.text_left(&d.file, line(y, FILE, 24.0), 12.0, muted, false)?;
    y += FILE + GAP;
    for (label, value, second) in &d.rows {
        g.text_left(label, line(y, LABEL, 0.0), 11.0, muted, false)?;
        y += LABEL;
        g.text_left(value, line(y, VALUE, 0.0), 13.0, white, false)?;
        y += VALUE;
        if let Some(s) = second {
            g.text_left(s, line(y, SECOND, 0.0), 12.0, muted, false)?;
            y += SECOND;
        }
        y += GAP;
    }
    g.text_left("Folder", line(y, LABEL, 0.0), 11.0, muted, false)?;
    y += LABEL;
    g.text_left(&d.folder, line(y, SECOND, 0.0), 12.0, muted, false)?;
    g.text_left("Show in folder", l.show_in_folder, 13.0, accent, hover_link)?;
    Ok(())
}

pub fn inside(r: &gfx::Rect, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Open the photo's folder in Explorer with the photo selected.
pub fn show_in_folder(path: &Path) {
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows::core::HSTRING;
    unsafe {
        let pidl = ILCreateFromPathW(&HSTRING::from(path.as_os_str()));
        if pidl.is_null() {
            return;
        }
        let _ = SHOpenFolderAndSelectItems(pidl, None, 0);
        ILFree(Some(pidl));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_durations_read_well() {
        assert_eq!(file_size(2_400_000), "2.4 MB");
        assert_eq!(file_size(850_000), "850 KB");
        assert_eq!(file_size(12), "1 KB");
        assert_eq!(file_size(3_200_000_000), "3.2 GB");
        assert_eq!(duration(65.4), "1:05");
        assert_eq!(duration(3725.0), "1:02:05");
    }

    #[test]
    fn panel_sits_top_right_and_grows_with_rows() {
        let mut d = Details {
            heading: Some("Friday".into()),
            file: "IMG_1.HEIC".into(),
            rows: vec![("Size", "4032 × 3024".into(), Some("HEIC".into()))],
            folder: "C:\\Photos".into(),
        };
        let a = layout(&d, 1200.0);
        assert_eq!(a.panel.right, 1200.0 - MARGIN);
        assert_eq!(a.panel.top, TOP);
        assert!(inside(
            &a.show_in_folder,
            a.show_in_folder.left + 5.0,
            a.show_in_folder.top + 5.0
        ));
        assert!(a.show_in_folder.bottom <= a.panel.bottom);
        d.rows.push(("Camera", "iPhone".into(), None));
        assert!(layout(&d, 1200.0).panel.bottom > a.panel.bottom);
    }
}
