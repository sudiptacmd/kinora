# UX audit (2026-12-03)

Method: debug build driven with `KINORA_SCREENSHOT` plus scripted states (`KINORA_DEBUG_ACTIONS`), in Midnight and
Daylight, at 1280x800 and 720x450, with a generated 1080p clip (stereo audio, embedded SRT, chapters), JPEGs and a
corrupt file. Checked against the impeccable and ui-ux-pro-max checklists (hierarchy, spacing, alignment, states,
copy, accessibility). Screenshots are not committed; they live in `target/ux/before` and `target/ux/after`.

New debug-only actions (debug builds only): `hold` (keep controls visible), `menu=chapters|volume`, `ab`,
`toast=<text>`, `sidebar`, `together`, `url`, and `settings_tab=together|privacy`. Home-screen runs now execute
scripted actions too, so settings tabs can be captured without opening media.

| # | Screen | Finding | Severity | Fixed | Before / after (`target/ux/...`) |
|---|---|---|---|---|---|
| 1 | Settings > Appearance | Theme preview matching the page background (Midnight on Midnight) had no outline and vanished. Now every preview has a hairline, and the selected theme/layout gets a 2px accent ring (always laid out, so selecting never shifts content). | High | Yes | `before/settings-midnight.png` / `after/settings-appearance.png`, `after/set-appearance-daylight.png` |
| 2 | Settings nav | Shortcuts editor showed while "Playback" was highlighted. Shortcuts now has its own nav entry with a new Kinora Line keyboard icon (`apps/kinora/assets/icons/keyboard.svg`, also in `docs/design/icons/`). Nav always matches the visible section. | High | Yes | `after/set-shortcuts.png`, `after/set-kb-conflict.png` |
| 3 | Cinema, top-left | "Dark rectangle with garbled glyphs" at the top-left is not Kinora UI. It is the burned-in clock box of ffmpeg `testsrc2` test clips (it showed up at the top-left of the first capture, a `testsrc2` clip, with no Kinora chrome drawn there), and the title scrim dims it into a faint chip. Real cause of a related oddity fixed: letterbox bars used the theme background, so the scrim edge showed as a band; the video bed is now black in every layout. No chip is drawn by the title bar. | Medium | Yes (bed) / not a bug (OSD) | `before/player-midnight.png` / `after/cinema-hold.png` |
| 4 | Alignment | Buttons with a fixed height and non-centred content rendered text at the top: settings nav rows, reduced-motion button, font choices, subtitle search button, Home recent rows, playlist rows. All now centre vertically. Time label vs icons checked in Cinema, Classic and Mini: baselines match. | High | Yes | `before/settings-midnight.png` (Manrope chip sits high) / `after/settings-appearance.png` |
| 5 | Home recent media | Long titles ran under the duration and the chevron. Titles now clip inside their own cell and show the full text in a tooltip. (Clip, not "...": iced text has no ellipsis support.) | High | Yes | `after/home-recent.png` |
| 6 | Menus (Quick, Subtitles, Audio) | Popover was translucent, so subtitle text and video detail showed through it. Now opaque. | High | Yes | `after/menu-quick.png` / `after/cinema-daylight.png` |
| 7 | Subtitle/audio menus | Choices without icons did not line up with icon rows, and the check sat at the far right. Now a left check slot aligns every label; Delay row padding matches. | Medium | Yes | `after/menu-subs.png` |
| 8 | Track labels | Raw codec names (`MOV_TEXT`) and language `und` shown in the menu. Codecs get friendly names (Text, SRT, ASS, PGS...), the quick menu uses the same track label as the track list. | Medium | Yes | `after/menu-subs.png`, `after/cinema-daylight.png` |
| 9 | Error state | Opening a corrupt file toasted `cannot open media: /full/path: Invalid data found when processing input`. Now "Can't play broken.mp4. The file may be damaged or in a format Kinora doesn't support." (raw text still logged). | High | Yes | `after/error-broken.png` |
| 10 | Settings > Watch Together / Privacy | Placeholder copy ("will be available with Watch Together") was stale, and Privacy named a Clear history action that was not there. Both now describe the real behaviour; Privacy has a working Clear history button (disabled when empty). | Medium | Yes | `after/set-together.png`, `after/set-privacy.png` |
| 11 | Settings > Playback, Subtitles, Appearance font | Choices were bare text with no affordance. Now a shared chip style (hairline, accent ring when selected, 36px height). | Medium | Yes | `after/set-playback.png`, `after/set-subtitles-small.png` |
| 12 | Settings > Subtitles | Empty inputs had no placeholder. Added `en, es`, `en, ja`, `Paste your key`. | Low | Yes | `after/set-subtitles-small.png` |
| 13 | Watch Together panel | "Start a room" / "Copy invite" were ghost buttons inset 12px from the heading above. Now filled so the left edge lines up. | Low | Yes | `after/together-panel.png` |
| 14 | Settings > Playback | Shortcuts link was a chevron row; now a keyboard-icon button matching the nav. | Low | Yes | `after/set-playback.png` |
| 15 | Focus rings | iced buttons do not expose keyboard focus; only text inputs show the focus colour. Needs a custom focusable wrapper. | Medium | No | n/a |
| 16 | Text truncation | No ellipsis (iced limitation); titles clip. A measured "..." would need font metrics. | Low | No | n/a |
| 17 | Photo viewer | Capture shows an empty canvas for the main photo in the headless screenshot (thumbnails and chrome are fine); could be capture timing, not verified in a live window. Filmstrip shows placeholder icons for not-yet-decoded thumbnails. | Medium | No | `after/photo-midnight.png` |
| 18 | Home | Empty state is top-weighted at 800px height. Left as is to keep the approved comp. | Low | No | `before/home-midnight.png` |
| 19 | Mini layout | Looks identical to Cinema in a 720x450 capture because the window is frameless in the real app only; resize grips and window buttons were not exercised here. | Low | Not verified | `after/mini-midnight.png` |

