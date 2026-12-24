//! Where a venue's audience stands: areas of its floor, each an outline
//! somebody drew.
//!
//! An area is a set piece without a shape. It stands on the venue's floor by
//! its middle, so it moves, is named and is deleted as any piece is, and its
//! corners and density are parameters of its node.

use std::collections::BTreeMap;

use glam::{DMat4, DVec2, DVec3, Vec3};

use crate::build::{facade_from_three, three_from_facade};
use crate::venue::{MAX_OFFSET_M, Node, NodeKind, Params, ResolvedVenue, VenueGraph};

/// What an area's node has for a `catalog_ref`.
pub const AREA_REF: &str = "audience/area";

/// How full an area is beside the venue's others, 0 to 1.
pub const DENSITY_PARAM: &str = "density";

/// How an area's people dress ([`DressCode`]); on the venue's root, how those
/// of every area without its own do.
pub const DRESS_PARAM: &str = "dress";

/// How many of an area's people ever take their phones out, 0 to 1: the
/// music says when they do. On the venue's root, how many do in every area
/// without its own.
pub const PHONES_PARAM: &str = "phones";

/// [`PHONES_PARAM`] where nobody has said.
pub const USUAL_PHONES: f64 = 0.2;

/// How many people the venue holds, over all its areas. On its root.
pub const PEOPLE_PARAM: &str = "people";

/// What [`PEOPLE_PARAM`] says; `None` where nobody has said.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn people(params: &Params) -> Option<u32> {
    params
        .lookup(PEOPLE_PARAM)
        .map(|count| count.round().clamp(0.0, f64::from(MOST_PEOPLE)) as u32)
}

/// What [`PHONES_PARAM`] says on a node; `None` leaves it to the venue.
#[must_use]
pub fn phones(params: &Params) -> Option<f64> {
    params
        .lookup(PHONES_PARAM)
        .map(|share| share.clamp(0.0, 1.0))
}

/// What a crowd came dressed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DressCode {
    Warehouse,
    Rave,
    Festival,
    Club,
    Street,
}

impl DressCode {
    pub const ALL: [Self; 5] = [
        Self::Warehouse,
        Self::Rave,
        Self::Festival,
        Self::Club,
        Self::Street,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Warehouse => "Warehouse",
            Self::Rave => "Rave",
            Self::Festival => "Festival",
            Self::Club => "Club",
            Self::Street => "Street",
        }
    }

    /// The one with this [`label`](Self::label), however it is capitalised.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|code| code.label().eq_ignore_ascii_case(name))
    }

    /// The one a node's parameters name; `None` leaves it to the venue.
    #[must_use]
    pub fn of(params: &Params) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|code| params.lookup(DRESS_PARAM) == Some(code.param()))
    }

    /// What [`DRESS_PARAM`] is for it. Kept in venues: never renumber.
    #[must_use]
    pub fn param(self) -> f64 {
        match self {
            Self::Warehouse => 1.0,
            Self::Rave => 2.0,
            Self::Festival => 3.0,
            Self::Club => 4.0,
            Self::Street => 5.0,
        }
    }

    /// What people wear where nobody has said.
    #[must_use]
    pub fn usual(outdoors: bool) -> Self {
        if outdoors {
            Self::Festival
        } else {
            Self::Warehouse
        }
    }
}

pub const MAX_CORNERS: usize = 64;

/// The least room an area has, square metres: one person's.
const LEAST_M2: f64 = 0.5;

/// An area of the floor, in plan: `(u, v)`, stage right and toward the crowd,
/// in metres.
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    pub outline: Vec<DVec2>,
    pub density: f64,
    /// Its own dress code, when it has one.
    pub dress: Option<DressCode>,
    /// Its own share of phones, when it has one.
    pub phones: Option<f64>,
}

/// Why an outline is no area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutlineError {
    Corners(usize),
    OutOfRange,
    Crossed,
    Small,
}

impl std::fmt::Display for OutlineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Corners(count) => write!(
                f,
                "an audience area has 3 to {MAX_CORNERS} corners, not {count}"
            ),
            Self::OutOfRange => write!(
                f,
                "an audience area's corners are finite and within {MAX_OFFSET_M} m"
            ),
            Self::Crossed => write!(f, "an audience area's outline cannot cross itself"),
            Self::Small => write!(f, "an audience area is at least {LEAST_M2} square metres"),
        }
    }
}

fn corner_key(corner: usize, axis: char) -> String {
    format!("corner{corner}_{axis}")
}

/// Twice the area, positive counter-clockwise.
fn doubled(outline: &[DVec2]) -> f64 {
    edges(outline).map(|(a, b)| a.perp_dot(b)).sum()
}

