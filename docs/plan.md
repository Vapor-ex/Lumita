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
│   ├── lumita-ui/       WinUI panels (info, library side panel, settings)
│   └── lumita-smart/    on-device models (0.3)
├── spikes/              throwaway experiments for the spike milestone
├── packaging/           MSIX manifest and assets
├── vcpkg.json           native libraries (from 0.1)
└── docs/
```

Rules that keep the layout honest:

- `lumita-core` and `lumita-media` know nothing about windows or WinUI, so they can be tested headless.
- **Only `lumita-ui` touches WinUI.** If the spike chooses the C# fallback, this one crate is replaced and nothing else changes.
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
| Windows SDK | 10.0.19041+ | `signtool` for signing |
| Windows App SDK runtime | 2.7 | `winget install Microsoft.WindowsAppRuntime.2` (needed for the WinUI panels) |
| cargo-deny | 0.22+ | `cargo install --locked cargo-deny` |
| vcpkg + CMake | latest | From 0.1, for the native libraries |

WinUI is used from Rust through [winui3-rs](https://github.com/Alovchin91/winui3-rs) (MIT, community-maintained), **without** its `MsixDynamicDependency` feature; the [spike report](spike-report.md) confirmed it.
