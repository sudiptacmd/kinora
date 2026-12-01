# Art Direction — Round 2 (product owner decisions)

Decisions locked by the product owner:
- Default theme: **Midnight**. Default layout: **Cinema**.
- Controls: **floating translucent card** over the video (as in mockup-cinema).
- Logo: **new flip-card reel mark** (replace the stacked-cards play icon, which reads as generic).
- **Always-on-top toggle** available in every layout (pin icon in the title area + `Ctrl/Cmd+T`).
- **Mini layout must feel like Picture-in-Picture.**

## Fixes to round 1
1. `overlay` color in every theme is ~99% opaque (`...FC`). Translucent card needs ~75–82% alpha
   (e.g. `CC`–`D1`) so video shows through; keep text contrast >= 4.5:1 assuming a worst-case bright frame
   (validate against both the overlay-over-white and overlay-over-black composites).
2. Cinema: the title bar auto-hides together with the controls during playback (integrated title, no permanent strip).
3. One consistent icon set across all screens (same subtitle/playlist/volume glyphs everywhere). Name the set and license in DESIGN.md.

## Logo — flip-card reel
The 1890s Kinora viewer worked by flipping a reel of photo cards mounted radially around a hub.
Design a mark from that mechanism: cards fanning around a center (motion implied), optionally with a subtle
play-triangle negative space. Must read at 16 px, work as single-color, and in the amber accent on Midnight.
Deliver 3 options: `logo-a.png`, `logo-b.png`, `logo-c.png` plus a recommended one copied to `logo.png`
(keep round 1 as `logo-round1.png`). Original artwork only.

## Mini layout = PiP
Update `layouts/mini.toml` and DESIGN.md:
- Borderless window, rounded corners (radius_lg), always-on-top ON by default, aspect ratio locked to the video.
- No chrome at rest — pure video. On hover: soft scrim with center play/pause, ±10 s, a thin seek bar at the
  bottom edge, and top-right buttons: "back to full player", close, pin (always-on-top) toggle.
- Drag anywhere to move; resize from any corner; snaps to screen corners with margin; double-click returns to full.
- Default size 400x225, min 240x135. Remembers position/size.
Add any schema fields you need to the layout TOML (e.g. `[window] borderless`, `always_on_top`, `lock_aspect`,
`snap_to_corners`, `hover_controls`) and document each field in DESIGN.md under "Layout schema v2".
Also add `always_on_top = false` to cinema/classic `[window]`.

## New mockups (Midnight, original/abstract content only)
- `mockup-cinema-v2.png` (with fixes 1–3 and the pin toggle visible)
- `mockup-mini-pip.png` (PiP floating over a blurred generic desktop, hover state)
- `mockup-photo.png` (photo viewer: image fit to window, filmstrip at bottom, zoom %, EXIF info panel collapsed/expanded toggle, next/prev arrows)
- `mockup-settings.png` (settings: Appearance tab with theme cards + layout cards, plus Playback, Subtitles, Watch Together, Privacy sections in a left nav)

Write all files inside docs/design/. Update DESIGN.md accordingly. Print a summary at the end.