fn edges(outline: &[DVec2]) -> impl Iterator<Item = (DVec2, DVec2)> + '_ {
    (0..outline.len()).map(|i| (outline[i], outline[(i + 1) % outline.len()]))
}

/// Whether two segments cross between their ends.
fn cross((a, b): (DVec2, DVec2), (c, d): (DVec2, DVec2)) -> bool {
    let side = |p: DVec2, q: DVec2, r: DVec2| (q - p).perp_dot(r - p);
    side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
}

/// Square metres.
#[must_use]
pub fn size_m2(outline: &[DVec2]) -> f64 {
    doubled(outline).abs() / 2.0
}

/// The middle of the box round the outline.
#[must_use]
pub fn middle(outline: &[DVec2]) -> DVec2 {
    let low = outline.iter().copied().reduce(DVec2::min);
    let high = outline.iter().copied().reduce(DVec2::max);
    (low.unwrap_or_default() + high.unwrap_or_default()) / 2.0
}

#[must_use]
pub fn holds(outline: &[DVec2], p: DVec2) -> bool {
    edges(outline)
        .filter(|(a, b)| {
            (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x
        })
        .count()
        % 2
        == 1
}

/// Over its people's heads, metres above an area's floor.
const HEADS_M: f64 = 1.9;

/// How far along a ray it first meets the people of an area `height` metres up:
/// the space over the outline as high as they are, not only its floor.
#[must_use]
pub fn meets(outline: &[DVec2], height: f64, from: DVec3, along: DVec3) -> Option<f64> {
    let reach = |z: f64| (z - from.z) / along.z;
    let (feet, heads) = (reach(height), reach(height + HEADS_M));
    let (enter, leave) = (feet.min(heads).max(0.0), feet.max(heads));
    if !(enter.is_finite() && leave.is_finite() && enter <= leave) {
        return None;
    }
    let at = |t: f64| (from + along * t).truncate();
    if holds(outline, at(enter)) {
        return Some(enter);
    }
    let (start, path) = (at(enter), at(leave) - at(enter));
    edges(outline)
        .filter_map(|(a, b)| {
            let side = b - a;
            let facing = path.perp_dot(side);
            let (t, u) = (
                (a - start).perp_dot(side) / facing,
                (a - start).perp_dot(path) / facing,
            );
            ((0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u)).then_some(t)
        })
        .min_by(f64::total_cmp)
        .map(|t| enter + (leave - enter) * t)
}

pub fn check(outline: &[DVec2]) -> Result<(), OutlineError> {
    if !(3..=MAX_CORNERS).contains(&outline.len()) {
        return Err(OutlineError::Corners(outline.len()));
    }
    let far = |p: &DVec2| !p.is_finite() || p.abs().max_element() > MAX_OFFSET_M;
    if outline.iter().any(far) {
        return Err(OutlineError::OutOfRange);
    }
    let sides: Vec<_> = edges(outline).collect();
    if (0..sides.len()).any(|i| (0..i).any(|k| cross(sides[i], sides[k]))) {
        return Err(OutlineError::Crossed);
    }
    if size_m2(outline) < LEAST_M2 {
        return Err(OutlineError::Small);
    }
    Ok(())
}

impl Area {
    /// The area a node is, about the node's own place. `None` for any other
    /// node, and for corners a partial sync has left less than an area.
    #[must_use]
    pub fn of(node: &Node) -> Option<Self> {
        (node.catalog_ref.as_deref() == Some(AREA_REF)).then(|| Self::read(&node.params))?
    }

    fn read(params: &Params) -> Option<Self> {
        let outline: Vec<DVec2> = (0..MAX_CORNERS)
            .map_while(|i| {
                let axis = |axis| params.lookup(&corner_key(i, axis));
                Some(DVec2::new(axis('u')?, axis('v')?))
            })
            .collect();
        (outline.len() >= 3).then(|| Self {
            outline,
            density: params.get(DENSITY_PARAM, 1.0).clamp(0.0, 1.0),
            dress: DressCode::of(params),
            phones: phones(params),
        })
    }

    /// The parameters that make a node this area, `None` for each a longer
    /// outline left behind.
    #[must_use]
    pub fn params(&self) -> BTreeMap<String, Option<f64>> {
        (0..MAX_CORNERS)
            .flat_map(|i| {
                let corner = self.outline.get(i);
                [('u', corner.map(|p| p.x)), ('v', corner.map(|p| p.y))]
                    .map(|(axis, value)| (corner_key(i, axis), value))
            })
            .chain([
                (DENSITY_PARAM.to_owned(), Some(self.density)),
                (DRESS_PARAM.to_owned(), self.dress.map(DressCode::param)),
                (PHONES_PARAM.to_owned(), self.phones),
            ])
            .collect()
    }
}

/// The most people a venue is filled with.
pub const MOST_PEOPLE: u32 = 4000;

/// An area where it stands in the venue.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub node: String,
    pub label: Option<String>,
    pub area: Area,
    /// Above the venue's floor, metres.
    pub height: f64,
}

