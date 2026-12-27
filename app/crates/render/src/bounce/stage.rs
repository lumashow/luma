use glam::{UVec3, Vec2, Vec3, Vec4};
use luma_scene::bvh::TriMesh;
use luma_scene::mesh::Image;

use super::bake::{self, Baked, Blockers, Face, Settings};
use super::panes::{Colours, Pane, Panes};
use super::task::Task;
use crate::frame::{Draw, Frame};

/// A triangle narrower than this, in metres, carries no discs: a tube's
/// facet, a bolt. What it is part of takes its bounce from the air.
const MIN_WIDTH_M: f32 = 0.1;
/// A triangle smaller than this, in square metres, carries no discs.
const MIN_AREA_M2: f32 = 0.02;
/// How far past the stage the ground carries discs when no walls end it.
const GROUND_MARGIN_M: f32 = 4.0;
/// Most air points along each axis: the air texture's size.
pub(crate) const AIR_MAX: UVec3 = UVec3::new(32, 32, 16);
/// Most points along each axis the haze takes the sky's light at: the fog
/// texture's size.
pub(crate) const FOG_MAX: UVec3 = UVec3::new(64, 64, 32);
/// Air points a stage gets when it is big enough to want more.
const AIR_POINTS: f32 = 1500.0;
/// Points for the haze, likewise.
const FOG_POINTS: f32 = 48_000.0;
/// Most cells in the grid that finds discs.
const GRID_CELLS: f32 = 1_000_000.0;
/// The share of a square `spacing` across that a disc stands for, on
/// average: a triangle is halved until its pieces are under three quarters
/// of one.
const PIECE_SHARE: f32 = 0.45;
/// Discs a relight workgroup lights (`bounce_relight.wgsl`).
pub(crate) const BLOCK: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Budget {
    /// Metres between discs on a small stage.
    pub spacing: f32,
    /// About the most discs on any stage: a big one gets them further
    /// apart.
    pub discs: f32,
    /// How much closer the slow bake's discs are: it takes seconds more to
    /// find their links, and a frame little to light them.
    pub finer: f32,
    pub error: f32,
    /// Output pixels per texel of the low pictures, along each axis.
    pub step: u32,
    /// Whether a pixel the low pictures miss (an edge, a thin face) looks
    /// further, in the texels round it and then among its own discs, before
    /// it takes the air's bounce. Without, it takes the air's at once.
    pub search: bool,
}

/// Faces whose glow an image shapes: a screen, a poster. Read on the bake's
/// thread.
struct Sign {
    first: usize,
    uvs: Vec<[Vec2; 3]>,
    image: Image,
}

impl Sign {
    /// Each face glows as brightly as its image does on the whole.
    fn light(&self, faces: &mut [Face]) {
        const POINTS: u32 = 16;
        let colours = Colours::of(&self.image);
        for (face, &[a, b, c]) in faces[self.first..].iter_mut().zip(&self.uvs) {
            let sum: Vec4 = (0..POINTS)
                .map(|i| {
                    let (u, v) = bake::even(i, POINTS, 0.0);
                    let (u, v) = if u + v > 1.0 {
                        (1.0 - u, 1.0 - v)
                    } else {
                        (u, v)
                    };
                    colours.at(a + (b - a) * u + (c - a) * v)
                })
                .sum();
            face.glow *= sum.truncate() / POINTS as f32;
        }
    }
}

pub(crate) struct Input {
    faces: Vec<Face>,
    positions: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    panes: Vec<Pane>,
    signs: Vec<Sign>,
    lo: Vec3,
    hi: Vec3,
    /// Where the air points go: round what stands there, without the
    /// ground's margin. A point outside a room's walls would lend the inside
    /// of them its daylight.
    air: (Vec3, Vec3),
    /// The quick bake's; [`Input::settings`] has the slow one's.
    quick: Settings,
    finer: f32,
}

/// The draws light bounces among: every opaque one but the lights' own
/// bodies, which move, and the room's panels the camera hides or fades.
pub(crate) fn draws(frame: &Frame, opaque: usize) -> impl Iterator<Item = &Draw> {
    let panel = |draw: &&Draw| {
        frame.meshes[draw.mesh]
            .key
            .starts_with(crate::frame::ROOM_PANEL)
    };
    let opaque = &frame.draws[..opaque];
    let panels = opaque.iter().chain(&frame.draws[frame.looked_through()]);
    opaque
        .iter()
        .filter(move |draw| !panel(draw) && !crate::frame::is_luminaire(frame, draw))
        .chain(frame.steady(panels.filter(panel)))
}

