<p align="center"><img src="assets/icon/lumita-256.png" width="112" alt="Lumita icon"></p>

<h1 align="center">Lumita</h1>

<p align="center"><b>The photos app on Windows 11 — how it should be.</b><br>
Fast, calm and local. Your photos, videos, and nothing else.</p>

<p align="center">
  <a href="https://github.com/Vapor-ex/Lumita/releases/latest"><img src="https://img.shields.io/github/v/release/Vapor-ex/Lumita?label=download&color=2b6cb0" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/Windows-11-0078d4" alt="Windows 11">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-475569" alt="MIT license"></a>
</p>

<p align="center"><img src="docs/screenshots/viewer.jpg" alt="Lumita showing a photo in its frosted, borderless window with the filmstrip below" width="860"></p>

Windows 11 split its Photos app in two: a bare *Photo Viewer*, and a gallery built around OneDrive. Lumita brings back one calm app for the photos on your own PC: open any photo in a blink, and browse your whole library by date.

## Highlights

**Opens in a blink.** Double-click a photo and it is there, sharp, in about a seventh of a second: a borderless, frosted window, the rest of the folder in a filmstrip below, and controls that fade away until you need them. Videos play right there too, with the filmstrip unfolding into a frame strip you drag to scrub.

**Your whole library, calmly.** Open Lumita from Start and every photo and video in your folders is there, newest first, in a grid with nothing printed on it. Step back to Years and Months, keep albums, and find Videos, Favorites and your real folder tree one click away; a photo zooms straight out of its tile into the viewer.

<p align="center"><img src="docs/screenshots/library.jpg" alt="The library: a side panel with All photos, Videos, Favorites and Folders, and a grid of photos" width="860"></p>

**iPhone photos as they are.** HEIC and Display P3 colour without paid extensions, HEVC video with sound, RAW previews, and PNG, GIF, WebP, TIFF and more. iCloud and OneDrive folders work as they are: files not on this PC show their thumbnail without downloading.

**Edit, then share.** Crop to any shape, straighten, rotate and mirror; set light and colour with a few sliders, or pick a look (Vivid, Film, Mono…). Save in place, or as a copy, with the date, place and camera details kept. Copy, duplicate, share, print, or set a photo as your desktop or lock screen from the ⋯ menu.

**Careful with your photos.** Rotate without losing quality (JPEG, PNG and HEIC: only the orientation changes), delete to the Recycle Bin with Undo, and every original you change is kept for 30 days. Info shows when, with what and where a photo was taken, with Show in folder.

<p align="center"><img src="docs/screenshots/info.jpg" alt="The info panel over a photo: date, size, folder and Show in folder" width="640"></p>

## Install

Download **Lumita-…-setup-x64.exe** from the [latest release](https://github.com/Vapor-ex/Lumita/releases/latest) and run it. No administrator rights; install anywhere, even on another drive (Lumita then keeps its library data next to itself). At the end, setup opens **Settings → Default apps** so you can choose Lumita for photos and videos. A portable zip is there too.

Windows 11, 64-bit. The installer is not code-signed yet, so SmartScreen may ask first: choose **More info → Run anyway**. Every release is built in the open by GitHub Actions and can be checked with `gh attestation verify <file> -R Vapor-ex/Lumita`.

## Keyboard

| Key | |
|---|---|
| **← →** | Previous, next |
| **Space** · **M** | Play or pause · sound on or off |
| **R** · **Shift+R** | Rotate right · left |
| **E** | Edit (**Ctrl+S** saves, **Esc** cancels) |
| **Ctrl+C** · **Ctrl+P** | Copy · print |
| **Delete** · **Ctrl+Z** | Delete to the Recycle Bin · undo |
| **Alt+Enter** | Info |
| **L** | Library |
| **I** · **F** | Immersive · frosted or clear window |
| **Esc** | Close, or back to the photo from the library |

The wheel or a pinch zooms; in the library, Ctrl + wheel changes the tile size, and Ctrl- or Shift-click selects photos to add to an album, copy, share or delete together (right-click for the menu).

## Private by design

No account, no cloud, no telemetry. Your photos stay where they are: Lumita keeps a small index and thumbnails on your PC, and only changes a photo when you rotate, edit or delete it (and keeps the original for 30 days).

## What's next

Lumita 0.3 covers viewing, browsing and simple edits. Next, in 0.4: search ("dog", "beach"), places and trips, and on-device People. Follow the [roadmap](https://github.com/users/Vapor-ex/projects/1), and [open an issue](https://github.com/Vapor-ex/Lumita/issues) with what you miss from the old Windows Photos app.

## Build from source

Rust (stable) and the Visual Studio build tools; the native libraries (libheif, FFmpeg, LibRaw) come from vcpkg. See [docs/plan.md](docs/plan.md); the design is in [docs/design.md](docs/design.md).

## License

[MIT](LICENSE). Lumita is not affiliated with Microsoft or Apple. Photos in the screenshots are from [Unsplash](https://unsplash.com), served by [Lorem Picsum](https://picsum.photos); the Santorini photo is by [Margaret Barley](https://unsplash.com/photos/Qo51KwK1dKg).
