//! Seek bar: canvas widget with track, buffered range, fill, chapter ticks, hover/drag thumb.

use iced::mouse;
use iced::widget::canvas::{self, Action, Frame, Geometry, Path};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme};

use crate::app::Message;
use crate::style::Tokens;

#[derive(Debug)]
pub struct Seek<'a> {
    pub t: Tokens,
    /// 0..=1
    pub pos: f32,
    pub buffered: f32,
    pub chapters: &'a [f32],
    pub hover: Option<f32>,
    pub enabled: bool,
}

#[derive(Debug, Default)]
pub struct SeekState {
    dragging: bool,
    hovering: bool,
}

fn frac(bounds: Rectangle, p: Point) -> f32 {
    let span = bounds.width - 12.0;
    if span <= 0.0 {
        return 0.0;
    }
    ((p.x - bounds.x - 6.0) / span).clamp(0.0, 1.0)
}

impl canvas::Program<Message> for Seek<'_> {
    type State = SeekState;

    fn update(
        &self,
        state: &mut SeekState,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        if !self.enabled {
            return None;
        }
        match event {
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let p = cursor.position_in(bounds)?;
                state.dragging = true;
                Some(Action::publish(Message::SeekStart(frac(bounds, Point::new(p.x + bounds.x, p.y)))).and_capture())
            }
            canvas::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if state.dragging {
                    return Some(Action::publish(Message::SeekDrag(frac(bounds, *position))).and_capture());
                }
                if cursor.is_over(bounds) {
                    state.hovering = true;
                    Some(Action::publish(Message::SeekHover(Some(frac(bounds, *position)))))
                } else if state.hovering {
                    state.hovering = false;
                    Some(Action::publish(Message::SeekHover(None)))
                } else {
                    None
                }
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.dragging => {
                state.dragging = false;
                let f = cursor.position().map(|p| frac(bounds, p)).unwrap_or(self.pos);
                Some(Action::publish(Message::SeekEnd(f)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &SeekState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let t = self.t;
        let (w, h) = (bounds.width, bounds.height);
        let cy = h / 2.0;
        let inset = 6.0; // room for the thumb at the ends
        let x0 = inset;
        let span = (w - 2.0 * inset).max(1.0);
        let bar = |f: &mut Frame, from: f32, to: f32, th: f32, col: Color| {
            let wd = ((to - from) * span).max(0.0);
            if wd > 0.0 {
                f.fill(
                    &Path::rounded_rectangle(
                        Point::new(x0 + from * span, cy - th / 2.0),
                        Size::new(wd, th),
                        (th / 2.0).into(),
                    ),
                    col,
                );
            }
        };
        bar(&mut f, 0.0, 1.0, 2.0, t.track);
        bar(&mut f, 0.0, self.buffered.clamp(0.0, 1.0), 3.0, t.buffer);
        bar(&mut f, 0.0, self.pos.clamp(0.0, 1.0), 4.0, t.fill);

        for &c in self.chapters {
            if c <= 0.001 || c >= 0.999 {
                continue;
            }
            let x = x0 + c * span;
            // solid backing so ticks read over every segment
            f.fill_rectangle(Point::new(x - 2.0, cy - 6.0), Size::new(4.0, 12.0), t.bg);
            f.fill_rectangle(Point::new(x - 1.0, cy - 5.0), Size::new(2.0, 10.0), t.text);
        }

        let active = state.dragging || state.hovering || self.hover.is_some();
        if active && self.enabled {
            if let Some(hv) = self.hover {
                f.fill_rectangle(Point::new(x0 + hv * span - 0.5, cy - 7.0), Size::new(1.0, 14.0), crate::style::alpha(t.text, 0.5));
            }
            f.fill(&Path::circle(Point::new(x0 + self.pos.clamp(0.0, 1.0) * span, cy), 6.0), t.fill);
        }
        vec![f.into_geometry()]
    }

    fn mouse_interaction(&self, _s: &SeekState, bounds: Rectangle, cursor: mouse::Cursor) -> mouse::Interaction {
        if self.enabled && cursor.is_over(bounds) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}
