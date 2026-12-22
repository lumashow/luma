//! Draws the people of a [`Frame`] (`luma_crowd`).
//!
//! They are not [`Frame::draws`]: a draw that moves makes every fixture's
//! shadow map and the bounced light stale, and a crowd always moves. They are
//! drawn on top of the scene's own passes instead.
//!
//! Each frame the CPU picks who is in view and how finely to draw them
//! ([`plan`]); one compute pass bends everybody's skeleton; each pass that
//! wants them then draws one instanced run for each body and level.
//!
//! - **Shadows**: they are drawn into the fixtures' shadow maps, which the
//!   surfaces, the haze and the bounce all read. Only a few maps a frame are
//!   drawn again for the crowd's sake (`QualityBudget::crowd_shadow_redraws`),
//!   the ones that matter most and have waited longest first.
//! - **Fixtures**: another compute pass finds each person's light once
//!   (`crowd_light.wgsl`), and their pixels read it.
//! - **Bounce**: they take it from the air like anything small, and send
//!   what lands on them back through the floor they stand on.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3};
use luma_crowd::library::{FRAMES_PER_BEAT, Library, Sheet, Vertex};
use luma_crowd::night::{Night, VENUE_SEED};
use luma_crowd::place::{Blocked, Decks, Floor};
use luma_crowd::{COLORS, Limbs, Motion, Person, Prop};
use luma_scene::audience::{Audience, DressCode};

use luma_scene::coords::{three_pose_from_data, three_to_world_basis};

use crate::frame::{Camera, Frame};
use crate::gpu::{binding, depth_state, storage_entry, texture_entry, uniform_entry};
use crate::scene_desc::Piece;

