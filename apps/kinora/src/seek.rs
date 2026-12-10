//! Allocation-free seek geometry and pointer/keyboard interaction.

use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Operation, Tree, operation::Focusable, tree},
};
use iced::keyboard::{Event as KeyEvent, Key, key::Named};
use iced::{Border, Color, Element, Event, Length, Rectangle, Renderer, Size, Theme, mouse};
use kinora_core::Micros;

use crate::app::Message;
use crate::style::Tokens;

#[derive(Debug)]
pub struct Seek<'a> {
    pub t: Tokens,
    pub pos: f32,
    pub buffered: f32,
    /// Watch Together guest: movie time already fetched from the host, sorted `(start, end)`.
    /// Drawn as a lighter segment of the track, behind the played part. Empty everywhere else.
    pub fetched: &'a [(Micros, Micros)],
    /// Chapter start times; drawn as splits in the bar (empty = one continuous bar).
    pub chapters: &'a [Micros],
    pub duration: Micros,
    pub keyboard: bool,
    /// A-B loop markers as fractions of the duration.
    pub markers: [Option<f32>; 2],
}

#[derive(Default)]
struct State {
    dragging: bool,
    hovering: bool,
    focused: bool,
}

impl Focusable for State {
    fn is_focused(&self) -> bool {
        self.focused
    }
    fn focus(&mut self) {
        self.focused = true;
    }
    fn unfocus(&mut self) {
        self.focused = false;
    }
}

fn fraction(bounds: Rectangle, x: f32) -> f32 {
    ((x - bounds.x) / bounds.width.max(1.0)).clamp(0.0, 1.0)
}

impl Widget<Message, Theme, Renderer> for Seek<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(16.0))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        let size = self.size();
        layout::Node::new(limits.resolve(size.width, size.height, Size::ZERO))
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _: &Renderer,
        operation: &mut dyn Operation,
    ) {
        if self.keyboard {
            operation.focusable(None, layout.bounds(), tree.state.downcast_mut::<State>());
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        let hover = cursor
            .position_over(bounds)
            .map(|point| fraction(bounds, point.x));
        let message = match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(pos) = hover else {
                    if state.focused {
                        state.unfocus();
                        shell.publish(Message::SeekFocus(false));
                    }
                    return;
                };
                state.dragging = true;
                shell.capture_event();
                Message::SeekStart(pos)
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if state.dragging => {
                shell.capture_event();
                Message::SeekDrag(fraction(bounds, position.x))
            }
            Event::Mouse(mouse::Event::CursorMoved { .. } | mouse::Event::CursorLeft) => {
                let over =
                    hover.is_some() && !matches!(event, Event::Mouse(mouse::Event::CursorLeft));
                if !over && !state.hovering {
                    return;
                }
                state.hovering = over;
                Message::SeekHover(hover.filter(|_| over))
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.dragging => {
                state.dragging = false;
                state.hovering = hover.is_some();
                shell.capture_event();
                let pos = cursor
                    .position()
                    .map_or(self.pos, |p| fraction(bounds, p.x));
                Message::SeekEnd(pos, hover)
            }
            Event::Keyboard(KeyEvent::KeyPressed { key, modifiers, .. }) if state.focused => {
                let step = if modifiers.shift() { 60 } else { 5 };
                let message = match key {
                    Key::Named(Named::ArrowLeft) => Message::SeekBy(-step),
                    Key::Named(Named::ArrowRight) => Message::SeekBy(step),
                    Key::Named(Named::Home) => Message::SeekEnd(0.0, None),
                    Key::Named(Named::End) => Message::SeekEnd(1.0, None),
                    _ => return,
                };
                shell.capture_event();
                message
            }
            _ => return,
        };
        shell.publish(message);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<State>();
        let active = cursor.is_over(bounds) || state.dragging;
        let height = if active { 5.0 } else { 3.0 };
        let y = bounds.center_y() - height / 2.0;
        let fill = |renderer: &mut Renderer, bounds: Rectangle, color: Color, border: Border| {
            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    border,
                    ..renderer::Quad::default()
                },
                color,
            );
        };
        let fetched_color = self.t.buffer;
        let played = self.pos.clamp(0.0, 1.0);
        let buffered = self.buffered.clamp(played, 1.0);
        let mut start = 0.0;
        let mut left_gap = 0.0;
        let duration = self.duration.max(1) as f64;
        let mut boundaries = self
            .chapters
            .iter()
            .map(|&start| (start as f64 / duration) as f32)
            .filter(|&chapter| chapter > 0.0 && chapter < 1.0)
            .chain(std::iter::once(1.0))
            .peekable();
        while let Some(end) = boundaries.next() {
            let next = *boundaries.peek().unwrap_or(&1.0);
            let right_gap = if end < 1.0 {
                2.0_f32.min((end - start).min(next - end) * bounds.width / 4.0)
            } else {
                0.0
            };
            let left = start * bounds.width + left_gap;
            let right = end * bounds.width - right_gap;
            let mut paint = |a: f32, b: f32, color: Color| {
                let x = (a * bounds.width).max(left);
                let width = (b * bounds.width).min(right) - x;
                if width > 0.0 {
                    fill(
                        renderer,
                        Rectangle {
                            x: bounds.x + x,
                            y,
                            width,
                            height,
                        },
                        color,
                        Border::default(),
                    );
                }
            };
            // Back to front: the empty track, what the guest already holds, what the decoder has
            // buffered, then the played part.
            paint(0.0, 1.0, self.t.track);
            for &(from, to) in self.fetched {
                let (from, to) = (
                    (from as f64 / duration) as f32,
                    (to as f64 / duration) as f32,
                );
                if to > start && from < end {
                    paint(from, to, fetched_color);
                }
            }
            paint(played, buffered, self.t.buffer);
            paint(0.0, played, self.t.fill);
            start = end;
            left_gap = right_gap;
        }

        let mark_h = 12.0;
        let mark_y = bounds.center_y() - mark_h / 2.0;
        if let [Some(a), Some(b)] = self.markers {
            let (x0, x1) = (bounds.x + a * bounds.width, bounds.x + b * bounds.width);
            fill(
                renderer,
                Rectangle {
                    x: x0,
                    y,
                    width: (x1 - x0).max(0.0),
                    height,
                },
                crate::style::alpha(self.t.accent, 0.55),
                Border::default(),
            );
        }
        for marker in self.markers.into_iter().flatten() {
            let x = (bounds.x + marker * bounds.width - 1.0)
                .clamp(bounds.x, bounds.x + bounds.width - 2.0);
            fill(
                renderer,
                Rectangle {
                    x,
                    y: mark_y,
                    width: 2.0,
                    height: mark_h,
                },
                self.t.accent,
                Border::default().rounded(1.0),
            );
        }
        if active {
            let x =
                bounds.x + (played * bounds.width).clamp(6.0, (bounds.width - 6.0).max(6.0)) - 6.0;
            let y = bounds.center_y() - 6.0;
            fill(
                renderer,
                Rectangle {
                    x,
                    y,
                    width: 12.0,
                    height: 12.0,
                },
                self.t.fill,
                Border::default().rounded(6.0),
            );
        }
        if state.focused && self.keyboard {
            fill(
                renderer,
                bounds,
                Color::TRANSPARENT,
                Border::default()
                    .color(self.t.focus)
                    .width(2.0)
                    .rounded(4.0),
            );
        }
    }

    fn mouse_interaction(
        &self,
        _: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
}

impl<'a> From<Seek<'a>> for Element<'a, Message> {
    fn from(seek: Seek<'a>) -> Self {
        Self::new(seek)
    }
}
