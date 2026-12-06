//! Floating camera tiles: the `TileLayer` widget (drag, resize, z-order, snapping hand-off) and the
//! tile, chip and menu visuals (`docs/TOGETHER_V2.md` 9.4).
//!
//! The widget owns only input: it lays children out at normalised rectangles, hit-tests them,
//! tracks drags and publishes [`TileEvent`]s. All state (positions, order, snapping) lives in
//! `crate::tiles::TileSet` and `app::rt::State`, so the maths is unit tested without iced.

use iced::advanced::widget::{Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer};
use iced::widget::{button, column, container, mouse_area, row, shader, slider, stack};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Length, Padding, Rectangle, Shadow, Size,
    Vector, border, keyboard,
};
use kinora_core::rt::{CamState, MicState};
use kinora_render::widget::TileProgram;

use super::{El, space, txt};
use crate::app::{App, Message, Participant, RtMsg, TileAct, cam_tier_label};
use crate::fakert;
use crate::icons::Icon;
use crate::style::{self, Tokens};
use crate::tiles::{self, Edge, Hit, NRect, Point, Rect};

const RADIUS: f32 = 8.0;
const SHADOW_PAD: f32 = 22.0;

/// What the layer reports. Rectangles are in layer pixels together with the layer size, so the
/// handler can normalise them.
#[derive(Debug, Clone)]
pub enum TileEvent {
    Focus(u8),
    Move {
        id: u8,
        rect: Rect,
        area: tiles::Size,
        /// Alt held: no snapping.
        alt: bool,
    },
    Resize {
        id: u8,
        rect: Rect,
        area: tiles::Size,
    },
    Release(u8),
    Menu(u8),
    Spotlight(u8),
    Hover(Option<u8>),
}

#[derive(Debug, Clone, Copy)]
enum DragMode {
    Move { grab: Point },
    Resize(Edge),
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    id: u8,
    mode: DragMode,
    start: Rect,
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    hover: Option<u8>,
    mods: keyboard::Modifiers,
    last_click: Option<mouse::Click>,
}

pub struct TileLayer<'a> {
    tiles: Vec<(u8, NRect)>,
    children: Vec<El<'a>>,
    /// The tile whose hover button shows.
    hover: Option<u8>,
    selected: Option<u8>,
    guides: Vec<tiles::Guide>,
    guide_color: Color,
}

impl std::fmt::Debug for TileLayer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TileLayer")
            .field("tiles", &self.tiles.len())
            .finish()
    }
}

impl<'a> TileLayer<'a> {
    pub fn new(guide_color: Color) -> Self {
        Self {
            tiles: Vec::new(),
            children: Vec::new(),
            hover: None,
            selected: None,
            guides: Vec::new(),
            guide_color,
        }
    }

    pub fn push(mut self, id: u8, at: NRect, child: El<'a>) -> Self {
        self.tiles.push((id, at));
        self.children.push(child);
        self
    }

    pub fn hover(mut self, hover: Option<u8>, selected: Option<u8>) -> Self {
        self.hover = hover;
        self.selected = selected;
        self
    }

    pub fn guides(mut self, guides: Vec<tiles::Guide>) -> Self {
        self.guides = guides;
        self
    }

    fn px_rects(&self, area: tiles::Size) -> Vec<(u8, Rect)> {
        self.tiles
            .iter()
            .map(|(id, n)| (*id, tiles::clamp(n.px(area), area)))
            .collect()
    }

    fn hit(&self, area: tiles::Size, p: Point) -> Option<(u8, Rect, Hit)> {
        self.px_rects(area).into_iter().rev().find_map(|(id, r)| {
            let more = self.hover == Some(id) || self.selected == Some(id);
            tiles::hit(r, p, more).map(|h| (id, r, h))
        })
    }
}

fn local(b: Rectangle, p: iced::Point) -> Point {
    Point::new(p.x - b.x, p.y - b.y)
}

fn interaction_for(hit: Hit) -> mouse::Interaction {
    match hit {
        Hit::More => mouse::Interaction::Pointer,
        Hit::Move => mouse::Interaction::Grab,
        Hit::Resize(edge) => resize_interaction(edge),
    }
}

fn resize_interaction(edge: Edge) -> mouse::Interaction {
    match edge {
        Edge::N | Edge::S => mouse::Interaction::ResizingVertically,
        Edge::E | Edge::W => mouse::Interaction::ResizingHorizontally,
        Edge::NE | Edge::SW => mouse::Interaction::ResizingDiagonallyUp,
        Edge::NW | Edge::SE => mouse::Interaction::ResizingDiagonallyDown,
    }
}