/// Lengths loose hair bends in, each a joint of its own after the body's.
const HAIR: usize = 3;
/// How long each length trails the one above, seconds.
const HAIR_LAG_S: f32 = 0.07;
/// Every body stands inside this, whatever it is doing, metres round its hips.
const REACH_M: f32 = 1.3;
const HIPS_M: f32 = 1.0;
/// The squares people are grouped by to find whose shadows a cone casts.
const HUDDLE_M: f32 = 3.0;
/// How close to the camera nobody is drawn, metres.
const ROOM_M: f32 = 0.3;
/// How tall a person is drawn, in pixels, for each level after the first to
/// take over: where its triangles come to a pixel or two across.
const LEVEL_PIXELS: [f32; 3] = [420.0, 190.0, 80.0];

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct GpuPerson {
    place: [f32; 4],
    dance: [u32; 4],
    next: [u32; 4],
    limbs: [u32; 4],
    mix: [f32; 4],
    more: [f32; 4],
    colors: [[f32; 4]; COLORS],
    inks: [[f32; 4]; COLORS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct GpuJoint {
    pivot: [f32; 4],
    parent: i32,
    mirror: u32,
    limbs: u32,
    pad: u32,
    grips: [[f32; 4]; Prop::COUNT],
}

/// People who share a body and a level.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Run {
    indices: Range<u32>,
    base_vertex: i32,
    people: Range<u32>,
}

fn motion(library: &Library, motion: &Motion) -> [u32; 4] {
    let clip = &library.clips[motion.clip];
    let frame = (motion.beat * FRAMES_PER_BEAT).rem_euclid(clip.frames as f32);
    [
        clip.first_frame,
        clip.frames,
        u32::from(motion.mirrored),
        frame.to_bits(),
    ]
}

fn limb_bits(limbs: Limbs) -> u32 {
    match limbs {
        Limbs::LeftArm => 1,
        Limbs::RightArm => 2,
        Limbs::Arms => 3,
    }
}

impl Frame {
    /// The triangles of everything standing in the venue: its pieces and its
    /// fixtures, not its ground or walls.
    fn solids(&self) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        self.draws
            .iter()
            .filter(|draw| draw.editor_object.is_some())
            .flat_map(|draw| {
                let mesh = &self.meshes[draw.mesh];
                mesh.indices.chunks_exact(3).map(|corners| {
                    [0, 1, 2].map(|i| {
                        let position = mesh.vertices[corners[i] as usize].position;
                        draw.model.transform_point3(position.into())
                    })
                })
            })
    }

    /// Where on a floor of this height nobody can stand.
    #[must_use]
    pub fn blocked(&self, height: f32) -> Blocked {
        Blocked::by(
            self.solids()
                .map(|solid| solid.map(|p| p - Vec3::Z * height)),
        )
    }

    /// Where somebody plays, by the gear that stands in the venue: a booth, or
    /// players and mixers side by side.
    #[must_use]
    pub fn decks(&self, pieces: &[Piece]) -> Vec<Decks> {
        /// From the middle of a booth, and of a unit, to who stands at it.
        const BOOTH_M: f32 = 0.82;
        const UNIT_M: f32 = 0.5;
        /// Units this close are played by one person.
        const REACH_M: f32 = 1.6;
        // Each with how high its player's feet can be.
        let mut found: Vec<(Vec3, Vec2)> = Vec::new();
        let mut units: Vec<(Vec3, Vec2, f32)> = Vec::new();
        for piece in pieces {
            let turned = Mat4::from_mat3(three_to_world_basis())
                * three_pose_from_data(piece.pos, piece.rot);
            let (at, front) = (
                turned.transform_point3(Vec3::ZERO),
                turned.transform_vector3(Vec3::Z).truncate(),
            );
            let front = front.normalize_or(Vec2::Y);
            match piece.kind.as_str() {
                "dj_booth" => {
                    found.push((at - front.extend(0.0) * BOOTH_M + Vec3::Z * 0.3, front));
                }
                // A unit's own front is where its player stands.
                "cdj" | "mixer" => {
                    let with = units.iter_mut().find(|(sum, house, count)| {
                        (*sum / *count).distance(at) < REACH_M && house.dot(-front) > 0.0
                    });
                    match with {
                        Some((sum, house, count)) => {
                            *sum += at;
                            *house -= front;
                            *count += 1.0;
                        }
                        None => units.push((at, -front, 1.0)),
                    }
                }
                _ => {}
            }
        }
        let booths = found.len();
        for (sum, house, count) in units {
            let house = house.normalize_or(Vec2::Y);
            let at = sum / count - house.extend(0.0) * UNIT_M;
            // More gear at a booth is played by whoever plays there.
            let booth = |(player, _): &(Vec3, Vec2)| player.distance(at) < REACH_M;
            if !found[..booths].iter().any(booth) {
                found.push((at - Vec3::Z * 0.4, house));
            }
        }
        found
            .into_iter()
            .map(|(at, house)| Decks {
                at: at.with_z(self.top_under(at)),
                heading: house.x.atan2(-house.y),
            })
            .collect()
    }

    /// The highest thing to stand on under a point; the ground when there is
    /// none.
    fn top_under(&self, at: Vec3) -> f32 {
        let p = at.truncate();
        self.solids()
            .filter_map(|corners| {
                let [a, b, c] = corners.map(Vec3::truncate);
                let area = (b - a).perp_dot(c - a);
                let (u, v) = (
                    (p - a).perp_dot(c - a) / area,
                    (b - a).perp_dot(p - a) / area,
                );
                // Upright triangles have no area from above.
                let over = area.abs() > 1e-6 && u >= 0.0 && v >= 0.0 && u + v <= 1.0;
                let [a, b, c] = corners.map(|corner| corner.z);
                over.then(|| a + (b - a) * u + (c - a) * v)
            })
            .filter(|top| *top <= at.z)
            .fold(0.0, f32::max)
    }

    /// The floors `count` of `audience` stand on: the areas somebody drew, or
    /// the open floor before the stage. Each came to see who plays nearest to
    /// it.
    #[must_use]
    pub fn floors(&self, audience: &Audience, decks: &[Decks], count: usize) -> Vec<Floor> {
        let usual = DressCode::usual(self.sky.is_some());
        let (dress, phones) = (audience.dress.unwrap_or(usual), audience.phones);
        let areas = &audience.areas;
        let mut open = self.floor_before_stage(dress, phones as f32, count);
        let nearest = |outline: &[Vec2], or: Vec2| {
            let middle = outline.iter().sum::<Vec2>() / outline.len().max(1) as f32;
            let players = decks.iter().map(|decks| decks.at.truncate());
            players
                .min_by(|a, b| a.distance(middle).total_cmp(&b.distance(middle)))
                .unwrap_or(or)
        };
        open.front = nearest(&open.outline, open.front);
        if areas.is_empty() {
            return vec![open];
        }
        areas
            .iter()
            .map(|placed| {
                let outline: Vec<Vec2> =
                    placed.area.outline.iter().map(|at| at.as_vec2()).collect();
                (nearest(&outline, open.front), outline, placed)
            })
            .map(|(front, outline, placed)| Floor {
                outline,
                blocked: if placed.height == 0.0 {
                    open.blocked.clone()
                } else {
                    self.blocked(placed.height as f32)
                },
                height: placed.height as f32,
                density: placed.area.density as f32,
                dress: placed.area.dress.unwrap_or(dress),
                phones: placed.area.phones.unwrap_or(phones) as f32,
                front,
                room: open.room,
            })
            .collect()
    }

    /// `count` of `audience` as they stand about before there is any music.
    #[must_use]
    pub fn waiting(&self, audience: &Audience, pieces: &[Piece], count: usize) -> Vec<Person> {
        let decks = self.decks(pieces);
        let floors = self.floors(audience, &decks, count);
        Night::new(&floors, &decks, count, VENUE_SEED)
            .people()
            .collect()
    }

    fn floor_before_stage(&self, dress: DressCode, phones: f32, count: usize) -> Floor {
        let (low, high) = self.solids().flatten().fold(
            (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
            |(low, high), p| (low.min(p.truncate()), high.max(p.truncate())),
        );
        let rig = if low.x <= high.x {
            (low, high)
        } else {
            (Vec2::ZERO, Vec2::ZERO)
        };
        let room = self.walls.map(|walls| {
            (
                Vec3::from(walls.min).truncate(),
                Vec3::from(walls.max).truncate(),
            )
        });
        Floor::before(self.blocked(0.0), rig, room, dress, phones, count)
    }
}

/// Everybody as the GPU is told of them: those in view first, those who share
/// a body and level together, then the others, who still cast shadows and
/// send light on.
pub(crate) struct Plan {
    pub people: Vec<GpuPerson>,
    pub runs: Vec<Run>,
    /// Where each of the frame's people is in `people`.
    pub place: Vec<u32>,
}

/// What of the crowd a picture depends on: zero for nobody.
pub(crate) fn identity(crowd: &[Person]) -> u64 {
    crowd.iter().fold(0, |mut identity: u64, person| {
        let mut fold = |value: f32| {
            let word = u64::from(value.to_bits()) + 1;
            identity = (identity.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
        };
        fold(person.position.x);
        fold(person.position.y);
        fold(person.position.z);
        fold(person.heading);
        fold(person.dance.clip as f32);
        fold(person.dance.beat);
        identity
    })
}

/// People who stand near each other, whom a cone reaches or misses together.
pub(crate) struct Huddle {
    pub middle: Vec3,
    pub reach: f32,
    /// Their places in the frame's crowd.
    pub people: Vec<u32>,
}

pub(crate) fn huddles(crowd: &[Person]) -> Vec<Huddle> {
    let square = |person: &Person| (person.position / HUDDLE_M).floor().as_ivec3();
    let mut sorted: Vec<([i32; 3], u32)> = crowd
        .iter()
        .enumerate()
        .map(|(i, person)| (square(person).to_array(), i as u32))
        .collect();
    sorted.sort_unstable();
    sorted
        .chunk_by(|a, b| a.0 == b.0)
        .map(|run| {
            let hips = |&(_, i): &([i32; 3], u32)| {
                let person = &crowd[i as usize];
                (
                    person.position + Vec3::Z * HIPS_M * person.scale,
                    person.scale,
                )
            };
            let middle = run.iter().map(|one| hips(one).0).sum::<Vec3>() / run.len() as f32;
            let reach = run
                .iter()
                .map(|one| hips(one).0.distance(middle) + REACH_M * hips(one).1)
                .fold(0.0, f32::max);
            Huddle {
                middle,
                reach,
                people: run.iter().map(|&(_, i)| i).collect(),
            }
        })
        .collect()
}

/// `CrowdGround` in `crowd_ground.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct Ground {
    corner: [f32; 2],
    height: f32,
    per_metre: f32,
}

/// Cells along each side of it: `CROWD_CELLS`.
const CELLS: u32 = 64;
pub(crate) const GROUND_BYTES: u64 = CELLS as u64 * CELLS as u64 * 3 * 4;

impl Ground {
    pub(crate) fn under(crowd: &[Person]) -> Self {
        let mut spots = crowd.iter().map(|person| person.position);
        let Some(first) = spots.next() else {
            return Self::default();
        };
        let (low, high) = spots.fold((first, first), |(low, high), spot| {
            (low.min(spot), high.max(spot))
        });
        // Whole metres, so the cells stay put while people sway in them.
        let corner = low.truncate().floor() - 2.0;
        let side = (high.truncate().ceil() + 2.0 - corner).max_element();
        Self {
            corner: corner.to_array(),
            height: low.z,
            per_metre: CELLS as f32 / side.max(CELLS as f32),
        }
    }
}

/// `CrowdLightParams` in `crowd_light.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct LightParams {
    people: u32,
    cones: u32,
    pad: [u32; 2],
    ground: Ground,
}

