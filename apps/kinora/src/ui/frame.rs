//! Resize grips for the frameless Mini layout. With no OS borders, an invisible ring of hit areas
//! around the window starts a native edge/corner resize (`window::drag_resize`).

use iced::mouse::Interaction;
use iced::widget::{container, mouse_area, stack};
use iced::window::Direction;
use iced::{Length, Padding, Rectangle, Size};

use super::{El, space};
use crate::app::{App, Message};

/// Thickness of the edge grips, in logical pixels.
const EDGE: f32 = 6.0;
/// Side of the square corner grips; corners win over edges where they overlap.
const CORNER: f32 = 14.0;

/// Every grip rectangle for a window of `size`, corners first so they take priority.
pub fn grips(size: Size) -> Vec<(Rectangle, Direction)> {
    let (w, h) = (size.width, size.height);
    let rect = |x, y, width, height| Rectangle {
        x,
        y,
        width,
        height,
    };
    let (cw, ch) = (CORNER.min(w / 2.0), CORNER.min(h / 2.0));
    vec![
        (rect(0.0, 0.0, cw, ch), Direction::NorthWest),
        (rect(w - cw, 0.0, cw, ch), Direction::NorthEast),
        (rect(0.0, h - ch, cw, ch), Direction::SouthWest),
        (rect(w - cw, h - ch, cw, ch), Direction::SouthEast),
        (rect(cw, 0.0, w - 2.0 * cw, EDGE), Direction::North),
        (rect(cw, h - EDGE, w - 2.0 * cw, EDGE), Direction::South),
        (rect(0.0, ch, EDGE, h - 2.0 * ch), Direction::West),
        (rect(w - EDGE, ch, EDGE, h - 2.0 * ch), Direction::East),
    ]
}

/// Which resize direction (if any) a point inside the window belongs to.
#[cfg(test)]
pub fn hit(point: iced::Point, size: Size) -> Option<Direction> {
    grips(size)
        .into_iter()
        .find(|(r, _)| r.contains(point))
        .map(|(_, d)| d)
}

fn interaction(direction: Direction) -> Interaction {
    match direction {
        Direction::North | Direction::South => Interaction::ResizingVertically,
        Direction::East | Direction::West => Interaction::ResizingHorizontally,
        Direction::NorthWest | Direction::SouthEast => Interaction::ResizingDiagonallyDown,
        Direction::NorthEast | Direction::SouthWest => Interaction::ResizingDiagonallyUp,
    }
}

impl App {
    /// Invisible resize handles on top of everything else; empty when the window has a frame.
    pub(super) fn resize_grips<'a>(&self) -> Option<El<'a>> {
        if !self.frameless() || self.fullscreen || self.maximized {
            return None;
        }
        let mut layers = stack![];
        for (r, direction) in grips(self.win_size) {
            let area = mouse_area(space().width(r.width).height(r.height))
                .on_press(Message::WinResize(direction))
                .interaction(interaction(direction));
            layers = layers.push(
                container(area)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: r.y,
                        left: r.x,
                        ..Padding::ZERO
                    }),
            );
        }
        Some(layers.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Point;

    const SIZE: Size = Size::new(800.0, 450.0);

    fn at(x: f32, y: f32) -> Option<&'static str> {
        hit(Point::new(x, y), SIZE).map(|d| match d {
            Direction::North => "North",
            Direction::South => "South",
            Direction::East => "East",
            Direction::West => "West",
            Direction::NorthEast => "NorthEast",
            Direction::NorthWest => "NorthWest",
            Direction::SouthEast => "SouthEast",
            Direction::SouthWest => "SouthWest",
        })
    }

    #[test]
    fn edges_resize_in_one_axis() {
        assert_eq!(at(400.0, 1.0), Some("North"));
        assert_eq!(at(400.0, 449.0), Some("South"));
        assert_eq!(at(1.0, 225.0), Some("West"));
        assert_eq!(at(799.0, 225.0), Some("East"));
    }

    #[test]
    fn corners_win_over_edges() {
        assert_eq!(at(1.0, 1.0), Some("NorthWest"));
        assert_eq!(at(10.0, 2.0), Some("NorthWest"));
        assert_eq!(at(799.0, 1.0), Some("NorthEast"));
        assert_eq!(at(1.0, 449.0), Some("SouthWest"));
        assert_eq!(at(799.0, 449.0), Some("SouthEast"));
        assert_eq!(at(790.0, 448.0), Some("SouthEast"));
    }

    #[test]
    fn interior_is_not_a_grip() {
        assert_eq!(at(400.0, 225.0), None);
        assert_eq!(at(EDGE + 1.0, 225.0), None);
        assert_eq!(at(400.0, EDGE + 1.0), None);
        assert_eq!(at(400.0, 450.0 - EDGE - 1.0), None);
    }

    #[test]
    fn grips_do_not_overlap_and_stay_inside() {
        let list = grips(SIZE);
        let bounds = Rectangle::with_size(SIZE);
        for (i, (a, _)) in list.iter().enumerate() {
            assert!(bounds.contains(Point::new(a.x, a.y)));
            assert!(a.x + a.width <= SIZE.width + 0.01 && a.y + a.height <= SIZE.height + 0.01);
            for (b, _) in &list[i + 1..] {
                assert!(a.intersection(b).is_none_or(|r| r.width * r.height < 0.01));
            }
        }
    }

    #[test]
    fn tiny_windows_still_get_all_grips() {
        let list = grips(Size::new(320.0, 180.0));
        assert_eq!(list.len(), 8);
        assert!(list.iter().all(|(r, _)| r.width > 0.0 && r.height > 0.0));
    }
}
