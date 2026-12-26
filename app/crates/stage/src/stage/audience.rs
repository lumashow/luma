//! Drawing where the audience stands: a click for each corner, and handles on
//! the corners, the edges and the middle of the area that is selected.

use glam::{DVec2, Vec2, Vec4};
use luma_core::Luma;
use luma_scene::audience::{
    self, Area, Audience, DRESS_PARAM, DressCode, PEOPLE_PARAM, PHONES_PARAM, Placed, USUAL_PHONES,
};
use luma_scene::build::three_from_facade;
use luma_scene::{Camera, Ray};
use luma_ui::float;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use rune::{Cursor, El, Phase, PointerPress, Shape, Tx, canvas, el, row, text};

use super::build::Build;
use super::edit::set_param_over;
use super::hand::Hand;
use super::page::{build_mut, build_state};
use crate::visualizer::Section;

/// What a corner lands on, metres.
const GRID_M: f64 = 0.25;
/// How near the first corner a click closes the outline, pixels.
const CLOSES_PX: f32 = 12.0;
const HANDLE_PX: f32 = 22.0;
const CORNER_DOT_PX: f32 = 11.0;
const EDGE_DOT_PX: f32 = 7.0;
const INSET: f32 = 12.0;

/// An outline on its way: its corners in plan, and where the next would go.
#[derive(Debug, Default)]
pub(crate) struct Drawing {
    corners: Vec<DVec2>,
    next: Option<DVec2>,
}

impl Drawing {
    /// A click there; the outline once it has come round to its start.
    fn click(&mut self, at: DVec2, on_first: bool) -> Option<Vec<DVec2>> {
        if on_first && self.corners.len() >= 3 {
            return Some(self.corners.clone());
        }
        if self.corners.last() != Some(&at) && self.corners.len() < audience::MAX_CORNERS {
            self.corners.push(at);
        }
        None
    }
}

/// What of an area a pointer has hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Grip {
    Corner(usize),
    /// The edge after this corner, which a pull gives a corner of its own.
    Edge(usize),
    Middle,
}

/// An area being pulled about, until the venue it is written to is read back.
#[derive(Debug)]
pub(crate) struct Reshaping {
    node: String,
    grip: Grip,
    /// Where the pointer took hold, in window pixels.
    start: Vec2,
    was: Vec<DVec2>,
    outline: Vec<DVec2>,
}

fn snap(at: DVec2) -> DVec2 {
    (at / GRID_M).round() * GRID_M
}

fn pulled(was: &[DVec2], grip: Grip, from: DVec2, to: DVec2) -> Vec<DVec2> {
    let mut outline = was.to_vec();
    match grip {
        Grip::Corner(i) => outline[i] = snap(to),
        Grip::Edge(i) => outline.insert(i + 1, snap(to)),
        Grip::Middle => {
            let by = snap(to - from);
            outline.iter_mut().for_each(|corner| *corner += by);
        }
    }
    outline
}

impl Build {
    pub(crate) fn areas(&self) -> Vec<Placed> {
        audience::placed(&self.graph, |node| self.room.pose(node))
    }

    pub(crate) fn audience(&self) -> Audience {
        let root = self.room().0;
        Audience {
            areas: self.areas(),
            dress: self.dress(root),
            phones: self.phones(root),
            people: self.people(),
        }
    }

    /// The dress code a node names, the one being chosen included.
    pub(crate) fn dress(&self, node: &str) -> Option<DressCode> {
        let param = self.param(node, DRESS_PARAM, 0.0);
        DressCode::ALL
            .into_iter()
            .find(|code| code.param() == param)
    }

    /// How many of a node's people take their phones out, the share being
    /// chosen included: an area's own or the venue's.
    pub(crate) fn phones(&self, node: &str) -> f64 {
        let usual = self.param(self.room().0, PHONES_PARAM, USUAL_PHONES);
        self.param(node, PHONES_PARAM, usual)
    }

    /// How many people the venue holds, the number being chosen included.
    /// `None` where nobody has said.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn people(&self) -> Option<u32> {
        self.said(self.room().0, PEOPLE_PARAM)
            .map(|count| count.round().clamp(0.0, f64::from(audience::MOST_PEOPLE)) as u32)
    }

    /// The area that is selected, when what is selected is one.
    pub(crate) fn selected_area(&self) -> Option<&str> {
        self.selected
            .as_deref()
            .filter(|node| self.is_audience(node))
    }

    pub(crate) fn is_audience(&self, node: &str) -> bool {
        self.graph.node(node).is_some_and(|n| Area::of(n).is_some())
    }

    /// The area whose people a ray meets first.
    pub(crate) fn area_at(&self, ray: &Ray) -> Option<String> {
        let (from, along) = (ray.origin.as_dvec3(), ray.dir.as_dvec3());
        self.areas()
            .into_iter()
            .filter_map(|placed| {
                let far = audience::meets(&placed.area.outline, placed.height, from, along)?;
                Some((far, placed.node))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, node)| node)
    }
}

