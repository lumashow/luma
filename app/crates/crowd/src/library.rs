//! The bodies and the clips, in the one file they ship as.
//!
//! `CRWD`, the header's length, a JSON [`Header`], then four arrays: vertices,
//! indices, joint rotations and hip positions. The arrays go to the GPU as they
//! are, so this module only finds its way round them.

use anyhow::Context;
use serde::Deserialize;

use crate::Prop;

/// Samples of a clip in one beat.
pub const FRAMES_PER_BEAT: f32 = 16.0;

/// One corner of a body, as the vertex shader reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    /// xyz, and how open to the sky the point is.
    pub normal: [i8; 4],
    pub joints: [u8; 4],
    pub weights: [u8; 4],
    /// Colour slot, roughness, glow, and the [`Prop`] it is part of as the
    /// shader numbers them, 0 for the person themselves.
    pub material: [u8; 4],
    /// Where it is on the body's [`Sheet`].
    pub uv: [u16; 2],
}

#[derive(Clone, Debug, Deserialize)]
pub struct Joint {
    pub name: String,
    /// The joint it hangs from, or -1.
    pub parent: i32,
    /// Where it turns, on a body standing at rest, metres.
    pub pivot: [f32; 3],
    /// For a finger, how it turns round each [`Prop`]: quaternions.
    pub grips: Option<[[f32; 4]; Prop::COUNT]>,
}

/// The music a dance belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    House,
    Techno,
    Bass,
    DrumAndBass,
    Melodic,
}

/// How someone is built, and whose moves they were captured from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Build {
    Woman,
    Man,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hand {
    Left,
    Right,
}

/// Who somebody who waits does it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waits {
    Alone,
    /// Talking to a friend.
    Together,
}

/// A part of a song people have moves of their own for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Moment {
    /// The drop is coming, and everybody knows.
    Build,
    /// It has just come.
    Drop,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Clip {
    pub name: String,
    pub beats: u32,
    /// The tempo it was danced at.
    pub bpm: f32,
    /// How much of a body's strength it takes, 0 standing to 1 going off.
    pub energy: f32,
    /// None for a move that goes with anything.
    #[serde(default)]
    pub styles: Vec<Style>,
    /// None for a move anybody would do.
    pub build: Option<Build>,
    /// Set for a way of standing about while nothing plays.
    #[serde(default)]
    pub waits: Option<Waits>,
    /// Set for a way of walking: how far it gets in a beat, metres. Its feet
    /// stay put only at that.
    #[serde(default)]
    pub travels: Option<f32>,
    /// The part of a song it is for, where it is for one.
    #[serde(default)]
    pub on: Option<Moment>,
    /// What a performer does, not a crowd.
    #[serde(default)]
    pub performs: bool,
    /// The hand it is about, when one arm can do it on top of another dance.
    pub hand: Option<Hand>,
    /// What that hand holds. Such a clip is only ever danced by the arm, or
    /// by all of somebody who waits.
    pub holds: Option<Prop>,
    pub first_frame: u32,
    /// The clip's mean pose is stored in the frame after them.
    pub frames: u32,
}

/// One level of detail's run of the index array.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Level {
    pub first_index: u32,
    pub index_count: u32,
    pub base_vertex: i32,
}

/// What a body's folds, seams and strands look like, two JPEGs of one size:
/// a tangent normal's x and y with the shade in the folds, and the square
/// root of what to multiply the colour by.
#[derive(Clone, Copy, Debug)]
pub struct Sheet {
    pub relief: &'static [u8],
    pub tint: &'static [u8],
}

/// A round part of a body: everything within `radius` of the line between its
/// ends.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Bulk {
    /// The joint it moves with.
    pub joint: usize,
    /// On a body standing at rest, metres.
    pub ends: [[f32; 3]; 2],
    pub radius: f32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Body {
    pub name: String,
    /// Finest first.
    pub levels: Vec<Level>,
    /// A few boxes that cast its shadow. Their normals mean nothing.
    pub shadow: Level,
    /// What its hair lies on.
    pub bulk: [Bulk; 6],
    pub build: Build,
    /// Index into [`Library::strands`]; its hair is on the body's own sheet
    /// without.
    pub strands: Option<usize>,
    /// Bytes of each of its sheet's images.
    sheet: [usize; 2],
}

#[derive(Debug, Deserialize)]
struct Header {
    joints: Vec<Joint>,
    clips: Vec<Clip>,
    bodies: Vec<Body>,
    /// Bytes of each hairstyle's images.
    strands: Vec<[usize; 2]>,
    /// Bytes of each array.
    bytes: [usize; 5],
}

pub struct Library {
    pub joints: Vec<Joint>,
    pub clips: Vec<Clip>,
    pub bodies: Vec<Body>,
    pub vertices: &'static [u8],
    pub indices: &'static [u8],
    /// For each frame, each joint's turn from its parent: a quaternion of
    /// four signed 16-bit fractions.
    pub rotations: &'static [u8],
    /// For each frame, where the hips are: three metres and a spare.
    pub hips: &'static [u8],
    /// One for each body.
    pub sheets: Vec<Sheet>,
    /// One for each hairstyle that is made of cards: where a body's sheet has
    /// the shade in its folds, these say how much of each place is hair.
    pub strands: Vec<Sheet>,
}

