//! Settings → Shortcuts: every keyboard shortcut, grouped by category, with a search box and a
//! recorder for changing bindings. While a binding is being recorded the normal shortcuts are
//! suspended (see `App::key`), so the key you press is captured instead of acted on.

use iced::keyboard::{Key, Modifiers};
use iced::widget::{button, column, container, row, text_input};
use iced::{Alignment, Length, Task};

use super::{El, space, txt};
use crate::app::{App, Message, Tab};
use crate::keymap::{Action, Category, Combo, KeyName, MAX_BINDINGS};
use crate::style::{self, Tokens};

/// Which binding is being recorded: `index` is the chip being replaced, `None` adds a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub action: Action,
    pub index: Option<usize>,
}

/// A recorded combo that another action already uses, waiting for Replace or Cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    pub combo: Combo,
    pub other: Action,
}

#[derive(Debug, Default)]
pub struct Editor {
    pub filter: String,
    pub recording: Option<Slot>,
    pub pending: Option<Pending>,
    pub notice: Option<&'static str>,
}

impl Editor {
    pub fn cancel(&mut self) {
        self.recording = None;
        self.pending = None;
        self.notice = None;
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    Filter(String),
    Record(Action, Option<usize>),
    Cancel,
    Replace,
    Reset(Action),
    ResetAll,
}

fn kb(msg: Msg) -> Message {
    Message::Keybinds(msg)
}

impl App {
    /// True while a key press belongs to the recorder instead of the shortcuts.
    pub(crate) fn kb_recording(&self) -> bool {
        self.settings_open && self.tab == Tab::Shortcuts && self.kb.recording.is_some()
    }

    pub(crate) fn update_keybinds(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Filter(text) => self.kb.filter = text,
            Msg::Record(action, index) => {
                let full = index.is_none() && self.keymap.bindings(action).len() >= MAX_BINDINGS;
                self.kb.cancel();
                if full {
                    self.kb.notice = Some("Remove a shortcut first. Each action holds up to four.");
                } else {
                    self.kb.recording = Some(Slot { action, index });
                }
            }
            Msg::Cancel => self.kb.cancel(),
            Msg::Replace => return self.kb_replace(),
            Msg::Reset(action) => {
                self.kb.cancel();
                self.keymap.reset(action);
                return self.kb_save();
            }
            Msg::ResetAll => {
                self.kb.cancel();
                self.keymap.reset_all();
                return self.kb_save();
            }
        }
        Task::none()
    }

    fn kb_save(&mut self) -> Task<Message> {
        self.cfg.keybinds = self.keymap.to_overrides();
        self.save_config()
    }

    fn kb_replace(&mut self) -> Task<Message> {
        let (Some(slot), Some(pending)) = (self.kb.recording, self.kb.pending) else {
            return Task::none();
        };
        self.keymap.unbind(pending.other, &pending.combo);
        self.keymap.set(slot.action, slot.index, pending.combo);
        self.kb.cancel();
        self.kb_save()
    }

    /// A key press while recording.
    pub(crate) fn kb_key(&mut self, key: &Key, mods: Modifiers) -> Task<Message> {
        let system_modifier = if cfg!(target_os = "macos") {
            mods.control()
        } else {
            mods.logo()
        };
        if system_modifier {
            if KeyName::from_iced(key).is_some() {
                self.kb.notice = Some("Combinations with the system key cannot be used.");
            }
            return Task::none();
        }
        match Combo::from_event(key, mods) {
            Some(combo) => self.kb_combo(combo),
            None => Task::none(), // a modifier on its own: keep waiting for the real key
        }
    }

    fn kb_combo(&mut self, combo: Combo) -> Task<Message> {
        let Some(slot) = self.kb.recording else {
            return Task::none();
        };
        self.kb.notice = None;
        if combo.key == KeyName::Escape {
            self.kb.cancel();
            return Task::none();
        }
        if self.kb.pending.is_some() {
            return if combo.key == KeyName::Enter {
                self.kb_replace()
            } else {
                Task::none()
            };
        }
        if combo == Combo::plain(KeyName::Backspace) {
            if let Some(i) = slot.index {
                self.keymap.remove(slot.action, i);
                self.kb.cancel();
                return self.kb_save();
            }
            self.kb.cancel();
            return Task::none();
        }
        if let Some(why) = combo.reserved() {
            self.kb.notice = Some(why);
            return Task::none();
        }
        if let Some(other) = self.keymap.conflict(slot.action, &combo) {
            self.kb.pending = Some(Pending { combo, other });
            return Task::none();
        }
        self.keymap.set(slot.action, slot.index, combo);
        self.kb.cancel();
        self.kb_save()
    }