Screens captured without a before image (no UI change expected, audited as is): classic, Together panel, URL
dialog, subtitle search, 720x450 Cinema.

Performance: no per-frame work was added. The black video bed is a static container; chrome fade, auto-hide and the
0% paused CPU path are untouched.

## Round 2 (2026-12-07): contrast and text size
Checked all four themes numerically (text, muted, accent, danger, success, focus, seek track all pass WCAG AA).
- **Fixed:** input and unselected-chip outlines were 1.6-2.2:1 against their surroundings (WCAG 1.4.11 asks 3:1).
  New derived `Tokens::edge` (faintest text-colour mix that reads 3:1 on background, surface and surface_alt) is used by
  text inputs, settings chips and Watch Together chips; unit-tested for every built-in theme.
- **Fixed:** smallest text size 11 -> 12 px in all themes (captions, hints, the new Connection lines).
- **Added earlier today:** Watch Together Connection block (upload, download, ping, loss).
- **Still open, cannot be fixed in iced 0.14:** buttons take no keyboard focus (#15) and there is no screen-reader
  tree (iced has no AccessKit support), so assistive-tech names and focus rings need a toolkit change or a custom
  focus layer. Not attempted. The skill's `impeccable context` launcher was not run (it downloads a binary).
- **Volume with the mouse:** a slider is now always visible next to the speaker (wide layouts), and the mouse wheel
  over the video or the speaker changes volume in 5 % steps with a toast. It used to live behind an unhinted right
  click on the speaker.
- **Click targets:** shortcut-editor Replace/Cancel, per-person gain reset (28 -> 32 px) and reaction picks enlarged.
- Round-2 method note: done by reading code and screenshots (Midnight and Daylight, Cinema and Classic captured in
  `target/ux/pol`), without the impeccable skill, which was removed at the owner's request. Daylight and Classic
  shots were captured but not reviewed in detail.
