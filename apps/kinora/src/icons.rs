//! Phosphor Regular icons (MIT, see assets/icons/LICENSE-phosphor.txt) embedded as SVG, plus the
//! placeholder Kinora mark. Handles are created once.

use std::sync::OnceLock;

use iced::widget::{Svg, svg};
use iced::{Color, Length};

macro_rules! icons {
    ($($name:ident => $file:literal),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[allow(dead_code)]
        pub enum Icon { $($name),* }

        const SOURCES: &[&[u8]] = &[
            $(include_bytes!(concat!("../assets/icons/", $file, ".svg")) as &[u8]),*
        ];
    };
}

icons! {
    Play => "play", Pause => "pause", SkipBack => "skip-back", SkipForward => "skip-forward",
    SpeakerHigh => "speaker-high", SpeakerLow => "speaker-low", SpeakerNone => "speaker-none",
    SpeakerX => "speaker-x", Fullscreen => "arrows-out-simple", ExitFullscreen => "arrows-in-simple",
    Subtitles => "subtitles", Queue => "queue", More => "dots-three", Gear => "gear",
    FolderOpen => "folder-open", Link => "link", Users => "users-three", Close => "x",
    Minimize => "minus", Maximize => "square", Copy => "copy-simple", Send => "paper-plane-right",
    Pin => "push-pin", Check => "check", CaretRight => "caret-right", Gauge => "gauge",
    Clock => "clock-counter-clockwise", List => "list-bullets", Sliders => "sliders-horizontal",
    FileVideo => "file-video", Palette => "palette", Forward10 => "clock-clockwise",
    Back10 => "clock-counter-clockwise", Layout => "app-window",
}

static HANDLES: OnceLock<Vec<svg::Handle>> = OnceLock::new();
static MARK: OnceLock<svg::Handle> = OnceLock::new();

impl Icon {
    pub fn handle(self) -> svg::Handle {
        HANDLES
            .get_or_init(|| SOURCES.iter().map(|b| svg::Handle::from_memory(*b)).collect())[self as usize]
            .clone()
    }

    /// A tinted square icon of `size` logical px.
    pub fn view<'a>(self, size: f32, color: Color) -> Svg<'a> {
        tinted(self.handle(), size, color)
    }
}

/// Placeholder brand mark (two offset cards with a play cut-out).
pub fn mark<'a>(size: f32, color: Color) -> Svg<'a> {
    let h = MARK
        .get_or_init(|| svg::Handle::from_memory(include_bytes!("../assets/mark.svg") as &[u8]))
        .clone();
    tinted(h, size, color)
}

fn tinted<'a>(h: svg::Handle, size: f32, color: Color) -> Svg<'a> {
    svg(h)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
}