/// Where a ray meets the level `height` metres above the floor, in plan.
fn on_level(ray: &Ray, height: f64) -> Option<DVec2> {
    let (from, along) = (ray.origin.as_dvec3(), ray.dir.as_dvec3());
    let t = (height - from.z) / along.z;
    (t.is_finite() && t > 0.0).then(|| (from + along * t).truncate())
}

fn under_pointer(s: &Luma, at: Vec2, height: f64) -> Option<DVec2> {
    let view = crate::area(s).visualizer.as_ref()?;
    on_level(&view.stage_pick_ray(at)?, height)
}

/// Say what whoever stands on `node` is like: how they dress
/// ([`DRESS_PARAM`]), how many have their phones out ([`PHONES_PARAM`]) or, on
/// the venue's root alone, how many there are ([`PEOPLE_PARAM`]). On the root
/// that is everybody, so no area keeps a value of its own.
pub(crate) fn set_people(s: &mut Luma, node: &str, key: &'static str, value: f64, tx: &mut Tx) {
    let Some(build) = build_state(s) else {
        return;
    };
    let mut under = Vec::new();
    if build.room().0 == node {
        let own = |area: &Placed| {
            let node = build.graph.node(&area.node);
            node.is_some_and(|node| node.params.lookup(key).is_some())
        };
        let areas = build.areas().into_iter().filter(own);
        under.extend(areas.map(|placed| placed.node));
    }
    set_param_over(s, node, under, key, value, tx);
}

pub(crate) fn start(s: &mut Luma, tx: &mut Tx) {
    if let Some(build) = build_mut(s) {
        build.select(None);
        build.hand = Hand::Drawing(Drawing::default());
    }
    if let Some(state) = crate::visualizer_mut(s) {
        state.clear_selection();
        state.open_section(Section::Crowd);
        state.look_over_floor();
    }
    tx.blur();
    tx.focus("stage/viewport", false);
}

fn drawing_mut(s: &mut Luma) -> Option<&mut Drawing> {
    match build_mut(s).map(|build| &mut build.hand) {
        Some(Hand::Drawing(drawing)) => Some(drawing),
        _ => None,
    }
}

pub(super) fn aim(s: &mut Luma, at: Vec2) {
    let next = under_pointer(s, at, 0.0).map(snap);
    if let Some(drawing) = drawing_mut(s) {
        drawing.next = next;
    }
}

pub(super) fn click(s: &mut Luma, at: Vec2, tx: &mut Tx) {
    let Some(corner) = under_pointer(s, at, 0.0).map(snap) else {
        return;
    };
    let first = drawing_mut(s).and_then(|drawing| drawing.corners.first().copied());
    let on_first = first
        .and_then(|first| {
            let view = crate::area(s).visualizer.as_ref()?;
            let pane = view.stage_pane();
            let size = (pane.size.x, pane.size.y);
            let mark = super::layer::project(&view.camera(), size, three(first, 0.0))?;
            Some((pane.origin + mark).distance(at) <= CLOSES_PX)
        })
        .unwrap_or(false);
    let closed = drawing_mut(s).and_then(|drawing| drawing.click(corner, on_first));
    if let Some(outline) = closed {
        finish(s, outline, tx);
    }
}

/// Take the last corner back. Whether an area is being drawn.
pub(super) fn step_back(s: &mut Luma) -> bool {
    drawing_mut(s)
        .map(|drawing| drawing.corners.pop())
        .is_some()
}

fn finish(s: &mut Luma, outline: Vec<DVec2>, tx: &mut Tx) {
    if let Err(error) = audience::check(&outline) {
        s.report_failure("The area was not drawn", error);
        return;
    }
    if let Some(build) = build_mut(s) {
        if build.committing {
            return;
        }
        build.hand = Hand::Idle;
    }
    write(s, None, &outline);
    fill_empty(s, &outline, tx);
}

