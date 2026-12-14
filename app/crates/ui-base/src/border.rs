//! Borders that take room in layout: `border_all(1.0, ..)` pushes the
//! content in by 1 pt on each side, so a bordered control is 2 pt wider and a
//! `border_b(1.0, ..)` row 1 pt taller than its content and padding. Rune's
//! `.border(..)` and `.border_sides(..)` take no room (rune/src/el/visuals/paint.rs,
//! `El::border`); `.border_layout()` makes them take it, as CSS does.
//!
//! Each call replaces the element's border, as Rune's do, so sides chained
//! (`border_t().border_b()`) are one call here (`border_y`, or
//! `border_edges`).

use rune::{Color, El};

pub trait Borders {
    /// `[top, right, bottom, left]` points.
    fn border_edges(self, widths: [f32; 4], color: Color) -> Self;

    /// All four sides.
    fn border_all(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([width; 4], color)
    }
    /// The top side.
    fn border_t(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([width, 0.0, 0.0, 0.0], color)
    }
    /// The right side.
    fn border_r(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([0.0, width, 0.0, 0.0], color)
    }
    /// The bottom side.
    fn border_b(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([0.0, 0.0, width, 0.0], color)
    }
    /// The left side.
    fn border_l(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([0.0, 0.0, 0.0, width], color)
    }
    /// The left and right sides.
    fn border_x(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([0.0, width, 0.0, width], color)
    }
    /// The top and bottom sides.
    fn border_y(self, width: f32, color: Color) -> Self
    where
        Self: Sized,
    {
        self.border_edges([width, 0.0, width, 0.0], color)
    }
}

impl Borders for El {
    fn border_edges(self, widths: [f32; 4], color: Color) -> Self {
        self.border_sides(widths, color).border_layout()
    }
}
