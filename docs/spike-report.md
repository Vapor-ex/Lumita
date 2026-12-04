# Spike report: Rust + WinUI

December 2026. Milestone [Spike: Rust + WinUI](https://github.com/Vapor-ex/Lumita/milestone/1). Code in [`spikes/`](../spikes). Measured on the development laptop: Intel Core with Iris Xe graphics plus an RTX 4070, 2560 × 1440 at 240 Hz, Windows 11 build 26300, photos 12 MP JPEG from an iPhone/camera, SSD.

## Verdict

**Go: Rust for everything, WinUI 3 from Rust for the panels.** The C# fallback is not needed. Every budget that the spike could measure is met with margin, as long as Lumita ships **unpackaged** (see [packaging](#9-packaging-and-set-default)).

| # | Question | Result |
|---|---|---|
| [#3](https://github.com/Vapor-ex/Lumita/issues/3) | Frosted borderless window with our own caption buttons, snap layouts | ✅ Works, including snap layouts. One gap: the DWM backdrop turns solid when the window is unfocused |
| [#4](https://github.com/Vapor-ex/Lumita/issues/4) | GPU photo layer: corners, shadow, zoom, fading controls | ✅ |
| [#5](https://github.com/Vapor-ex/Lumita/issues/5) | Cold start to first pixels | ✅ **127 ms** median (budget 150), sharp photo **200 ms** (budget 300) |
| [#6](https://github.com/Vapor-ex/Lumita/issues/6) | WinUI panel on demand from Rust | ✅ Loads in **57–169 ms** on demand, transparent over our drawing, styled. IME confirmation pending |
| [#7](https://github.com/Vapor-ex/Lumita/issues/7) | 10,000-tile grid and fly animation | ✅ ~240 fps on the Intel GPU; fly lands in **321–333 ms** (budget 250–350) |
| [#8](https://github.com/Vapor-ex/Lumita/issues/8) | NTFS change journal without admin rights | ✅ Readable; records carry file IDs but **no names** |
| [#9](https://github.com/Vapor-ex/Lumita/issues/9) | MSIX with file associations and Set default | ⚠️ Works, but packaged launch costs **~110 ms** per double-click, and there is **no one-click Set default** for photo types. Recommendation: ship unpackaged |

## #3 Window

- **What works:** a plain Win32 window (`WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX`, no `WS_SYSMENU`) with the frame removed in `WM_NCCALCSIZE`, the frame extended over the client area, and `DWMWA_SYSTEMBACKDROP_TYPE` set to the transient (acrylic) backdrop. Our caption buttons are drawn by us and answer `WM_NCHITTEST` with `HTMINBUTTON` / `HTMAXBUTTON` / `HTCLOSE`; hovering maximize shows **Windows 11 snap layouts**, and minimize, maximize and restore work.
- **Pitfall found:** with `WS_SYSMENU`, DWM draws its own caption buttons underneath ours (two overlapping sets). Removing `WS_SYSMENU` fixes it. (Alt+Space system menu must be provided by us if wanted.)
- **Pitfall found:** clear mode must *not* extend the frame; an extended frame without a backdrop is painted black. Without the extension, transparent pixels show the desktop.
- **Gap:** the DWM backdrop falls back to a solid color when the window is unfocused (Windows' documented behavior). Keeping frost while unfocused needs a composition-based backdrop instead (host backdrop brush or Windows App SDK's acrylic controller with "input active" forced). → new 0.1 issue.
- **Not verified visually:** the blur of content behind the window. The test laptop runs MyDockFinder's Stage Manager, which hides other apps' windows, so only the wallpaper was ever behind the spike. To check by hand: run `spikes\target\release\spike-shell.exe <photo>` over a colorful window with Stage Manager off.

## #4 Photo layer

Direct3D 11 + Direct2D + DirectComposition, three visuals (scene, photo, overlay), each with its own premultiplied-alpha swap chain. The photo is drawn with an 8 px rounded geometric mask and a Direct2D shadow effect; zoom and pan redraw the photo layer; the controls layer fades with a compositor opacity animation.

- **Pitfall found:** `AddVisual(visual, insertAbove = true, NULL)` adds at the **bottom** of the z-order; use `false` to stack upwards.
- **Pitfall found:** tiles and filmstrip must **aspect-fill** (center crop); drawing the whole photo into a square stretches it.
- The composition target must be created with `topmost = false`, so on-demand WinUI panels (child windows) appear above our layers.

## #5 Cold start

Timeline (median of 15–20 launches, ms since the OS created the process):

| Step | Before | After |
|---|---|---|
| `main` entered | 13 | 13 |
| COM + imaging factory + photo header | 56 | 49 |
| Window created (hidden) | 60 | 53 |
| Embedded preview decoded | 81 | 70 |
| GPU device ready | 102 (sequential) | 94 (**parallel thread**) |
| **First pixels** | 198 | **122–127** |
| **Sharp screen-size photo** | 282 | **192–200** |

What got it there:

1. **GPU device creation on a worker thread** in parallel with reading the photo and creating the window (saved ~40 ms). It is now the critical path; the main thread waits ~20 ms for it.
2. **Cloaked first frame:** the window is shown with `DWMWA_CLOAK`, the first frame presented and committed, then uncloaked. This removed the empty frame with the default app icon that appeared on launch, at no measurable cost.
3. The embedded preview (EXIF thumbnail) is decoded in ~1 ms.

Notes:

- **Outliers:** 1 launch in ~40 took 0.5–1.1 s, all in GPU device creation (driver waking up). Rare; nothing to do in the app.
- **Integrated GPU:** the default adapter is the Intel Iris Xe, so the discrete RTX 4070 is never woken. Lumita should still request the minimum-power adapter explicitly (`DXGI_GPU_PREFERENCE_MINIMUM_POWER`) so this cannot change.
- The window-open animation adds ~7 ms to first pixels; keeping it is fine.
- Linking the WinUI bindings does not slow startup (WinUI is not loaded until used).

## #6 WinUI from Rust

[winui3-rs](https://github.com/Alovchin91/winui3-rs) (MIT, community-maintained, updated for Windows App SDK 2.6/2.7) hosts WinUI 3 content inside our existing window with `DesktopWindowXamlSource`:

1. Start the Windows App SDK runtime with **Windows 11's built-in dynamic dependency API**.
2. Create a `DispatcherQueueController` for the thread, compose the WinUI `Application` (`XamlApp::compose`), `WindowsXamlManager::InitializeForCurrentThread`, merge `XamlControlsResources`.
3. `DesktopWindowXamlSource` → `Initialize(window id)` → `SetContent` → `SiteBridge().MoveAndResize/Show`.

Results:

- **On-demand load:** 169 ms the first time in a fresh process (runtime 8, dispatcher 6, application 5, XAML 13, styles 9, building the first controls 128), and 57 ms when loaded during the fly animation in the full spike. Budget for opening the library: 700 ms.
- **The fly animation stays smooth while WinUI loads**, because it runs on the compositor (fly finished at 324 ms during a 57 ms WinUI load on the UI thread).
- **Transparency:** WinUI content is transparent over our drawing; our frosted side panel shows behind the WinUI controls.
- **Our own message loop keeps running;** no `Application.Start`.
- **Pitfall found:** winui3-rs's `MsixDynamicDependency` feature links `Microsoft.WindowsAppRuntime.dll` at load time, which cannot be found before the runtime is started ("Microsoft.WindowsAppRuntime.dll not found" dialog). Without that feature, winui3-rs uses the dynamic dependency API built into Windows 11, and nothing extra loads at startup.
- **Pending:** typing with an IME (Chinese Pinyin) and Tab focus in the WinUI text box, checked by hand.
- **Risk:** winui3-rs is a small community project. Lumita keeps all WinUI code in one crate (`lumita-ui`) so it can be replaced.

## #7 Grid and fly animation

- **Scrolling** 10,000 placeholder tiles, drawing only visible rows: ~240 fps on the Intel GPU at 240 Hz (mean 4.1–4.2 ms per frame against a 4.17 ms budget; 0–4 of 239 frames slow; worst 5–11 ms).
- **Fly:** the photo layer gets a compositor transform animation (uniform scale + offset, cover-fit to the tile) and an animated rounded clip that crops it to the tile's square. 300 ms ease-out; landing confirmed at 321–333 ms.
- Entering the library scrolls the grid so the photo's tile is visible before flying (otherwise the photo can fly off-screen in narrow windows).

## #8 Change journal

- A normal user can read the journal with `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`, using a handle to the **volume's root folder** (`C:\` with `FILE_READ_ATTRIBUTES` and backup semantics). A handle to the volume itself (`\\.\C:`) fails without admin rights.
- **Records include file ID, parent folder ID and reason, but no file names** for unprivileged readers. Lumita's index keys files by NTFS file ID anyway: a record is matched by ID, and for new files the path is resolved by ID (`OpenFileById` + final path).
- All test changes appeared: create, rename (old/new), move to a subfolder (same ID, new parent), in-place edit (truncate + extend), delete, and on the other drive the copy half of a cross-drive move.
- **File IDs:** unchanged across rename, move within a drive and in-place edit; different after a move from C: to E:. Cross-drive moves need the fingerprint match from the design.

## #9 Packaging and Set default

An MSIX with `windows.fileTypeAssociation` for .jpg, .jpeg, .png, .heic and .mp4 installs without admin (signed with an already-trusted certificate), registers as an "Open with" handler, and launches with the file path on the command line when a photo is opened through it. But:

| 10 launches each, through a file association | Packaged (MSIX) | Unpackaged |
|---|---|---|
| Process created → `main` | 80 ms | 13 ms |
| First pixels (median) | **244 ms** ❌ | **134 ms** ✅ |
| Sharp photo (median) | 321 ms | 200 ms |

- **Packaged launch costs ~110 ms per double-click**, mostly before our code runs (package activation and extra system libraries) plus slower device setup. That breaks the 150 ms budget.
- **No one-click "Set default":** Settings → Apps → Default apps → *Lumita* (reachable with `ms-settings:defaultapps?registeredAUMID=…`) lists each type separately; there is no single button for a photo app on this build. Lumita's onboarding must guide the user through this page, or register a focused set of types.
- `IApplicationActivationManager::ActivateForFile` does not work for full-trust desktop apps (it is the UWP contract); desktop apps are opened through their file-type registration with the path on the command line.

**Recommendation: ship Lumita unpackaged.** A normal installer (winget, and an EXE/MSI installer for the Microsoft Store, which accepts unpackaged apps) registers the file types and a `RegisteredApplications` capabilities entry in the user's registry; that is enough to appear in Settings → Default apps. WinUI already works unpackaged through Windows 11's dynamic dependency API.

## Changes to the design

- **Packaging (§14):** unpackaged installer with registry file associations, not MSIX.
- **Rendering (§4):** no `WS_SYSMENU`; composition target below child windows; z-order rule; cloaked first frame; device creation in parallel; request the minimum-power GPU.
- **Change detection (§6.4):** journal via the root-folder handle; records have no names, so the index must key on NTFS file IDs.
- **WinUI (§13):** winui3-rs without `MsixDynamicDependency`; the C# fallback is not needed.
- **New open item:** frost that stays while the window is unfocused (composition-based backdrop).
- **New open item:** onboarding for Default apps without a one-click button.
