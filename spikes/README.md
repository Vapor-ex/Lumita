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

## usn (#8)

Reads the NTFS change journal as a normal user and checks NTFS file ID stability. It creates, renames, moves, edits and deletes files in temporary folders on C: and E:, then replays the journal. Set `ALL=1` to print every record.

```
target\release\spike-usn.exe
```

## winui (#6)

A plain Win32 window that loads WinUI 3 on demand (press **W**, or `--auto <ms>`) and shows a panel with a text box over a striped background. The shell spike also loads a WinUI library side panel when entering the library (**L**).

```
target\release\spike-winui.exe [--auto <ms>] [--exit-after <ms>]
```
