//! Where a page is drawn in the room the pane has, and which point of the
//! page a point of that room is.

/// A page's picture on screen. Lengths are the window's logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placement {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Logical pixels to one CSS pixel.
    pub scale: f32,
}

impl Placement {
    /// A page of `page` CSS pixels in the middle of `room`, whole and never
    /// larger than life: enlarging a phone's page would only blur it.
    pub fn fit(room: (f32, f32), page: (f32, f32)) -> Option<Self> {
        if room.0 < 1. || room.1 < 1. || page.0 < 1. || page.1 < 1. {
            return None;
        }
        let scale = (room.0 / page.0).min(room.1 / page.1).min(1.);
        let (width, height) = (page.0 * scale, page.1 * scale);
        Some(Self {
            x: (room.0 - width) / 2.,
            y: (room.1 - height) / 2.,
            width,
            height,
            scale,
        })
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    /// The page's CSS pixel under a point of the room, kept on the page: a
    /// drag goes on when the pointer leaves it.
    pub fn to_page(&self, x: f32, y: f32) -> (f32, f32) {
        let last = |length: f32| (length / self.scale - 1.).max(0.);
        (
            ((x - self.x) / self.scale).clamp(0., last(self.width)),
            ((y - self.y) / self.scale).clamp(0., last(self.height)),
        )
    }

    /// Where in the room a CSS pixel of the page is.
    pub fn from_page(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.y + y * self.scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_page_is_scaled_and_centered() {
        let at = Placement::fit((640., 800.), (1280., 800.)).unwrap();
        assert_eq!((at.x, at.y, at.width, at.height), (0., 200., 640., 400.));
        assert_eq!(at.scale, 0.5);
        assert_eq!(at.to_page(320., 400.), (640., 400.));
        assert_eq!(at.from_page(640., 400.), (320., 400.));
        assert!(!at.contains(320., 100.));
        // Off the page, a drag stays on its edge.
        assert_eq!(at.to_page(-50., 900.), (0., 799.));
    }

    #[test]
    fn a_small_page_is_not_enlarged() {
        let at = Placement::fit((1000., 1000.), (390., 844.)).unwrap();
        assert_eq!(at.scale, 1.);
        assert_eq!((at.x, at.y), (305., 78.));
        assert_eq!(at.to_page(305., 78.), (0., 0.));
    }

    #[test]
    fn no_room_draws_nothing() {
        assert_eq!(Placement::fit((0., 10.), (10., 10.)), None);
        assert_eq!(Placement::fit((10., 10.), (0., 10.)), None);
    }
}
