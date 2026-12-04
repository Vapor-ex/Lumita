# Design notes

Lumita is in its design phase. The design document (architecture, data flow, image pipeline, timeline layout) will land here before any code.

Decisions to pin down first:

1. **UI route**: Rust with WinUI 3 (via community bindings) for the window chrome, and custom GPU surfaces for the photo grid and viewer. A short spike decides; if Rust + WinUI hits a wall, only the thin UI shell moves to C#.
2. **Version 1 scope**: the viewer's exact features.
3. **Library model**: which folders are watched by default, indexing in place (photos are never moved or copied), and where favorites and albums are stored.
4. **Look and feel**: reference screens, acrylic background, typography, motion.
