//! Embedded Kinora Line glyphs and the approved Kinora mark.

use std::sync::OnceLock;

use iced::widget::{Svg, svg};
use iced::{Color, Length};

macro_rules! icons {
    ($($name:ident => $file:literal),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Icon { $($name),* }

        impl Icon {
            pub fn view<'a>(self, size: f32, color: Color) -> Svg<'a> {
                match self {
                    $(Self::$name => {
                        static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
                        tinted(handle(&HANDLE, include_bytes!(concat!("../assets/icons/", $file, ".svg"))), size, color)
                    }),*
                }
            }
        }
    };
}

icons! {
    Play => "play",
    Pause => "pause",
    Prev => "prev",
    Next => "next",
    VolumeHigh => "volume-2",
    VolumeLow => "volume-1",
    VolumeNone => "volume-0",
    Mute => "mute",
    Fullscreen => "fullscreen",
    ExitFullscreen => "exit-fullscreen",
    Subtitles => "subtitles",
    Playlist => "playlist",
    Settings => "settings",
    FolderOpen => "folder-open",
    Url => "url",
    Together => "together",
    Close => "close",
    Minimize => "minimize",
    Maximize => "maximize",
    Restore => "restore",
    Copy => "copy",
    Send => "send",
    Pin => "pin",
    Pinned => "pinned",
    ChevronRight => "chevron-right",
    ChevronDown => "chevron-down",
    Speed => "speed",
    Film => "film",
    Appearance => "appearance",
    Privacy => "privacy",
    Pip => "pip",
    AudioTrack => "audio-track",
    Chapters => "chapters",
    Info => "info",
    ZoomIn => "zoom-in",
    ZoomOut => "zoom-out",
    Rotate => "rotate",
    RotateLeft => "rotate-left",
    Trash => "trash",
    Minus => "minus",
    PrevPhoto => "prev-photo",
    NextPhoto => "next-photo",
    Emoji => "emoji",
    Slideshow => "slideshow",
    Plus => "plus",
    Search => "search",
    Check => "check",
    Camera => "camera",
    Loop => "loop",
    Keyboard => "keyboard",
    Mic => "mic",
    MicOff => "mic-off",
    Cam => "cam",
    CamOff => "cam-off",
    Lock => "lock",
    Unlock => "unlock",
    Ptt => "ptt",
    Speaker => "speaker",
    Headphones => "headphones",
    Device => "device",
    Arrange => "arrange",
    Quality => "quality",
    Eye => "eye",
    EyeOff => "eye-off",
    Signal1 => "signal-1",
    Signal2 => "signal-2",
    Signal3 => "signal-3",
    UserX => "user-x",
    Flip => "flip",
    Spotlight => "spotlight",
    Crown => "crown",
    Chat => "chat",
    More => "more",
}

fn handle(cache: &OnceLock<svg::Handle>, source: &'static [u8]) -> svg::Handle {
    cache
        .get_or_init(|| svg::Handle::from_memory(source))
        .clone()
}

pub fn mark<'a>(size: f32, color: Color) -> Svg<'a> {
    static MARK: OnceLock<svg::Handle> = OnceLock::new();
    tinted(
        handle(&MARK, include_bytes!("../assets/logo.svg")),
        size,
        color,
    )
}

pub fn layout_preview<'a>() -> Svg<'a> {
    static PREVIEW: OnceLock<svg::Handle> = OnceLock::new();
    svg(handle(
        &PREVIEW,
        include_bytes!("../assets/layout-preview.svg"),
    ))
    .width(Length::Fill)
    .height(Length::Fill)
    .content_fit(iced::ContentFit::Cover)
}

fn tinted<'a>(h: svg::Handle, size: f32, color: Color) -> Svg<'a> {
    svg(h)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
}
