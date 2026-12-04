# Design notes

- **[design.md](design.md)**: the full design: principles, experience, lifecycle, rendering, viewer, library model, storage, timeline, formats, smart features, threads, performance budgets, the technology spike, packaging, privacy and roadmap.

## Decision log

Decisions made while designing Lumita, newest last.

| # | Decision | Why |
|---|---|---|
| 1 | Windows only, native, no cloud, no accounts | Calm and fast; cross-platform apps feel foreign on Windows |
| 2 | Name **Lumita** (display name "Lumita Photos") | Clean on GitHub, winget and the Store; avoids Microsoft and Apple trademarks |
| 3 | Rust for core and renderer; WinUI only for panels; a spike decides how WinUI is hosted | Rust preferred; only a thin layer is at risk |
| 4 | Index in place; albums, favorites and pins are virtual | Never move or copy photos |
| 5 | Lumita never changes photos or writes into photo folders on its own; no XMP export | Originals stay untouched; a saved edit is a new file, written only when the user saves it and where they choose |
| 6 | Identity = asset + file records (NTFS file ID, fingerprint) | Albums survive renames and moves, even across drives |
| 7 | No duplicate detection or duplicate collection | Duplicates are rare and usually intentional |
| 8 | Deleted photos kept in the index for 30 days | Restores from the Recycle Bin keep their albums |
| 9 | Sources chosen on first launch; Pictures and iCloud Photos pre-detected | User stays in control |
| 10 | No resident process, no start at sign-in; exit when the window closes | Quiet; cold start is engineered instead |
| 11 | Viewer drawn by Lumita's GPU renderer; WinUI loads only for panels | Instant double-click |
| 12 | One window with viewer and library modes; library panel slides in, photo flies into the grid | Apple Photos feel without a second window |
| 13 | Photo grid drawn by the same GPU renderer as the viewer | Fast scrolling; seamless fly animation |
| 14 | 8 px rounded corners (Windows 11 window radius), minimum display size, no zooming to a dot | Consistent with Windows; corners look right |
| 15 | Container backdrop: light frost by default, clear as a setting | Both look good; user preference |
| 16 | Window keeps its size between photos | No resize jumps or flashing controls |
| 17 | Controls auto-hide after 2 s; immersive toggle in the toolbar | Calm viewing |
| 18 | HEIC via libheif, HEVC video via FFmpeg with GPU decoding | Users never need the paid HEVC extension |
| 19 | Smart features on-device, only while open and on AC power | Battery and quiet |
| 20 | People last, opt-in, permissive models only | Hardest part; privacy |