/// An area drawn in a venue with nobody in it would stay an empty outline:
/// people come with it, one to a square metre.
fn fill_empty(s: &mut Luma, outline: &[DVec2], tx: &mut Tx) {
    let empty = crate::area(s)
        .visualizer
        .as_ref()
        .is_some_and(|view| view.people() == 0);
    let Some(root) = build_state(s)
        .filter(|_| empty)
        .map(|build| build.room().0.to_owned())
    else {
        return;
    };
    let people = audience::size_m2(outline)
        .ceil()
        .min(f64::from(audience::MOST_PEOPLE));
    set_people(s, &root, PEOPLE_PARAM, people, tx);
}

fn write(s: &mut Luma, node: Option<&str>, outline: &[DVec2]) {
    let Some(build) = build_state(s) else { return };
    let outline = outline.iter().map(|corner| corner.to_array()).collect();
    let pending = s.library.set_audience(&build.venue_id, node, outline);
    super::edit::verb(s, pending);
}

fn grab(s: &mut Luma, placed: &Placed, grip: Grip, start: Vec2) {
    if let Some(build) = build_mut(s).filter(|build| !build.committing) {
        build.reshaping = Some(Reshaping {
            node: placed.node.clone(),
            grip,
            start,
            was: placed.area.outline.clone(),
            outline: placed.area.outline.clone(),
        });
    }
}

fn pull(s: &mut Luma, height: f64, by: Vec2) {
    let Some(start) = build_state(s).and_then(|build| Some(build.reshaping.as_ref()?.start)) else {
        return;
    };
    let from = under_pointer(s, start, height);
    let to = under_pointer(s, start + by, height);
    if let (Some(from), Some(to)) = (from, to)
        && let Some(held) = build_mut(s).and_then(|build| build.reshaping.as_mut())
    {
        held.outline = pulled(&held.was, held.grip, from, to);
    }
}

fn let_go(s: &mut Luma, cancelled: bool) {
    let Some(held) = build_state(s).and_then(|build| build.reshaping.as_ref()) else {
        return;
    };
    let (node, outline) = (held.node.clone(), held.outline.clone());
    if !cancelled && outline != held.was {
        match audience::check(&outline) {
            // Stays as it was let go until the venue is read back.
            Ok(()) => return write(s, Some(&node), &outline),
            Err(error) => s.report_failure("The area was not changed", error),
        }
    }
    if let Some(build) = build_mut(s) {
        build.reshaping = None;
    }
}

fn remove_corner(s: &mut Luma, placed: &Placed, corner: usize) {
    if placed.area.outline.len() <= 3 || build_state(s).is_none_or(|build| build.committing) {
        return;
    }
    let mut outline = placed.area.outline.clone();
    outline.remove(corner);
    match audience::check(&outline) {
        Ok(()) => write(s, Some(&placed.node), &outline),
        Err(error) => s.report_failure("The area was not changed", error),
    }
}

fn three(at: DVec2, height: f64) -> glam::DVec3 {
    three_from_facade(at.extend(height))
}

/// What of an outline is in the picture, in its pixels.
fn seen(camera: &Camera, size: (f32, f32), outline: &[DVec2], height: f64) -> Vec<[f32; 2]> {
    let view = camera.view_projection(size.0 / size.1);
    let mut corners: Vec<Vec4> = outline
        .iter()
        .map(|at| view * at.extend(height).as_vec3().extend(1.0))
        .collect();
    // In front of the eye, then a little past each side of the pane. Depth is
    // reversed: 1 at the near plane.
    const EDGE: f32 = 1.1;
    for plane in [
        Vec4::new(0.0, 0.0, -1.0, 1.0),
        Vec4::new(-1.0, 0.0, 0.0, EDGE),
        Vec4::new(1.0, 0.0, 0.0, EDGE),
        Vec4::new(0.0, -1.0, 0.0, EDGE),
        Vec4::new(0.0, 1.0, 0.0, EDGE),
    ] {
        let whole = std::mem::take(&mut corners);
        for (i, &to) in whole.iter().enumerate() {
            let from = whole[(i + whole.len() - 1) % whole.len()];
            let (a, b) = (plane.dot(from), plane.dot(to));
            if (a >= 0.0) != (b >= 0.0) {
                corners.push(from.lerp(to, a / (a - b)));
            }
            if b >= 0.0 {
                corners.push(to);
            }
        }
    }
    corners
        .into_iter()
        .map(|p| {
            [
                (p.x / p.w * 0.5 + 0.5) * size.0,
                (0.5 - p.y / p.w * 0.5) * size.1,
            ]
        })
        .collect()
}

fn dot(diameter: f32, alpha: f32) -> El {
    luma_ui::instant_paint(el())
        .size(diameter, diameter)
        .radius(diameter / 2.0)
        .fill(ladder::foreground_alpha(alpha))
}

