//! Photo viewer: the zoom/pan widget (this file) and the state machine behind it (`state`).
//!
//! Scale is always expressed relative to the photo's *original* pixels, so swapping the texture
//! (EXIF preview -> display-size decode -> full decode) never changes what is on screen.

use iced::advanced::{
    Clipboard, Layout, Shell, Widget, image, layout,
    mouse::click,
    renderer,
    widget::{Tree, tree},
};
use iced::widget::image::Handle;
use iced::{
    Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector, mouse, window,
};

mod anim;
mod clip;
mod state;

pub use state::{Msg, PhotoState, STRIDE};

/// How the photo is sized in its viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Whole photo visible (never upscaled past 1:1).
    Fit,
    /// Viewport covered completely.
    Fill,
    /// One photo pixel per logical pixel.
    Actual,
    /// Explicit scale (from wheel / buttons).
    Custom(f32),
}

/// View parameters owned by the app; the widget keeps only pan offset and in-flight zoom.
#[derive(Debug, Clone, Copy)]
pub struct ViewState {
    pub mode: Mode,
    /// Bumped whenever the app (not the widget) changes the view: resets pan.
    pub epoch: u32,
    /// Quarter turns clockwise applied on top of the EXIF orientation.
    pub turns: u8,
    /// Effective scale last reported by the widget (for the zoom label).
    pub shown: f32,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            mode: Mode::Fit,
            epoch: 0,
            turns: 0,
            shown: 1.0,
        }
    }
}

impl ViewState {
    pub fn set(&mut self, mode: Mode) {
        self.mode = mode;
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub fn reset(&mut self) {
        self.turns = 0;
        self.set(Mode::Fit);
    }

    pub fn cycle(&mut self) {
        self.set(match self.mode {
            Mode::Fit => Mode::Fill,
            Mode::Fill => Mode::Actual,
            Mode::Actual | Mode::Custom(_) => Mode::Fit,
        });
    }

    pub fn rotate(&mut self, clockwise: bool) {
        self.turns = (self.turns + if clockwise { 1 } else { 3 }) % 4;
        self.set(Mode::Fit);
    }

    pub fn zoom_step(&mut self, factor: f32) {
        self.set(Mode::Custom(
            (self.shown * factor).clamp(MIN_SCALE, MAX_SCALE),
        ));
    }

    /// Label for the header zoom button, e.g. `Fit · 17%`.
    pub fn label(&self) -> String {
        let percent = self.shown * 100.0;
        match self.mode {
            Mode::Fit => format!("Fit · {percent:.0}%"),
            Mode::Fill => format!("Fill · {percent:.0}%"),
            Mode::Actual => "100%".to_owned(),
            Mode::Custom(_) => format!("{percent:.0}%"),
        }
    }
}

const MIN_SCALE: f32 = 0.01;
const MAX_SCALE: f32 = 48.0;

fn rotated(pixels: (u32, u32), turns: u8) -> Size {
    let (w, h) = (pixels.0.max(1) as f32, pixels.1.max(1) as f32);
    if turns.is_multiple_of(2) {
        Size::new(w, h)
    } else {
        Size::new(h, w)
    }
}

/// Scale that makes the whole (rotated) photo fit `bounds`, without the 1:1 cap.
fn contain(pixels: (u32, u32), turns: u8, bounds: Size) -> f32 {
    let s = rotated(pixels, turns);
    (bounds.width / s.width).min(bounds.height / s.height)
}

fn scale_for(mode: Mode, pixels: (u32, u32), turns: u8, bounds: Size) -> f32 {
    let s = rotated(pixels, turns);
    match mode {
        Mode::Fit => contain(pixels, turns, bounds).min(1.0),
        Mode::Fill => (bounds.width / s.width).max(bounds.height / s.height),
        Mode::Actual => 1.0,
        Mode::Custom(v) => v,
    }
    .clamp(MIN_SCALE, MAX_SCALE)
}

#[derive(Debug)]
pub struct Photo<'a> {
    pub handle: &'a Handle,
    /// Original photo size after EXIF orientation.
    pub pixels: (u32, u32),
    pub view: ViewState,
}

