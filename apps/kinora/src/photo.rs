//! Fit, zoom, rotate and pan a photo using the existing GPU image renderer.

use iced::advanced::{
    Clipboard, Layout, Shell, Widget, image, layout, renderer,
    widget::{Tree, tree},
};
use iced::widget::image::Handle;
use iced::{Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};

use crate::app::Message;

#[derive(Debug, Clone, Copy)]
pub struct PhotoTransform {
    pub zoom: f32,
    turns: u8,
}

impl Default for PhotoTransform {
    fn default() -> Self {
        Self { zoom: 1.0, turns: 0 }
    }
}

impl PhotoTransform {
    pub fn zoom_by(&mut self, factor: f32) {
        self.zoom = (self.zoom * factor).clamp(1.0, 16.0);
    }

    pub fn fit(&mut self) {
        self.zoom = 1.0;
    }

    pub fn rotate(&mut self) {
        self.turns = (self.turns + 1) % 4;
        self.fit();
    }

    pub fn size(self, (w, h): (u32, u32)) -> Size {
        if self.turns.is_multiple_of(2) { Size::new(w as f32, h as f32) } else { Size::new(h as f32, w as f32) }
    }

    pub fn fit_scale(self, pixels: (u32, u32), bounds: Size) -> f32 {
        let size = self.size(pixels);
        (bounds.width / size.width.max(1.0)).min(bounds.height / size.height.max(1.0))
    }
}

#[derive(Debug)]
pub struct Photo<'a> {
    pub handle: &'a Handle,
    pub pixels: (u32, u32),
    pub transform: PhotoTransform,
}

#[derive(Default)]
struct Pan {
    handle: Option<Handle>,
    offset: Vector,
    drag_from: Option<Point>,
}

impl Photo<'_> {
    fn offset_limit(&self, bounds: Rectangle) -> Vector {
        let size = self.transform.size(self.pixels);
        let scale = self.transform.fit_scale(self.pixels, bounds.size()) * self.transform.zoom;
        Vector::new(
            (size.width * scale - bounds.width).max(0.0) / 2.0,
            (size.height * scale - bounds.height).max(0.0) / 2.0,
        )
    }
}

impl Widget<Message, Theme, Renderer> for Photo<'_> {
    fn tag(&self) -> tree::Tag { tree::Tag::of::<Pan>() }
    fn state(&self) -> tree::State { tree::State::new(Pan { handle: Some(self.handle.clone()), ..Pan::default() }) }

    fn diff(&self, tree: &mut Tree) {
        let pan = tree.state.downcast_mut::<Pan>();
        if pan.handle.as_ref() != Some(self.handle) || self.transform.zoom == 1.0 {
            *pan = Pan { handle: Some(self.handle.clone()), ..Pan::default() };
        }
    }

    fn size(&self) -> Size<Length> { Size::new(Length::Fill, Length::Fill) }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn update(
        &mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor,
        _: &Renderer, _: &mut dyn Clipboard, shell: &mut Shell<'_, Message>, _: &Rectangle,
    ) {
        let pan = tree.state.downcast_mut::<Pan>();
        let bounds = layout.bounds();
        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let amount = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 48.0,
                }
                .clamp(-4.0, 4.0);
                let factor = 1.25_f32.powf(amount);
                let effective = (self.transform.zoom * factor).clamp(1.0, 16.0) / self.transform.zoom;
                if let Some(point) = cursor.position() {
                    let anchor = point - bounds.center();
                    pan.offset = anchor + (pan.offset - anchor) * effective;
                }
                shell.publish(Message::PhotoZoom(factor));
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if self.transform.zoom > 1.0 => {
                pan.drag_from = cursor.position_over(bounds);
                if pan.drag_from.is_none() {
                    return;
                }
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let Some(previous) = pan.drag_from.replace(*position) else {
                    pan.drag_from = None;
                    return;
                };
                let max = self.offset_limit(bounds);
                let next = pan.offset + (*position - previous);
                pan.offset = Vector::new(next.x.clamp(-max.x, max.x), next.y.clamp(-max.y, max.y));
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left) | mouse::Event::CursorLeft) => {
                if pan.drag_from.take().is_none() {
                    return;
                }
                shell.request_redraw();
            }
            _ => return,
        }
        shell.capture_event();
    }

    fn draw(&self, tree: &Tree, renderer: &mut Renderer, _: &Theme, _: &renderer::Style,
        layout: Layout<'_>, _: mouse::Cursor, viewport: &Rectangle) {
        use iced::advanced::{Renderer as _, image::Renderer as _};

        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else { return };
        let pan = tree.state.downcast_ref::<Pan>();
        let max = self.offset_limit(bounds);
        let scale = self.transform.fit_scale(self.pixels, bounds.size()) * self.transform.zoom;
        let (width, height) = (self.pixels.0 as f32 * scale, self.pixels.1 as f32 * scale);
        let image_bounds = Rectangle {
            x: bounds.center_x() - width / 2.0 + pan.offset.x.clamp(-max.x, max.x),
            y: bounds.center_y() - height / 2.0 + pan.offset.y.clamp(-max.y, max.y),
            width,
            height,
        };
        let rotation = f32::from(self.transform.turns) * std::f32::consts::FRAC_PI_2;
        renderer.with_layer(clip, |renderer| {
            renderer.draw_image(image::Image::from(self.handle).rotation(rotation), image_bounds, clip);
        });
    }

    fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, _: &Rectangle, _: &Renderer)
        -> mouse::Interaction {
        if tree.state.downcast_ref::<Pan>().drag_from.is_some() {
            mouse::Interaction::Grabbing
        } else if self.transform.zoom > 1.0 && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::None
        }
    }
}

impl<'a> From<Photo<'a>> for Element<'a, Message> {
    fn from(photo: Photo<'a>) -> Self { Self::new(photo) }
}
