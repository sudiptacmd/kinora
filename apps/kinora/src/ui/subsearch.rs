//! "Find online" panel: opt-in subtitle search and one-click download.

use iced::widget::overlay::menu;
use iced::widget::{
    button, column, container, mouse_area, pick_list, row, scrollable, stack, text, text_input,
};
use iced::{Alignment, Border, Color, Length, Shadow, Theme};
use kinora_subtitle::online::SubtitleResult;

use super::{El, ibtn, space, txt};
use crate::app::{App, Message, Tab};
use crate::icons::Icon;
use crate::style::{self, Tokens};
use crate::subs::online::{provider_title, quota_line};
use crate::subs::{Busy, LANGS, SubMsg, language_name};

fn sub(msg: SubMsg) -> Message {
    Message::Sub(msg)
}

fn pick_style(t: Tokens) -> impl Fn(&Theme, pick_list::Status) -> pick_list::Style {
    move |_, _| pick_list::Style {
        text_color: t.text,
        placeholder_color: t.muted,
        handle_color: t.muted,
        background: t.surface_alt.into(),
        border: Border::default().rounded(t.r_sm),
    }
}

fn menu_style(t: Tokens) -> impl Fn(&Theme) -> menu::Style {
    move |_| menu::Style {
        background: t.overlay.into(),
        border: Border::default().rounded(t.r_sm),
        text_color: t.text,
        selected_text_color: t.accent_text,
        selected_background: t.accent.into(),
        shadow: Shadow::default(),
    }
}

fn badge<'a>(t: Tokens, label: &'static str, color: Color) -> El<'a> {
    container(txt(label, t.xs, color).font(style::bold()))
        .padding([2, 6])
        .style(style::outline(color, 1.0, t.r_sm))
        .into()
}

impl App {
    fn result_row<'a>(&'a self, t: Tokens, index: usize, r: &'a SubtitleResult) -> El<'a> {
        let busy = self.subs.search.busy;
        let name = if r.release.is_empty() {
            r.file_name.as_str()
        } else {
            r.release.as_str()
        };
        let mut meta = format!(
            "{} · {}",
            provider_title(&r.provider),
            language_name(&r.language)
        );
        if r.downloads > 0 {
            meta.push_str(&format!(" · {} downloads", r.downloads));
        }
        let mut tags = row![].spacing(6).align_y(Alignment::Center);
        if r.hash_match {
            tags = tags.push(badge(t, "Hash match", t.success));
        }
        if r.hearing_impaired {
            tags = tags.push(badge(t, "SDH", t.muted));
        }
        let state = match busy {
            Busy::Downloading(i) if i == index => txt("Downloading...", t.sm, t.accent),
            _ => txt("", t.sm, t.muted),
        };
        let content = row![
            column![
                txt(name, t.sm, t.text)
                    .font(style::semibold())
                    .wrapping(text::Wrapping::None),
                txt(meta, t.xs, t.muted).wrapping(text::Wrapping::None),
            ]
            .spacing(2)
            .width(Length::Fill),
            tags,
            state,
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        button(container(content).center_y(Length::Fill))
            .width(Length::Fill)
            .height(52)
            .padding([0, 10])
            .clip(true)
            .style(style::ghost(t))
            .on_press_maybe((busy == Busy::Idle).then(|| sub(SubMsg::Download(index))))
            .into()
    }

    pub(super) fn subtitle_search_panel(&self, t: Tokens) -> Option<El<'_>> {
        let search = &self.subs.search;
        if !search.open {
            return None;
        }
        let busy = search.busy != Busy::Idle;
        let has_os = !self.cfg.opensubtitles_key.0.trim().is_empty();
        let has_dl = !self.cfg.subdl_key.0.trim().is_empty();
        let can_search = (has_os || has_dl) && !busy;

        let mut body = column![
            row![
                txt("Find subtitles online", t.lg, t.text).font(style::bold()).width(Length::Fill),
                ibtn(t, Icon::Close, "Close", sub(SubMsg::CloseSearch), false),
            ].align_y(Alignment::Center),
            txt(
                "Nothing is sent until you press Search. It sends this video's file hash and the title below to the providers you have a key for.",
                t.xs, t.muted,
            ),
        ].spacing(10);

        if !has_os || !has_dl {
            let mut notes = column![].spacing(4);
            if !has_os {
                notes = notes.push(txt("OpenSubtitles is off: it needs a free API key from opensubtitles.com/consumers.", t.xs, t.muted));
            }
            if !has_dl {
                notes = notes.push(txt(
                    "SubDL is off: it needs an API key from subdl.com/panel/api.",
                    t.xs,
                    t.muted,
                ));
            }
            notes = notes.push(
                button(txt("Add keys in Settings", t.sm, t.accent))
                    .padding(0)
                    .style(style::ghost(t))
                    .on_press(Message::SettingsTab(Tab::Subtitles)),
            );
            body = body.push(notes);
        }

        let query = text_input("Title", &search.query)
            .font(style::font())
            .on_input(|q| sub(SubMsg::Query(q)))
            .on_submit_maybe(can_search.then(|| sub(SubMsg::RunSearch)))
            .size(t.sm)
            .padding(10)
            .style(style::composer(t));
        let language = pick_list(LANGS, Some(search.lang), |l| sub(SubMsg::Language(l)))
            .text_size(t.sm)
            .padding(10)
            .width(130)
            .style(pick_style(t))
            .menu_style(menu_style(t));
        let go = button(
            container(
                txt(
                    if search.busy == Busy::Searching {
                        "Searching..."
                    } else {
                        "Search"
                    },
                    t.sm,
                    t.accent_text,
                )
                .font(style::bold()),
            )
            .center_y(Length::Fill),
        )
        .padding([0, 16])
        .height(40)
        .style(style::primary(t))
        .on_press_maybe(can_search.then(|| sub(SubMsg::RunSearch)));
        body = body.push(
            row![query, language, go]
                .spacing(8)
                .align_y(Alignment::Center),
        );

        if search.searched && search.results.is_empty() && search.errors.is_empty() {
            body = body.push(txt(
                "No subtitles found. Try a shorter title or another language.",
                t.sm,
                t.muted,
            ));
        }
        if !search.results.is_empty() {
            let mut list = column![].spacing(2);
            for (i, r) in search.results.iter().enumerate() {
                list = list.push(self.result_row(t, i, r));
            }
            body = body.push(scrollable(list).height(Length::Shrink));
        }
        for error in &search.errors {
            body = body.push(txt(error.as_str(), t.sm, t.danger));
        }
        let quotas: Vec<String> = search
            .quota
            .iter()
            .filter_map(|(p, q)| quota_line(p, q))
            .collect();
        if !quotas.is_empty() {
            body = body.push(txt(quotas.join("   "), t.xs, t.muted));
        }

        let width = (self.win_size.width - 32.0).clamp(280.0, 640.0);
        let card = mouse_area(
            container(body)
                .padding(16)
                .width(width)
                .max_height((self.win_size.height - 48.0).max(200.0))
                .style(style::popover(t)),
        )
        .on_press(Message::Noop)
        .interaction(iced::mouse::Interaction::Idle);
        let dismiss = mouse_area(
            container(space().width(Length::Fill).height(Length::Fill))
                .style(style::fill(style::alpha(Color::BLACK, 0.4), 0.0)),
        )
        .on_press(sub(SubMsg::CloseSearch))
        .interaction(iced::mouse::Interaction::Idle);
        Some(stack![dismiss, container(card).center(Length::Fill)].into())
    }
}