impl LightParams {
    pub(crate) fn new(people: usize, cones: usize, ground: Ground) -> Self {
        Self {
            people: people as u32,
            cones: cones as u32,
            pad: [0; 2],
            ground,
        }
    }
}

pub(crate) fn ground_prelude() -> &'static str {
    include_str!("shaders/crowd_ground.wgsl")
}

pub(crate) fn plan(
    library: &Library,
    crowd: &[Person],
    camera: &Camera,
    view_proj: Mat4,
    height: u32,
) -> Plan {
    let rows = view_proj.transpose();
    // The four sides; the near and far planes take nobody a side does not.
    let sides = [
        rows.w_axis + rows.x_axis,
        rows.w_axis - rows.x_axis,
        rows.w_axis + rows.y_axis,
        rows.w_axis - rows.y_axis,
    ]
    .map(|plane| plane / plane.truncate().length());
    let forward = (camera.target - camera.eye).normalize_or_zero();
    let pixels_at_1m = height as f32 / (2.0 * (camera.fov_y_deg.to_radians() * 0.5).tan());
    let mut seen: Vec<(u32, u32, u32)> = crowd
        .iter()
        .enumerate()
        .filter_map(|(i, person)| {
            let middle = person.position + Vec3::Z * HIPS_M * person.scale;
            let reach = REACH_M * person.scale;
            if sides
                .iter()
                .any(|side| side.dot(middle.extend(1.0)) < -reach)
            {
                return None;
            }
            let depth = (middle - camera.eye).dot(forward);
            // Someone standing where the camera is would fill it with their
            // inside.
            let off = camera.eye - middle;
            let within = off.truncate().length() < ROOM_M && off.z.abs() < 2.0 * HIPS_M;
            if depth < -reach || within {
                return None;
            }
            let pixels = 1.75 * person.scale * pixels_at_1m / depth.max(0.1);
            let levels = library.bodies[person.body].levels.len();
            let level = LEVEL_PIXELS.iter().filter(|p| pixels < **p).count();
            Some((person.body as u32, level.min(levels - 1) as u32, i as u32))
        })
        .collect();
    seen.sort_unstable();
    let mut place = vec![u32::MAX; crowd.len()];
    for (at, &(_, _, i)) in seen.iter().enumerate() {
        place[i as usize] = at as u32;
    }
    let mut order: Vec<u32> = seen.iter().map(|&(_, _, i)| i).collect();
    for (i, at) in place
        .iter_mut()
        .enumerate()
        .filter(|(_, at)| **at == u32::MAX)
    {
        *at = order.len() as u32;
        order.push(i as u32);
    }
    let people = order
        .iter()
        .map(|&i| {
            let person = &crowd[i as usize];
            let (next, along) = person
                .next
                .as_ref()
                .map_or((&person.dance, 0.0), |(next, along)| (next, *along));
            let (limbs, much) = person.limbs.as_ref().map_or(
                (motion(library, &person.dance), 0.0),
                |(limbs, with, much)| {
                    let mut with = motion(library, with);
                    with[2] |= limb_bits(*limbs) << 1;
                    (with, *much)
                },
            );
            let held = person.holds.map_or(0, |prop| prop as u32 + 1);
            GpuPerson {
                place: person.position.extend(person.heading).to_array(),
                dance: motion(library, &person.dance),
                next: motion(library, next),
                limbs,
                mix: [
                    along,
                    much,
                    person.size,
                    HAIR_LAG_S * person.bpm / 60.0 * FRAMES_PER_BEAT,
                ],
                more: [
                    person.scale,
                    held as f32,
                    person.body as f32,
                    library.bodies[person.body]
                        .strands
                        .map_or(0.0, |strands| (library.sheets.len() + strands) as f32),
                ],
                colors: person.clothes.map(|cloth| {
                    cloth
                        .color
                        .extend(f32::from(cloth.pattern as u8))
                        .to_array()
                }),
                inks: person
                    .clothes
                    .map(|cloth| cloth.ink.extend(cloth.cut).to_array()),
            }
        })
        .collect();
    let mut runs: Vec<Run> = Vec::new();
    let mut start = 0;
    for run in seen.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
        let level = library.bodies[run[0].0 as usize].levels[run[0].1 as usize];
        let end = start + run.len() as u32;
        runs.push(Run {
            indices: level.first_index..level.first_index + level.index_count,
            base_vertex: level.base_vertex,
            people: start..end,
        });
        start = end;
    }
    Plan {
        people,
        runs,
        place,
    }
}

