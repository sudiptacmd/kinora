//! Appearance preferences: accent colour and UI font (state and update; view is `ui/appearance.rs`).

use iced::Task;

use super::{App, Message};
use crate::appearance::{self, FontChoice};

#[derive(Debug, Clone)]
pub enum Msg {
    /// A preset, or `None` for the theme's own accent.
    Accent(Option<String>),
    /// Text typed in the custom hex field.
    Hex(String),
    Font(FontChoice),
    FontLoaded(bool),
}

#[derive(Debug, Default)]
pub struct State {
    /// Contents of the custom hex field.
    pub hex: String,
    inter_loaded: bool,
}

impl State {
    pub fn new(cfg: &crate::config::Config) -> Self {
        Self {
            hex: appearance::accent_of(cfg)
                .map(|c| c.to_string())
                .unwrap_or_default(),
            inter_loaded: appearance::font_of(cfg) == FontChoice::Inter,
        }
    }
}

impl App {
    /// Rebuilds the colour tokens from the current theme and accent.
    fn refresh_tokens(&mut self) {
        if let Some(t) = self.catalog.theme(&self.cfg.theme) {
            self.tokens = appearance::tokens(t, &self.cfg);
            self.iced_theme = self.tokens.iced_theme();
        }
    }

    pub(super) fn update_appearance(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Accent(accent) => {
                self.ap.hex = accent.clone().unwrap_or_default();
                self.cfg.accent = accent;
            }
            Msg::Hex(text) => {
                let parsed = appearance::parse_hex(&text);
                self.ap.hex = text;
                match parsed {
                    Some(c) => self.cfg.accent = Some(c.to_string()),
                    None => return Task::none(),
                }
            }
            Msg::Font(choice) => {
                appearance::set_font(choice);
                self.cfg.font = choice.id().into();
                let mut tasks = vec![self.save_config()];
                if choice == FontChoice::Inter && !self.ap.inter_loaded {
                    self.ap.inter_loaded = true;
                    for bytes in appearance::INTER_FONTS {
                        tasks.push(
                            iced::font::load(bytes)
                                .map(|r| Message::Appearance(Msg::FontLoaded(r.is_ok()))),
                        );
                    }
                }
                return Task::batch(tasks);
            }
            Msg::FontLoaded(ok) => {
                if !ok {
                    tracing::warn!("Inter font could not be loaded");
                }
                return Task::none();
            }
        }
        self.refresh_tokens();
        self.save_config()
    }
}
