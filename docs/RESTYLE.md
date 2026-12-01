# Brief — implement the round 3 design in the app

Owner-approved design: `docs/design/ROUND3.md`, `docs/design/DESIGN.md`, comps `docs/design/comps/*.html` + `*.png`
(Midnight default; also Daylight/OLED cinema comps), tokens in `docs/design/themes/*.toml` & `layouts/*.toml`,
icons `docs/design/icons/*.svg`, logo `docs/design/assets/logo.svg`, Manrope font files (OFL) in `docs/design/comps/fonts/`.
Read `CLAUDE.md` and `docs/HANDOFF.md` first.

## Do
1. **Tokens:** copy round-3 theme + layout TOMLs into `crates/kinora-theme/builtin/`; extend the Theme/Layout types for any
   new fields (serde defaults so older files parse). Keep the WCAG test passing (add scrim-over-white/black checks if fields exist).
2. **Font:** bundle Manrope (only the weights used, ideally a variable font or 400/500/600) in `apps/kinora/assets/fonts/`
   with OFL.txt; load via `iced::font::load` / `Settings::fonts` at startup without blocking first paint; set as default font.
   Tabular numerals for times/rates (if iced can't select `tnum`, use fixed-width layout for digits).
3. **Icons:** replace Phosphor icons with Kinora Line SVGs (copy into `apps/kinora/assets/icons/`, remove Phosphor files
   and its license if no longer used). Icons tinted via theme color (svg style). 20 px default.
4. **Logo:** use `logo.svg` for home and title area; also set the window icon (rasterize at build time or embed a PNG
   rendered from the SVG with `resvg` in build.rs — keep runtime deps minimal).
5. **Screens — match the comps pixel-closely** (spacing, sizes, opacity, radii, hierarchy):
   - Home (`home.png`), Cinema (`cinema.png`: top/bottom gradient scrims, no boxed card, 3px→5px seek bar split at chapters,
     knob on hover, borderless settings menu), Classic (`classic.png`), Mini PiP (`mini-pip.png`), Watch Together panel
     (`together.png`, UI only — wiring is a separate task), Photo (`photo.png`: filmstrip, info panel, zoom controls),
     Settings (`settings.png`).
   - Remove leftover boxes/borders/dividers/badges that the comps don't have.
   - Gradients: iced supports linear gradients on container backgrounds — use them for scrims.
6. Keep performance rules: no redraw when idle, no per-frame allocation, fade animations only while visible.

## Verify
- `cargo build --release -p kinora`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`.
- Run the app briefly on a generated test clip and a photo (see `target/testmedia/`) to confirm no panics.
- Add a debug-only flag/env `KINORA_SCREENSHOT=<path>` that saves a window screenshot after first frame
  (iced `window::screenshot`) so the PM can compare against comps; produce screenshots for home, cinema (controls shown),
  photo and settings into `target/screens/` if feasible.

## Rules
Don't touch `docs/design/` (read-only). No git write commands. No AI attribution anywhere.
Report: what changed, any deviations from comps and why, test results, screenshot paths.