    /// Scripted editor states for screenshots (`KINORA_DEBUG_ACTIONS`):
    /// `settings_tab=shortcuts;kb_filter=seek;kb_record=player.seek_back:0;kb_press=F`.
    #[cfg(debug_assertions)]
    pub(crate) fn debug_keybinds(&mut self, name: &str, value: &str) {
        match name {
            "settings_tab" => {
                self.tab = match value {
                    "shortcuts" => Tab::Shortcuts,
                    "playback" => Tab::Playback,
                    "subtitles" => Tab::Subtitles,
                    "audio" => Tab::Audio,
                    "together" => Tab::Together,
                    "privacy" => Tab::Privacy,
                    _ => Tab::Appearance,
                };
                self.settings_open = true;
            }
            "kb_filter" => self.kb.filter = value.to_owned(),
            "kb_record" => {
                let (id, index) = value.split_once(':').unwrap_or((value, ""));
                if let Some(action) = Action::from_id(id) {
                    let _ = self.update_keybinds(Msg::Record(action, index.parse().ok()));
                }
            }
            "kb_press" => {
                if let Some(combo) = Combo::parse(value) {
                    let _ = self.kb_combo(combo);
                }
            }
            _ => {}
        }
    }

    pub(super) fn keybinds_tab(&self, t: Tokens) -> El<'_> {
        let filter = self.kb.filter.trim().to_lowercase();
        let reset_all = button(
            container(txt("Reset all to defaults", t.md, t.text).font(style::bold()))
                .center_y(Length::Fill),
        )
        .padding([0, 12])
        .height(t.ctl_h)
        .style(style::action(t, Some(t.surface)))
        .on_press_maybe((!self.keymap.to_overrides().is_empty()).then_some(kb(Msg::ResetAll)));
        let search = text_input("Search shortcuts", &self.kb.filter)
            .on_input(|s| kb(Msg::Filter(s)))
            .size(t.md)
            .padding(10)
            .style(style::composer(t));
        let mut list = column![
            row![
                txt("Keyboard shortcuts", t.xl, t.text)
                    .font(style::bold())
                    .width(Length::Fill),
                reset_all
            ]
            .align_y(Alignment::Center),
            txt(
                "Click a shortcut to change it, or + to add another. Photo and player shortcuts can share a key.",
                t.sm,
                t.muted
            ),
            search,
        ]
        .spacing(12);
        if let Some(note) = self.kb.notice
            && self.kb.recording.is_none()
        {
            list = list.push(txt(note, t.sm, t.danger));
        }

