//! Design tokens -> iced styles. Every widget style is derived from [`Tokens`].

use iced::widget::{button, container, slider};
use iced::{Background, Border, Color, Shadow, Theme, Vector, border};
use kinora_theme::{Rgba, Theme as KTheme};

pub fn c(r: Rgba) -> Color {
    let [r, g, b, a] = r.to_f32();
    Color { r, g, b, a }
}

#[derive(Debug, Clone, Copy)]
pub struct Tokens {
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub overlay: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_text: Color,
    pub border: Color,
    pub focus: Color,
    pub danger: Color,
    pub success: Color,
    pub track: Color,
    pub buffer: Color,
    pub fill: Color,
    pub r_sm: f32,
    pub r_md: f32,
    pub r_lg: f32,
    pub ctl_h: f32,
    pub bw: f32,
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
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
            text: c(k.text),
            muted: c(k.text_muted),
            accent: c(k.accent),
            accent_text: c(k.accent_text),
            border: c(k.border),
            focus: c(k.focus),
            danger: c(k.danger),
            success: c(k.success),
            track: c(k.seek_track),
            buffer: c(k.seek_buffer),
            fill: c(k.seek_fill),
            r_sm: t.shape.radius_sm,
            r_md: t.shape.radius_md,
            r_lg: t.shape.radius_lg,
            ctl_h: t.shape.control_height,
            bw: t.shape.border_width,
            xs: t.typography.size_xs,
            sm: t.typography.size_sm,
            md: t.typography.size_md,
            lg: t.typography.size_lg,
            xl: t.typography.size_xl,
            normal_ms: t.motion.normal_ms,
            autohide_ms: t.motion.autohide_ms,
        }
    }

    /// All colors with alpha multiplied by `k` (used for chrome fade).
    pub fn faded(mut self, k: f32) -> Self {
        if k >= 0.999 {
            return self;
        }
        for col in [
            &mut self.bg,
            &mut self.surface,
            &mut self.surface_alt,
            &mut self.overlay,
            &mut self.text,
            &mut self.muted,
            &mut self.accent,
            &mut self.accent_text,
            &mut self.border,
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

    /// Base iced theme so unstyled widgets (scrollbars, etc.) inherit the palette.
    pub fn iced_theme(&self) -> Theme {
        let opaque = |mut x: Color| {
            x.a = 1.0;
            x
        };
        Theme::custom(
            "kinora".to_string(),
            iced::theme::Palette {
                background: opaque(self.bg),
                text: self.text,
                primary: self.accent,
                success: self.success,
                warning: self.accent,
                danger: self.danger,
            },
        )
    }
}

pub fn alpha(mut col: Color, a: f32) -> Color {
    col.a *= a;
    col
}

fn rounded(color: Color, width: f32, radius: f32) -> Border {
    Border { color, width, radius: border::radius(radius) }
}

/// Solid window / page background.
pub fn page(t: Tokens, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg)),
        text_color: Some(t.text),
        border: rounded(Color::TRANSPARENT, 0.0, radius),
        ..Default::default()
    }
}

/// Panels, menus, dialogs.
pub fn surface(t: Tokens, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.surface)),
        text_color: Some(t.text),
        border: rounded(t.border, t.bw, radius),
        shadow: Shadow { color: Color { a: 0.35 * t.surface.a, ..Color::BLACK }, offset: Vector::new(0.0, 4.0), blur_radius: 16.0 },
        ..Default::default()
    }
}

/// Flat panel (no shadow) used for docked areas.
pub fn flat(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.surface)),
        text_color: Some(t.text),
        border: rounded(t.border, 0.0, 0.0),
        ..Default::default()
    }
}

/// The floating translucent control card.
pub fn card(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.overlay)),
        text_color: Some(t.text),
        border: rounded(t.border, t.bw, t.r_lg),
        ..Default::default()
    }
}

/// Plain translucent strip (title overlay, scrims).
pub fn scrim(col: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { background: Some(Background::Color(col)), ..Default::default() }
}

pub fn outline(col: Color, width: f32, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { border: rounded(col, width, radius), ..Default::default() }
}

pub fn swatch(col: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(col)),
        border: rounded(Color::TRANSPARENT, 0.0, radius),
        ..Default::default()
    }
}

/// Bare icon / text button: transparent, `surface_alt` on hover.
pub fn ghost(t: Tokens, active: bool, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(t.surface_alt),
            _ if active => Some(alpha(t.surface_alt, 0.7)),
            _ => None,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: if status == button::Status::Disabled { alpha(t.muted, 0.6) } else { t.text },
            border: rounded(Color::TRANSPARENT, 0.0, radius),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Close button: danger tint on hover.
pub fn ghost_danger(t: Tokens, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: matches!(status, button::Status::Hovered | button::Status::Pressed)
            .then_some(Background::Color(alpha(t.danger, 0.9))),
        text_color: t.text,
        border: rounded(Color::TRANSPARENT, 0.0, radius),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn primary(t: Tokens, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => mix(t.accent, Color::WHITE, 0.12),
            button::Status::Pressed => mix(t.accent, Color::BLACK, 0.12),
            _ => t.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.accent_text,
            border: rounded(Color::TRANSPARENT, 0.0, radius),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn secondary(t: Tokens, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => t.surface_alt,
            _ => t.surface,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.text,
            border: rounded(t.border, t.bw, radius),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Selectable card/row: selected gets an accent outline plus raised fill.
pub fn selectable(t: Tokens, selected: bool, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match (status, selected) {
            (button::Status::Hovered | button::Status::Pressed, _) => t.surface_alt,
            (_, true) => alpha(t.surface_alt, 0.8),
            _ => t.surface,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.text,
            border: rounded(if selected { t.accent } else { t.border }, if selected { 2.0 } else { t.bw }, radius),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Round translucent button for PiP hover controls.
pub fn round(t: Tokens, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let base = alpha(t.overlay, 0.9);
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => t.surface_alt,
            _ => base,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.text,
            border: rounded(t.border, t.bw, radius),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn volume(t: Tokens) -> impl Fn(&Theme, slider::Status) -> slider::Style {
    move |_, status| {
        let r = if status == slider::Status::Active { 5.0 } else { 6.0 };
        slider::Style {
            rail: slider::Rail {
                backgrounds: (Background::Color(t.fill), Background::Color(t.track)),
                width: 4.0,
                border: rounded(Color::TRANSPARENT, 0.0, 2.0),
            },
            handle: slider::Handle {
                shape: slider::HandleShape::Circle { radius: r },
                background: Background::Color(t.text),
                border_width: 0.0,
                border_color: Color::TRANSPARENT,
            },
        }
    }
}

pub fn mix(a: Color, b: Color, k: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * k,
        g: a.g + (b.g - a.g) * k,
        b: a.b + (b.b - a.b) * k,
        a: a.a,
    }
}
