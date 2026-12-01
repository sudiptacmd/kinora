# Art Direction Brief — Kinora

You are the **art director** for Kinora, an open-source, Rust-built, cross-platform media player
(see ../PRD.md and ../ARCHITECTURE.md). Pillars: secure, instant, light, beautiful by default, social (Watch Together).
Name origin: the Kinora, an 1890s flip-card motion-picture viewer. Brand can nod to that heritage while feeling 2026-modern.

## Constraints
- UI is built with **iced** (Rust, wgpu). Design must be achievable with: solid fills, rgba overlays, rounded rects,
  1px borders, simple shadows, one custom font family + icon set, opacity/position animations. No blur is guaranteed
  (treat backdrop blur as optional enhancement), no complex gradients beyond 2-stop linear.
- Video is the hero: chrome must disappear during playback (auto-hide), never compete with content.
- Must look great in a 480x270 mini window and on a 4K screen.
- Accessibility: text contrast >= 4.5:1 on its background; focus ring visible in every theme.

## Deliverables (write all files inside docs/design/)
1. `DESIGN.md` — brand concept, logo concept, typography (pick an OFL-licensed font, name it), icon set
   recommendation (OFL/MIT, e.g. Lucide/Phosphor), spacing scale, component specs (control bar, seek bar with
   buffered + chapters + thumbnail preview, volume, buttons, menus, toasts, Watch Together panel, empty/home screen,
   settings), motion guidelines, and how each layout behaves.
2. `themes/*.toml` — exactly **4 built-in themes** using the schema below. Suggested direction (you may refine):
   a refined dark default, a true-black OLED theme, a light theme, and one bold signature theme.
3. `layouts/*.toml` — exactly **3 layouts**: `cinema` (floating overlay controls, auto-hide, integrated title bar),
   `classic` (docked control bar + toggleable right playlist sidebar), `mini` (compact, always-on-top-friendly, minimal controls).
4. Images via your image generation tool, saved as PNG into `docs/design/assets/`:
   - `logo.png` (app icon, square, works at 16px and 512px), 
   - `mockup-cinema.png`, `mockup-classic.png`, `mockup-home.png` (empty/home screen), `mockup-together.png`.
   Mockups should use the default theme; content frames must be original/abstract (no real films, people or brands).

## Theme schema (must follow exactly; colors are "#RRGGBB" or "#RRGGBBAA")
```toml
[meta]
id = "midnight"          # kebab-case, unique
name = "Midnight"
mode = "dark"            # "dark" | "light"

[color]
background = "#..."      # window bg behind letterboxed video
surface = "#..."         # panels, menus
surface_alt = "#..."     # hovered rows, inputs
overlay = "#...AA"       # control bar scrim over video
text = "#..."
text_muted = "#..."
accent = "#..."
accent_text = "#..."     # text/icons on accent
border = "#..."
focus = "#..."
danger = "#..."
success = "#..."
seek_track = "#..."
seek_buffer = "#..."
seek_fill = "#..."

[shape]
radius_sm = 6
radius_md = 10
radius_lg = 16
control_height = 40
border_width = 1

[typography]
font_family = "Inter"
size_xs = 11
size_sm = 13
size_md = 15
size_lg = 20
size_xl = 28

[motion]
fast_ms = 120
normal_ms = 200
autohide_ms = 2500
```

## Layout schema
```toml
[meta]
id = "cinema"
name = "Cinema"

[window]
title_bar = "integrated"   # "integrated" | "system"
min_width = 480
min_height = 270

[controls]
placement = "overlay"      # "overlay" | "docked"
auto_hide = true
show_title = true
show_playlist_button = true
compact = false            # mini layout uses true

[sidebar]
enabled = false            # playlist sidebar available
position = "right"
width = 320
```

When finished, print a short summary of the creative direction and the list of files produced.
