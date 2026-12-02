//! Kinora theme and layout tokens.
//!
//! Themes and layouts are plain TOML (schema in `docs/design/BRIEF.md`). Built-ins are embedded
//! in the binary; user files are loaded from a config directory (`themes/*.toml`, `layouts/*.toml`).
#![forbid(unsafe_code)]

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

/// Errors produced while parsing or loading themes/layouts.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid color {0:?}: expected #RRGGBB or #RRGGBBAA")]
    Color(String),
    #[error("toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid theme: {0}")]
    Invalid(String),
}

/// 8-bit RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Straight-alpha floats in 0..=1.
    pub fn to_f32(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        ]
    }

    /// Same color with alpha scaled by `k` (0..=1).
    pub fn scale_alpha(self, k: f32) -> Self {
        Self {
            a: (self.a as f32 * k.clamp(0.0, 1.0)).round() as u8,
            ..self
        }
    }

    /// WCAG relative luminance (alpha ignored).
    pub fn luminance(self) -> f64 {
        fn ch(c: u8) -> f64 {
            let c = c as f64 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * ch(self.r) + 0.7152 * ch(self.g) + 0.0722 * ch(self.b)
    }

    /// Composite `self` over an opaque `bg`; result is opaque.
    pub fn over(self, bg: Rgba) -> Rgba {
        let a = self.a as f32 / 255.0;
        let mix = |f: u8, b: u8| (f as f32 * a + b as f32 * (1.0 - a)).round() as u8;
        Rgba {
            r: mix(self.r, bg.r),
            g: mix(self.g, bg.g),
            b: mix(self.b, bg.b),
            a: 255,
        }
    }
}

impl FromStr for Rgba {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        let bad = || Error::Color(s.to_owned());
        let hex = s.strip_prefix('#').ok_or_else(bad)?;
        if !hex.is_ascii() || (hex.len() != 6 && hex.len() != 8) {
            return Err(bad());
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad());
        Ok(Rgba {
            r: byte(0)?,
            g: byte(2)?,
            b: byte(4)?,
            a: if hex.len() == 8 { byte(6)? } else { 255 },
        })
    }
}

impl fmt::Display for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.a == 255 {
            write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            write!(
                f,
                "#{:02X}{:02X}{:02X}{:02X}",
                self.r, self.g, self.b, self.a
            )
        }
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(de::Error::custom)
    }
}

impl Serialize for Rgba {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// WCAG 2.x contrast ratio between two colors (alpha ignored; composite first if needed).
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Colors {
    pub background: Rgba,
    pub surface: Rgba,
    pub surface_alt: Rgba,
    pub overlay: Rgba,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrim_top: Option<Rgba>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrim_bottom: Option<Rgba>,
    pub text: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub accent_text: Rgba,
    pub border: Rgba,
    pub focus: Rgba,
    pub danger: Rgba,
    pub success: Rgba,
    pub seek_track: Rgba,
    pub seek_buffer: Rgba,
    pub seek_fill: Rgba,
}

impl Colors {
    pub fn title_scrim(&self) -> Rgba {
        self.scrim_top.unwrap_or(Rgba {
            a: self.overlay.a.max(0xe6),
            ..self.overlay
        })
    }

