//! Subtitle, audio and video track menus.

use iced::widget::{Column, button, container, row, text};
use iced::{Alignment, Length};
use kinora_core::{TrackInfo, TrackKind};

use super::{El, ibtn, space, txt};
use crate::app::{App, Message, Tab};
use crate::icons::Icon;
use crate::keymap::Action;
use crate::style::{self, Tokens};
use crate::subs::{self, AUDIO_DELAY_STEP, SUB_DELAY_STEP, Selection, SubMsg, track_label};

fn sub(msg: SubMsg) -> Message {
    Message::Sub(msg)
}

pub(super) fn heading<'a>(t: Tokens, label: &'static str) -> El<'a> {
    container(txt(label, t.xs, t.muted).font(style::bold()))
        .padding([10, 10])
        .into()
}

pub(super) fn row_item<'a>(
    t: Tokens,
    icon: Option<Icon>,
    label: String,
    value: String,
    selected: bool,
    message: Message,
) -> El<'a> {
    let mut body = row![].spacing(8).align_y(Alignment::Center);
    match icon {
        Some(icon) => {
            body = body.push(icon.view(20.0, if selected { t.accent } else { t.text }));
        }
        // Choices without an icon keep a check slot, so labels line up with the rows that have one.
        None => {
            body = body.push(if selected {
                container(Icon::Check.view(16.0, t.accent))
                    .center(Length::Fixed(20.0))
                    .into()
            } else {
                El::from(space().width(20))
            });
        }
    }
    body = body
        .push(
            txt(label, t.sm, if selected { t.accent } else { t.text })
                .width(Length::Fill)
                .wrapping(text::Wrapping::None),
        )
        .push(txt(value, t.sm, t.muted).wrapping(text::Wrapping::None));
    button(container(body).center_y(Length::Fill))
        .width(Length::Fill)
        .height(42)
        .padding([0, 10])
        .clip(true)
        .style(style::ghost(t))
        .on_press(message)
        .into()
}

fn delay_row<'a>(
    t: Tokens,
    label: &'static str,
    value: String,
    earlier: (String, Message),
    later: (String, Message),
    reset: Message,
) -> El<'a> {
    row![
        txt(label, t.sm, t.text).width(Length::Fill),
        ibtn(t, Icon::Minus, earlier.0, earlier.1, false),
        button(container(txt(value, t.sm, t.text)).center(Length::Fill))
            .padding(0)
            .width(72)
            .height(t.ctl_h)
            .style(style::ghost(t))
            .on_press(reset),
        ibtn(t, Icon::Plus, later.0, later.1, false),
    ]
    .spacing(2)
    .padding([0, 10])
    .align_y(Alignment::Center)
    .into()
}

/// Human-friendly name of a subtitle codec.
fn codec_label(codec: &str) -> String {
    match codec.to_ascii_lowercase().as_str() {
        "mov_text" | "text" | "tx3g" => "Text".into(),
        "subrip" | "srt" => "SRT".into(),
        "ass" | "ssa" => "ASS".into(),
        "webvtt" => "WebVTT".into(),
        "hdmv_pgs_subtitle" => "PGS".into(),
        "dvd_subtitle" => "VobSub".into(),
        other => other.to_uppercase(),
    }
}

fn empty_note<'a>(t: Tokens, text: &'static str) -> El<'a> {
    container(txt(text, t.sm, t.muted)).padding(10).into()
}

impl App {
    /// Short description of the current subtitle choice for the quick menu.
    pub(super) fn subtitle_status(&self) -> String {
        match self.subs.selection {
            Selection::Off => "Off".into(),
            Selection::Embedded(id) => self
                .info
                .iter()
                .flat_map(|i| i.tracks.iter())
                .find(|t| t.id == id)
                .map_or_else(|| "On".into(), track_label),
            Selection::External(_) => self.subs.current_ext().map_or_else(
                || "On".into(),
                |e| {
                    e.lang
                        .as_deref()
                        .map_or_else(|| "File".into(), subs::language_name)
                },
            ),
        }
    }

    fn tracks_of(&self, kind: TrackKind) -> Vec<&TrackInfo> {
        subs::tracks_of(self.info.as_ref(), kind)
    }