impl Placed {
    fn at(node: &str, label: Option<&str>, mut area: Area, world: DMat4) -> Self {
        for corner in &mut area.outline {
            let at = world.transform_point3(three_from_facade(corner.extend(0.0)));
            *corner = facade_from_three(at).truncate();
        }
        Self {
            node: node.to_owned(),
            label: label.map(str::to_owned),
            area,
            height: facade_from_three(world.transform_point3(DVec3::ZERO)).z,
        }
    }
}

/// Every area of a venue, by node id. `pose` is each node's in the solved
/// venue.
pub fn placed(graph: &VenueGraph, pose: impl Fn(&str) -> Option<DMat4>) -> Vec<Placed> {
    let mut areas: Vec<Placed> = graph
        .nodes()
        .filter_map(|node| {
            let (area, world) = (Area::of(node)?, pose(&node.id)?);
            Some(Placed::at(&node.id, node.label.as_deref(), area, world))
        })
        .collect();
    areas.sort_by(|a, b| a.node.cmp(&b.node));
    areas
}

/// A venue's audience: where it stands, and what it is like where an area does
/// not say.
#[derive(Clone, Debug, PartialEq)]
pub struct Audience {
    /// By node id. With none, people stand on the open floor before the stage.
    pub areas: Vec<Placed>,
    pub dress: Option<DressCode>,
    /// How many ever take their phones out, 0 to 1.
    pub phones: f64,
    /// How many people there are. `None` where nobody has said, and the
    /// device's own number stands in ([`Audience::people_or`]).
    pub people: Option<u32>,
}

impl Default for Audience {
    fn default() -> Self {
        Self {
            areas: Vec::new(),
            dress: None,
            phones: USUAL_PHONES,
            people: None,
        }
    }
}

impl Audience {
    /// How many people there are, `usual` where the venue does not say.
    #[must_use]
    pub fn people_or(&self, usual: u32) -> u32 {
        self.people.unwrap_or(usual).min(MOST_PEOPLE)
    }

    /// How many people fit comfortably across the venue's drawn audience areas,
    /// weighted by each area's density (~1 person per square metre). Zero when
    /// no audience areas are drawn.
    #[must_use]
    pub fn capacity(&self) -> u32 {
        let people: f64 = self
            .areas
            .iter()
            .map(|placed| size_m2(&placed.area.outline) * placed.area.density)
            .sum();
        (people.round().max(0.0) as u32).min(MOST_PEOPLE)
    }