#[derive(Default)]
struct Pan {
    epoch: u32,
    custom: Option<f32>,
    offset: Vector,
    drag_from: Option<Point>,
    reported: f32,
    last_click: Option<click::Click>,
}

impl Photo<'_> {
    fn scale(&self, pan: &Pan, bounds: Size) -> f32 {
        pan.custom
            .unwrap_or_else(|| scale_for(self.view.mode, self.pixels, self.view.turns, bounds))
    }

    fn limit(&self, scale: f32, bounds: Size) -> Vector {
        let s = rotated(self.pixels, self.view.turns);
        Vector::new(
            (s.width * scale - bounds.width).max(0.0) / 2.0,
            (s.height * scale - bounds.height).max(0.0) / 2.0,
        )
    }

    fn sync(&self, pan: &mut Pan) {
        if pan.epoch != self.view.epoch {
            *pan = Pan {
                epoch: self.view.epoch,
                reported: pan.reported,
                last_click: pan.last_click,
                ..Pan::default()
            };
        }
    }
}

impl Widget<crate::app::Message, Theme, Renderer> for Photo<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Pan>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Pan {
            epoch: self.view.epoch,
            ..Pan::default()
        })
    }

    fn diff(&self, tree: &mut Tree) {
        self.sync(tree.state.downcast_mut::<Pan>());
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, crate::app::Message>,
        _: &Rectangle,
    ) {
        use crate::app::Message;
        let pan = tree.state.downcast_mut::<Pan>();
        self.sync(pan);
        let bounds = layout.bounds();
        match event {
            Event::Window(window::Event::RedrawRequested(_)) => {
                let scale = self.scale(pan, bounds.size());
                if (scale - pan.reported).abs() > 1e-4 {
                    pan.reported = scale;
                    shell.publish(Message::Photo(Msg::Scale(scale)));
                }
                return;
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let amount = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 48.0,
                }
                .clamp(-4.0, 4.0);
                let old = self.scale(pan, bounds.size());
                let lo =
                    (contain(self.pixels, self.view.turns, bounds.size()) * 0.25).max(MIN_SCALE);
                let new = (old * 1.2_f32.powf(amount)).clamp(lo.min(old), MAX_SCALE);
                if let Some(point) = cursor.position() {
                    // Keep the photo point under the cursor fixed.
                    let anchor = point - bounds.center();
                    let k = new / old;
                    let next = anchor + (pan.offset - anchor) * k;
                    let max = self.limit(new, bounds.size());
                    pan.offset =
                        Vector::new(next.x.clamp(-max.x, max.x), next.y.clamp(-max.y, max.y));
                }
                pan.custom = Some(new);
                pan.reported = new;
                shell.publish(Message::Photo(Msg::Zoomed(new)));
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(point) = cursor.position_over(bounds) else {
                    return;
                };
                let click = click::Click::new(point, mouse::Button::Left, pan.last_click);
                pan.last_click = Some(click);
                if click.kind() == click::Kind::Double {
                    shell.publish(Message::Photo(Msg::ToggleActual));
                    shell.capture_event();
                    return;
                }
                let scale = self.scale(pan, bounds.size());
                let max = self.limit(scale, bounds.size());
                if max.x > 0.0 || max.y > 0.0 {
                    pan.drag_from = Some(point);
                    shell.publish(Message::Photo(Msg::Interact));
                    shell.request_redraw();
                } else {
                    return;
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let Some(previous) = pan.drag_from.replace(*position) else {
                    pan.drag_from = None;
                    return;
                };
                let max = self.limit(self.scale(pan, bounds.size()), bounds.size());
                let next = pan.offset + (*position - previous);
                pan.offset = Vector::new(next.x.clamp(-max.x, max.x), next.y.clamp(-max.y, max.y));
                shell.request_redraw();
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left) | mouse::Event::CursorLeft,
            ) => {
                if pan.drag_from.take().is_none() {
                    return;
                }
                shell.request_redraw();
            }
            _ => return,
        }
        shell.capture_event();
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::{Renderer as _, image::Renderer as _};

        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        let pan = tree.state.downcast_ref::<Pan>();
        let scale = if pan.epoch == self.view.epoch {
            self.scale(pan, bounds.size())
        } else {
            scale_for(self.view.mode, self.pixels, self.view.turns, bounds.size())
        };
        let offset = if pan.epoch == self.view.epoch {
            pan.offset
        } else {
            Vector::ZERO
        };
        let max = self.limit(scale, bounds.size());
        let (width, height) = (
            self.pixels.0.max(1) as f32 * scale,
            self.pixels.1.max(1) as f32 * scale,
        );
        let image_bounds = Rectangle {
            x: bounds.center_x() - width / 2.0 + offset.x.clamp(-max.x, max.x),
            y: bounds.center_y() - height / 2.0 + offset.y.clamp(-max.y, max.y),
            width,
            height,
        };
        let rotation = f32::from(self.view.turns) * std::f32::consts::FRAC_PI_2;
        // Pixel art / icons stay crisp when magnified a lot.
        let filter = if scale >= 4.0 {
            image::FilterMethod::Nearest
        } else {
            image::FilterMethod::Linear
        };
        renderer.with_layer(clip, |renderer| {
            renderer.draw_image(
                image::Image::from(self.handle)
                    .rotation(rotation)
                    .filter_method(filter),
                image_bounds,
                clip,
            );
        });
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        let pan = tree.state.downcast_ref::<Pan>();
        if pan.drag_from.is_some() {
            mouse::Interaction::Grabbing
        } else if cursor.is_over(layout.bounds()) {
            let bounds = layout.bounds().size();
            let max = self.limit(self.scale(pan, bounds), bounds);
            if max.x > 0.0 || max.y > 0.0 {
                mouse::Interaction::Grab
            } else {
                mouse::Interaction::None
            }
        } else {
            mouse::Interaction::None
        }
    }
}

