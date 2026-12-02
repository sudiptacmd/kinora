//! Appearance preferences: the user accent colour and the UI font.
//!
//! The accent is applied by rewriting the theme's accent-derived tokens before they become
//! [`crate::style::Tokens`], so every widget that used the theme accent follows. The UI font is a
//! process-wide choice read by `style::font()` / `semibold()` / `bold()`, so switching is live.

use std::sync::atomic::{AtomicU8, Ordering};

use iced::font::{Family, Weight};
use kinora_theme::{Rgba, Theme, contrast_ratio};

use crate::config::Config;

/// Bundled Inter weights (Medium, SemiBold, Bold), Latin/Greek/Cyrillic subset.
pub const INTER_FONTS: [&[u8]; 3] = [
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Inter-Bold.ttf"),
];

/// Foreground colours tried on top of an accent fill.
const DARK_ON_ACCENT: Rgba = Rgba::new(0x11, 0x13, 0x18, 255);
const LIGHT_ON_ACCENT: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 255);
/// The accent is also drawn as text/icons on theme surfaces, so keep it readable there.
const MIN_ACCENT_CONTRAST: f64 = 4.5;

/// Curated accent presets (name, hex). Each is adjusted per theme for contrast.
pub const PRESETS: [(&str, &str); 8] = [
    ("Blue", "#3B82F6"),
    ("Violet", "#8B5CF6"),
    ("Pink", "#EC4899"),
    ("Red", "#EF4444"),
    ("Orange", "#F97316"),
    ("Green", "#22C55E"),
    ("Teal", "#14B8A6"),
    ("Sky", "#0EA5E9"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontChoice {
    #[default]
    Manrope,
    Inter,
    System,
}

impl FontChoice {
    pub const ALL: [FontChoice; 3] = [FontChoice::Manrope, FontChoice::Inter, FontChoice::System];

    pub fn id(self) -> &'static str {
        match self {
            FontChoice::Manrope => "manrope",
            FontChoice::Inter => "inter",
            FontChoice::System => "system",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FontChoice::Manrope => "Manrope",
            FontChoice::Inter => "Inter",
            FontChoice::System => "System default",
        }
    }

    /// Unknown or missing ids fall back to Manrope.
    pub fn from_id(id: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|f| f.id().eq_ignore_ascii_case(id.trim()))
            .unwrap_or_default()
    }

    fn to_u8(self) -> u8 {
        match self {
            FontChoice::Manrope => 0,
            FontChoice::Inter => 1,
            FontChoice::System => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => FontChoice::Inter,
            2 => FontChoice::System,
            _ => FontChoice::Manrope,
        }
    }

    pub fn font(self, weight: Weight) -> iced::Font {
        let family = match self {
            FontChoice::Manrope => Family::Name("Manrope"),
            FontChoice::Inter => Family::Name("Inter"),
            FontChoice::System => Family::SansSerif,
        };
        iced::Font {
            family,
            weight,
            ..iced::Font::DEFAULT
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set_font(choice: FontChoice) {
    CURRENT.store(choice.to_u8(), Ordering::Relaxed);
}

pub fn font_choice() -> FontChoice {
    FontChoice::from_u8(CURRENT.load(Ordering::Relaxed))
}

/// The configured font choice (invalid values fall back to Manrope).
pub fn font_of(cfg: &Config) -> FontChoice {
    FontChoice::from_id(&cfg.font)
}

/// Parses `#RRGGBB` (the `#` is optional). Anything else is `None`.
pub fn parse_hex(s: &str) -> Option<Rgba> {
    let s = s.trim();
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(Rgba::new(byte(0)?, byte(2)?, byte(4)?, 255))
}

/// The configured accent, if present and valid.
pub fn accent_of(cfg: &Config) -> Option<Rgba> {
    cfg.accent.as_deref().and_then(parse_hex)
}

/// Black or white, whichever has the higher WCAG contrast on `fill`.
pub fn text_on(fill: Rgba) -> Rgba {
    if contrast_ratio(DARK_ON_ACCENT, fill) >= contrast_ratio(LIGHT_ON_ACCENT, fill) {
        DARK_ON_ACCENT
    } else {
        LIGHT_ON_ACCENT
    }
}

fn mix(a: Rgba, b: Rgba, k: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Rgba::new(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b), a.a)
}

fn to_hsl(c: Rgba) -> (f32, f32, f32) {
    let (r, g, b) = (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f32, s: f32, l: f32) -> Rgba {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h.rem_euclid(360.0) / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let ch = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgba::new(ch(r), ch(g), ch(b), 255)
}

/// Moves `accent` lighter (dark themes) or darker (light themes) until it reads on every
/// surface it is drawn over. Colours that already read are returned untouched.
pub fn fit_accent(accent: Rgba, theme: &Theme) -> Rgba {
    let c = &theme.color;
    let worst = |a: Rgba| {
        [c.background, c.surface, c.surface_alt]
            .into_iter()
            .map(|bg| contrast_ratio(a, bg.over(c.background)))
            .fold(f64::MAX, f64::min)
    };
    if worst(accent) >= MIN_ACCENT_CONTRAST {
        return accent;
    }
    let lighten = c.background.luminance() < 0.5;
    let (h, s, mut l) = to_hsl(accent);
    let mut best = accent;
    for _ in 0..60 {
        l = (if lighten { l + 0.01 } else { l - 0.01 }).clamp(0.0, 1.0);
        best = from_hsl(h, s, l);
        if worst(best) >= MIN_ACCENT_CONTRAST {
            break;
        }
    }
    best
}

/// A copy of `theme` with the accent-derived tokens (accent, text on accent, seek fill, focus
/// ring) rebuilt from `accent`. `None` returns the theme unchanged.
pub fn themed(theme: &Theme, accent: Option<Rgba>) -> Theme {
    let mut out = theme.clone();
    let Some(accent) = accent else { return out };
    let a = fit_accent(accent, theme);
    let c = &mut out.color;
    c.accent = a;
    c.accent_text = text_on(a);
    c.seek_fill = a;
    c.focus = mix(a, c.text, 0.4);
    out
}

/// Tokens for `theme` with the user's accent from `cfg` applied.
pub fn tokens(theme: &Theme, cfg: &Config) -> crate::style::Tokens {
    crate::style::Tokens::new(&themed(theme, accent_of(cfg)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin(id: &str) -> Theme {
        kinora_theme::Catalog::builtin().theme(id).unwrap().clone()
    }

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex("#22C55E"), Some(Rgba::new(0x22, 0xC5, 0x5E, 255)));
        assert_eq!(parse_hex("22c55e"), Some(Rgba::new(0x22, 0xC5, 0x5E, 255)));
        assert_eq!(parse_hex("  #000000 "), Some(Rgba::new(0, 0, 0, 255)));
        for bad in [
            "",
            "#",
            "#12345",
            "#1234567",
            "#GGGGGG",
            "red",
            "#22C55E80",
            "#é2C55E",
        ] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn text_on_picks_the_readable_foreground() {
        assert_eq!(text_on(Rgba::new(255, 255, 255, 255)), DARK_ON_ACCENT);
        assert_eq!(text_on(Rgba::new(255, 235, 59, 255)), DARK_ON_ACCENT);
        assert_eq!(text_on(Rgba::new(0, 0, 0, 255)), LIGHT_ON_ACCENT);
        assert_eq!(text_on(Rgba::new(30, 60, 200, 255)), LIGHT_ON_ACCENT);
    }

    #[test]
    fn every_preset_is_readable_on_every_theme() {
        let catalog = kinora_theme::Catalog::builtin();
        for theme in &catalog.themes {
            for (name, hex) in PRESETS {
                let t = themed(theme, parse_hex(hex));
                let c = &t.color;
                assert!(
                    contrast_ratio(c.accent, c.background) >= MIN_ACCENT_CONTRAST,
                    "{name} on {}",
                    theme.meta.id
                );
                assert!(
                    contrast_ratio(c.accent_text, c.accent) >= 4.5,
                    "text on {name} / {}",
                    theme.meta.id
                );
                assert_eq!(c.seek_fill, c.accent);
                assert_ne!(c.focus, c.accent);
            }
        }
    }

    #[test]
    fn readable_accents_are_kept_and_none_is_identity() {
        let midnight = builtin("midnight");
        assert_eq!(themed(&midnight, None), midnight);
        let light = Rgba::new(0xF5, 0xBD, 0x69, 255);
        assert_eq!(fit_accent(light, &midnight), light);
        // A dark accent on a dark theme is lightened; a light accent on a light theme darkened.
        let dark = Rgba::new(0x10, 0x20, 0x80, 255);
        assert!(fit_accent(dark, &midnight).luminance() > dark.luminance());
        let daylight = builtin("daylight");
        let pale = Rgba::new(0xFF, 0xF0, 0x80, 255);
        assert!(fit_accent(pale, &daylight).luminance() < pale.luminance());
    }

    #[test]
    fn hsl_round_trips() {
        for c in [
            Rgba::new(34, 197, 94, 255),
            Rgba::new(1, 2, 3, 255),
            Rgba::new(250, 10, 128, 255),
        ] {
            let (h, s, l) = to_hsl(c);
            let back = from_hsl(h, s, l);
            assert!(
                back.r.abs_diff(c.r) <= 1 && back.g.abs_diff(c.g) <= 1 && back.b.abs_diff(c.b) <= 1
            );
        }
    }

    #[test]
    fn font_ids() {
        assert_eq!(FontChoice::from_id("inter"), FontChoice::Inter);
        assert_eq!(FontChoice::from_id("System"), FontChoice::System);
        assert_eq!(FontChoice::from_id("comic sans"), FontChoice::Manrope);
        for f in FontChoice::ALL {
            assert_eq!(FontChoice::from_id(f.id()), f);
        }
    }

    #[test]
    fn config_round_trip_and_fallbacks() {
        let defaults = Config::default();
        assert_eq!(defaults.accent, None);
        assert_eq!(font_of(&defaults), FontChoice::Manrope);

        let cfg = Config {
            accent: Some("#22C55E".into()),
            font: "inter".into(),
            ..Config::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(accent_of(&back), Some(Rgba::new(0x22, 0xC5, 0x5E, 255)));
        assert_eq!(font_of(&back), FontChoice::Inter);

        // Missing keys use defaults; invalid values fall back instead of failing the load.
        let old: Config = toml::from_str("theme = \"daylight\"").unwrap();
        assert_eq!(accent_of(&old), None);
        assert_eq!(font_of(&old), FontChoice::Manrope);
        let bad: Config = toml::from_str("accent = \"nope\"\nfont = \"wingdings\"").unwrap();
        assert_eq!(accent_of(&bad), None);
        assert_eq!(font_of(&bad), FontChoice::Manrope);
    }
}
