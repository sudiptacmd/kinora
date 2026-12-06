//! Round 3 tokens and shared widget styles.

use iced::widget::{button, container, slider, text_input};
use iced::{Background, Border, Color, Shadow, Theme, Vector};
use kinora_theme::{Rgba, Theme as KTheme};

/// Manrope, used where the UI font choice must not apply (subtitle text).
pub const FONT: iced::Font = iced::Font {
    weight: iced::font::Weight::Medium,
    ..iced::Font::with_name("Manrope")
};
pub const BOLD: iced::Font = iced::Font {
    weight: iced::font::Weight::Bold,
    ..FONT
};

/// Current UI font (see `appearance`), at the regular, semibold and bold weights.
pub fn font() -> iced::Font {
    crate::appearance::font_choice().font(iced::font::Weight::Medium)
}
pub fn semibold() -> iced::Font {
    crate::appearance::font_choice().font(iced::font::Weight::Semibold)
}
pub fn bold() -> iced::Font {
    crate::appearance::font_choice().font(iced::font::Weight::Bold)
}

fn c(r: Rgba) -> Color {
    let [r, g, b, a] = r.to_f32();
    Color { r, g, b, a }
}

#[derive(Debug, Clone, Copy)]
pub struct Tokens {
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub overlay: Color,
    pub scrim_top: Color,
    pub scrim_bottom: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_text: Color,
    pub border: Color,
    /// Outline of inputs and unselected chips: at least 3:1 against the page and both surfaces
    /// (WCAG 1.4.11), which the decorative `border` hairline is not.
    pub edge: Color,
    pub focus: Color,
    pub danger: Color,
    pub success: Color,
    pub track: Color,
    pub buffer: Color,
    pub fill: Color,
    pub r_sm: f32,
    pub r_lg: f32,
    pub ctl_h: f32,
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
    pub fast_ms: u32,
    pub normal_ms: u32,
    pub autohide_ms: u32,
}

impl Tokens {
    pub fn new(t: &KTheme) -> Self {
        let k = &t.color;
        Self {
            bg: c(k.background),
            surface: c(k.surface),
            surface_alt: c(k.surface_alt),
            overlay: c(k.overlay),
            scrim_top: c(k.title_scrim()),
            scrim_bottom: c(k.transport_scrim()),
            text: c(k.text),
            muted: c(k.text_muted),
            accent: c(k.accent),
            accent_text: c(k.accent_text),
            border: c(k.border),
            edge: edge_color(c(k.text), [c(k.background), c(k.surface), c(k.surface_alt)]),
            focus: c(k.focus),
            danger: c(k.danger),
            success: c(k.success),
            track: c(k.seek_track),
            buffer: c(k.seek_buffer),
            fill: c(k.seek_fill),
            r_sm: t.shape.radius_sm,
            r_lg: t.shape.radius_lg,
            ctl_h: t.shape.control_height,
            xs: t.typography.size_xs,
            sm: t.typography.size_sm,
            md: t.typography.size_md,
            lg: t.typography.size_lg,
            xl: t.typography.size_xl,
            fast_ms: t.motion.fast_ms,
            normal_ms: t.motion.normal_ms,
            autohide_ms: t.motion.autohide_ms,
        }
    }

    pub fn faded(mut self, k: f32) -> Self {
        for col in [
            &mut self.bg,
            &mut self.surface,
            &mut self.surface_alt,
            &mut self.overlay,
            &mut self.scrim_top,
            &mut self.scrim_bottom,
            &mut self.text,
            &mut self.muted,
            &mut self.accent,
            &mut self.accent_text,
            &mut self.border,
            &mut self.edge,
            &mut self.focus,
            &mut self.danger,
            &mut self.success,
            &mut self.track,
            &mut self.buffer,
            &mut self.fill,
        ] {
            col.a *= k;
        }
        self
    }

    pub fn iced_theme(&self) -> Theme {
        Theme::custom(
            "Kinora",
            iced::theme::Palette {
                background: self.bg,
                text: self.text,
                primary: self.accent,
                success: self.success,
                warning: self.accent,
                danger: self.danger,
            },
        )
    }
}