/// A `PersonLight` in `crowd_lit.wgsl`.
const PERSON_LIGHT_BYTES: u64 = 4 * 112 + 3 * 64;

/// The library on the GPU and what draws it. Built the first time a frame has
/// people in it.
pub(crate) struct Pipelines {
    pose_layout: wgpu::BindGroupLayout,
    pose: wgpu::ComputePipeline,
    light_layout: wgpu::BindGroupLayout,
    light: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
    depth: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
    multisampled: Drawn,
    single: std::sync::OnceLock<Drawn>,
    joints: wgpu::Buffer,
    rotations: wgpu::Buffer,
    hips: wgpu::Buffer,
    bulk: wgpu::Buffer,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// A layer for each body.
    sheets: wgpu::TextureView,
    sampler: wgpu::Sampler,
    stride: u64,
}

/// The pipelines that have a sample count.
struct Drawn {
    nearest: wgpu::RenderPipeline,
    lit: wgpu::RenderPipeline,
}

/// This frame's crowd, ready to draw in any of the passes.
pub(crate) struct Prepared {
    group: wgpu::BindGroup,
    light: wgpu::BindGroup,
    count: u32,
    runs: Vec<Run>,
    /// By place in the frame's crowd: their body, and their place here.
    casters: Vec<(u32, u32)>,
}

