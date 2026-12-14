use glam::Vec2;

/// A box in window points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Rect {
    pub(crate) origin: Vec2,
    pub(crate) size: Vec2,
}