    pub fn transport_scrim(&self) -> Rgba {
        self.scrim_bottom.unwrap_or(Rgba {
            a: self.overlay.a.max(0xeb),
            ..self.overlay
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub control_height: f32,
    pub border_width: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Typography {
    pub font_family: String,
    pub size_xs: f32,
    pub size_sm: f32,
    pub size_md: f32,
    pub size_lg: f32,
    pub size_xl: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Motion {
    pub fast_ms: u32,
    pub normal_ms: u32,
    pub autohide_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub meta: ThemeMeta,
    pub color: Colors,
    pub shape: Shape,
    pub typography: Typography,
    pub motion: Motion,
}

impl Theme {
    pub fn parse(src: &str) -> Result<Self, Error> {
        let t: Theme = toml::from_str(src)?;
        t.validate()?;
        Ok(t)
    }

    fn validate(&self) -> Result<(), Error> {
        if !is_kebab(&self.meta.id) {
            return Err(Error::Invalid(format!(
                "id {:?} is not kebab-case",
                self.meta.id
            )));
        }
        Ok(())
    }

    /// Text-on-background contrast pairs that must meet WCAG AA (4.5:1).
    /// Returns `(label, ratio)` for each pair.
    pub fn contrast_report(&self) -> Vec<(&'static str, f64)> {
        let c = &self.color;
        let mut report = vec![
            ("text on background", contrast_ratio(c.text, c.background)),
            ("text on surface", contrast_ratio(c.text, c.surface)),
            ("text on surface_alt", contrast_ratio(c.text, c.surface_alt)),
            (
                "text_muted on background",
                contrast_ratio(c.text_muted, c.background),
            ),
            (
                "text_muted on surface",
                contrast_ratio(c.text_muted, c.surface),
            ),
            (
                "accent_text on accent",
                contrast_ratio(c.accent_text, c.accent),
            ),
        ];
        let white = Rgba::new(255, 255, 255, 255);
        let black = Rgba::new(0, 0, 0, 255);
        for (backing, labels) in [
            (
                c.overlay,
                [
                    "text on overlay over white",
                    "text on overlay over black",
                    "text_muted on overlay over white",
                    "text_muted on overlay over black",
                ],
            ),
            (
                c.title_scrim(),
                [
                    "text on top scrim over white",
                    "text on top scrim over black",
                    "text_muted on top scrim over white",
                    "text_muted on top scrim over black",
                ],
            ),
            (
                c.transport_scrim(),
                [
                    "text on bottom scrim over white",
                    "text on bottom scrim over black",
                    "text_muted on bottom scrim over white",
                    "text_muted on bottom scrim over black",
                ],
            ),
        ] {
            for (label, (foreground, frame)) in labels.into_iter().zip([
                (c.text, white),
                (c.text, black),
                (c.text_muted, white),
                (c.text_muted, black),
            ]) {
                let background = backing.over(frame);
                report.push((
                    label,
                    contrast_ratio(foreground.over(background), background),
                ));
            }
        }
        report
    }

    /// Smallest ratio from [`Theme::contrast_report`].
    pub fn min_contrast(&self) -> f64 {
        self.contrast_report()
            .into_iter()
            .map(|(_, r)| r)
            .fold(f64::INFINITY, f64::min)
    }
}

fn is_kebab(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleBar {
    #[default]
    Integrated,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    #[default]
    Overlay,
    Docked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    #[default]
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutMeta {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSpec {
    pub title_bar: TitleBar,
    pub min_width: u32,
    pub min_height: u32,
    /// Default window size for layouts that remember one (e.g. mini/PiP).
    #[serde(default)]
    pub default_width: Option<u32>,
    #[serde(default)]
    pub default_height: Option<u32>,
    /// No OS decorations at all (PiP-style window).
    #[serde(default)]
    pub borderless: bool,
    #[serde(default)]
    pub always_on_top: bool,
    /// Keep the window aspect ratio equal to the video's.
    #[serde(default)]
    pub lock_aspect: bool,
    /// Snap to screen corners (with margin) after a drag.
    #[serde(default)]
    pub snap_to_corners: bool,
    #[serde(default = "default_snap_margin")]
    pub snap_margin: u32,
    #[serde(default)]
    pub remember_geometry: bool,
    /// Legacy spelling of the controls option.
    #[serde(default)]
    pub hover_controls: bool,
}

fn default_snap_margin() -> u32 {
    16
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlsSpec {
    pub placement: Placement,
    pub auto_hide: bool,
    pub show_title: bool,
    pub show_playlist_button: bool,
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub hover_controls: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarSpec {
    pub enabled: bool,
    #[serde(default)]
    pub position: Side,
    pub width: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub meta: LayoutMeta,
    pub window: WindowSpec,
    pub controls: ControlsSpec,
    pub sidebar: SidebarSpec,
}

impl Layout {
    pub fn parse(src: &str) -> Result<Self, Error> {
        let l: Layout = toml::from_str(src)?;
        if !is_kebab(&l.meta.id) {
            return Err(Error::Invalid(format!(
                "id {:?} is not kebab-case",
                l.meta.id
            )));
        }
        Ok(l)
    }
}

const BUILTIN_THEMES: &[&str] = &[
    include_str!("../builtin/themes/midnight.toml"),
    include_str!("../builtin/themes/oled.toml"),
    include_str!("../builtin/themes/daylight.toml"),
    include_str!("../builtin/themes/ember.toml"),
];

const BUILTIN_LAYOUTS: &[&str] = &[
    include_str!("../builtin/layouts/cinema.toml"),
    include_str!("../builtin/layouts/classic.toml"),
    include_str!("../builtin/layouts/mini.toml"),
];

/// Id of the default theme.
pub const DEFAULT_THEME: &str = "midnight";
/// Id of the default layout.
pub const DEFAULT_LAYOUT: &str = "cinema";

/// Built-in themes (parsed on call; cheap, ~4 tiny TOML files).
pub fn builtin_themes() -> Vec<Theme> {
    BUILTIN_THEMES
        .iter()
        .map(|s| Theme::parse(s).expect("built-in theme is valid"))
        .collect()
}

/// Built-in layouts.
pub fn builtin_layouts() -> Vec<Layout> {
    BUILTIN_LAYOUTS
        .iter()
        .map(|s| Layout::parse(s).expect("built-in layout is valid"))
        .collect()
}

/// All themes and layouts available to the user.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub themes: Vec<Theme>,
    pub layouts: Vec<Layout>,
}

impl Catalog {
    pub fn builtin() -> Self {
        Self {
            themes: builtin_themes(),
            layouts: builtin_layouts(),
        }
    }

    /// Built-ins plus user files from `<dir>/themes/*.toml` and `<dir>/layouts/*.toml`.
    /// A user file with the same id replaces the built-in. Invalid files are skipped and
    /// returned as warnings.
    pub fn with_user_dir(dir: &Path) -> (Self, Vec<String>) {
        let mut cat = Self::builtin();
        let mut warnings = Vec::new();
        for t in load_dir(&dir.join("themes"), Theme::parse, &mut warnings) {
            match cat.themes.iter_mut().find(|x| x.meta.id == t.meta.id) {
                Some(slot) => *slot = t,
                None => cat.themes.push(t),
            }
        }
        for l in load_dir(&dir.join("layouts"), Layout::parse, &mut warnings) {
            match cat.layouts.iter_mut().find(|x| x.meta.id == l.meta.id) {
                Some(slot) => *slot = l,
                None => cat.layouts.push(l),
            }
        }
        (cat, warnings)
    }

    pub fn theme(&self, id: &str) -> Option<&Theme> {
        self.themes.iter().find(|t| t.meta.id == id)
    }

    pub fn layout(&self, id: &str) -> Option<&Layout> {
        self.layouts.iter().find(|l| l.meta.id == id)
    }

    /// Index of the theme with this id, falling back to the default (then 0).
    pub fn theme_index(&self, id: &str) -> usize {
        self.themes
            .iter()
            .position(|t| t.meta.id == id)
            .or_else(|| self.themes.iter().position(|t| t.meta.id == DEFAULT_THEME))
            .unwrap_or(0)
    }

    pub fn layout_index(&self, id: &str) -> usize {
        self.layouts
            .iter()
            .position(|l| l.meta.id == id)
            .or_else(|| {
                self.layouts
                    .iter()
                    .position(|l| l.meta.id == DEFAULT_LAYOUT)
            })
            .unwrap_or(0)
    }
}

fn load_dir<T>(
    dir: &Path,
    parse: fn(&str) -> Result<T, Error>,
    warnings: &mut Vec<String>,
) -> Vec<T> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        match std::fs::read_to_string(&path)
            .map_err(Error::from)
            .and_then(|s| parse(&s))
        {
            Ok(v) => out.push(v),
            Err(e) => warnings.push(format!("{}: {e}", path.display())),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors() {
        assert_eq!(
            "#FF8000".parse::<Rgba>().unwrap(),
            Rgba::new(255, 128, 0, 255)
        );
        assert_eq!("#ff800080".parse::<Rgba>().unwrap().a, 0x80);
        for bad in ["FF8000", "#FFF", "#GG0000", "#12345", "", "#1234567é"] {
            assert!(bad.parse::<Rgba>().is_err(), "{bad}");
        }
    }

    #[test]
    fn color_roundtrip() {
        let c: Rgba = "#12AB34CD".parse().unwrap();
        assert_eq!(c.to_string().parse::<Rgba>().unwrap(), c);
    }

    #[test]
    fn contrast_known_values() {
        let black = Rgba::new(0, 0, 0, 255);
        let white = Rgba::new(255, 255, 255, 255);
        assert!((contrast_ratio(black, white) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn builtins_load_and_are_unique() {
        let cat = Catalog::builtin();
        assert!(cat.themes.len() >= 4);
        assert!(cat.layouts.len() >= 3);
        assert!(cat.theme(DEFAULT_THEME).is_some());
        assert!(cat.layout(DEFAULT_LAYOUT).is_some());
        let mut ids: Vec<_> = cat.themes.iter().map(|t| &t.meta.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), cat.themes.len());
    }

    #[test]
    fn builtin_themes_meet_wcag_aa() {
        for t in builtin_themes() {
            for (label, ratio) in t.contrast_report() {
                assert!(ratio >= 4.5, "{}: {label} = {ratio:.2}", t.meta.id);
            }
        }
    }

    #[test]
    fn older_tokens_get_scrim_and_layout_defaults() {
        let src = BUILTIN_THEMES[0]
            .lines()
            .filter(|line| !line.starts_with("scrim_"))
            .collect::<Vec<_>>()
            .join("\n");
        let c = Theme::parse(&src).unwrap().color;
        assert_eq!(
            c.title_scrim(),
            Rgba {
                a: 0xe6,
                ..c.overlay
            }
        );
        assert_eq!(
            c.transport_scrim(),
            Rgba {
                a: 0xeb,
                ..c.overlay
            }
        );
        let classic = Layout::parse(BUILTIN_LAYOUTS[1]).unwrap();
        assert_eq!(classic.window.snap_margin, 16);
        assert!(!classic.window.remember_geometry);
        assert!(!classic.controls.hover_controls);
    }

    #[test]
    fn bad_color_reports_error() {
        let src = include_str!("../builtin/themes/midnight.toml").replace("#F5BD69", "nope");
        assert!(Theme::parse(&src).is_err());
    }
}