    /// What a picture of everybody has to hold, in the renderer's world: every
    /// area's corners, on its floor and over its people's heads.
    pub fn corners(&self) -> impl Iterator<Item = Vec3> + '_ {
        self.areas.iter().flat_map(|placed| {
            let corners = placed.area.outline.iter();
            corners
                .flat_map(|at| [0.0, HEADS_M].map(|over| at.extend(placed.height + over).as_vec3()))
        })
    }

    #[must_use]
    pub fn of(venue: &ResolvedVenue) -> Self {
        let root = venue.poses().find(|pose| pose.kind == NodeKind::Venue);
        let root = root.map(|pose| &pose.params);
        let mut areas: Vec<Placed> = venue
            .poses()
            .filter(|pose| pose.catalog_ref.as_deref() == Some(AREA_REF))
            .filter_map(|pose| {
                let area = Area::read(&pose.params)?;
                Some(Placed::at(
                    &pose.node,
                    pose.label.as_deref(),
                    area,
                    pose.world,
                ))
            })
            .collect();
        areas.sort_by(|a, b| a.node.cmp(&b.node));
        Self {
            areas,
            dress: root.and_then(DressCode::of),
            phones: root.and_then(phones).unwrap_or(USUAL_PHONES),
            people: root.and_then(people),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corners(points: &[(f64, f64)]) -> Vec<DVec2> {
        points.iter().map(|p| DVec2::new(p.0, p.1)).collect()
    }

    fn node(area: &Area) -> Node {
        Node {
            id: "pit".into(),
            kind: NodeKind::Piece,
            catalog_ref: Some(AREA_REF.into()),
            label: None,
            params: area
                .params()
                .into_iter()
                .filter_map(|(key, value)| Some((key, value?)))
                .collect(),
        }
    }

    #[test]
    fn an_area_reads_back_from_its_node() {
        let area = Area {
            outline: corners(&[(0.0, 0.0), (4.0, 0.0), (5.0, 3.0), (0.0, 3.0)]),
            density: 0.4,
            dress: Some(DressCode::Club),
            phones: Some(0.0),
        };
        assert_eq!(Area::of(&node(&area)), Some(area.clone()));
        let mut deck = node(&area);
        deck.catalog_ref = Some("truss/straight".into());
        assert_eq!(Area::of(&deck), None);
    }

    #[test]
    fn a_shorter_outline_leaves_no_corner_behind() {
        let long = Area {
            outline: corners(&[(0.0, 0.0), (4.0, 0.0), (5.0, 3.0), (0.0, 3.0)]),
            density: 1.0,
            dress: None,
            phones: None,
        };
        let short = Area {
            outline: long.outline[..3].to_vec(),
            density: 1.0,
            dress: None,
            phones: None,
        };
        let kept = short.params();
        for (key, value) in long.params() {
            assert!(kept.contains_key(&key), "{key} of {value:?} would stay");
        }
        assert_eq!(kept.values().flatten().count(), 3 * 2 + 1);
    }

    #[test]
    fn only_an_outline_with_an_inside_is_an_area() {
        let square = corners(&[(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 2.0)]);
        assert_eq!(check(&square), Ok(()));
        assert!(holds(&square, DVec2::new(1.0, 1.0)));
        assert!(!holds(&square, DVec2::new(3.0, 1.0)));
        assert_eq!(check(&square[..2]), Err(OutlineError::Corners(2)));
        let bow = corners(&[(0.0, 0.0), (2.0, 2.0), (2.0, 0.0), (0.0, 2.0)]);
        assert_eq!(check(&bow), Err(OutlineError::Crossed));
        let line = corners(&[(0.0, 0.0), (2.0, 0.0), (4.0, 0.0)]);
        assert_eq!(check(&line), Err(OutlineError::Small));
    }

    #[test]
    fn a_ray_meets_the_people_of_an_area_and_not_only_its_floor() {
        let square = corners(&[(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)]);
        let ray = |to: DVec3| {
            let from = DVec3::new(2.0, 14.0, 4.0);
            meets(&square, 0.0, from, to - from)
        };
        // The floor inside, and a head at the far edge whose ray lands past it.
        assert!(ray(DVec3::new(2.0, 2.0, 0.0)).is_some());
        assert!(ray(DVec3::new(2.0, 0.1, 1.7)).is_some());
        // Beside it, short of it, and over everybody.
        assert_eq!(ray(DVec3::new(9.0, 2.0, 0.0)), None);
        assert_eq!(ray(DVec3::new(2.0, 9.0, 0.0)), None);
        assert_eq!(ray(DVec3::new(2.0, 2.0, 3.5)), None);
        // Behind the eye.
        let from = DVec3::new(2.0, 2.0, 5.0);
        assert_eq!(meets(&square, 0.0, from, DVec3::Z), None);
    }

    #[test]
    fn a_venue_without_a_count_takes_the_usual_one() {
        let said = |people| Audience {
            people,
            ..Audience::default()
        };
        assert_eq!(said(None).people_or(50), 50);
        assert_eq!(said(Some(0)).people_or(50), 0);
        assert_eq!(said(Some(MOST_PEOPLE + 1)).people_or(50), MOST_PEOPLE);
    }

    #[test]
    fn capacity_scales_with_drawn_area_and_density_and_caps_at_most_people() {
        let empty = Audience::default();
        assert_eq!(empty.capacity(), 0);

        let room = Audience {
            areas: vec![
                Placed {
                    node: "pit".into(),
                    label: None,
                    area: Area {
                        outline: corners(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]),
                        density: 1.0,
                        dress: None,
                        phones: None,
                    },
                    height: 0.0,
                },
                Placed {
                    node: "balcony".into(),
                    label: None,
                    area: Area {
                        outline: corners(&[(0.0, 0.0), (10.0, 0.0), (10.0, 8.0), (0.0, 8.0)]),
                        density: 0.5,
                        dress: None,
                        phones: None,
                    },
                    height: 4.0,
                },
            ],
            ..Audience::default()
        };
        assert_eq!(room.capacity(), 140);

        let field = Audience {
            areas: vec![Placed {
                node: "field".into(),
                label: None,
                area: Area {
                    outline: corners(&[(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)]),
                    density: 1.0,
                    dress: None,
                    phones: None,
                },
                height: 0.0,
            }],
            ..Audience::default()
        };
        assert_eq!(field.capacity(), MOST_PEOPLE);
    }
}