/// The areas over the room, and what there is to take hold of.
pub(super) fn layer(build: &Build, camera: &Camera, origin: Vec2, size: (f32, f32)) -> Vec<El> {
    if size.0 <= 1.0 || size.1 <= 1.0 {
        return Vec::new();
    }
    let mut areas = build.areas();
    let held = build.reshaping.as_ref();
    if let Some(held) = held
        && let Some(placed) = areas.iter_mut().find(|placed| placed.node == held.node)
    {
        placed.area.outline = held.outline.clone();
    }
    let chosen = |placed: &Placed| build.selected.as_ref() == Some(&placed.node);

    let accent = ladder::accent();
    let mut shape = Shape::new();
    for placed in &areas {
        let outline = seen(camera, size, &placed.area.outline, placed.height);
        let (fill, line) = if chosen(placed) {
            (0.22, 1.0)
        } else {
            (0.10, 0.55)
        };
        shape = shape.fill(outline.clone(), accent.alpha(fill)).stroke_with(
            outline,
            true,
            1.5,
            rune::LineCap::Round,
            accent.alpha(line),
        );
    }
    let mut out = Vec::new();
    if let Hand::Drawing(drawing) = &build.hand {
        let mut corners = drawing.corners.clone();
        corners.extend(drawing.next);
        let outline = seen(camera, size, &corners, 0.0);
        shape = shape.fill(outline.clone(), accent.alpha(0.18)).stroke_with(
            outline,
            true,
            2.0,
            rune::LineCap::Round,
            accent,
        );
        for (i, corner) in corners.iter().enumerate() {
            if let Some(at) = super::layer::project(camera, size, three(*corner, 0.0)) {
                let diameter = if i == 0 { CORNER_DOT_PX } else { EDGE_DOT_PX };
                out.push(
                    dot(diameter, 0.95)
                        .key(format!("audience-corner-{i}"))
                        .absolute(at.x - diameter / 2.0, at.y - diameter / 2.0),
                );
            }
        }
        out.push(bar(drawing));
    }
    let picture =
        canvas(shape)
            .key("audience-areas")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    out.insert(0, picture);

    if let Some(placed) = areas.iter().find(|placed| chosen(placed))
        && matches!(build.hand, Hand::Idle)
    {
        out.extend(handles(
            placed,
            held.map(|held| held.grip),
            camera,
            origin,
            size,
        ));
    }
    out
}

fn handles(
    placed: &Placed,
    held: Option<Grip>,
    camera: &Camera,
    origin: Vec2,
    size: (f32, f32),
) -> Vec<El> {
    let outline = &placed.area.outline;
    let count = outline.len();
    let edge = |i: usize| (Grip::Edge(i), (outline[i] + outline[(i + 1) % count]) / 2.0);
    let grips: Vec<(Grip, DVec2)> = match held {
        // The one in the hand alone, under the key it was grabbed by.
        Some(Grip::Edge(i)) => vec![(Grip::Edge(i), outline[i + 1])],
        Some(Grip::Corner(i)) => vec![(Grip::Corner(i), outline[i])],
        Some(Grip::Middle) => vec![(Grip::Middle, audience::middle(outline))],
        None => (0..count)
            .map(edge)
            .chain((0..count).map(|i| (Grip::Corner(i), outline[i])))
            .chain([(Grip::Middle, audience::middle(outline))])
            .collect(),
    };
    grips
        .into_iter()
        .filter_map(|(grip, at)| {
            let at = super::layer::project(camera, size, three(at, placed.height))?;
            let (key, label, mark) = match grip {
                Grip::Corner(i) => (
                    format!("audience-grip-{i}"),
                    format!("Audience corner {}", i + 1),
                    dot(CORNER_DOT_PX, 0.95),
                ),
                Grip::Edge(i) => (
                    format!("audience-grip-edge-{i}"),
                    format!("Audience edge {}", i + 1),
                    dot(EDGE_DOT_PX, 0.55),
                ),
                Grip::Middle => (
                    "audience-grip-middle".to_owned(),
                    "Move audience area".to_owned(),
                    luma_ui::instant_paint(el())
                        .size(CORNER_DOT_PX + 4.0, CORNER_DOT_PX + 4.0)
                        .radius(4.0)
                        .fill(ladder::accent()),
                ),
            };
            let (area, height) = (placed.clone(), placed.height);
            let mut handle = row()
                .key(key)
                .absolute(at.x - HANDLE_PX / 2.0, at.y - HANDLE_PX / 2.0)
                .size(HANDLE_PX, HANDLE_PX)
                .center()
                .cursor(Cursor::Grab)
                .on_drag(
                    move |s: &mut Luma, drag: &mut rune::Drag, _tx| match drag.phase {
                        Phase::Down => grab(s, &area, grip, origin + at),
                        Phase::Move => pull(s, height, Vec2::new(drag.dx, drag.dy)),
                        Phase::Up => let_go(s, drag.cancelled()),
                    },
                )
                .child(mark);
            if let Grip::Corner(i) = grip {
                let area = placed.clone();
                handle = handle.on_secondary_press(move |s: &mut Luma, _: PointerPress, _tx| {
                    remove_corner(s, &area, i);
                });
            }
            Some(handle.agent_node(Role::Button, label))
        })
        .collect()
}