    pub(super) fn subtitle_menu<'a>(
        &'a self,
        t: Tokens,
        mut items: Column<'a, Message>,
    ) -> Column<'a, Message> {
        let selection = self.subs.selection;
        items = items.push(row_item(
            t,
            None,
            "Off".into(),
            String::new(),
            selection == Selection::Off,
            sub(SubMsg::Select(Selection::Off)),
        ));
        for track in self.tracks_of(TrackKind::Subtitle) {
            let mut value = codec_label(&track.codec);
            if track.forced {
                value = format!("Forced · {value}");
            }
            items = items.push(row_item(
                t,
                None,
                track_label(track),
                value,
                selection == Selection::Embedded(track.id),
                sub(SubMsg::Select(Selection::Embedded(track.id))),
            ));
        }
        for (index, ext) in self.subs.external.iter().enumerate() {
            let value = ext
                .lang
                .as_deref()
                .map(subs::language_name)
                .unwrap_or_default();
            items = items.push(row_item(
                t,
                Some(Icon::Film),
                ext.file_name(),
                value,
                selection == Selection::External(index),
                sub(SubMsg::Select(Selection::External(index))),
            ));
        }
        if self.subs.loading {
            items = items.push(empty_note(t, "Loading subtitles..."));
        }
        items = items
            .push(space().height(4))
            .push(row_item(
                t,
                Some(Icon::FolderOpen),
                "Load file...".into(),
                String::new(),
                false,
                sub(SubMsg::LoadFile),
            ))
            .push(row_item(
                t,
                Some(Icon::Search),
                "Find online...".into(),
                String::new(),
                false,
                sub(SubMsg::OpenSearch),
            ))
            .push(space().height(4))
            .push(delay_row(
                t,
                "Delay",
                subs::delay_label(self.subs.delay),
                (
                    self.keymap.tip("Earlier", Action::SubDelayDown),
                    sub(SubMsg::Delay(-SUB_DELAY_STEP)),
                ),
                (
                    self.keymap.tip("Later", Action::SubDelayUp),
                    sub(SubMsg::Delay(SUB_DELAY_STEP)),
                ),
                sub(SubMsg::ResetDelay),
            ))
            .push(space().height(4))
            .push(row_item(
                t,
                Some(Icon::Settings),
                "Subtitle settings".into(),
                String::new(),
                false,
                Message::SettingsTab(Tab::Subtitles),
            ));
        items
    }

    pub(super) fn audio_menu<'a>(
        &'a self,
        t: Tokens,
        mut items: Column<'a, Message>,
    ) -> Column<'a, Message> {
        let audio = self.tracks_of(TrackKind::Audio);
        if audio.is_empty() {
            items = items.push(empty_note(t, "No audio tracks"));
        }
        for track in audio {
            let mut parts: Vec<String> = Vec::new();
            if let Some(ch) = track.channels {
                parts.push(subs::channel_label(ch));
            }
            parts.push(track.codec.to_uppercase());
            items = items.push(row_item(
                t,
                None,
                track_label(track),
                parts.join(" "),
                Some(track.id) == self.selected_audio,
                Message::SelectAudio(track.id),
            ));
        }
        items = items.push(space().height(4)).push(delay_row(
            t,
            "Audio delay",
            subs::delay_label(self.subs.audio_delay),
            (
                self.keymap.tip("Earlier", Action::AudioDelayDown),
                sub(SubMsg::AudioDelay(-AUDIO_DELAY_STEP)),
            ),
            (
                self.keymap.tip("Later", Action::AudioDelayUp),
                sub(SubMsg::AudioDelay(AUDIO_DELAY_STEP)),
            ),
            sub(SubMsg::ResetAudioDelay),
        ));
        let video = self.tracks_of(TrackKind::Video);
        if video.len() > 1 {
            items = items.push(heading(t, "Video"));
            let current = self.video_track_id();
            for track in video {
                let size = track
                    .width
                    .zip(track.height)
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_default();
                let label = if track.title.is_some() || track.language.is_some() {
                    track_label(track)
                } else {
                    format!("Video {}", track.id)
                };
                items = items.push(row_item(
                    t,
                    None,
                    label,
                    size,
                    Some(track.id) == current,
                    sub(SubMsg::SelectVideo(track.id)),
                ));
            }
        }
        items
    }

    fn video_track_id(&self) -> Option<u32> {
        let video = self.tracks_of(TrackKind::Video);
        self.subs.video_track.or_else(|| {
            video
                .iter()
                .find(|t| t.default)
                .or(video.first())
                .map(|t| t.id)
        })
    }
}
