# Design notes

- **[design.md](design.md)**: the full design: principles, experience, lifecycle, rendering, viewer, library model, storage, timeline, formats, smart features, threads, performance budgets, the technology spike, packaging, privacy and roadmap.
- **[plan.md](plan.md)**: the implementation plan: milestones, code layout, working rules and development environment. Progress lives on the [Lumita roadmap](https://github.com/users/Vapor-ex/projects/1) board.

## Decision log

Decisions made while designing Lumita, newest last.

| # | Decision | Why |
|---|---|---|
| 1 | Windows only, native, no cloud, no accounts | Calm and fast; cross-platform apps feel foreign on Windows |
| 2 | Name **Lumita** (display name "Lumita Photos") | Clean on GitHub, winget and the Store; avoids Microsoft and Apple trademarks |
| 3 | Rust for core and renderer; WinUI only for panels; a spike decides how WinUI is hosted | Rust preferred; only a thin layer is at risk |
| 4 | Index in place; albums, favorites and pins are virtual | Never move or copy photos |
| 5 | Lumita never writes to photos on its own; no XMP export | Indexing and albums never touch files |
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
| 21 | **Save** writes the edit into the original photo (plus "Save as copy"); **Delete** sends the photo to the Recycle Bin | One app after a double-click, like Windows Photos: no trip to Explorer to delete, no separate editor |
| 22 | Safety nets: originals kept 30 days for "Revert to original"; Undo toast instead of a delete confirmation; confirm only where no Recycle Bin exists | Editing and deleting real files must be reversible |
| 23 | Lossless rotation via the orientation tag; metadata preserved; atomic writes; RAW edits only as copies; HEIC encoded with Kvazaar (BSD) | Quality, safety and licensing |
| 24 | **Go: Rust + WinUI 3 from Rust** (winui3-rs, `DesktopWindowXamlSource`, no C# fallback) | Spike: loads on demand in 57–169 ms, transparent over Lumita's drawing ([report](spike-report.md)) |
| 25 | **Ship unpackaged** (installer with registry file associations), not MSIX | A packaged launch costs ~110 ms per double-click and breaks the 150 ms budget |
| 26 | GPU device on a worker thread, cloaked first frame, minimum-power GPU | First pixels 122–127 ms median; no empty frame; the discrete GPU stays asleep |
| 27 | Index keyed by NTFS file ID | The unprivileged change journal has no file names |
| 28 | Open items: frost that stays while unfocused; Default apps onboarding without a one-click button | Found in the spike |
| 29 | Zoom out stops at the opening size or fit, whichever is smaller; the cap wins over the minimum display size | "The larger of fit and minimum" would make a photo smaller than the window unable to return to its opening size (#15) |
| 30 | Video controls live in the filmstrip: the video's tile unfolds into a frame strip under a fixed center playhead; drag to scrub | Apple Photos' model; no separate progress bar; neighbours stay attached, so how many show depends on the video's length (§5.8) |
| 31 | Strip length: one 54 DIP tile per 2 s, 4 to 40 tiles; play/pause, mute, loop clips ≤ 30 s; no volume or speed controls | Short clips keep context visible, long videos stay scrubbable; resolves the open question on video controls |
| 32 | Trim in the same strip: keyframe-snapped stream copy by default (lossless), optional exact trim re-encoded with Windows' Media Foundation encoder | Lossless and fast; exact cuts without bundling a GPL encoder |
| 33 | The info panel is drawn with Direct2D like the rest of the viewer, not WinUI | WinUI would make every install carry Microsoft's Windows App SDK runtime (~60 MB) for one panel; drawn, it opens instantly and matches the look. WinUI arrives with the library (0.2), where rich controls are needed |
| 34 | The library's side panel is drawn with Direct2D too, not WinUI | Same reasons as 33: no Windows App SDK runtime, one look, instant; native edit boxes are added where text is typed (album names, search) |
| 35 | 0.2 ships a basic library: sources, index, thumbnails, All photos / Videos / Favorites / Folders, the zoom between grid and viewer | Enough to use Lumita every day; Years and Months, albums, pins, recents, the change journal and cross-volume identity move to 0.3 (#97–#100) |
| 36 | Roadmap reordered: 0.3 is the essentials (simple edits, filters, copy and share, Years and Months, albums); search, places and People move to 0.4, which completes the rest (0.5 merged) | 0.3 is the version shown publicly, so what people try first must be there; smart features are added value |
| 37 | Lumita stays a photos app, not a media player: videos play well, but movie and show features (more containers, subtitles, audio tracks, resume, HDR) are added value for 0.4 or later (#112) | Keeps the app focused and light; an all-inclusive media edition (manga, shows, anime) may come later as a separate pro version |