impl<'a> From<Photo<'a>> for Element<'a, crate::app::Message> {
    fn from(photo: Photo<'a>) -> Self {
        Self::new(photo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_scale_as_expected() {
        let b = Size::new(1000.0, 500.0);
        // 2000x1000 photo: fit = 0.5, fill = 0.5 (same aspect), actual = 1.
        assert!((scale_for(Mode::Fit, (2000, 1000), 0, b) - 0.5).abs() < 1e-6);
        assert!((scale_for(Mode::Actual, (2000, 1000), 0, b) - 1.0).abs() < 1e-6);
        // Square photo: fit uses height, fill uses width.
        assert!((scale_for(Mode::Fit, (1000, 1000), 0, b) - 0.5).abs() < 1e-6);
        assert!((scale_for(Mode::Fill, (1000, 1000), 0, b) - 1.0).abs() < 1e-6);
        // Quarter turn swaps the axes.
        assert!((scale_for(Mode::Fit, (2000, 1000), 1, b) - 0.25).abs() < 1e-6);
        // Small photos are never upscaled by Fit.
        assert!((scale_for(Mode::Fit, (100, 50), 0, b) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cycle_and_rotate() {
        let mut v = ViewState::default();
        v.cycle();
        assert_eq!(v.mode, Mode::Fill);
        v.cycle();
        assert_eq!(v.mode, Mode::Actual);
        v.cycle();
        assert_eq!(v.mode, Mode::Fit);
        v.rotate(false);
        assert_eq!(v.turns, 3);
        v.rotate(true);
        v.rotate(true);
        assert_eq!(v.turns, 1);
        let g = v.epoch;
        v.zoom_step(2.0);
        assert!(v.epoch != g && matches!(v.mode, Mode::Custom(_)));
    }
}
