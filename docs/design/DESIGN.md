# Kinora art direction

Kinora takes its name from the 1890s viewer that flipped still cards into moving pictures. The approved mark is the radial fan of four cards turning around a lower-left spindle. Use the original single-color geometry from the vector master for the app mark, Home lockup, and integrated title. Keep the gaps open at small sizes, use the theme accent for the mark, and set the wordmark “Kinora” in Manrope Bold. [Approved vector master](assets/logo.svg)

Cinema and Midnight are the default pairing. Use the direct transport of IINA, the quiet playback overlays of Netflix and YouTube, and the compact control hierarchy of mpv with uosc as polish benchmarks. Give the picture the largest available area. Use space, type weight, and the difference between primary and muted text to show hierarchy. Keep adjacent rows free of divider lines. Use concise actions such as **Open file**, **Copy invite**, and **Retry**, and name states in plain language.

## Theme and type

| Theme | Background / accent | Use |
| --- | --- | --- |
| [Midnight](themes/midnight.toml) | Charcoal `#101218` / amber `#F5BD69` | Default |
| [OLED](themes/oled.toml) | True black `#000000` / sea glass `#A1EDDF` | True-black letterboxing and slightly lifted panels |
| [Daylight](themes/daylight.toml) | Warm paper `#F4F1EB` / burnt ochre `#8E470C` | Light playback chrome with dark foregrounds |
| [Ember](themes/ember.toml) | Plum-black `#1D111A` / persimmon `#FF8061` | Warm playback cues and a cool focus ring |

Use **Manrope**, licensed under SIL OFL 1.1, at 400–500 for secondary copy, 600 for primary labels, and 700–750 for headings, elapsed time, and selected labels. Enable OpenType tabular figures on every time, rate, percentage, technical readout, and numeric column. Keep elapsed and duration widths stable as values change. The comps set `font-variant-numeric: tabular-nums` at the root and preserve it in controls. [Approved Manrope specimen](fonts-specimen/manrope.png) · [Manrope license](comps/fonts/OFL.txt)

| Token | Size / line height | Use |
| --- | --- | --- |
| `size_xs` | 11 / 16 | Compact metadata and preview timestamps |
| `size_sm` | 13 / 18 | Time, settings menu, shortcuts, and helper text |
| `size_md` | 14 / 20 | Controls, lists, chat, and body text |
| `size_lg` | 17 / 24 | Section headings |
| `size_xl` | 24 / 32 | Page and panel headings, Home wordmark |

### Kinora Line

Use the original Kinora Line set across player, window, room, file, photo, and Settings controls. Each source uses a 24 × 24 viewBox, a 1.75 px `currentColor` stroke, and round caps and joins. Render at 20 px in 36 px hit targets. Rounded corners on the captions, window, and picture-in-picture glyphs echo the card ends of the mark. Preserve the same outer footprint across play/pause, volume steps, and enter/exit pairs. The 51 SVGs are covered by the repository’s MPL 2.0 license. [Kinora Line preview](icons/SPRITE.html) · [Repository license](../../LICENSE)

Name icon-only actions for assistive technology and show matching tooltips. Use the transition pair `pin` / `pinned` with a pressed state for Always on top. Use position, weight, text, or a simple marker to distinguish selections. Reserve accent for progress, the playhead, active controls and selections, the brand mark, and Home’s primary action. Use the normal text color for the primary transport glyph.

### Spacing, surfaces, and focus

- Use an 8 px grid with 8 px inside a group, 16 px between groups, 24 px for regular panel and playback insets, and 32–64 px for major sections. Tune fine icon and seek details on a 4 px subdivision. Dimensions are logical pixels.
- Keep `radius_sm = 6`, `radius_md = 8`, `radius_lg = 10`, `control_height = 36`, and `border_width = 1`. Use 6 px for compact hover fills and small popovers, and 10 px for menus and the PiP window. Keep the 8 px token available to existing consumers. Panel boundaries come from `background` and `surface` fills. Title text, window buttons, list rows, and selected states sit directly on their surfaces.
- Draw a 2 px `focus` outline with a small `background` backing to carry it across artwork and filled controls. Keep focus visible over hover and active states. Status uses text alongside any color cue.

