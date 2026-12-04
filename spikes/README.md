# Spikes

Throwaway experiments for the [Spike: Rust + WinUI](https://github.com/Vapor-ex/Lumita/milestone/1) milestone. They answer design questions; they are not Lumita's code and are not shipped. Results go to [`docs/spike-report.md`](../docs/spike-report.md).

Build: `cargo build --release` in this folder (a separate Cargo workspace).

## shell (#3, #4, #5, #7)

A borderless frosted window with Lumita-drawn caption buttons, a GPU photo layer, a 10,000-tile grid and the viewer ↔ tile fly animation.

```
target\release\spike-shell.exe <photo.jpg>                 interactive
target\release\spike-shell.exe <photo.jpg> --bench-start   cold-start timeline, then exit
target\release\spike-shell.exe <photo.jpg> --bench-scroll  fly into the library, scroll benchmark, exit
```

Keys: **F** frost / clear · **I** immersive · **L** library (fly) · **B** scroll benchmark (in the library) · mouse wheel zoom, drag to pan · **Esc** quit.

Timings and benchmark results are appended to `%TEMP%\lumita-spike\log.txt`.
