# Art Direction — Round 3 (product owner feedback)

Feedback on rounds 1–2: "looks vibe-coded, not professional", "don't like the font".
Specifically: **too many boxes and borders**, **icons feel generic**.
Polish benchmarks chosen: **IINA**, **Netflix / YouTube player**, **mpv + uosc**.
Logo: **A (radial flip-card fan)** approved — vector master at `assets/logo.svg`; use it, don't redraw.
Font: **Manrope** (OFL) chosen — see `fonts-specimen/manrope.png` for the approved feel.
The direction rendered in `fonts-specimen/*.html` (gradient scrim, thin chapter-split seek bar, borderless menu,
tabular numerals) was well received — use it as the starting point.

## Principles
1. Containers are the exception. Hierarchy from spacing, type weight/size and opacity — not borders/cards.
   No divider lines between list rows; no pill around title or window buttons; no checkmark badges.
2. Cinema controls: bottom gradient scrim (no boxed card), thin 3 px seek bar that grows to 5 px on hover,
   split at chapters, knob only on hover. Top gradient for title. Everything fades together.
3. Restraint in size: 20 px icons, 13–15 px UI text, 8 px spacing grid, radii 6/10 only (menus, PiP window).
4. Numbers: tabular figures everywhere time/rates appear.
5. Accent used sparingly: seek fill, knob, active state. Not on large buttons; primary CTA on Home may use it.
6. **Custom icon set** ("Kinora Line"): design our own ~40 icons on a 24 px grid, 1.75 px stroke, round caps/joins,
   consistent optical sizes. Must include: play, pause, prev, next, skip-back-10, skip-fwd-10, volume 0/1/2, mute,
   subtitles, audio-track, settings, speed, pip, exit-pip, fullscreen, exit-fullscreen, pin, pinned, playlist,
   chapters, together (people), link, copy, chat, emoji, send, close, minimize, maximize, restore, folder-open,
   url, zoom-in, zoom-out, fit, rotate, info, prev-photo, next-photo, slideshow, search, check, chevron-down/right.
   Deliver as individual SVGs in `docs/design/icons/` (stroke="currentColor") plus `icons/SPRITE.html` preview.
   Icons should have a subtle Kinora character (e.g. slightly rounded geometry echoing the logo's card ends) but stay crisp at 20 px.

## Update tokens
- All 4 themes: `font_family = "Manrope"`. Re-tune type scale (size_xs 11, sm 13, md 14, lg 17, xl 24 suggested).
- `overlay` is now used for menus/popovers/PiP hover scrim only; add optional `scrim_top`/`scrim_bottom` colors if useful
  (document schema additions in DESIGN.md; keep old fields).
- Reduce radius_lg to 10, keep radius_sm 6, radius_md 8. control_height 36.
- Re-verify contrast (text over scrim composited on white AND black frames >= 4.5:1).

## Mockups — build as precise HTML comps, NOT image generation
Write each screen as a static HTML file in `docs/design/comps/` using the real tokens (Manrope via Google Fonts link,
icons inlined from your SVGs, the logo SVG). Use abstract CSS backgrounds or simple SVG shapes as "video/photo" content —
no AI imagery, no real films/people/brands. Then render each to PNG at 1440x900 with headless Edge:
`"C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe" --headless=new --disable-gpu --hide-scrollbars --window-size=1440,900 --virtual-time-budget=6000 --user-data-dir=<a temp dir> --screenshot=<abs png path> file:///<abs html path>`
Screens: `home`, `cinema` (controls visible + settings menu open), `classic` (with playlist), `mini-pip` (hover state, over a plain desktop-ish backdrop), `together` (panel open), `photo` (filmstrip + info panel), `settings` (Appearance).
Also render `cinema-daylight` and `cinema-oled` to prove themes.

Update DESIGN.md to reflect all of the above (replace outdated round-1/2 guidance; keep history short in a changelog section).
Write only inside docs/design/. Print a concise summary at the end.
