<p align="center"><img src="assets/icon/lumita-256.png" width="128" alt="Lumita icon: a glass filmstrip"></p>

<h1 align="center">Lumita</h1>

<p align="center">
  <b>Calm, local photos for Windows.</b><br>
  No cloud, no account: a borderless viewer for every double-click, and a quiet library behind it.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-475569" alt="MIT license"></a>
</p>

> **Status: 0.2, the library.** Double-click any photo or video and Lumita opens it; open Lumita from Start for your whole library. Open an issue with what you miss from the old Windows Photos app.

## Install

Download **`Lumita-0.1.0-setup-x64.exe`** from [Releases](https://github.com/Vapor-ex/Lumita/releases) and run it. It installs for your account only (no administrator rights) and never starts with Windows; at the end it opens Settings so you can choose Lumita for photos and videos. Or take the portable zip and run `Lumita.exe` from anywhere.

Windows 11 (64-bit) is required. The installer is not code-signed yet, so SmartScreen may warn: choose **More info → Run anyway**, or check the download first with `gh attestation verify` (see the release notes).

What 0.1 does:

- **Opens in a blink**: a borderless, frosted window with the photo, a filmstrip of the folder sorted by date taken, and controls that fade away.
- **HEIC and Display P3** from iPhones without Microsoft's extensions, RAW previews, PNG, GIF, WebP, TIFF and more.
- **Video** with GPU decoding and sound; the filmstrip unfolds into a frame strip you drag to scrub.
- **Zoom** to full resolution with the wheel or a pinch; swipe between photos on a touchpad.
- **Rotate losslessly** (JPEG, PNG and HEIC: only the orientation changes), **delete to the Recycle Bin** with Undo.
- **Info panel**: when, camera, exposure, size, location, Show in folder.
- **iCloud and OneDrive folders**: files that are not on this PC show their thumbnails without downloading.
- **Library** (0.2): open Lumita from Start, choose your photo folders once, and browse everything by date in a calm grid; Videos, Favorites (the heart in the viewer) and your real folder tree. Photos stay where they are; Lumita only keeps an index and thumbnails.

## Why

Windows 11 split its Photos app: the familiar app became a single-image *Photo Viewer*, and the gallery moved into OneDrive. If you keep your photos on your own computer, you are left without a photo library. Lumita brings it back, the way it should feel.

## What it will be

- **Viewer first.** Double-click any photo or video: it opens instantly in a borderless window, with a filmstrip of the rest of the folder or album. The library stays out of the way until you want it.
- **A calm library.** Edge-to-edge photo tiles with nothing on them, floating controls on an acrylic background, and a timeline by **years** (one photo each) and **months** (a few, in varied layouts).
- **Collections.** Pinned, Favorites, Albums, Recents, Videos, Screenshots, Live Photos, Travel, and later People, built from your photos' own information and small on-device models.
- **The Windows Photos basics.** Folders, slideshow, rotate and crop, light and color (saved into the photo, revertible for 30 days), delete to the Recycle Bin, set as wallpaper or lock screen, print, share.
- **Local and private.** Your photos stay where they are; Lumita indexes them in place and only changes a photo when you edit or delete it. Nothing is uploaded, ever.
- **Windows only, on purpose.** Native WinUI, built for Windows 11, light on memory and battery.

## Roadmap

1. **Viewer** (0.1, released): borderless, instant, filmstrip, zoom, video, HEIC, set as default
2. **Library** (0.2): your photo folders indexed in place, All photos, Videos, Favorites, Folders; then years / months, albums, pins, recents
3. **Smart**: search ("dog", "beach"), screenshots, travel, best photo picks
4. **People**: opt-in, on-device face grouping

Design and plan live in [`docs/`](docs); progress is on the [Lumita roadmap](https://github.com/users/Vapor-ex/projects/1) board.

## License

[MIT](LICENSE). Lumita is not affiliated with Microsoft or Apple.