pub fn alpha(col: Color, factor: f32) -> Color {
    Color {
        a: col.a * factor,
        ..col
    }
}

pub fn fill(col: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        container::Style::default()
            .background(col)
            .border(Border::default().rounded(radius))
    }
}

pub fn outline(col: Color, width: f32, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        container::Style::default()
            .border(Border::default().color(col).width(width).rounded(radius))
    }
}

pub fn gradient(col: Color, strong: f32, from_bottom: bool) -> impl Fn(&Theme) -> container::Style {
    let angle = if from_bottom {
        0.0
    } else {
        std::f32::consts::PI
    };
    let bg = iced::gradient::Linear::new(angle)
        .add_stop(0.0, col)
        .add_stop(strong.clamp(0.0, 1.0), col)
        .add_stop(1.0, alpha(col, 0.0));
    move |_| container::Style::default().background(bg)
}

pub fn popover(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        container::Style::default()
            // Opaque, so subtitles and video detail never show through a menu.
            .background(Color {
                a: 1.0,
                ..t.overlay
            })
            .border(Border::default().rounded(t.r_lg))
            .shadow(Shadow {
                color: alpha(Color::BLACK, 0.24),
                offset: Vector::new(0.0, 12.0),
                blur_radius: 32.0,
            })
    }
}

pub fn ghost(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    action(t, None)
}

pub fn action(t: Tokens, base: Option<Color>) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, state| {
        let bg = match state {
            button::Status::Hovered | button::Status::Pressed => Some(t.surface_alt),
            _ => base,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: t.text,
            border: Border::default().rounded(t.r_sm),
            ..button::Style::default()
        }
    }
}

pub fn primary(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, state| {
        let col = match state {
            button::Status::Hovered => mix(t.accent, Color::WHITE, 0.10),
            button::Status::Pressed => mix(t.accent, Color::BLACK, 0.10),
            _ => t.accent,
        };
        button::Style {
            background: Some(col.into()),
            text_color: t.accent_text,
            border: Border::default().rounded(t.r_sm),
            ..button::Style::default()
        }
    }
}

fn luminance(c: Color) -> f32 {
    let f = |v: f32| {
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
}

fn contrast(a: Color, b: Color) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The faintest mix of the text colour over each surface that still reads at 3:1 on all of them.
fn edge_color(text: Color, surfaces: [Color; 3]) -> Color {
    let base = surfaces[0];
    let mut amount = 0.2;
    while amount < 1.0 {
        let edge = mix(base, text, amount);
        if surfaces.iter().all(|s| contrast(edge, *s) >= 3.05) {
            return edge;
        }
        amount += 0.02;
    }
    text
}

fn mix(a: Color, b: Color, amount: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * amount,
        g: a.g + (b.g - a.g) * amount,
        b: a.b + (b.b - a.b) * amount,
        ..a
    }
}

pub fn composer(t: Tokens) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, state| text_input::Style {
        background: t.surface_alt.into(),
        border: if matches!(state, text_input::Status::Focused { .. }) {
            Border::default().color(t.focus).width(2.0).rounded(t.r_sm)
        } else {
            Border::default().color(t.edge).width(1.0).rounded(t.r_sm)
        },
        icon: t.text,
        placeholder: t.muted,
        value: t.text,
        selection: alpha(t.focus, 0.4),
    }
}

pub fn volume(t: Tokens) -> impl Fn(&Theme, slider::Status) -> slider::Style {
    move |_, status| slider::Style {
        rail: slider::Rail {
            backgrounds: (t.fill.into(), t.track.into()),
            width: 3.0,
            border: Border::default().rounded(1.5),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle {
                radius: if status == slider::Status::Active {
                    4.0
                } else {
                    6.0
                },
            },
            background: t.text.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

#[cfg(test)]
mod edge_tests {
    use super::*;

    #[test]
    fn edge_reads_at_three_to_one_on_every_theme_surface() {
        for theme in kinora_theme::builtin_themes() {
            let t = Tokens::new(&theme);
            for surface in [t.bg, t.surface, t.surface_alt] {
                assert!(contrast(t.edge, surface) >= 3.0, "{}", theme.meta.id);
            }
        }
    }
}