/// People a cone reaches, as [`Prepared::cast_by`] lists them: a body, and
/// where its people are in the list.
pub(crate) type Casters = Vec<(usize, Range<u32>)>;

impl Prepared {
    /// Append those of `huddles` to `list`, body by body.
    pub(crate) fn cast_by<'a>(
        &self,
        huddles: impl Iterator<Item = &'a Huddle>,
        list: &mut Vec<u32>,
    ) -> Casters {
        let mut people: Vec<(u32, u32)> = huddles
            .flat_map(|huddle| &huddle.people)
            .map(|&i| self.casters[i as usize])
            .collect();
        people.sort_unstable();
        people
            .chunk_by(|a, b| a.0 == b.0)
            .map(|run| {
                let from = list.len() as u32;
                list.extend(run.iter().map(|&(_, place)| place));
                (run[0].0 as usize, from..list.len() as u32)
            })
            .collect()
    }
}

/// What the crowd keeps on the GPU from frame to frame.
#[derive(Default)]
pub(crate) struct Buffers {
    skin: Option<wgpu::Buffer>,
    lights: Option<wgpu::Buffer>,
}

const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![
    0 => Float32x3, 1 => Snorm8x4, 2 => Uint8x4, 3 => Unorm8x4, 4 => Uint8x4, 5 => Unorm16x2
];