### Theme schema additions and scrim contrast

The [original theme schema](BRIEF.md#theme-schema-must-follow-exactly-colors-are-rrggbb-or-rrggbbaa) retains its fields. Each Round 3 TOML adds two optional `[color]` entries. Use `#RRGGBB` or `#RRGGBBAA`, with six digits meaning opaque.

| Field | Use and default |
| --- | --- |
| `color.overlay` | Existing field for menus, popovers, and the PiP hover scrim. |
| `color.scrim_top` | Strong end of the two-color title gradient. If omitted, derive it from the overlay RGB and use at least `E6` alpha. |
| `color.scrim_bottom` | Strong end of the two-color transport gradient. If omitted, derive it from the overlay RGB and use at least `EB` alpha. |

Hold the specified opacity behind text and glyphs. Fade into the picture past the occupied area. Cinema’s title uses a 60 px strong region fading by 168 px. Transport uses an 82 px strong region fading by 224 px. Use the PiP `overlay` at its specified opacity beneath the action glyphs and the seek rail, with a shorter fade into the picture. Scale the fade to the viewport and keep the occupied area backed at its specified opacity. When a custom palette fails the scrim test, raise opacity and verify it again, or use a backing color that passes.

Composite with source-over in encoded sRGB over tone-mapped video. The table gives ratios for `text / text_muted` against the rounded 8-bit composite. All entries meet 4.5:1. The lowest scrim results are 5.71:1 at the top edge and 5.98:1 at the bottom edge, both in Daylight over black. The lowest popover and PiP result is 5.15:1. [Contrast check](comps/contrast.py) · [WCAG contrast calculation](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html)

| Theme | Backing | Over black | Over white |
| --- | --- | ---: | ---: |
| Midnight | `scrim_top` | 17.44 / 8.90 | 13.34 / 6.81 |
| Midnight | `scrim_bottom` | 17.32 / 8.84 | 14.07 / 7.18 |
| Midnight | `overlay` | 17.55 / 8.96 | 11.55 / 5.89 |
| OLED | `scrim_top` | 19.29 / 9.36 | 16.15 / 7.83 |
| OLED | `scrim_bottom` | 19.29 / 9.36 | 16.92 / 8.21 |
| OLED | `overlay` | 19.29 / 9.36 | 14.26 / 6.92 |
| Daylight | `scrim_top` | 12.08 / 5.71 | 15.09 / 7.14 |
| Daylight | `scrim_bottom` | 12.65 / 5.98 | 15.09 / 7.14 |
| Daylight | `overlay` | 10.88 / 5.15 | 15.09 / 7.14 |
| Ember | `scrim_top` | 17.06 / 10.34 | 12.90 / 7.82 |
| Ember | `scrim_bottom` | 16.92 / 10.26 | 13.61 / 8.25 |
| Ember | `overlay` | 17.11 / 10.37 | 11.07 / 6.71 |

## Playback components

| Component | Specification |
| --- | --- |
| Transport | Put the seek rail above a 36 px action row. Group previous, play/pause, next, volume, and elapsed / duration on the left. Group subtitles, playlist, Watch Together, playback settings, PiP, and fullscreen on the right as space allows. Suppress previous and next when the queue has no applicable item. Keep play/pause stationary as it changes state. On narrow screens retain play/pause, volume, time, settings, and fullscreen, and move the remaining actions into menus. |
| Seek rail | Draw 3 px of track at rest and 5 px on hover inside a stable interaction band. Split track, buffer, and played ranges at chapter boundaries with 4 px gaps at desktop width. Shrink the gaps when chapters are short. Draw the 12 px playhead knob only while the pointer is over the rail. Give the slider keyboard focus feedback and an accessible time value. Show **Live** or omit the rail for unseekable items. |
| Seek preview | On pointer hover or keyboard focus, show the corresponding 160 × 90 still with a solid time and chapter footer, 8 px above the rail. Clamp to the video viewport. Use a compact still or a time label when space is tight or the still is unavailable. Commit pointer seeking on release. |
| Volume | Toggle mute from the speaker and restore the previous volume when unmuted. Provide a nearby slider on wide layouts or an anchored popover in tight spaces. Pair it with a numeric readout. |
| Buttons | Use bare transport and window buttons with a quiet hover fill. Use 8–12 px side padding for labeled actions. Use `accent_text` on the accent-filled Home action. Use a danger label for destructive actions. |
| Menus | Put a borderless `overlay` surface above the trigger with 10 px corners and 8 px inset. Align leading icons, labels, right-aligned values, and submenu chevrons. Give rows hover or focus fills. Indicate a current option with a label or its weight. Clamp to the viewport. Arrow keys navigate, Enter activates, and Escape closes and returns focus. |
| Toasts | Show up to two status messages with 16 px inset, up to 320 px wide, on an anchored popover or solid surface. Use 6 px corners and a dismiss control. Auto-dismiss confirmations after four seconds and pause that while hovered or focused. Keep messages that require action until resolved or dismissed. Announce updates without taking focus. |

Space toggles playback, Left/Right seek, Up/Down adjust volume, F toggles fullscreen, and M toggles mute. Leave text inputs and open menus in control of their own keystrokes. Raise flexible captions above visible bottom chrome and preserve authored caption positions. The pin is available in each layout and via **Ctrl+T** on Windows and Linux or **Cmd+T** on macOS. Briefly reveal it when that shortcut changes the state.

## Screens and layouts

**Home.** Center the mark, wordmark, drop instruction, and **Open file** action. Put **Open URL** and **Join a room** together below. Once media exists, add a short recent list with thumbnails, filenames, and resume times where available. Keep Home vertically scrollable at short heights. During a file drag, show a visible drop perimeter and put errors beside their action.

**Cinema.** Let media fill the viewport while respecting its display aspect ratio. The title gradient carries the mark, media title, optional chapter name, pin, and window actions. The bottom gradient carries the transport, with no card around either group. Use a transient playlist and dock Watch Together when the media viewport can stay at least 480 px wide. Always on top starts off.

**Classic.** Place persistent transport below the video and use the system title bar. If the platform cannot accommodate the pin there, expose it in adjacent chrome. The 320 px playlist docks beside the image and gives each item a thumbnail, title, duration, and clear current state. The same surface becomes transient when docked space is insufficient. Fullscreen uses the Cinema reveal behavior. Always on top starts off.

**Mini / PiP.** Default to 400 × 225 px and enforce a 240 × 135 px minimum for 16:9. Keep the display aspect ratio when resizing, clip to the 10 px radius, and start with Always on top enabled. At rest the window shows only video. On hover or keyboard focus, reveal the central −10 s, play/pause, and +10 s buttons, a top-right group for Back to full player, pin, and Close, plus a bottom-edge seek rail. Drag from the picture and resize from any corner. Snap within a 24 px capture zone to the configured work-area margin. Double-click the picture to restore the previous full layout and playback state. Remember geometry and clamp it to the current work area on restore. The comp shows a resized 560 × 315 window.

**Watch Together.** Use a 320 px solid panel with a persistent header and connection state, a compact member list, and independently scrolling chat beside the video. Label host and guest roles, separate closing the panel from ending the session, and keep invite, message, and reaction controls reachable. Show actionable join, reconnecting, and shared-file states where they occur. Confirm ending the room for everyone. Use a dismissible sheet at narrow widths and restore focus to the opener.

**Photo.** Center the entire image in Fit and report the actual scale. Allow pan when zoomed in. Keep previous and next at the viewport edges and dock a scrollable filmstrip with the active thumbnail underlined. EXIF toggles a plain side panel of present metadata, or a dismissible sheet on narrow screens. Refit the photo when the panel changes width.

**Appearance.** Put Appearance, Playback, Subtitles, Watch Together, and Privacy in a compact left navigation. Use flat palette samples and layout diagrams with titles below. Show the chosen theme and layout by name and selection text. Apply appearance changes immediately. Keep reduced motion accessible in the same view and follow the system by default.

### Layout schema v2

The [base layout fields](BRIEF.md#layout-schema) define title bar, minimum dimensions, controls, and sidebar. The built-in presets are [Cinema](layouts/cinema.toml), [Classic](layouts/classic.toml), and [Mini](layouts/mini.toml).

| Optional field | Type and default | Behavior |
| --- | --- | --- |
| `window.default_width`, `window.default_height` | Positive integer pair. Use normal app sizing when omitted. | Initial target size. Saved geometry takes precedence. |
| `window.borderless` | Boolean, `false` | Suppress native chrome and use the client drag surface. |
| `window.always_on_top` | Boolean, `false` | Initial stacking preference. The shared pin toggles it at runtime. |
| `window.lock_aspect` | Boolean, `false` | Constrain the window to the display aspect ratio. Use the preset ratio until metadata is available. |
| `window.snap_to_corners` | Boolean, `false` | Snap to the work-area corner when the drag ends inside its capture zone. |
| `window.snap_margin` | Nonnegative integer, `16` | Logical-pixel inset after snapping. |
| `window.remember_geometry` | Boolean, `false` | Restore the last size and position against the current work area. |
| `controls.hover_controls` | Boolean, `false` | Use the PiP pointer and keyboard focus reveal behavior when auto-hide is enabled. |

### Motion

Use 120 ms for hover and reveal, 200 ms for exit and panel movement, and at most 8 px of travel. Cinema shows and fades its title, gradients, and transport as one chrome group. During playback, hide 2,500 ms after the last pointer activity. Hold the reveal while paused, scrubbing, focused inside chrome, or when a playback menu is open. Start a full idle delay when the last hold ends. Hidden chrome leaves hit testing and focus order. PiP fades after pointer exit once focus and interaction holds clear. Reduced motion makes the transitions immediate and retains the idle delay.

## HTML comps

The comps use the theme TOMLs, the original logo and icon SVGs inline, and two original geometric stills. *Afterimage* pairs a copper-colored ribbon with a blue-green coast. *Basalt Study* uses a dark ridge and layered dunes. Manrope loads through Google Fonts with a bundled Latin WOFF2 for local captures.

| Screen | HTML | State |
| --- | --- | --- |
| Home | [home.html](comps/home.html) | Open actions and recent media |
| Cinema | [cinema.html](comps/cinema.html) | Midnight, playback settings open |
| Classic | [classic.html](comps/classic.html) | Docked transport and playlist |
| Mini PiP | [mini-pip.html](comps/mini-pip.html) | Hover controls on a plain desktop |
| Watch Together | [together.html](comps/together.html) | Docked room and chat |
| Photo | [photo.html](comps/photo.html) | Fit, filmstrip, and expanded EXIF |
| Settings | [settings.html](comps/settings.html) | Appearance |
| Cinema Daylight | [cinema-daylight.html](comps/cinema-daylight.html) | Same picture and controls in Daylight |
| Cinema OLED | [cinema-oled.html](comps/cinema-oled.html) | Same picture and controls in OLED |

From the repository root, `python docs/design/comps/build.py --render` regenerates the HTML and theme CSS and captures the nine 1440 × 900 PNGs beside the HTML in headless Edge. The script uses a fresh local profile per screen and validates the PNG headers.

## Changelog

- Round 3 switched to Manrope, gradient chrome, Kinora Line, and HTML comps, and adopted the approved radial card fan.
- Round 2 established Midnight and Cinema as the default pairing, added always-on-top and Mini PiP, and explored the radial mark.
- Round 1 introduced the four themes and three layouts.
