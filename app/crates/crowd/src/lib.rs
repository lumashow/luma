//! The people in a venue.
//!
//! [`library`] is what every crowd is made from: bodies in their clothes and
//! dance clips that repeat on the beat. [`place`] finds everyone a spot,
//! `milling` moves them about it, and [`night`] decides what each of them does
//! to the music and to each other. A [`Person`] is one of them at one moment, everything the renderer needs to
//! draw them.

mod chance;
pub mod library;
mod milling;
mod near;
pub mod night;
pub mod place;
pub mod wardrobe;
mod ways;

use glam::Vec3;
use serde::Deserialize;

/// Colours a body's parts are painted from: skin, hair, clothes, shoes and
/// whatever they hold.
pub const COLORS: usize = 8;

/// What is on a cloth. The numbers are `crowd_cloth.wgsl`'s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pattern {
    #[default]
    Plain,
    /// Something small on the chest.
    Logo,
    /// Something small on the chest and large on the back.
    Print,
    /// Something large on the front.
    Graphic,
    Stripes,
    Check,
    TieDye,
    Camo,
    /// A team's shirt, with a number.
    Jersey,
    /// Faded in blotches.
    Washed,
    Floral,
    /// Worn pale where denim wears.
    Denim,
}

/// What one part of somebody is coloured.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cloth {
    /// Linear, as `ink` is.
    pub color: Vec3,
    /// What the pattern is drawn in.
    pub ink: Vec3,
    pub pattern: Pattern,
    /// Which of a pattern's many it is, 0 to 1.
    pub cut: f32,
}

impl Cloth {
    #[must_use]
    pub fn plain(color: Vec3) -> Self {
        Self {
            color,
            ..Self::default()
        }
    }
}

/// A clip at a moment of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Index into [`library::Library::clips`].
    pub clip: usize,
    /// Beats since the clip's first downbeat; it repeats.
    pub beat: f32,
    /// Danced left for right.
    pub mirrored: bool,
}

/// A thing somebody has in their right hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prop {
    Phone,
    Cup,
    GlowStick,
}

impl Prop {
    /// How many there are.
    pub const COUNT: usize = 3;
}

/// What a second clip takes over from the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limbs {
    LeftArm,
    RightArm,
    Arms,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Person {
    /// Between the feet, on the floor, world space.
    pub position: Vec3,
    /// Which way they face, radians counterclockwise from -Y.
    pub heading: f32,
    /// Times the height the bodies are modelled at.
    pub scale: f32,
    /// Index into [`library::Library::bodies`].
    pub body: usize,
    /// One for each of the body's parts.
    pub clothes: [Cloth; COLORS],
    pub dance: Motion,
    /// The dance they are changing to, and how far along the change is, 0 to 1.
    pub next: Option<(Motion, f32)>,
    /// Limbs that do something else, and how much of it, 0 to 1.
    pub limbs: Option<(Limbs, Motion, f32)>,
    pub holds: Option<Prop>,
    /// How big they dance: 1 is as it was captured.
    pub size: f32,
    /// Beats a minute they dance at now; loose hair trails by time, not beats.
    pub bpm: f32,
}