        let mut shown = 0;
        for category in Category::ALL {
            let mut section = column![].spacing(4);
            let mut any = false;
            for &action in Action::ALL
                .iter()
                .filter(|a| a.category() == category && !a.hidden())
            {
                if !filter.is_empty() && !self.kb_matches(action, &filter) {
                    continue;
                }
                any = true;
                shown += 1;
                section = section.push(self.kb_row(t, action));
            }
            if any {
                list = list
                    .push(space().height(8))
                    .push(txt(category.label(), t.lg, t.text).font(style::bold()))
                    .push(section);
            }
        }
        if shown == 0 {
            list = list.push(txt("No shortcuts match.", t.md, t.muted));
        }
        list = list
            .push(space().height(16))
            .push(txt("Always available", t.lg, t.text).font(style::bold()))
            .push(
                column![
                    fixed(
                        t,
                        "Esc",
                        "Close the open panel, exit full screen, cancel recording"
                    ),
                    fixed(t, "Tab / Shift+Tab", "Move keyboard focus"),
                    fixed(t, "Left / Right, Home / End", "Move the focused seek bar"),
                    fixed(
                        t,
                        "Enter / Esc",
                        "Confirm or cancel moving a photo to Trash"
                    ),
                    fixed(
                        t,
                        "Double-click",
                        "Full screen, or back to full player in Mini"
                    ),
                ]
                .spacing(4),
            );
        list.width(Length::Fill).into()
    }

    fn kb_matches(&self, action: Action, filter: &str) -> bool {
        action.label().to_lowercase().contains(filter)
            || action.id().contains(filter)
            || action.category().label().to_lowercase().contains(filter)
            || self.keymap.summary(action).to_lowercase().contains(filter)
    }

    fn kb_row(&self, t: Tokens, action: Action) -> El<'_> {
        let recording = self.kb.recording.filter(|s| s.action == action);
        let chip = |label: String, active: bool, message: Message| -> El<'_> {
            button(
                container(txt(
                    label,
                    t.sm,
                    if active { t.accent_text } else { t.text },
                ))
                .center_y(Length::Fill),
            )
            .padding([0, 10])
            .height(32)
            .style(move |th, st| {
                if active {
                    style::primary(t)(th, st)
                } else {
                    style::action(t, Some(t.surface_alt))(th, st)
                }
            })
            .on_press(message)
            .into()
        };
        let bindings = self.keymap.bindings(action);
        let mut chips = row![].spacing(6).align_y(Alignment::Center);
        for (i, combo) in bindings.iter().enumerate() {
            let active = recording.is_some_and(|s| s.index == Some(i));
            chips = chips.push(chip(
                if active {
                    "Press a key...".to_owned()
                } else {
                    combo.display()
                },
                active,
                kb(Msg::Record(action, Some(i))),
            ));
        }
        if bindings.is_empty() && recording.is_none() {
            chips = chips.push(txt("Not set", t.sm, t.muted));
        }
        if bindings.len() < MAX_BINDINGS {
            let adding = recording.is_some_and(|s| s.index.is_none());
            chips = chips.push(chip(
                if adding {
                    "Press a key...".to_owned()
                } else {
                    "+".to_owned()
                },
                adding,
                kb(Msg::Record(action, None)),
            ));
        }
        let reset = button(container(txt("Reset", t.sm, t.muted)).center_y(Length::Fill))
            .padding([0, 8])
            .height(32)
            .style(style::ghost(t))
            .on_press_maybe((!self.keymap.is_default(action)).then_some(kb(Msg::Reset(action))));
        let reset: El<'_> = if self.keymap.is_default(action) {
            space().width(60).into()
        } else {
            reset.into()
        };
        let line = row![
            txt(action.label(), t.md, t.text).width(Length::Fill),
            chips,
            reset
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let mut body = column![line].spacing(4);
        if recording.is_some() {
            if let Some(p) = self.kb.pending {
                body = body.push(
                    row![
                        txt(
                            format!(
                                "{} is already used by {}.",
                                p.combo.display(),
                                p.other.label()
                            ),
                            t.sm,
                            t.danger
                        ),
                        button(
                            container(txt("Replace", t.sm, t.accent_text).font(style::bold()))
                                .center_y(Length::Fill),
                        )
                        .padding([0, 10])
                        .height(28)
                        .style(style::primary(t))
                        .on_press(kb(Msg::Replace)),
                        button(container(txt("Cancel", t.sm, t.text)).center_y(Length::Fill))
                            .padding([0, 10])
                            .height(28)
                            .style(style::action(t, Some(t.surface_alt)))
                            .on_press(kb(Msg::Cancel)),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                );
            } else {
                body = body.push(txt(
                    "Press a key... (Esc to cancel, Backspace to clear)",
                    t.sm,
                    t.muted,
                ));
                if let Some(note) = self.kb.notice {
                    body = body.push(txt(note, t.sm, t.danger));
                }
            }
        }
        container(body).padding([6, 0]).width(Length::Fill).into()
    }
}

fn fixed<'a>(t: Tokens, key: &'a str, description: &'a str) -> El<'a> {
    row![
        txt(key, t.md, t.text).width(Length::Fixed(260.0)),
        txt(description, t.md, t.muted)
    ]
    .spacing(12)
    .into()
}