impl Clip {
    /// Whether it is danced to the beat; people wait and walk in their own
    /// time.
    #[must_use]
    pub fn is_danced(&self) -> bool {
        self.waits.is_none() && self.travels.is_none()
    }
}

impl Library {
    /// The library the app ships with, read once.
    pub fn shipped() -> &'static Self {
        static LIBRARY: std::sync::OnceLock<Library> = std::sync::OnceLock::new();
        LIBRARY.get_or_init(|| {
            Self::read(include_bytes!("../assets/crowd.bin"))
                .expect("the crowd library is embedded")
        })
    }

    pub fn read(file: &'static [u8]) -> anyhow::Result<Self> {
        let body = file.strip_prefix(b"CRWD").context("not a crowd library")?;
        let (length, body) = body
            .split_first_chunk::<4>()
            .context("the crowd library has no header")?;
        let length = u32::from_le_bytes(*length) as usize;
        let (header, mut rest) = body
            .split_at_checked(length)
            .context("the crowd library's header is cut short")?;
        let header: Header = serde_json::from_slice(header)?;
        let mut take = |bytes: usize| -> anyhow::Result<&'static [u8]> {
            let (array, after) = rest
                .split_at_checked(bytes)
                .context("the crowd library is cut short")?;
            rest = after;
            Ok(array)
        };
        let [vertices, indices, rotations, hips, _] = header.bytes;
        let arrays = [
            take(vertices)?,
            take(indices)?,
            take(rotations)?,
            take(hips)?,
        ];
        let mut sheet = |[relief, tint]: [usize; 2]| -> anyhow::Result<Sheet> {
            Ok(Sheet {
                relief: take(relief)?,
                tint: take(tint)?,
            })
        };
        let bodies = header.bodies.iter();
        let sheets = bodies
            .map(|body| sheet(body.sheet))
            .collect::<anyhow::Result<_>>()?;
        let strands = header
            .strands
            .iter()
            .map(|strands| sheet(*strands))
            .collect::<anyhow::Result<_>>()?;
        Ok(Self {
            vertices: arrays[0],
            indices: arrays[1],
            rotations: arrays[2],
            hips: arrays[3],
            sheets,
            strands,
            joints: header.joints,
            clips: header.clips,
            bodies: header.bodies,
        })
    }

    #[must_use]
    pub fn joint(&self, name: &str) -> Option<usize> {
        self.joints.iter().position(|joint| joint.name == name)
    }

    #[must_use]
    pub fn clip(&self, name: &str) -> Option<usize> {
        self.clips.iter().position(|clip| clip.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_index_in_the_shipped_library_is_in_range() {
        let library = Library::shipped();
        let vertices = library.vertices.len() / std::mem::size_of::<Vertex>();
        let joints = library.joints.len();
        let indices: Vec<u32> = bytemuck::pod_collect_to_vec(library.indices);
        for (i, joint) in library.joints.iter().enumerate() {
            assert!(
                joint.parent < i as i32,
                "{} comes before its parent",
                joint.name
            );
        }
        for body in &library.bodies {
            for level in body.levels.iter().chain([&body.shadow]) {
                let run = &indices[level.first_index as usize..][..level.index_count as usize];
                assert!(run
                    .iter()
                    .all(|i| ((*i as i32 + level.base_vertex) as usize) < vertices));
            }
        }
        let frames = library.rotations.len() / 8 / joints;
        assert_eq!(frames, library.hips.len() / 16);
        for clip in &library.clips {
            assert_eq!(clip.frames as f32, clip.beats as f32 * FRAMES_PER_BEAT);
            assert!((clip.first_frame + clip.frames) < frames as u32);
        }
    }

    /// A normal of no length lights as no number, which glare spreads.
    #[test]
    fn every_normal_points_somewhere() {
        let vertices: Vec<Vertex> = bytemuck::pod_collect_to_vec(Library::shipped().vertices);
        for vertex in vertices {
            let [x, y, z, _] = vertex.normal.map(f32::from);
            assert!(glam::Vec3::new(x, y, z).length() > 100.0);
        }
    }

    #[test]
    fn a_clip_ends_where_it_starts() {
        // The step across the seam is one of the clip's own steps. A clip starts
        // on its downbeat, often its quickest, so it may be a little the largest.
        let library = Library::shipped();
        let joints = library.joints.len();
        let rotations: Vec<[i16; 4]> = bytemuck::pod_collect_to_vec(library.rotations);
        let turn = |a: usize, b: usize| {
            (0..joints)
                .map(|j| {
                    let (a, b) = (rotations[a * joints + j], rotations[b * joints + j]);
                    let dot: f32 = (0..4)
                        .map(|k| f32::from(a[k]) / 32767.0 * f32::from(b[k]) / 32767.0)
                        .sum();
                    1.0 - dot.abs().min(1.0)
                })
                .fold(0.0, f32::max)
        };
        for clip in &library.clips {
            let (first, count) = (clip.first_frame as usize, clip.frames as usize);
            let inside = (1..count)
                .map(|i| turn(first + i - 1, first + i))
                .fold(0.0, f32::max);
            let seam = turn(first + count - 1, first);
            // Of `1 - cos`, which goes as the angle squared: a fifth more turn.
            assert!(seam <= 1.44 * inside, "{}", clip.name);
        }
    }
}
