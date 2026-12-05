# Lumita design

Status: draft for review, December 2026. Nothing here is built yet; the [spike](#13-technology-and-the-spike) decides the last open technical question.

Lumita is a calm, local photo app for Windows 11: a borderless viewer for every double-click, and an Apple Photos-style library in the same window. This document describes how it should behave and how it is built so that it feels instant and quiet.

**Contents**

1. [Principles](#1-principles)
2. [Experience overview](#2-experience-overview)
3. [Process and window lifecycle](#3-process-and-window-lifecycle)
4. [Rendering architecture](#4-rendering-architecture)
5. [Viewer](#5-viewer)
6. [Library model](#6-library-model)
7. [Storage and caches](#7-storage-and-caches)
8. [Timeline and layout](#8-timeline-and-layout)
9. [Media formats](#9-media-formats)
10. [Smart features](#10-smart-features)
11. [Threads and scheduling](#11-threads-and-scheduling)
12. [Performance budgets](#12-performance-budgets)
13. [Technology and the spike](#13-technology-and-the-spike)
14. [Packaging and distribution](#14-packaging-and-distribution)
15. [Privacy and security](#15-privacy-and-security)
16. [Roadmap](#16-roadmap)
17. [Open questions](#17-open-questions)

---

## 1. Principles

1. **Instant.** A double-click shows the photo before you notice the app starting. Every design choice is measured against the [budgets](#12-performance-budgets).
2. **Calm.** Photos fill the space; controls float, fade when idle and never jump around. The same month always looks the same.
3. **Local, and hands off unless you act.** Lumita never moves, renames or copies your photos, and never uploads anything. Indexing, albums, favorites and everything else it knows live in its own database and cache. A photo file changes only when **you** save an edit or delete it, exactly as in Windows Photos, with safety nets: deletes go to the Recycle Bin and every edit can be reverted for 30 days ([§5.6](#56-edits), [§5.7](#57-delete)). There is no XMP or other metadata export.
4. **Quiet.** No tray icon, no start at sign-in, no service, no scheduled task. Lumita runs while one of its windows is open and exits when the last one closes.
5. **Windows only.** Built for Windows 11 with native APIs, not a cross-platform port.
6. **Free and open.** MIT-licensed, with only permissively licensed models and libraries (or LGPL libraries linked dynamically).

## 2. Experience overview

One window, two modes.

**Viewer mode** (what a double-click opens):

```
┌──────────────────────────────────────────────────────────┐
│ (◉) Library                               [ – ▢ ✕ ]      │  ← floating, frosted patches
│                                                          │
│              ╭────────────────────────╮                  │
│              │                        │                  │
│              │         photo          │  ← rounded,      │
│              │                        │    soft shadow   │
│              ╰────────────────────────╯                  │
│                                                          │
│        ( ✎  ⓘ  ↻  ⇪  ⛶ immersive )                       │  ← floating toolbar
│   ▢ ▢ ▢ ▢ [▣] ▢ ▢ ▢ ▢ ▢                                  │  ← filmstrip
└──────────────────────────────────────────────────────────┘
   container: light frost (default) or clear, a user setting
```

**Library mode** (the round Library button, top left):

The library panel slides in from the left as a floating frosted panel (drawn with Direct2D like the viewer; decision 34), and the photo you were viewing shrinks into its tile in the photo grid, which takes over the window. Clicking any photo flies it back out into the viewer and folds the panel away. There is no separate library window.

```
┌──────────────────────────────────────────────────────────┐
│ ╭──────────╮                              [ – ▢ ✕ ]      │
│ │ Library  │  ▣ ▣ ▣ ▣ ▣ ▣ ▣ ▣                            │
│ │ Years    │  ▣ ▣ ▣ ▣ ▣ ▣ ▣ ▣     photo grid             │
│ │ Months   │  ▣ ▣ ▣ ▣ ▣ ▣ ▣ ▣     (no text on tiles)     │
│ │ All      │  ▣ ▣ ▣ ▣ ▣ ▣ ▣ ▣                            │
│ │──────────│                                             │
│ │ Pinned   │                                             │
│ │ Albums   │                                             │
│ │ Recents  │                                             │
│ │ Travel   │                                             │
│ │ Folders  │                                             │
│ ╰──────────╯                                             │
└──────────────────────────────────────────────────────────┘
```

## 3. Process and window lifecycle

- **Start on demand.** Lumita starts when you double-click a photo or video (it is the registered handler) or open it from the Start menu. There is no resident process. A second double-click while Lumita runs is handed to the running instance (single-instance redirection), which shows that photo in the existing window.
- **Exit when closed.** The close button closes the window; the process exits. The disk cache (index, thumbnails, layout) stays, which is what makes the next cold start fast.
- **Any photo opens.** A photo outside the library opens in the viewer with its folder as the filmstrip. It is not added to the library.
- **Library from the viewer.** The first switch to library mode in a session may take a moment while the library's UI loads. This is accepted.
- **Background work only while open.** Index catch-up, thumbnails and the smart features run only while Lumita is open ([§11](#11-threads-and-scheduling)).
- **Window size is stable.** The window opens sized to the first photo ([§5.1](#51-photo-size)) and then **keeps its size**. Moving to a photo with a different shape fits it inside the same window, with no window resize and no flashing controls. You can resize or maximize the window yourself.

## 4. Rendering architecture

Two kinds of UI share one native window:

| Element | Drawn by | Why |
|---|---|---|
| Window backdrop (light frost or clear) | Windows (DWM system backdrop) | Free, consistent with Windows 11 |
| Photo, zoom and pan | **Lumita's GPU renderer** | Speed; progressive refinement |
| Filmstrip | **Lumita's GPU renderer** | Fast scrolling, placeholders |
| Floating toolbar, Library button, caption buttons | **Lumita's GPU renderer** | Available before any UI framework loads |
| Library photo grid (years, months, all, albums) | **Lumita's GPU renderer** | 100k-item scrolling; the viewer ↔ grid fly animation needs one renderer |
| Info panel, library side panel, first-launch card | **Lumita's GPU renderer** (decisions 33, 34) | Instant, one look, no Windows App SDK runtime to install |
| Text input (album names, search), settings | Native Win32 edit controls and Windows dialogs; WinUI 3 only if a later feature needs richer controls | IME and accessibility come with the system controls |

**The native window.** Lumita creates a plain borderless Win32 window, extends the frame into the whole client area and asks Windows for a system backdrop: Acrylic for the light-frost setting, none for clear. It draws its own minimize, maximize and close buttons on a small frosted patch, and answers Windows' hit-tests so that dragging, snapping, double-click-to-maximize and **Windows 11 snap layouts** (hover on maximize) behave like any other window. Acrylic stays active when the window loses focus, so it never flashes to a solid color.

**The GPU renderer.** Direct3D 11 with Direct2D for 2D drawing, presented through DirectComposition. Each layer (backdrop tint, photo, filmstrip, controls) is its own composition visual, so animations such as fading the controls or flying a photo into the grid run on the compositor at the display's refresh rate without redrawing everything.

**No UI framework at run time.** Everything on screen is drawn by Lumita's renderer (Direct3D 11, Direct2D, DirectWrite, DirectComposition) in one Win32 window; dialogs are Windows' own (folder picker, message boxes, Settings). The spike proved WinUI 3 can be hosted from Rust (§13), and it remains an option for rich controls later, but nothing ships with it today: users never need the Windows App SDK runtime.

**Learned in the spike** ([report](spike-report.md)): the window omits `WS_SYSMENU` (otherwise DWM draws its own caption buttons under Lumita's); clear mode does not extend the frame (it would be painted black); the composition target is created below child windows so WinUI panels appear on top; the first frame is shown cloaked and uncloaked once composited (no empty frame or placeholder icon); the GPU device is created on a worker thread in parallel with reading the photo; Lumita requests the minimum-power GPU so the discrete GPU is never woken. The DWM backdrop turns solid while the window is unfocused; keeping frost needs a composition-based backdrop (open item).

**Corners.** Windows 11 rounds top-level windows at 8 px. Lumita uses the same radius for the photo (8 px, scaled with display scaling), and 4 px for small elements such as filmstrip thumbnails, matching Windows' own small-element radius. Corners and shadow disappear when the photo is zoomed to fill the window edge to edge.

## 5. Viewer

### 5.1 Photo size

All sizes are in effective pixels (DIP): physical pixels divided by the display's scale factor. Let `W × H` be the photo's pixels, `s` the scale factor of the monitor under the pointer, and `A` that monitor's work area (screen minus taskbar), in DIP.

1. **Natural size:** `N = (W × H) / s`, so a photo occupies the same physical size it would at 100% scaling. A 64 × 64 image on a 4K screen at 200% is 64 × 64 DIP (128 × 128 physical), not a dot.
2. **Too large:** if `N` does not fit in `0.65 · A` (tunable between 0.5 and 0.7), scale down to fit it.
3. **Too small:** the **minimum display size** is a short side of `max(160 DIP, 0.25 · A.shortSide)`. Smaller photos are enlarged to it. Enlargement of more than 4× is shown with nearest-neighbor scaling (crisp pixels), below that with high-quality filtering.
4. **Zoom range:** zooming out stops at the opening size or "fit in window", whichever is smaller, and never below the minimum display size unless the window itself is smaller; you cannot shrink a photo to a dot, and you can always return to the size it opened at. When the minimum display size and the cap conflict (extreme panoramas), the cap wins so the photo stays on screen. Zooming in goes up to 800% of the photo's pixels. Zoom follows the pointer (scroll wheel, pinch, keyboard) and snaps briefly at "fit" and "100%".
5. **Window size on open:** the photo's display size plus room for the filmstrip and toolbar, centered on the monitor under the pointer. After that the window keeps its size ([§3](#3-process-and-window-lifecycle)).

### 5.2 Progressive display

1. **Embedded preview** (~10–30 ms): nearly every camera file contains a small preview (JPEG EXIF thumbnail, HEIC thumbnail item, large JPEG inside RAW files). It is shown immediately, scaled up.
2. **Screen-size decode:** the full photo decoded directly at the needed size. JPEG decoding at 1/2, 1/4 or 1/8 scale is several times faster than a full decode; other formats decode with downscaling.
3. **Full-resolution tiles:** only when zoomed past screen size, decoded in tiles of 512 × 512 around the visible area, so a 48-megapixel photo never needs to be in memory at once.

Each step cross-fades into the next (150 ms), so there is never a visible jump. Correct orientation (EXIF rotation) is applied before the first frame.

### 5.3 Filmstrip and navigation

- **Contents:** the photo's folder (sorted by date taken, then name) when opened from Explorer; the current album, month or search result when opened from the library.
- **About 10 thumbnails visible**, the current one highlighted, scrolled smoothly by wheel, drag or arrow keys.
- **Thumbnails:** from the library's cache for library photos; for any other folder, from each file's embedded preview, which is fast to read. Until a thumbnail is ready, the tile shows the photo's placeholder color ([§7.3](#73-placeholders)), so fast scrolling never shows empty boxes; only scrolling very far ahead slows loading.
- **Prefetch:** the next and previous two photos are decoded ahead, so arrow keys feel instant. Decoded images live in a GPU memory budget (default 512 MB) and are dropped least-recently-viewed first.
- **Videos** show their first frame with a play icon; when a video is current, its tile unfolds into a frame strip that is also its timeline and trim control ([§5.8](#58-video-in-the-filmstrip)).

### 5.4 Controls, auto-hide and immersive mode

- **Floating toolbar:** edit, info, rotate, share, immersive. Frosted, rounded, centered above the filmstrip.
- **Auto-hide:** filmstrip, toolbar, caption buttons and the Library button fade out after 2 seconds without mouse movement, and fade back in on any movement or key press.
- **Immersive toggle** in the toolbar hides them immediately and keeps them hidden until the mouse moves. The container backdrop dims slightly, leaving just the photo.
- Controls never move when you go to another photo: the window does not resize, and nothing reflows.

### 5.5 Info panel

A frosted panel on the right of the window, drawn with the rest of the viewer (Direct2D, so it opens instantly and needs no WinUI runtime; decision 33): date and time, camera and lens, exposure, dimensions and file size, location with a place name (offline, [§10.3](#103-places-and-travel)), file path with "Show in folder", and the albums the photo belongs to. Opened with the toolbar's ⓘ button or Alt+Enter (Properties, as in Explorer); Esc closes it; it stays open from photo to photo. In 0.1 the location shows as coordinates; place names arrive with the library (0.3).

### 5.6 Edits

The Windows Photos basics: rotate, crop and straighten, light and color adjustments, and later filters, so Lumita is the only app you need after a double-click. Edits are non-destructive while you work and are written only when you choose:

- **Save** writes the edited photo **in place**, in its own folder with its own name. **Save as copy** writes a new file through a Save dialog (suggested name `IMG_1234 (edited).jpg`).
- **Revert to original, for 30 days.** Before overwriting, Lumita moves the untouched original into its own cache (`%LOCALAPPDATA%\Lumita\originals`). "Revert to original" in the edit panel restores it. Originals older than 30 days are purged, matching the removal policy. Settings show the space used and can turn this off.
- **Lossless rotation.** Rotate (from the toolbar or the edit panel) changes only the orientation tag, as Windows Photos did, so the image is never recompressed. For JPEG that is a 2-byte write in place (too small to be torn, and the file keeps its NTFS file ID); PNG is turned pixel for pixel, which is lossless, and swapped in atomically; HEIC changes its rotation property through libheif. Crop and adjustments re-encode once, from the original rather than from an earlier edit, so repeated edits don't degrade quality.
- **Metadata is preserved:** date taken, location, camera and exposure details, the color profile and the Live Photo content identifier are copied into the saved file. The orientation tag is reset after a re-encode that applies the rotation.
- **Safe writes:** the edited image is written to a temporary file in the same folder, then swapped in atomically, so a crash or full disk can never leave a half-written photo.
- **Formats:**

  | Original | Save (in place) | Save as copy |
  |---|---|---|
  | JPEG, PNG, WebP | Same format, high quality (JPEG keeps its chroma subsampling) | JPEG, PNG, WebP or HEIC |
  | HEIC / HEIF | HEIC, encoded with **Kvazaar** (BSD-licensed; x265 is GPL and is avoided) | JPEG or HEIC |
  | RAW (DNG, CR3, NEF…) | Not possible: Lumita cannot write RAW files | JPEG or HEIC (the only option) |
  | Video | Trim, lossless (stream copy, keyframe cut) ([§5.8](#58-video-in-the-filmstrip)) | Trim, lossless or exact (re-encoded with the Windows encoder) |

- **Lumita updates its index itself** after a save (same asset, new version), so thumbnails and the library refresh immediately rather than waiting for change detection.

Also: set as desktop or lock-screen background, print, share (the Windows share sheet), and slideshow.

### 5.7 Delete

- **Delete** (key or toolbar) sends the photo, and its paired Live Photo video, to the **Recycle Bin**, through the same Windows file operation Explorer uses. Nothing is deleted permanently.
- **No confirmation dialog.** An **Undo** toast stays for a few seconds instead and restores the file if clicked. The viewer moves to the next photo straight away.
- **Where there is no Recycle Bin** (network shares, and many USB sticks and SD cards), Lumita asks first, because the delete would be permanent.
- **Cloud folders** (iCloud Photos, OneDrive): deleting the local file also deletes it from the cloud and the user's other devices, because that is how those sync apps work. The first delete in such a folder says so once.
- **The library follows:** the asset is marked removed straight away and purged after 30 days. Restoring the file from the Recycle Bin re-links it with its albums and favorites, through the fingerprint ([§6.3](#63-identity-assets-and-files)).
- Removing a photo **from an album** only removes it from the album and never touches the file.

### 5.8 Video in the filmstrip

Videos play inside the viewer, and their controls live **in the filmstrip itself**, as in Apple Photos: there is no separate progress bar, and the frame strip is the timeline.

**The frame strip.** When the current item is a video, its filmstrip tile unfolds into a strip of frames sampled across the video. The **playhead is a fixed line at the filmstrip's center**, and the strip slides under it as the video plays. Neighbouring photos stay attached at both ends of the strip, so they slide away and come back naturally:

```
Photo current (about ten thumbnails):
  [ ][ ][ ][ ][ ][■][ ][ ][ ][ ]

Video current, at its start: the strip begins at the playhead, the previous photos stay left
  [ ][ ][ ][ ][ ]│▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓
                 ▲ playhead (fixed, center)

Halfway: only video frames are visible
  ▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓│▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓

Near the end: the next photos come into view on the right
  ▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓│▓▓▓▓▓▓[ ][ ][ ][ ]
```

- **Strip length follows the video's length**, so how many neighbours stay visible is dynamic rather than a fixed count. One frame tile (54 DIP) stands for 2 s, with at least 4 tiles (short clips and Live Photo motion) and at most 40 tiles (2,160 DIP). A 6 s clip is a short strip with several photos still visible beside it; a 10-minute video is a long strip that fills the filmstrip and scrolls. Above 80 s the tiles stand for more time each, so a long video stays scrubbable in one drag.
- **Scrubbing is dragging the strip** (or the mouse wheel over it): the video follows the playhead live. While dragging, the nearest keyframe is shown at once (fast); on release, the exact frame is decoded. A small time pill above the playhead shows `0:12 / 1:05` while scrubbing and playing, and fades with the other controls.
- **Leaving the video**: dragging past either end of the strip snaps to the neighbouring photo, exactly like moving through photos; arrow keys still go to the previous or next item.
- **Frames for the strip** are decoded by the worker in the background ([§11](#11-threads-and-scheduling)): keyframes only, at evenly spaced times, so a strip appears within a few hundred milliseconds even for long videos. Until then the tiles show the video's poster frame.

**Playback.**
- **Play/pause:** Space, a click on the video, or the toolbar button (play replaces rotate in the toolbar for videos). Opening a video by double-click starts playback; moving to a video with arrow keys shows its first frame and waits for Space.
- **Sound:** on, with a mute toggle (M, and a speaker button in the toolbar). No volume slider: the Windows volume does that. No speed control in early versions.
- **End:** clips up to 30 s (and Live Photo motion) loop; longer videos stop on the last frame.
- **Controls auto-hide** with the others ([§5.4](#54-controls-auto-hide-and-immersive-mode)) while playing; moving the pointer brings back the strip.
- **Decoding:** FFmpeg with D3D11VA hardware decoding into GPU textures, converted to the photo layer by the GPU's video processor, so playback never copies frames through the CPU. Software decoding is the fallback. Audio is decoded by FFmpeg and played through WASAPI (shared mode); the audio clock drives A/V sync. HDR video is a later phase.

**Trim (length crop) in the same strip.**
- The **Trim** button (scissors) in the toolbar switches the strip into trim mode: the whole video is fitted to the filmstrip's width (no scrolling, neighbours hidden), with a **handle at each end** in the Windows accent color and the outside parts dimmed. Dragging a handle scrubs to that point; playback loops between the handles.
- **Done** saves, **Cancel** (or Esc) leaves without changes. As with photos ([§5.6](#56-edits)): **Save** trims in place and keeps the original for 30 days ("Revert to original"); **Save as copy** writes `IMG_1234 (trimmed).mov`.
- **Lossless by default:** the cut is a stream copy (no re-encoding, seconds even for long videos, nothing lost), so handles snap to keyframes (usually every 0.5–2 s on phones); a tick under the handle shows the snap. **Exact trim** (a toggle in trim mode) re-encodes the video once with Windows' built-in hardware encoder (Media Foundation through FFmpeg; H.264 or HEVC, matching the source), so the LGPL build is kept and no extra encoder is bundled.
- Metadata (date taken, location, Apple's content identifier for Live Photos) is carried into the trimmed file.

## 6. Library model

### 6.1 Sources and first launch

A **source** is a folder Lumita watches, such as Pictures, the iCloud Photos folder, an external drive or a network share. On first launch, Lumita asks which sources to use, with **Pictures** and the **iCloud Photos** folder (when iCloud for Windows is installed) pre-detected and offered. Nothing is scanned until the user confirms. Sources can be added and removed later in settings.

### 6.2 Index in place

- **Folders view** mirrors the real folder tree of each source, read-only.
- **Albums, favorites and pins** are virtual: rows in Lumita's database pointing at assets. A photo can be in many albums without existing twice on disk.
- Removing a photo from an album never touches the file. Deleting a photo sends the file to the Recycle Bin ([§5.7](#57-delete)).

### 6.3 Identity: assets and files

A path is a weak identity because it changes on rename or move, so Lumita separates two things:

- **Asset:** the logical photo, with a permanent Lumita ID. Albums, favorites, pins, scores, search data and faces attach here.
- **File record:** where the asset currently lives: source, relative path, volume ID, **NTFS file ID** (survives renames and moves within a volume), size, modified time, and a **fast fingerprint**: a 128-bit hash of the size plus three 64 KB chunks (start, middle, end). It takes milliseconds even for large videos.

| Change | Recognized by | Result |
|---|---|---|
| Rename or move within a volume | Same file ID | Path updated; albums untouched |
| Move to another volume or source | New file ID; fingerprint matches a file that just went missing | Treated as a move; albums untouched |
| Edited in place by another app | Same file ID; size or modified time changed | Same asset; metadata and thumbnails refreshed |
| Copied | New file ID; original still present | A new asset. Duplicates get no special treatment |
| Deleted | Gone, and no matching file appears | Marked removed; purged after 30 days |
| Source offline (drive unplugged, NAS asleep) | Whole source unreachable | Shown as unavailable; nothing purged |
| Restored from the Recycle Bin | Fingerprint matches a removed asset | Re-linked with its albums intact |

Live Photos (an iPhone HEIC and its short MOV) are paired into one asset by Apple's content identifier in their metadata, falling back to same name and capture time.

### 6.4 Change detection

1. **Live watching while open:** directory change notifications on each source. If the notification buffer overflows (for example during a huge copy), that folder falls back to step 3.
2. **The NTFS change journal for everything that happened while Lumita was closed.** Each NTFS volume keeps a journal of file changes, which normal apps can read without administrator rights (confirmed in the spike, through a handle to the volume's root folder). Unprivileged records carry the file ID, parent folder ID and the kind of change, **but not the file name**, so the index is keyed by NTFS file ID: records are matched by ID, and new files' paths are resolved by ID. Lumita stores its position per volume and, on start, replays the changes since then: seconds of catch-up instead of a rescan. If the journal was reset or has wrapped past Lumita's position, it falls back to step 3.
3. **Reconciliation scan:** walk the source, compare file ID, size and modified time with the database, then match "new" against "missing" files by fingerprint to detect moves. Used for FAT/exFAT drives (SD cards, many USB sticks), network shares and as the safety net.

**Cloud placeholders.** In iCloud Photos and OneDrive folders, files can be placeholders that download when opened. Lumita detects them (the file's recall-on-access attributes) and never reads their contents. It shows the thumbnail the cloud provider gives Windows (from the system thumbnail cache only, without triggering a download) and indexes a photo fully once it is available locally. Opening a placeholder in the viewer downloads just that file, as any app would.

### 6.5 Removal policy

Deleted files stay in the index, with their thumbnails, for **30 days**, then both are purged. Files on an offline source are never purged while the source is offline.

## 7. Storage and caches

Everything lives under `%LOCALAPPDATA%\Lumita` (settings under `%APPDATA%\Lumita`).

### 7.1 Database

One SQLite database in WAL mode, written by a single writer thread so that reads (the UI) never wait. Main tables:

| Table | Holds |
|---|---|
| `sources` | Root path, volume, type (NTFS or other), journal position, online state |
| `files` | Source, relative path, file ID, size, modified time, fingerprint, asset, removed-at |
| `assets` | Taken-at, width, height, orientation, kind (photo, video, Live Photo), duration, GPS, camera, placeholder color and tiny preview, quality score, version |
| `albums`, `album_items` | User albums and their order |
| `pins`, `favorites` | Pinned collections and favorite assets |
| `embeddings` | Search vectors per asset (and later face vectors) |
| `places` | Offline place names for GPS clusters |
| `layout_cache` | Precomputed section sizes and month mosaics |

### 7.2 Thumbnails

- **Three sizes:** 256 px (grid and filmstrip), 512 px (months), 1024 px (year heroes and the viewer's first frame for library photos), keyed by asset and version, so an edited photo automatically gets new thumbnails.
- **Pack files:** thumbnails are appended to a few large pack files with an index, rather than one file each; opening tens of thousands of tiny files is slow on Windows. Compacted occasionally to reclaim purged entries.
- **Format:** JPEG (fast to decode) to start. A later optimization stores grid thumbnails in a GPU-compressed texture format, so scrolling copies them straight to the graphics card without decoding.
- **Priority:** what is on screen first, then what is near the scroll position, then everything else in the background. Requests for tiles that scrolled away are cancelled.

### 7.3 Placeholders

Each asset row stores its average color and a tiny 4 × 4 color preview (about 20 bytes). Grids and the filmstrip draw these instantly, before thumbnails load, and thumbnails fade in over them. The screen is never blank.

## 8. Timeline and layout

### 8.1 Metadata-only layout

All timeline layouts are computed from the database alone (dates, aspect ratios, scores), never by opening images. Laying out 100,000 photos takes milliseconds, and drawing touches only what is visible. Section heights are stored as running totals, so jumping to "June 2019" or dragging the scrollbar lands instantly and exactly.

### 8.2 Zoom levels

- **Years:** one hero photo per year.
- **Months:** a mosaic of one to four key photos per month ([§8.3](#83-month-mosaics)).
- **All photos:** a dense justified grid with thin gaps; pinch or Ctrl+scroll changes the tile size.

Switching levels keeps the photo under the pointer anchored and animates between them. Tiles carry no text, badges or dates; the date appears in a floating pill while scrolling.

### 8.3 Month mosaics

1. **Choose key photos:** up to four per month by quality score ([§8.4](#84-quality-score)), picked with a diversity rule (maximal marginal relevance on capture time and search vectors), so you don't get four shots of the same scene.
2. **Choose a template** from a small catalog (for example 1 large; 1 large + 2 small; 2 equal; 1 + 3; 2 + 2) by count and the photos' orientations, minimizing how much each photo is cropped.
3. **Stability:** the choice is seeded by the month, so the same month always shows the same photos and layout unless the library changes. A grid that reshuffles on every launch feels restless.

### 8.4 Quality score

A number per photo combining: sharpness (variance of the Laplacian on the 256 px thumbnail), exposure (histogram clipping), faces present (once People exists), aesthetic and content signals from the search model (penalizing screenshots, documents and receipts), and a boost for favorites. Burst and near-identical shots within a few seconds are reduced to their best one when choosing heroes. Computed in the background ([§11](#11-threads-and-scheduling)); until a photo is scored, the photo nearest the middle of the month is used.

## 9. Media formats

| Format | Decoder | Notes |
|---|---|---|
| JPEG, PNG, GIF, BMP, TIFF | Windows Imaging Component (WIC) | Built in; scaled JPEG decoding |
| WebP, AVIF | WIC with Windows' free extensions, else bundled libwebp / dav1d | |
| HEIC / HEIF (iPhone) | Bundled **libheif** with **libde265** (both LGPL, linked dynamically) | No need for Microsoft's $0.99 HEVC extension |
| RAW (DNG, CR2/3, NEF, ARW…) | Embedded preview first; **LibRaw** (LGPL) for full decode | |
| Video (H.264, HEVC, AV1) | Bundled **FFmpeg** (LGPL build) with **D3D11VA hardware decoding**, software fallback | Uses the GPU's decoder directly, so HEVC needs no paid extension |

**Color.** Photos are color-managed: embedded profiles such as iPhone's Display P3 are converted to the display's profile. HDR photos (gain maps) and HDR video are a later phase.

**Patents.** HEVC is patent-encumbered, which is why Microsoft charges for its extension. Free open-source apps commonly ship these decoders; revisit if Lumita ever becomes paid.

## 10. Smart features

All on-device, with ONNX Runtime and DirectML on the GPU. Models download separately on first use of a feature, keeping the app small.

### 10.1 Search

A CLIP-style image–text model (OpenAI CLIP ViT-B/32, MIT-licensed weights) turns each photo into a vector; typing "dog on a beach" compares the text's vector against all photos. A brute-force comparison over 100,000 vectors takes well under 0.1 s on a modern CPU, so no separate vector database is needed. Search covers the photos processed so far.

### 10.2 Collections from metadata

No AI needed: **Recents** (date added), **Videos**, **Live Photos**, **Screenshots** (exact screen-sized dimensions, no camera metadata, PNG from phones), **Favorites**, **Pinned**, **Albums**, **Folders**.

### 10.3 Places and travel

GPS coordinates are turned into place names offline with a bundled city dataset (GeoNames, CC-BY). **Travel** groups photos taken more than a set distance from the user's most common location over consecutive days into trips ("Kyoto, May 2025").

### 10.4 People (later, opt-in)

Face detection with **YuNet** and recognition with **SFace** (OpenCV Zoo; licenses to confirm from the model files, both listed as permissive), clustered into people that the user names once. Off by default, clearly explained, with a one-click "forget all faces" that deletes every face vector.

### 10.5 Compute etiquette

Smart processing runs only while Lumita is open, **only on AC power**, at low priority, pausing whenever the user scrolls or views. A **"Prepare library now"** button processes everything in one go when the user chooses.

## 11. Threads and scheduling

| Thread / pool | Does | Never does |
|---|---|---|
| UI thread | Input, layout, composition updates | Disk I/O, decoding, database writes |
| Render thread | Draws GPU layers | Waits on I/O |
| I/O pool | File reads, journal replay, scans | |
| Decode pool | Previews, screen-size decodes, tiles, thumbnails | |
| Database writer | All writes, batched | Reads for the UI (those use their own connections) |
| Smart worker | Search vectors, scores, faces | Runs on battery or while the user scrolls |

Every request carries a priority and a cancellation token. Visible work outranks prefetch, and prefetch outranks background work.

## 12. Performance budgets

Measured on a mid-range laptop with an SSD (the test machine: Intel Core with integrated graphics plus a discrete GPU, 2560 × 1440).

| Moment | Budget |
|---|---|
| Double-click to first pixels (cold start, embedded preview) | ≤ 150 ms |
| Double-click to sharp screen-size photo (12 MP JPEG / HEIC) | ≤ 300 ms |
| Next / previous photo (prefetched) | ≤ 16 ms (one frame) |
| Filmstrip and grid scrolling | Steady 60 fps (120 on high-refresh displays) |
| Viewer → library (first time in session, includes opening the index) | ≤ 700 ms |
| Library → viewer and back (fly animation) | 250–350 ms, at display refresh |
| Catch-up after a week closed (via change journal, 50k library) | ≤ 3 s before the library is current |
| Memory: viewer only / library open | ≤ 150 MB / ≤ 400 MB, plus the GPU budget |
| Process after closing the window | 0 (exits) |

## 13. Technology and the spike

**Language: Rust**, for the core (index, identity, decoding, caches, smart features) and the GPU renderer, using the official `windows` crate for Win32, Direct3D, Direct2D and DirectComposition.

**WinUI from Rust: proven by the spike ([report](spike-report.md)), not used so far** (the panels are drawn by Lumita, decisions 33 and 34). WinUI 3 content is hosted in Lumita's own window with `DesktopWindowXamlSource` through [winui3-rs](https://github.com/Alovchin91/winui3-rs) (without its `MsixDynamicDependency` feature, so the Windows App SDK runtime is found through Windows 11's built-in dynamic dependency API and nothing loads at startup). It loads on demand in 57–169 ms and is transparent over Lumita's drawing. The C# fallback below is not needed; all WinUI code stays in one crate (`lumita-ui`) because winui3-rs is a small community project.

**The spike checked, from Rust** (all passed except where the [report](spike-report.md) says otherwise):

1. A borderless window with a light-frost and a clear backdrop, Lumita's own caption buttons, dragging, snapping and **snap layouts on hover**.
2. A photo drawn with 8 px rounded corners and a drop shadow, zoom and pan, fading controls.
3. **Cold start to first pixels** within budget, measured.
4. A WinUI panel (with a text box that handles IME input) attached into that window on demand, with Lumita's frosted background behind it.
5. A grid of 10,000 placeholder tiles scrolling at display refresh, and one photo flying from the viewer into its tile and back.
6. Reading the NTFS change journal without administrator rights.
7. An MSIX package that registers Lumita for image types, so "Set default" in Settings works.

**Fallback:** if step 4 cannot be made reliable from Rust, only that layer changes: the WinUI panels are written in C# as a small component the Rust app hosts. The core, renderer and viewer stay in Rust.

## 14. Packaging and distribution

- **Unpackaged installer, not MSIX.** The spike measured ~110 ms extra on every double-click for a packaged (MSIX) launch, which breaks the 150 ms budget ([report §9](spike-report.md#9-packaging-and-set-default)). The installer registers Lumita's file types (photos and videos) and a `RegisteredApplications` capabilities entry in the user's registry, plus a Start menu entry. That is enough for Lumita to appear in Settings → Default apps.
- **Default apps onboarding.** Windows offers no one-click "Set default" for a photo app: each type is changed separately on Settings → Apps → Default apps → *Lumita*. Lumita never changes defaults itself (Windows blocks that, rightly); it opens that page (`ms-settings:defaultapps?registeredAUMID=…`) and guides the user through the common types. Open item: the exact onboarding flow.
- **Distribution:** GitHub releases with checksums and build attestations, **winget**, and the **Microsoft Store**, which is free for individual developers and accepts unpackaged (EXE/MSI) installers.
- **Size target:** under 60 MB installed without models; models download on first use of search or People.

## 15. Privacy and security

- No network access except downloading models from a fixed, documented URL when a smart feature is first used, and an opt-in update check if added later. No analytics.
- The database and caches contain thumbnails, places and (if enabled) face vectors: they stay in the user's profile and can be wiped from settings ("Clear library data").
- Lumita reads photo files read-only. It writes to a photo file only when the user saves an edit or deletes it ([§5.6](#56-edits), [§5.7](#57-delete)), and keeps the original for 30 days so that every edit can be reverted.

## 16. Roadmap

1. **Viewer (version 0.1):** borderless window, natural sizing, progressive display, zoom and pan, filmstrip (folder), auto-hide and immersive, info panel, lossless rotate (saved in place), delete to the Recycle Bin with undo, JPEG/PNG/HEIC/RAW preview/video, MSIX with "Set default".
2. **Library (0.2):** sources and first launch, index with identity and change detection, folders, years / months / all, albums, favorites, pins, recents, viewer ↔ library fly animation.
3. **Essentials (0.3), the build shown publicly:** crop (free or standard shapes), straighten and rotate by any angle, mirror, preset filters, light and color; save in place or as a copy, revert to original; copy, duplicate, share; slideshow, wallpaper, print; Years and Months; albums, pins, recents (decision 36).
4. **Smart and more (0.4):** search, screenshots, Live Photos, places and travel, quality scores and better heroes, opt-in People, "Prepare library now"; video trim; the change journal and cross-volume identity.

## 17. Open questions

- Exact light-frost tint and opacity for light and dark mode (tune with real photos and wallpapers).
- Keyboard map and touchpad gestures (follow Windows Photos where it had good conventions).
- Whether pinch-out from the viewer should enter library mode (an Apple Photos habit).