impl<'a> Widget<Message, iced::Theme, iced::Renderer> for TileLayer<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        let area = tiles::Size::new(size.width, size.height);
        let rects = self.px_rects(area);
        let nodes = self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .zip(rects)
            .map(|((child, tree), (_, r))| {
                let fixed = Size::new(r.w, r.h);
                child
                    .as_widget_mut()
                    .layout(tree, renderer, &layout::Limits::new(fixed, fixed))
                    .move_to(iced::Point::new(r.x, r.y))
            })
            .collect();
        layout::Node::with_children(size, nodes)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let bounds = layout.bounds();
        for ((child, tree), layout) in self
            .children
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
        {
            let b = layout.bounds();
            // The layer is larger than the tile so the soft shadow is not clipped.
            let clip = Rectangle {
                x: b.x - SHADOW_PAD,
                y: b.y - SHADOW_PAD,
                width: b.width + 2.0 * SHADOW_PAD,
                height: b.height + 2.0 * SHADOW_PAD + 6.0,
            };
            renderer.with_layer(clip, |renderer| {
                child
                    .as_widget()
                    .draw(tree, renderer, theme, style, layout, cursor, viewport);
            });
        }
        if !self.guides.is_empty() {
            renderer.with_layer(bounds, |renderer| {
                use iced::advanced::Renderer as _;
                for g in &self.guides {
                    let quad = if g.vertical {
                        Rectangle::new(
                            iced::Point::new(bounds.x + g.at - 0.5, bounds.y),
                            Size::new(1.0, bounds.height),
                        )
                    } else {
                        Rectangle::new(
                            iced::Point::new(bounds.x, bounds.y + g.at - 0.5),
                            Size::new(bounds.width, 1.0),
                        )
                    };
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: quad,
                            ..renderer::Quad::default()
                        },
                        Background::Color(self.guide_color),
                    );
                }
            });
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let b = layout.bounds();
        let area = tiles::Size::new(b.width, b.height);
        let publish = |shell: &mut Shell<'_, Message>, e: TileEvent| {
            shell.publish(Message::Rt(RtMsg::Tile(e)));
        };
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(mods)) => state.mods = *mods,
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let p = local(b, *position);
                if let Some(drag) = state.drag {
                    let e = match drag.mode {
                        DragMode::Move { grab } => TileEvent::Move {
                            id: drag.id,
                            rect: Rect::tile(p.x - grab.x, p.y - grab.y, drag.start.w),
                            area,
                            alt: state.mods.alt(),
                        },
                        DragMode::Resize(edge) => TileEvent::Resize {
                            id: drag.id,
                            rect: tiles::resize(drag.start, edge, p, area),
                            area,
                        },
                    };
                    publish(shell, e);
                    shell.capture_event();
                    shell.request_redraw();
                } else {
                    let over = self.hit(area, p).map(|(id, _, _)| id);
                    if over != state.hover {
                        state.hover = over;
                        publish(shell, TileEvent::Hover(over));
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(pos) = cursor.position() else { return };
                let p = local(b, pos);
                let Some((id, rect, hit)) = self.hit(area, p) else {
                    return;
                };
                shell.capture_event();
                match hit {
                    Hit::More => publish(shell, TileEvent::Menu(id)),
                    Hit::Move => {
                        let click = mouse::Click::new(pos, mouse::Button::Left, state.last_click);
                        state.last_click = Some(click);
                        publish(shell, TileEvent::Focus(id));
                        if click.kind() == mouse::click::Kind::Double {
                            publish(shell, TileEvent::Spotlight(id));
                        } else {
                            state.drag = Some(Drag {
                                id,
                                mode: DragMode::Move {
                                    grab: Point::new(p.x - rect.x, p.y - rect.y),
                                },
                                start: rect,
                            });
                        }
                    }
                    Hit::Resize(edge) => {
                        publish(shell, TileEvent::Focus(id));
                        state.drag = Some(Drag {
                            id,
                            mode: DragMode::Resize(edge),
                            start: rect,
                        });
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                let Some(pos) = cursor.position() else { return };
                if let Some((id, _, _)) = self.hit(area, local(b, pos)) {
                    publish(shell, TileEvent::Menu(id));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = state.drag.take() {
                    publish(shell, TileEvent::Release(drag.id));
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if let Some(drag) = state.drag {
            return match drag.mode {
                DragMode::Move { .. } => mouse::Interaction::Grabbing,
                DragMode::Resize(edge) => resize_interaction(edge),
            };
        }
        let b = layout.bounds();
        let area = tiles::Size::new(b.width, b.height);
        cursor
            .position()
            .and_then(|pos| self.hit(area, local(b, pos)))
            .map_or(mouse::Interaction::None, |(_, _, hit)| interaction_for(hit))
    }
}

impl<'a> From<TileLayer<'a>> for El<'a> {
    fn from(layer: TileLayer<'a>) -> Self {
        Element::new(layer)
    }
}

// ---- visuals -----------------------------------------------------------------------------

/// A stable avatar colour per person, readable under the theme's text.
pub fn avatar_color(id: u8, t: Tokens) -> Color {
    let h = fakert::hue_of(id) * 6.0;
    let (s, l) = (0.42_f32, 0.36_f32);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let col = Color::from_rgb(r + m, g + m, b + m);
    // Keep avatars legible with light text on dark themes and dark text on Daylight.
    if t.text.r > 0.5 {
        col
    } else {
        style::alpha(col, 1.0)
    }
}

fn disc<'a>(t: Tokens, p: &Participant, size: f32) -> El<'a> {
    container(
        txt(
            crate::room::initials(&p.name),
            (size * 0.4).max(10.0),
            Color::WHITE,
        )
        .font(style::bold()),
    )
    .center(size)
    .style(style::fill(avatar_color(p.id.0, t), size / 2.0))
    .into()
}

/// 1 px outline, or an accent ring that fades with the speaking level.
fn ring_style(t: Tokens, ring: f32, radius: f32) -> impl Fn(&iced::Theme) -> container::Style {
    move |_| {
        let rest = style::alpha(t.text, 0.16);
        let color = mix(rest, t.accent, ring);
        container::Style::default().border(
            Border::default()
                .color(color)
                .width(1.0 + ring)
                .rounded(radius),
        )
    }
}

fn mix(a: Color, b: Color, k: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * k,
        g: a.g + (b.g - a.g) * k,
        b: a.b + (b.b - a.b) * k,
        a: a.a + (b.a - a.a) * k,
    }
}

fn badge<'a>(t: Tokens, p: &Participant, size: f32) -> Vec<El<'a>> {
    let mut out: Vec<El<'a>> = Vec::new();
    if !p.mic_allowed {
        out.push(Icon::Lock.view(size, t.muted).into());
    }
    match p.media.mic {
        MicState::Live => {}
        _ => out.push(Icon::MicOff.view(size, t.text).into()),
    }
    if p.media.cam == CamState::Off && !p.you {
        out.push(Icon::CamOff.view(size, t.muted).into());
    }
    out
}

fn signal_icon(bars: u8) -> Icon {
    match bars {
        0 | 1 => Icon::Signal1,
        2 => Icon::Signal2,
        _ => Icon::Signal3,
    }
}

impl App {
    /// One floating camera tile: video (or an avatar while waiting), name scrim, badges,
    /// outline, speaking ring and the hover menu button.
    fn camera_tile<'a>(&'a self, t: Tokens, p: &'a Participant, hovered: bool) -> El<'a> {
        let id = p.id.0;
        let bed = container(space().width(Length::Fill).height(Length::Fill)).style(move |_| {
            container::Style::default()
                .background(Color::from_rgb(0.04, 0.04, 0.05))
                .border(Border::default().rounded(RADIUS))
                .shadow(Shadow {
                    color: style::alpha(Color::BLACK, 0.45),
                    offset: Vector::new(0.0, 5.0),
                    blur_radius: 16.0,
                })
        });
        // The host holds cameras back from a link that has no room for them: say so, and when
        // none are sent show the avatar rather than a frozen picture.
        let limited = p.cam_limit != kinora_core::rt::CamLimit::Full;
        let paused = !p.you && p.cam_limit == kinora_core::rt::CamLimit::Paused;
        let video: El<'a> = match self.rt.frame(id).filter(|_| !paused) {
            Some((frame, serial)) => shader(TileProgram {
                id: u32::from(id),
                frame: Some(frame.clone()),
                serial: *serial,
                corner_radius: RADIUS,
                mirror: p.you && self.rt.mirror,
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
            None => container(disc(t, p, 44.0)).center(Length::Fill).into(),
        };
        let mut name = row![].spacing(5).align_y(Alignment::Center);
        if p.you {
            // Always visible while transmitting.
            name = name.push(
                container(space().width(7).height(7))
                    .style(style::fill(Color::from_rgb(0.92, 0.26, 0.24), 3.5)),
            );
        }
        let label = if p.you {
            "You".to_owned()
        } else {
            p.name.clone()
        };
        name = name.push(
            txt(label, t.xs, t.text)
                .font(style::semibold())
                .wrapping(iced::widget::text::Wrapping::None),
        );
        for b in badge(t, p, 13.0) {
            name = name.push(b);
        }
        if !p.you && p.signal <= 1 {
            name = name.push(signal_icon(p.signal).view(13.0, t.danger));
        }
        let scrim_radius = border::bottom(RADIUS);
        let scrim = container(
            container(name)
                .padding([0, 8])
                .center_y(Length::Fill)
                .width(Length::Fill)
                .height(28)
                .clip(true),
        )
        .style(move |_| {
            let mut s = style::gradient(t.scrim_bottom, 0.45, true)(&iced::Theme::Dark);
            s.border = Border::default().rounded(scrim_radius);
            s
        })
        .width(Length::Fill);
        let scrim = container(scrim)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::End);
        let mut layers = stack![bed, video, scrim]
            .width(Length::Fill)
            .height(Length::Fill);
        if limited {
            let status = container(
                txt("Low bandwidth", t.xs, t.text).wrapping(iced::widget::text::Wrapping::None),
            )
            .padding([3, 5])
            .style(style::fill(style::alpha(Color::BLACK, 0.72), 5.0));
            layers = layers.push(
                container(status)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(6),
            );
        }
        if hovered {
            layers = layers.push(
                container(
                    container(Icon::More.view(18.0, t.text))
                        .center(24)
                        .style(style::fill(style::alpha(t.overlay, 0.8), 12.0)),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::End)
                .padding(Padding {
                    top: 6.0,
                    right: 6.0,
                    ..Padding::ZERO
                }),
            );
        }
        layers = layers.push(
            container(space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(ring_style(t, p.ring, RADIUS)),
        );
        layers.into()
    }

    /// An avatar chip: disc, name and state glyphs.
    fn avatar_chip<'a>(&'a self, t: Tokens, p: &'a Participant) -> El<'a> {
        let mut body = row![
            disc(t, p, 26.0),
            txt(p.name.as_str(), t.sm, t.text)
                .font(style::semibold())
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        for b in badge(t, p, 14.0) {
            body = body.push(b);
        }
        let ring = p.ring;
        container(
            container(body)
                .padding(Padding {
                    top: 4.0,
                    right: 10.0,
                    bottom: 4.0,
                    left: 5.0,
                })
                .center_y(Length::Fill)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(tiles::CHIP_W)
        .height(tiles::CHIP_H)
        .style(move |th| {
            let mut s = style::fill(style::alpha(t.overlay, 0.94), tiles::CHIP_H / 2.0)(th);
            s.border = Border::default()
                .color(mix(style::alpha(t.text, 0.16), t.accent, ring))
                .width(1.0 + ring)
                .rounded(tiles::CHIP_H / 2.0);
            s
        })
        .into()
    }

    /// The camera tiles and avatar chips over the whole app area. `None` when nothing shows.
    pub(super) fn tiles_layer(&self, t: Tokens) -> Option<El<'_>> {
        if !self.rt_tiles_visible() {
            return None;
        }
        let area = self.rt_area();
        let mut layers = stack![].width(Length::Fill).height(Length::Fill);
        let chips = self.rt.chip_ids();
        if !chips.is_empty() {
            let mut col = column![].spacing(6);
            for id in &chips {
                if let Some(p) = self.rt.part(*id) {
                    col = col.push(self.avatar_chip(t, p));
                }
            }
            let top = tiles::chip_rects(1, area)[0].y;
            layers = layers.push(
                container(col)
                    .padding(Padding {
                        left: tiles::INSET,
                        top,
                        ..Padding::ZERO
                    })
                    .width(Length::Fill)
                    .height(Length::Fill),
            );
        }
        let mut layer = TileLayer::new(style::alpha(t.accent, 0.7))
            .hover(self.rt.hover_tile, self.rt.sel)
            .guides(self.rt.guides.clone());
        for (id, n) in self.rt.tiles.norm_rects() {
            if let Some(p) = self.rt.part(id) {
                let hovered = self.rt.hover_tile == Some(id) || self.rt.sel == Some(id);
                layer = layer.push(id, n, self.camera_tile(t, p, hovered));
            }
        }
        layers = layers.push(layer);
        Some(layers.into())
    }

    /// Mini / PiP: a compact row of up to three speaking avatars and your mic and camera state.
    pub(super) fn mini_strip(&self, t: Tokens) -> Option<El<'_>> {
        if !self.rt_live() || !(self.frameless() && !self.fullscreen && !self.maximized) {
            return None;
        }
        if self.view != super::View::Player || self.chrome_alpha() <= 0.0 {
            return None;
        }
        let mut strip = row![].spacing(6).align_y(Alignment::Center);
        for p in self.rt.parts.iter().filter(|p| p.media.speaking).take(3) {
            strip = strip.push(disc(t, p, 26.0));
        }
        let me = self.rt.me();
        let pill = |icon: Icon, label: &'static str, on: bool| -> El<'_> {
            container(
                row![
                    icon.view(14.0, if on { t.accent } else { t.text }),
                    txt(label, t.xs, t.text)
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([3, 8])
            .style(style::fill(style::alpha(t.overlay, 0.9), 11.0))
            .into()
        };
        strip = strip.push(match me.media.mic {
            MicState::Live => pill(Icon::Mic, "Mic on", true),
            MicState::Muted => pill(Icon::MicOff, "Muted", false),
            MicState::Off => pill(Icon::MicOff, "Mic off", false),
        });
        if me.media.cam == CamState::On {
            strip = strip.push(pill(Icon::Cam, "Camera on", true));
        }
        Some(
            container(strip)
                .padding(Padding {
                    left: 72.0,
                    top: 14.0,
                    ..Padding::ZERO
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
        )
    }

    /// The per-person menu (volume, mute for me, hide camera, spotlight and host controls).
    pub(super) fn tile_menu_layer(&self, t: Tokens) -> Option<El<'_>> {
        if !self.rt_tiles_visible() {
            return None;
        }
        let id = self.rt.tile_menu?;
        let p = self.rt.part(id)?;
        let area = self.rt_area();
        let anchor = self
            .rt
            .tiles
            .rect(id, area)
            .unwrap_or_else(|| Rect::tile(area.w - 260.0, 80.0, 224.0));
        let mut items = column![].width(Length::Fill).spacing(2);
        let status = {
            let mut parts: Vec<&str> = Vec::new();
            if p.host {
                parts.push("Host");
            }
            parts.push(match p.media.mic {
                MicState::Live => "Mic on",
                MicState::Muted => "Muted",
                MicState::Off => "Mic off",
            });
            if p.media.cam == CamState::Off {
                parts.push("Camera off");
            }
            parts.join(" · ")
        };
        items = items.push(
            container(column![
                txt(if p.you { "You" } else { p.name.as_str() }, t.md, t.text).font(style::bold()),
                txt(status, t.xs, t.muted),
            ])
            .padding([6, 10]),
        );
        let msg = |m: RtMsg| Message::Rt(m);
        let act = |a: TileAct| Message::Rt(RtMsg::TileAct(id, a));
        let mut count = 2.0;
        if !p.you {
            items = items.push(
                row![
                    Icon::Speaker.view(20.0, t.text),
                    slider(0.0..=2.0, p.gain, move |g| msg(RtMsg::Gain(id, g)))
                        .step(0.01_f32)
                        .width(Length::Fill)
                        .style(style::volume(t)),
                    button(
                        container(
                            txt(format!("{:.0}%", p.gain * 100.0), t.sm, t.muted)
                                .width(40)
                                .align_x(Alignment::End)
                        )
                        .center_y(Length::Fill)
                    )
                    .padding(0)
                    .height(32)
                    .style(style::ghost(t))
                    .on_press(msg(RtMsg::GainReset(id))),
                ]
                .spacing(10)
                .padding([6, 10])
                .align_y(Alignment::Center),
            );
            count += 1.0;
            items = items.push(menu_item(
                t,
                Some(Icon::MicOff),
                "Mute for me",
                p.muted_local,
                false,
                act(TileAct::MuteLocal),
            ));
            items = items.push(menu_item(
                t,
                Some(if p.hide_cam { Icon::Eye } else { Icon::EyeOff }),
                if p.hide_cam {
                    "Show camera"
                } else {
                    "Hide camera for me"
                },
                p.hide_cam,
                false,
                act(TileAct::HideCam),
            ));
            count += 2.0;
        } else {
            items = items.push(menu_item(
                t,
                Some(Icon::Flip),
                "Mirror my view",
                self.rt.mirror,
                false,
                msg(RtMsg::Mirror(!self.rt.mirror)),
            ));
            items = items.push(menu_item(
                t,
                Some(Icon::EyeOff),
                "Hide my view",
                false,
                false,
                act(TileAct::HideSelf),
            ));
            count += 2.0;
        }
        let spot = self.rt.tiles.spotlighted() == Some(id);
        items = items.push(menu_item(
            t,
            Some(Icon::Spotlight),
            if spot { "Restore size" } else { "Spotlight" },
            spot,
            false,
            act(TileAct::Spotlight),
        ));
        items = items.push(menu_item(
            t,
            Some(Icon::Arrange),
            "Reset position",
            false,
            false,
            act(TileAct::Reset),
        ));
        count += 2.0;
        if self.rt.you_host() && !p.you {
            items = items.push(
                container(txt("Host controls", t.xs, t.muted).font(style::bold())).padding(
                    Padding {
                        top: 10.0,
                        right: 10.0,
                        bottom: 4.0,
                        left: 10.0,
                    },
                ),
            );
            items = items.push(menu_item_value(
                t,
                Some(Icon::Quality),
                "Limit camera quality",
                cam_tier_label(p.cam_cap),
                act(TileAct::LimitCam),
            ));
            items = items.push(menu_item(
                t,
                Some(Icon::CamOff),
                "Disable camera",
                !p.cam_allowed,
                false,
                act(TileAct::DisableCam),
            ));
            items = items.push(menu_item(
                t,
                Some(Icon::MicOff),
                "Disable microphone",
                !p.mic_allowed,
                false,
                act(TileAct::DisableMic),
            ));
            items = items.push(menu_item(
                t,
                Some(Icon::UserX),
                "Remove from room",
                false,
                true,
                act(TileAct::Remove),
            ));
            count += 5.0;
        }
        let width = 264.0_f32.min(area.w - 16.0);
        let height = 24.0 + count * 38.0;
        let x = (anchor.right() - width).clamp(8.0, (area.w - width - 8.0).max(8.0));
        let below = anchor.bottom() + 6.0;
        let y = if below + height <= area.h - 8.0 {
            below
        } else {
            (anchor.y - height - 6.0).max(8.0)
        };
        let catcher = mouse_area(space().width(Length::Fill).height(Length::Fill))
            .on_press(Message::Rt(RtMsg::CloseTileMenu))
            .on_right_press(Message::Rt(RtMsg::CloseTileMenu))
            .interaction(mouse::Interaction::Idle);
        let menu = mouse_area(
            container(items)
                .padding(8)
                .width(width)
                .style(style::popover(t)),
        )
        .on_press(Message::Noop)
        .interaction(mouse::Interaction::Idle);
        Some(
            stack![
                catcher,
                container(menu)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        left: x,
                        top: y,
                        ..Padding::ZERO
                    })
            ]
            .into(),
        )
    }
}

/// A 38 px menu row with a leading icon. `on` shows the accent check state; `danger` colours the
/// label for destructive actions.
pub(super) fn menu_item<'a>(
    t: Tokens,
    icon: Option<Icon>,
    label: impl Into<String>,
    on: bool,
    danger: bool,
    message: Message,
) -> El<'a> {
    let colour = if danger {
        t.danger
    } else if on {
        t.accent
    } else {
        t.text
    };
    let mut body = row![].spacing(10).align_y(Alignment::Center);
    if let Some(icon) = icon {
        body = body.push(icon.view(20.0, colour));
    }
    body = body.push(
        txt(label.into(), t.sm, colour)
            .width(Length::Fill)
            .wrapping(iced::widget::text::Wrapping::None),
    );
    if on {
        body = body.push(Icon::Check.view(16.0, t.accent));
    }
    button(container(body).center_y(Length::Fill))
        .width(Length::Fill)
        .height(38)
        .padding([0, 10])
        .style(style::ghost(t))
        .on_press(message)
        .into()
}

fn menu_item_value<'a>(
    t: Tokens,
    icon: Option<Icon>,
    label: &'a str,
    value: &'a str,
    message: Message,
) -> El<'a> {
    let mut body = row![].spacing(10).align_y(Alignment::Center);
    if let Some(icon) = icon {
        body = body.push(icon.view(20.0, t.text));
    }
    body = body
        .push(txt(label, t.sm, t.text).width(Length::Fill))
        .push(txt(value, t.sm, t.muted));
    button(container(body).center_y(Length::Fill))
        .width(Length::Fill)
        .height(38)
        .padding([0, 10])
        .style(style::ghost(t))
        .on_press(message)
        .into()
}
