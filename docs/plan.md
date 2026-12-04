# Implementation plan

How Lumita gets built: the order of work, the code layout, and the working rules. The *what* and *why* are in [design.md](design.md); progress is tracked on GitHub.

- **Board:** [Lumita roadmap](https://github.com/users/Vapor-ex/projects/1) (all issues)
- **Milestones:** [Spike](https://github.com/Vapor-ex/Lumita/milestone/1) → [0.1 Viewer](https://github.com/Vapor-ex/Lumita/milestone/2) → [0.2 Library](https://github.com/Vapor-ex/Lumita/milestone/3) → [0.3 Smart](https://github.com/Vapor-ex/Lumita/milestone/4) → [0.4 Edits & polish](https://github.com/Vapor-ex/Lumita/milestone/5) → [0.5 People](https://github.com/Vapor-ex/Lumita/milestone/6)

## Order of work

| Milestone | Goal | Exit criteria |
|---|---|---|
| **Spike: Rust + WinUI** | Prove the technical route before building | `docs/spike-report.md` with measured results and a go/no-go on WinUI from Rust |
| **0.1 Viewer** | Replace Photo Viewer for double-clicks | Viewer budgets met ([design §12](design.md#12-performance-budgets)); JPEG, PNG, HEIC, RAW previews and video; rotate and delete; MSIX with Set default; first release on GitHub and winget |
| **0.2 Library** | Bring back a local photo library | Sources, identity and change detection tested; years / months / all; albums; fly transition |
| **0.3 Smart** | Search and automatic collections | On-device search; screenshots, Live Photos, travel; better heroes |
| **0.4 Edits & polish** | The Windows Photos editing basics | Crop, adjustments, save in place or copy, revert; slideshow, wallpaper, print, share |
| **0.5 People** | Opt-in face grouping | Off by default; forget-all works |

Issues for the spike, 0.1 and 0.2 are detailed; later milestones have one issue per feature, to be broken down when their turn comes.

## Code layout

A Cargo workspace (created in the first 0.1 issue; the spike lives in `spikes/` and is not shipped):

```
Lumita/
├── crates/
│   ├── lumita/          the app (binary "Lumita"): startup, single instance, lifecycle, wiring
│   ├── lumita-core/     library model: database, identity, change detection, scheduling (no UI)
│   ├── lumita-media/    decoding, color, thumbnails, metadata (WIC, libheif, LibRaw, FFmpeg)
│   ├── lumita-render/   window shell, Direct3D/Direct2D/DirectComposition, viewer and grid drawing
│   ├── lumita-ui/       reserved for WinUI, should a later feature need it (unused: panels are drawn, decisions 33-34)
│   └── lumita-smart/    on-device models (0.3)
├── spikes/              throwaway experiments for the spike milestone
├── packaging/           MSIX manifest and assets
├── vcpkg.json           native libraries (from 0.1)
└── docs/
```

Rules that keep the layout honest:

- `lumita-core` and `lumita-media` know nothing about windows or WinUI, so they can be tested headless.
- **Only `lumita-ui` would touch WinUI**, if it is ever used; today nothing does, and users need no Windows App SDK runtime.
- The render thread never waits on disk or the database ([design §11](design.md#11-threads-and-scheduling)).

## Working rules

- **One issue, one branch, one pull request.** Branch names like `viewer/sizing-algorithm`. PRs reference their issue (`Closes #12`) and merge with squash + auto-merge once CI passes.
- **CI must pass:** format, Clippy with warnings as errors, tests and `cargo deny check` (licenses, advisories, sources). `main` is protected by the `check` job.
- **License policy** ([deny.toml](../deny.toml)): Rust crates must be permissively licensed (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, MPL-2.0 and similar). GPL is never allowed. LGPL is allowed only for native libraries (libheif, libde265, LibRaw, FFmpeg) that are linked dynamically and shipped with their license files. Models must allow redistribution.
- **Performance is a feature.** Work that touches the viewer, filmstrip or grid reports its effect on the [budgets](design.md#12-performance-budgets). Regressions are bugs.
- **Design changes update the docs** in the same PR, including the [decision log](README.md#decision-log).
- **Definition of done:** the issue's checklist is complete, tests cover the logic, and behavior was checked on the Intel GPU at 150% scaling (the default laptop case) as well as on the RTX 4070.

## Development environment

| Tool | Version | Notes |
|---|---|---|
| Rust (stable, MSVC) | 1.100+ | Pinned by `rust-toolchain.toml` |
| Visual Studio Build Tools | 2019 or 2022 | C++ build tools for the MSVC linker |
| Windows SDK | 10.0.22621+ for native builds | `signtool` for signing; FFmpeg 9 needs the C11 headers (`stdalign.h`, `stdbit.h`) of newer SDKs. Not needed if you use CI's prebuilt libraries |
| Windows App SDK runtime | 2.7 | Only for the spike's WinUI experiments (`spikes/`); Lumita itself does not use it |
| cargo-deny | 0.22+ | `cargo install --locked cargo-deny` |
| vcpkg | at the `builtin-baseline` in `vcpkg.json` | For the native libraries; brings its own CMake and Ninja |

WinUI is used from Rust through [winui3-rs](https://github.com/Alovchin91/winui3-rs) (MIT, community-maintained), **without** its `MsixDynamicDependency` feature; the [spike report](spike-report.md) confirmed it.

## Native libraries

libheif (with libde265 for decoding and Kvazaar for encoding), dav1d, LibRaw and FFmpeg are built from source with vcpkg in manifest mode ([`vcpkg.json`](../vcpkg.json)), as DLLs (`x64-windows` triplet). The `builtin-baseline` pins every version; bumping it is a reviewed change.

```
git clone https://github.com/microsoft/vcpkg E:\dev-cache\vcpkg
E:\dev-cache\vcpkg\bootstrap-vcpkg.bat -disableMetrics
set VCPKG_DEFAULT_BINARY_CACHE=E:\dev-cache\vcpkg-archives
E:\dev-cache\vcpkg\vcpkg.exe install --triplet x64-windows      (in the repository root)
python scripts\check_native_licenses.py
```

The result lands in `vcpkg_installed/` (not committed). **Without a local build:** download the `native-x64-windows` artifact of the latest [Native libraries](https://github.com/Vapor-ex/Lumita/actions/workflows/native.yml) run on `main` (`gh run download -n native-x64-windows -D vcpkg_installed/x64-windows`). The first build takes a while (FFmpeg dominates); later builds reuse the binary cache. CI ([native.yml](../.github/workflows/native.yml)) builds the same set with a cached binary archive whenever `vcpkg.json` changes.

**License guard rails** ([`check_native_licenses.py`](../scripts/check_native_licenses.py), run in CI):

- libheif's default features are off, because its `hevc` feature pulls in the GPL x265 encoder.
- FFmpeg is built without the `gpl`, `version3` and `nonfree` features; the check reads avutil's license string and configuration to prove it. Hardware decoding (D3D11VA, DXVA2) is enabled by the port on Windows.
- No x264/x265 binaries may appear, and every library must ship a license file. `--collect DIR` gathers them for the installer (#27).

**Rust side.** The native libraries are **loaded at run time**, when the first HEIC or video is opened (`LoadLibraryExW` + `GetProcAddress`), never linked: photo cold starts don't pay for them, Lumita still runs if they are missing, and the CI `check` job needs no native build. They are looked for next to `Lumita.exe`, then in `LUMITA_NATIVE_BIN`, then (debug builds) in `vcpkg_installed\x64-windows\bin`; their tests skip with a message when the DLLs aren't found. FFmpeg's struct layouts come from [`crates/lumita-media/src/ffmpeg/sys.rs`](../crates/lumita-media/src/ffmpeg/sys.rs), generated for the pinned version by [`tools/gen-ffmpeg-bindings.sh`](../tools/gen-ffmpeg-bindings.sh) (bindgen-cli + libclang); rerun it when FFmpeg is bumped, and Lumita refuses FFmpeg DLLs of another major version.