fn bar(drawing: &Drawing) -> El {
    let corners = drawing.corners.len();
    let ready = corners >= 3;
    let words = match corners {
        0 => "Click the first corner",
        1 | 2 => "Click the next corner",
        _ => "Click the first corner to close",
    };
    let mut done = float::btn_primary("Done").key("audience-done");
    if ready {
        done = done.on_press_tx(|s: &mut Luma, tx: &mut Tx| {
            if let Some(corners) = drawing_mut(s).map(|drawing| drawing.corners.clone()) {
                finish(s, corners, tx);
            }
        });
    } else {
        done = done.opacity(float::INERT_OPACITY);
    }
    row()
        .key("audience-bar")
        .pin(Some(0.0), Some(INSET), Some(0.0), None)
        .justify_center()
        .child(float::frosted_card(
            row()
                .on_press(|_: &mut Luma| {})
                .items_center()
                .gap(8.0)
                .padding(4.0)
                .child(
                    text(words)
                        .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                        .color(ladder::foreground())
                        .pl(6.0)
                        .agent_node(Role::Text, words),
                )
                .child(done.agent_node_with(Role::Button, "Done", NodeFlags::disabled(!ready)))
                .child(
                    float::btn("Cancel", "audience-cancel")
                        .on_press_tx(super::page::escape)
                        .agent_node(Role::Button, "Cancel area"),
                )
                .agent_node(Role::Card, "Audience area"),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Vec<DVec2> {
        [(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)]
            .map(DVec2::from)
            .into()
    }

    #[test]
    fn an_outline_closes_on_its_first_corner_once_it_has_an_inside() {
        let mut drawing = Drawing::default();
        let corners = square();
        assert_eq!(drawing.click(corners[0], false), None);
        assert_eq!(drawing.click(corners[0], true), None);
        assert_eq!(drawing.corners.len(), 1);
        for corner in &corners[1..] {
            assert_eq!(drawing.click(*corner, false), None);
        }
        assert_eq!(drawing.click(corners[0], true), Some(corners));
    }

    #[test]
    fn a_pull_moves_a_corner_splits_an_edge_or_moves_it_all() {
        let was = square();
        let (from, to) = (DVec2::new(4.0, 2.0), DVec2::new(6.0, 3.0));
        let corner = pulled(&was, Grip::Corner(1), was[1], to);
        assert_eq!((corner[1], corner.len()), (to, 4));
        let split = pulled(&was, Grip::Edge(1), from, to);
        assert_eq!(split, [was[0], was[1], to, was[2], was[3]]);
        // The edge back to the start too.
        assert_eq!(pulled(&was, Grip::Edge(3), from, to)[4], to);
        let moved = pulled(&was, Grip::Middle, from, to);
        assert!(
            moved
                .iter()
                .zip(&was)
                .all(|(now, was)| *now - *was == to - from)
        );
    }

    #[test]
    fn what_is_behind_the_eye_is_cut_off() {
        let eye = glam::Vec3::new(0.0, 0.0, 2.0);
        let camera = Camera::looking_from(eye, eye + glam::Vec3::Y * 5.0, 50.0);
        let size = (800.0, 600.0);
        let around = [(-9.0, -9.0), (9.0, -9.0), (9.0, 9.0), (-9.0, 9.0)].map(DVec2::from);
        let drawn = seen(&camera, size, &around, 0.0);
        assert!(drawn.len() >= 3);
        for [x, y] in drawn {
            assert!((-50.0..=850.0).contains(&x) && (-50.0..=650.0).contains(&y));
        }
        let behind = around.map(|at| at - DVec2::new(0.0, 20.0));
        assert!(seen(&camera, size, &behind, 0.0).is_empty());
    }
}