/// Every body's sheet: a normal's x and y, the shade in the folds, the tint.
/// Then every hairstyle's strands, with how much is hair for the shade.
fn sheets(device: &wgpu::Device, queue: &wgpu::Queue, library: &Library) -> wgpu::TextureView {
    let read = |file: &[u8]| {
        image::load_from_memory_with_format(file, image::ImageFormat::Jpeg)
            .expect("the crowd's sheets are JPEGs")
    };
    let layer = |sheet: &Sheet| {
        let (relief, tint) = (
            read(sheet.relief).into_rgb8(),
            read(sheet.tint).into_luma8(),
        );
        image::RgbaImage::from_fn(relief.width(), relief.height(), |x, y| {
            let [a, b, c] = relief.get_pixel(x, y).0;
            image::Rgba([a, b, c, tint.get_pixel(x, y).0[0]])
        })
    };
    let layers: Vec<image::RgbaImage> = std::thread::scope(|scope| {
        let reading: Vec<_> = library
            .sheets
            .iter()
            .chain(&library.strands)
            .map(|sheet| scope.spawn(|| layer(sheet)))
            .collect();
        reading
            .into_iter()
            .map(|sheet| sheet.join().expect("the crowd's sheets are read"))
            .collect()
    });
    let side = layers[0].width();
    let levels = side.ilog2() - 2;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("crowd-sheets"),
        size: wgpu::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: layers.len() as u32,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (layer, mut image) in layers.into_iter().enumerate() {
        for level in 0..levels {
            let side = side >> level;
            if level > 0 {
                image = image::imageops::thumbnail(&image, side, side);
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    mip_level: level,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: layer as u32,
                    },
                    ..texture.as_image_copy()
                },
                &image,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(side * 4),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: side,
                    height: side,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

/// The constants both shaders are written against.
fn prelude(library: &Library) -> String {
    let head = library.joint("c_head").expect("the crowd has heads");
    let mut chain = vec![head];
    while let parent @ 0.. = library.joints[chain[0]].parent {
        chain.insert(0, parent as usize);
    }
    let back = library.joint("c_spine3").expect("the crowd has backs");
    // Where a person's light is taken, from the ground up.
    let lit = ["l_lowleg", "c_spine3", "c_head"]
        .map(|name| library.joint(name).expect("the crowd has knees and chests"));
    let list: Vec<String> = chain.iter().map(|joint| format!("{joint}u")).collect();
    format!(
        "const JOINTS: u32 = {}u;\nconst HAIR: u32 = {HAIR}u;\nconst PROPS: u32 = {}u;\n\
         const BULKS: u32 = {}u;\n\
         const HEAD_LENGTH: u32 = {}u;\n\
         const HEAD_CHAIN: array<u32, {}> = array<u32, {}>({});\n\
         const BACK: u32 = {back}u;\n\
         const LIT_JOINTS: array<u32, 3> = array<u32, 3>({});\n\
         const LIT_PIVOTS: array<vec3<f32>, 3> = array<vec3<f32>, 3>({});\n",
        library.joints.len(),
        Prop::COUNT,
        library.bodies[0].bulk.len(),
        chain.len(),
        chain.len(),
        chain.len(),
        list.join(", "),
        lit.map(|joint| format!("{joint}u")).join(", "),
        lit.map(|joint| {
            let [x, y, z] = library.joints[joint].pivot;
            format!("vec3<f32>({x:?}, {y:?}, {z:?})")
        })
        .join(", "),
    )
}

fn gpu_joints(library: &Library) -> Vec<GpuJoint> {
    library
        .joints
        .iter()
        .enumerate()
        .map(|(i, joint)| {
            let other = if let Some(name) = joint.name.strip_prefix("l_") {
                format!("r_{name}")
            } else if let Some(name) = joint.name.strip_prefix("r_") {
                format!("l_{name}")
            } else {
                joint.name.clone()
            };
            let below = |name: &str| {
                let mut at = i as i32;
                while at >= 0 {
                    if library.joints[at as usize].name == name {
                        return true;
                    }
                    at = library.joints[at as usize].parent;
                }
                false
            };
            GpuJoint {
                pivot: Vec3::from(joint.pivot)
                    .extend(f32::from(u8::from(below("c_spine0"))))
                    .to_array(),
                parent: joint.parent,
                mirror: library.joint(&other).unwrap_or(i) as u32,
                limbs: u32::from(below("l_clavicle")) | u32::from(below("r_clavicle")) << 1,
                pad: 0,
                // No turn at all is no quaternion.
                grips: joint.grips.unwrap_or_default(),
            }
        })
        .collect()
}

impl Pipelines {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene_groups: [&wgpu::BindGroupLayout; 3],
        shadow_group: &wgpu::BindGroupLayout,
        scene_source: &str,
        format: wgpu::TextureFormat,
        samples: u32,
    ) -> Self {
        use wgpu::util::DeviceExt;
        let library = Library::shipped();
        let prelude = prelude(library);
        let compute = wgpu::ShaderStages::COMPUTE;
        let pose_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("crowd-pose"),
            entries: &[
                uniform_entry(0, compute),
                storage_entry(1, compute),
                storage_entry(2, compute),
                storage_entry(3, compute),
                storage_entry(4, compute),
                wgpu::BindGroupLayoutEntry {
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    ..storage_entry(5, compute)
                },
            ],
        });
        let pose = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("crowd-pose"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("crowd-pose"),
                    bind_group_layouts: &[Some(&pose_layout)],
                    immediate_size: 0,
                }),
            ),
            module: &crate::gpu::shader(
                device,
                "crowd-pose",
                &format!(
                    "{prelude}{}{}",
                    include_str!("shaders/crowd_person.wgsl"),
                    include_str!("shaders/crowd_pose.wgsl")
                ),
            ),
            entry_point: Some("pose"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("crowd"),
            entries: &[
                storage_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                storage_entry(1, wgpu::ShaderStages::VERTEX),
                wgpu::BindGroupLayoutEntry {
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    ..texture_entry(2)
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                storage_entry(4, wgpu::ShaderStages::FRAGMENT),
                storage_entry(5, wgpu::ShaderStages::VERTEX),
            ],
        });
        let [scene, environment, clusters] = scene_groups;
        let written = |binding: u32| wgpu::BindGroupLayoutEntry {
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            ..storage_entry(binding, compute)
        };
        let light_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("crowd-light"),
            entries: &[
                uniform_entry(0, compute),
                storage_entry(1, compute),
                storage_entry(2, compute),
                written(3),
                written(4),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("crowd"),
            bind_group_layouts: &[
                Some(scene),
                Some(&layout),
                Some(environment),
                Some(clusters),
            ],
            immediate_size: 0,
        });
        let lit = format!(
            "{scene_source}{prelude}{}{}",
            include_str!("shaders/crowd_person.wgsl"),
            include_str!("shaders/crowd_lit.wgsl")
        );
        let module = crate::gpu::shader(
            device,
            "crowd",
            &format!(
                "{lit}{}{}",
                include_str!("shaders/crowd.wgsl"),
                include_str!("shaders/crowd_cloth.wgsl")
            ),
        );
        let light = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("crowd-light"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("crowd-light"),
                    bind_group_layouts: &[
                        Some(scene),
                        Some(&light_layout),
                        Some(environment),
                        Some(clusters),
                    ],
                    immediate_size: 0,
                }),
            ),
            module: &crate::gpu::shader(
                device,
                "crowd-light",
                &format!(
                    "{lit}{}{}",
                    ground_prelude(),
                    include_str!("shaders/crowd_light.wgsl")
                ),
            ),
            entry_point: Some("light_people"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("crowd-shadow"),
            bind_group_layouts: &[Some(shadow_group), Some(&layout)],
            immediate_size: 0,
        });
        let buffer = |label: &str, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let stored = wgpu::BufferUsages::STORAGE;
        let joints = gpu_joints(library);
        let bulk: Vec<[[f32; 4]; 2]> = library
            .bodies
            .iter()
            .flat_map(|body| &body.bulk)
            .map(|bulk| {
                let [a, b] = bulk.ends.map(Vec3::from);
                [
                    a.extend(bulk.radius).to_array(),
                    b.extend(bulk.joint as f32).to_array(),
                ]
            })
            .collect();
        Self {
            depth: pipeline(device, &pipeline_layout, &module, "crowd-depth", None, 1),
            shadow: pipeline(device, &shadow_layout, &module, "crowd-shadow", None, 1),
            multisampled: Drawn::new(device, &pipeline_layout, &module, format, samples),
            single: std::sync::OnceLock::new(),
            joints: buffer("crowd-joints", bytemuck::cast_slice(&joints), stored),
            rotations: buffer("crowd-rotations", library.rotations, stored),
            hips: buffer("crowd-hips", library.hips, stored),
            bulk: buffer("crowd-bulk", bytemuck::cast_slice(&bulk), stored),
            vertices: buffer(
                "crowd-vertices",
                library.vertices,
                wgpu::BufferUsages::VERTEX,
            ),
            indices: buffer("crowd-indices", library.indices, wgpu::BufferUsages::INDEX),
            sheets: sheets(device, queue, library),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("crowd-sheets"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: 4,
                ..Default::default()
            }),
            stride: ((library.joints.len() + HAIR) * 3 * std::mem::size_of::<[f32; 4]>()) as u64,
            pose_layout,
            pose,
            light_layout,
            light,
            layout,
            pipeline_layout,
            module,
        }
    }

    /// Bend everybody of `plan`, given as `people` on the GPU. `count` holds
    /// how many they are, `params` the light pass's own, and `sent` where it
    /// leaves the light they send on.
    pub(crate) fn prepare(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        kept: &mut Buffers,
        [people, count, params, sent]: [&wgpu::Buffer; 4],
        plan: Plan,
        crowd: &[Person],
        timestamps: Option<wgpu::ComputePassTimestampWrites>,
    ) -> Prepared {
        let everybody = plan.people.len() as u32;
        let grown = |label: &str, held: &mut Option<wgpu::Buffer>, stride: u64| {
            let size = stride * u64::from(everybody);
            held.take_if(|buffer| buffer.size() < size);
            held.get_or_insert_with(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: size.next_power_of_two(),
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                })
            })
            .clone()
        };
        let skin = grown("crowd-skin", &mut kept.skin, self.stride);
        let lights = grown("crowd-lights", &mut kept.lights, PERSON_LIGHT_BYTES);
        let posed = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("crowd-pose"),
            layout: &self.pose_layout,
            entries: &[
                binding(0, count.as_entire_binding()),
                binding(1, people.as_entire_binding()),
                binding(2, self.joints.as_entire_binding()),
                binding(3, self.rotations.as_entire_binding()),
                binding(4, self.hips.as_entire_binding()),
                binding(5, skin.as_entire_binding()),
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("crowd-pose"),
            timestamp_writes: timestamps,
        });
        pass.set_pipeline(&self.pose);
        pass.set_bind_group(0, &posed, &[]);
        pass.dispatch_workgroups(everybody.div_ceil(32), 1, 1);
        drop(pass);
        Prepared {
            group: device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("crowd"),
                layout: &self.layout,
                entries: &[
                    binding(0, people.as_entire_binding()),
                    binding(1, skin.as_entire_binding()),
                    binding(2, wgpu::BindingResource::TextureView(&self.sheets)),
                    binding(3, wgpu::BindingResource::Sampler(&self.sampler)),
                    binding(4, lights.as_entire_binding()),
                    binding(5, self.bulk.as_entire_binding()),
                ],
            }),
            light: device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("crowd-light"),
                layout: &self.light_layout,
                entries: &[
                    binding(0, params.as_entire_binding()),
                    binding(1, people.as_entire_binding()),
                    binding(2, skin.as_entire_binding()),
                    binding(3, lights.as_entire_binding()),
                    binding(4, sent.as_entire_binding()),
                ],
            }),
            count: everybody,
            runs: plan.runs,
            casters: crowd
                .iter()
                .zip(plan.place)
                .map(|(person, place)| (person.body as u32, place))
                .collect(),
        }
    }

    /// Find everybody's fixture light, once the shadow maps are drawn.
    /// `clusters` holds every cone of the rig.
    pub(crate) fn light(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        crowd: &Prepared,
        [scene, environment, clusters]: [&wgpu::BindGroup; 3],
        timestamps: Option<wgpu::ComputePassTimestampWrites>,
    ) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("crowd-light"),
            timestamp_writes: timestamps,
        });
        pass.set_pipeline(&self.light);
        pass.set_bind_group(0, scene, &[]);
        pass.set_bind_group(1, &crowd.light, &[]);
        pass.set_bind_group(2, environment, &[]);
        pass.set_bind_group(3, clusters, &[]);
        pass.dispatch_workgroups(crowd.count.div_ceil(32), 1, 1);
    }

    /// Into a fixture's shadow map. `casters` is the map's group 0 with the
    /// list [`Prepared::cast_by`] filled.
    pub(crate) fn draw_shadow(
        &self,
        pass: &mut wgpu::RenderPass,
        crowd: &Prepared,
        list: &wgpu::BindGroup,
        casters: &Casters,
    ) {
        pass.set_pipeline(&self.shadow);
        pass.set_bind_group(0, list, &[]);
        pass.set_bind_group(1, &crowd.group, &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        for (body, people) in casters {
            let level = Library::shipped().bodies[*body].shadow;
            pass.draw_indexed(
                level.first_index..level.first_index + level.index_count,
                level.base_vertex,
                people.clone(),
            );
        }
    }

    fn drawn(&self, device: &wgpu::Device, format: wgpu::TextureFormat, samples: u32) -> &Drawn {
        if samples == 1 {
            self.single
                .get_or_init(|| Drawn::new(device, &self.pipeline_layout, &self.module, format, 1))
        } else {
            &self.multisampled
        }
    }

    fn draw(&self, pass: &mut wgpu::RenderPass, crowd: &Prepared, pipeline: &wgpu::RenderPipeline) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(1, &crowd.group, &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        for run in &crowd.runs {
            pass.draw_indexed(run.indices.clone(), run.base_vertex, run.people.clone());
        }
    }

    /// Into the depth prepass. Like the one below, it leaves its own vertices
    /// and group 1 bound.
    pub(crate) fn draw_depth(&self, pass: &mut wgpu::RenderPass, crowd: &Prepared) {
        self.draw(pass, crowd, &self.depth);
    }

    /// Into the scene pass, ahead of what they stand in front of: first their
    /// depth, so that nobody hidden is lit.
    pub(crate) fn draw_lit(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass,
        crowd: &Prepared,
        format: wgpu::TextureFormat,
        samples: u32,
    ) {
        let drawn = self.drawn(device, format, samples);
        self.draw(pass, crowd, &drawn.nearest);
        self.draw(pass, crowd, &drawn.lit);
    }
}