pub(crate) fn input(frame: &Frame, opaque: usize, budget: Budget) -> Option<Input> {
    let mut faces = Vec::new();
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    let mut signs = Vec::new();
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    let mut ground = None;
    let mut walled = false;
    for draw in draws(frame, opaque) {
        let mesh = &frame.meshes[draw.mesh];
        let material = &draw.material;
        let matte = material.base_color * (1.0 - material.metallic);
        let f0 = Vec3::splat(0.04).lerp(material.base_color, material.metallic);
        if crate::frame::is_ground(&mesh.key) {
            // The ground is drawn out to the horizon: it is cut to the stage
            // below, once the stage's size is known.
            let colour = frame
                .floor
                .map_or(matte, |floor| crate::floor::mean_color(floor.floor));
            ground = Some((
                draw.model.transform_point3(Vec3::ZERO).z,
                colour,
                material.roughness,
            ));
            continue;
        }
        walled |= mesh.key.starts_with(crate::frame::ROOM_PANEL);
        let mut sign = draw
            .textures
            .emissive
            .filter(|_| material.emissive != Vec3::ZERO)
            .map(|image| Sign {
                first: faces.len(),
                uvs: Vec::new(),
                image: frame.images[image].image.clone(),
            });
        let first = positions.len() as u32;
        for vertex in mesh.vertices.iter() {
            let p = draw.model.transform_point3(Vec3::from(vertex.position));
            lo = lo.min(p);
            hi = hi.max(p);
            positions.push(p);
        }
        for tri in mesh.indices.chunks_exact(3) {
            let mut corners = [tri[0], tri[1], tri[2]].map(|i| positions[(first + i) as usize]);
            // Wound the way the vertex normals say: stage models are not
            // reliably wound.
            let facing: Vec3 = tri
                .iter()
                .map(|&i| {
                    draw.model
                        .transform_vector3(Vec3::from(mesh.vertices[i as usize].normal))
                })
                .sum();
            let across = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
            let mut ids = [first + tri[0], first + tri[1], first + tri[2]];
            if across.dot(facing) < 0.0 {
                corners.swap(1, 2);
                ids.swap(1, 2);
            }
            triangles.push(ids);
            let area = across.length() * 0.5;
            let longest = (0..3)
                .map(|k| corners[k].distance(corners[(k + 1) % 3]))
                .fold(0.0, f32::max);
            if area >= MIN_AREA_M2 && 2.0 * area / longest.max(1e-6) >= MIN_WIDTH_M {
                faces.push(Face {
                    corners,
                    matte,
                    f0,
                    roughness: material.roughness,
                    ground: false,
                    glow: material.emissive,
                });
                if let Some(sign) = &mut sign {
                    sign.uvs.push(
                        [tri[0], tri[1], tri[2]].map(|i| mesh.vertices[i as usize].uv.into()),
                    );
                }
            }
        }
        signs.extend(sign);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let air = (lo, hi);
    if let Some((z, matte, roughness)) = ground {
        let margin = if walled { 0.0 } else { GROUND_MARGIN_M };
        let (a, b) = (lo.truncate() - margin, hi.truncate() + margin);
        let corners = [
            Vec3::new(a.x, a.y, z),
            Vec3::new(b.x, a.y, z),
            Vec3::new(b.x, b.y, z),
            Vec3::new(a.x, b.y, z),
        ];
        let first = positions.len() as u32;
        positions.extend(corners);
        for [i, j, k] in [[0, 1, 2], [0, 2, 3]] {
            triangles.push([first + i, first + j, first + k]);
            faces.push(Face {
                corners: [
                    corners[i as usize],
                    corners[j as usize],
                    corners[k as usize],
                ],
                matte,
                f0: Vec3::splat(0.04),
                roughness,
                ground: true,
                glow: Vec3::ZERO,
            });
        }
        lo = lo.min(corners[0]);
        hi = hi.max(corners[2]);
    }
    if faces.is_empty() {
        return None;
    }
    let area: f32 = faces
        .iter()
        .map(|face| {
            (face.corners[1] - face.corners[0])
                .cross(face.corners[2] - face.corners[0])
                .length()
                * 0.5
        })
        .sum();
    let panes = crate::glass::steady(frame)
        .into_iter()
        .map(|draw| Pane {
            model: draw.model,
            vertices: frame.meshes[draw.mesh].vertices.clone(),
            indices: frame.meshes[draw.mesh].indices.clone(),
            material: draw.material,
            image: draw
                .textures
                .base_color
                .map(|image| frame.images[image].image.clone()),
        })
        .collect();
    Some(Input {
        faces,
        positions,
        triangles,
        panes,
        signs,
        lo,
        hi,
        air: (air.0.with_z(lo.z), air.1),
        finer: budget.finer,
        quick: Settings {
            spacing: budget
                .spacing
                .max((area / (PIECE_SHARE * budget.discs)).sqrt()),
            error: budget.error,
            daylight: frame.sky.is_some(),
            rays: 1,
        },
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Lattice {
    pub origin: Vec3,
    pub step: f32,
    pub dims: UVec3,
}

pub(crate) struct Stage {
    pub baked: Baked,
    pub cells: Lattice,
    pub cell_discs: Vec<u32>,
    /// The ball round each [`BLOCK`] of discs: xyz its centre, w its radius.
    pub balls: Vec<[f32; 4]>,
    pub air: Lattice,
    /// Finer points for the haze and what each sees of the sky, from the slow
    /// bake; without them it takes the air points'.
    pub fog: Option<(Lattice, Vec<bake::AirSky>)>,
    /// Everything that stands in light's way, for the sun's ([`Self::sun`]).
    blockers: Blockers,
    /// Points along each side of a disc that look at the sun.
    pub sun_points: u32,
}

impl Stage {
    /// The share of the sun that reaches each disc ([`bake::sun_on_discs`]).
    pub(crate) fn sun(&self, to_sun: Vec3) -> Vec<[f32; 4]> {
        bake::sun_on_discs(&self.baked.discs, &self.blockers, to_sun, self.sun_points)
    }
}

/// How far the air points stay off the walls and the floor, which a point on
/// them would look along.
const AIR_INSET_M: f32 = 0.1;

impl Lattice {
    /// About `points` between `lo` and `hi`, `least` metres apart or more and
    /// no more than `most` along an axis.
    fn between((lo, hi): (Vec3, Vec3), points: f32, least: f32, most: UVec3) -> Self {
        let extent = (hi - lo - 2.0 * AIR_INSET_M).max(Vec3::splat(0.1));
        let step = (extent.x * extent.y * extent.z / points)
            .cbrt()
            .max(least)
            .max((extent / (most - 1).as_vec3()).max_element());
        Self {
            origin: lo + AIR_INSET_M,
            step,
            dims: ((extent / step).ceil().as_uvec3() + 1).min(most),
        }
    }

    fn points(&self, hi: Vec3) -> Vec<Vec3> {
        let dims = self.dims;
        (0..dims.z)
            .flat_map(|z| {
                (0..dims.y).flat_map(move |y| (0..dims.x).map(move |x| UVec3::new(x, y, z)))
            })
            // The last of each row can lie past the end, on the far side of a
            // wall or a roof: it stands in for the place just inside.
            .map(|at| (self.origin + at.as_vec3() * self.step).min(hi - AIR_INSET_M))
            .collect()
    }
}

/// How much work a bake is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Detail {
    /// Seconds: a ray a pair of surfaces.
    Quick,
    /// Up to a minute or two: smaller discs ([`Budget::finer`]), several rays
    /// a pair, and the sky's light in the haze on a finer lattice.
    Fine,
}

/// Rays from surface to surface in a fine bake.
const FINE_RAYS: usize = 4;

/// What a bake finds, and what is kept of it ([`super::keep`]).
#[derive(Default)]
pub(crate) struct Solved {
    pub baked: Baked,
    /// What each of the haze's points sees of the sky; none in a quick bake.
    pub fog_sky: Vec<bake::AirSky>,
}

impl Input {
    fn blockers(&self) -> Blockers {
        Blockers {
            solid: TriMesh::new(self.positions.clone(), self.triangles.clone()),
            panes: Panes::new(&self.panes),
        }
    }

    fn settings(&self, detail: Detail) -> Settings {
        match detail {
            Detail::Quick => self.quick,
            Detail::Fine => Settings {
                spacing: self.quick.spacing * self.finer,
                rays: FINE_RAYS,
                ..self.quick
            },
        }
    }

    fn air(&self) -> Lattice {
        Lattice::between(self.air, AIR_POINTS, 1.0, AIR_MAX)
    }

    fn fog(&self) -> Lattice {
        Lattice::between(self.air, FOG_POINTS, 0.25, FOG_MAX)
    }

    pub(super) fn solve(&self, detail: Detail, task: &Task) -> Option<Solved> {
        let fine = detail == Detail::Fine;
        let mut faces = self.faces.clone();
        for sign in &self.signs {
            sign.light(&mut faces);
        }
        let settings = self.settings(detail);
        let blockers = self.blockers();
        let (air, fog) = (self.air(), self.fog());
        let foggy = fine && settings.daylight;
        if foggy {
            task.expect(bake::air_cost(fog.dims));
        }
        let points = air.points(self.air.1);
        let baked = bake::bake(&faces, &blockers, (&points, air.dims), settings, task)?;
        let fog_sky = if foggy {
            bake::sky_at((&fog.points(self.air.1), fog.dims), &blockers, 1, task)?.1
        } else {
            Vec::new()
        };
        Some(Solved { baked, fog_sky })
    }

    /// The stage `solved` was found for.
    pub(super) fn stage(&self, solved: Solved, detail: Detail) -> Stage {
        let Solved { baked, fog_sky } = solved;
        let reach = baked
            .discs
            .iter()
            .map(|disc| disc.reach)
            .fold(0.0, f32::max);
        let (lo, hi) = (self.lo - reach, self.hi + reach);
        let extent = hi - lo;
        let cell = self
            .settings(detail)
            .spacing
            .max((extent.x * extent.y * extent.z / GRID_CELLS).cbrt());
        let cells = Lattice {
            origin: lo,
            step: cell,
            dims: (extent / cell).ceil().as_uvec3().max(UVec3::ONE),
        };
        let cell_discs = bake::grid(&baked, cells.origin, cells.dims, cells.step);
        let balls = baked
            .discs
            .chunks(BLOCK)
            .map(|block| {
                let centre = block.iter().map(|disc| Vec3::from(disc.pos)).sum::<Vec3>()
                    / block.len() as f32;
                let radius = block
                    .iter()
                    .map(|disc| centre.distance(Vec3::from(disc.pos)) + disc.radius)
                    .fold(0.0, f32::max);
                centre.extend(radius).to_array()
            })
            .collect();
        Stage {
            baked,
            cells,
            cell_discs,
            balls,
            air: self.air(),
            fog: (!fog_sky.is_empty()).then(|| (self.fog(), fog_sky)),
            blockers: self.blockers(),
            sun_points: match detail {
                Detail::Quick => 2,
                Detail::Fine => 4,
            },
        }
    }

    /// A name for everything a bake reads, as `version` of the kept files has it.
    pub(crate) fn digest(&self, version: u32) -> String {
        use sha2::{Digest as _, Sha256};
        fn vec3(hash: &mut Sha256, at: Vec3) {
            hash.update(bytemuck::bytes_of(&at.to_array()));
        }
        let mut hash = Sha256::new();
        hash.update(version.to_le_bytes());
        hash.update(format!("{:?}", self.settings(Detail::Fine)));
        for &at in [self.lo, self.hi, self.air.0, self.air.1]
            .iter()
            .chain(&self.positions)
        {
            vec3(&mut hash, at);
        }
        hash.update(bytemuck::cast_slice(&self.triangles));
        for face in &self.faces {
            for at in face.corners {
                vec3(&mut hash, at);
            }
            vec3(&mut hash, face.matte);
            vec3(&mut hash, face.f0);
            vec3(&mut hash, face.glow);
            hash.update(face.roughness.to_le_bytes());
            hash.update([u8::from(face.ground)]);
        }
        let image = |hash: &mut Sha256, image: &Image| {
            hash.update(image.width.to_le_bytes());
            hash.update(&image.rgba);
        };
        for sign in &self.signs {
            hash.update(sign.first.to_le_bytes());
            for uv in sign.uvs.iter().flatten() {
                hash.update(bytemuck::bytes_of(&uv.to_array()));
            }
            image(&mut hash, &sign.image);
        }
        for pane in &self.panes {
            hash.update(bytemuck::bytes_of(&pane.model.to_cols_array()));
            hash.update(format!("{:?}", pane.material));
            for vertex in pane.vertices.iter() {
                hash.update(bytemuck::bytes_of(&vertex.position));
                hash.update(bytemuck::bytes_of(&vertex.uv));
            }
            hash.update(bytemuck::cast_slice(&pane.indices));
            if let Some(of) = &pane.image {
                image(&mut hash, of);
            }
        }
        format!("{:x}", hash.finalize())
    }
}