impl Drawn {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        module: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        samples: u32,
    ) -> Self {
        let drawn = |label, entry| {
            pipeline(
                device,
                layout,
                module,
                label,
                Some((entry, format)),
                samples,
            )
        };
        Self {
            nearest: drawn("crowd-nearest", "fs_crowd_nearest"),
            lit: drawn("crowd-lit", "fs_crowd"),
        }
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    label: &str,
    fragment: Option<(&str, wgpu::TextureFormat)>,
    samples: u32,
) -> wgpu::RenderPipeline {
    let targets = fragment.map(|(entry, format)| {
        [Some(wgpu::ColorTargetState {
            format,
            blend: None,
            write_mask: if entry == "fs_crowd_nearest" {
                wgpu::ColorWrites::empty()
            } else {
                wgpu::ColorWrites::ALL
            },
        })]
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(if label == "crowd-shadow" {
                "vs_crowd_shadow"
            } else {
                "vs_crowd"
            }),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &VERTEX_ATTRIBUTES,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: fragment.map(|(entry, _)| wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            targets: targets.as_ref().map_or(&[], |targets| targets.as_slice()),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(if label == "crowd-lit" {
            // Exactly what the pass before left: between strands that is
            // whatever is behind them.
            wgpu::DepthStencilState {
                depth_compare: Some(wgpu::CompareFunction::Equal),
                ..depth_state(false)
            }
        } else {
            depth_state(true)
        }),
        multisample: wgpu::MultisampleState {
            count: samples,
            // A strand narrower than a pixel covers some of its samples.
            alpha_to_coverage_enabled: samples > 1 && label == "crowd-nearest",
            ..Default::default()
        },
        multiview_mask: None,
        cache: None,
    })
}
