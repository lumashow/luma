mod common;

use glam::{Vec2, Vec3, Vec4Swizzles};
use luma_fixture::spec::Template;
use luma_fixture::{build, Built, Fixture, Joint, JointKind};
use serde_json::Value;

fn built(id: &str) -> Built {
    build(&common::fixture(id)).unwrap()
}

fn joint(b: &Built, kind: JointKind) -> usize {
    b.joints
        .iter()
        .position(|j| j.kind == kind && j.element.is_none())
        .unwrap()
}

fn beam(b: &Built, angles: &[f32]) -> Vec3 {
    let w = b.world_matrices(angles);
    let h = &b.heads[0];
    w[h.node].transform_vector3(h.beam).normalize()
}

#[test]
fn a_moving_head_hangs_from_its_pivot() {
    let b = built("claypaky/sharpy");
    let w = b.world_matrices(&[]);
    let tilt = w[b.joints[joint(&b, JointKind::Tilt)].node].w_axis.xyz();
    let pan = w[b.joints[joint(&b, JointKind::Pan)].node].w_axis.xyz();
    assert!(
        tilt.length() < 1e-5,
        "the origin is the tilt pivot, got {tilt}"
    );
    assert!(
        pan.x.abs() < 1e-5 && pan.z.abs() < 1e-5 && pan.y > 0.0,
        "the pan axis runs up from the pivot to the base, got {pan}"
    );
    let (_, hi) = b.bounds().unwrap();
    assert!(
        hi.y > pan.y,
        "the clamp side is above the base's pan bearing"
    );
    assert!(
        beam(&b, &[]).dot(Vec3::NEG_Y) > 0.9999,
        "at rest the beam points down"
    );
    let lens = w[b.heads[0].node].transform_point3(b.heads[0].lens_centre);
    assert!(lens.y < 0.0, "the lens hangs below the pivot");
}

#[test]
fn positive_tilt_turns_the_beam_to_the_front() {
    let b = built("claypaky/sharpy");
    let mut angles = vec![0.0; b.joints.len()];
    angles[joint(&b, JointKind::Tilt)] = 30.0;
    assert!(
        beam(&b, &angles).z > 0.4,
        "the spec's front is +Z, and a positive tilt aims at it"
    );
}

#[test]
fn a_bar_set_facing_front_rests_facing_front() {
    let b = built("venue/tetra-bar");
    let tilt = &b.joints[joint(&b, JointKind::Tilt)];
    assert_eq!(tilt.rest, 90.0);
    assert!(
        beam(&b, &[]).dot(Vec3::NEG_Y) > 0.9999,
        "the meshes are built at tilt 0"
    );
    assert!(
        beam(&b, &b.rest_angles()).dot(Vec3::Z) > 0.9999,
        "rest faces the front"
    );
}

#[test]
fn a_hanging_spec_is_not_turned_over_again() {
    let f = common::fixture("oppsk/hyt-006-384sl");
    assert_eq!(f.rig.mount.hang, Some(true));
    let b = build(&f).unwrap();
    // The spec builds it hung already, so housing space is a translation of it.
    let m = b.housing_from_spec;
    assert!((m.x_axis.x - 1.0).abs() < 1e-6 && (m.y_axis.y - 1.0).abs() < 1e-6);
    assert!(beam(&b, &[]).dot(Vec3::NEG_Y) > 0.9999);
}

#[test]
fn cells_run_left_to_right_as_seen_from_the_front() {
    // Canonical
    // order is reading order from the audience, which looks along -Z.
    let b = built("venue/tetra-bar");
    let w = b.world_matrices(&b.rest_angles());
    let spec_from_housing = b.housing_from_spec.inverse();
    let xs: Vec<f32> = b
        .cells
        .iter()
        .map(|c| {
            spec_from_housing
                .transform_point3(w[c.node.unwrap()].transform_point3(c.centre))
                .x
        })
        .collect();
    assert!(xs.len() > 1);
    assert!(xs.windows(2).all(|p| p[0] < p[1]), "{xs:?}");
}

#[test]
fn cell_counts_agree_with_the_specs_own_summary() {
    for (id, text) in common::sample() {
        let summary: Value = serde_json::from_str(&text).unwrap();
        let Some(count) = summary.pointer("/cells/count").and_then(Value::as_u64) else {
            continue;
        };
        let b = build(&Fixture::from_json(&text).unwrap()).unwrap();
        assert_eq!(b.cells.len() as u64, count, "{id}");
        assert!(
            b.cells
                .iter()
                .enumerate()
                .all(|(i, c)| c.index as usize == i),
            "{id}"
        );
        if let Some(emitters) = summary.pointer("/cells/emitters").and_then(Value::as_u64) {
            let built: usize = b.cells.iter().map(|c| c.emitters.len()).sum();
            assert_eq!(built as u64, emitters, "{id}: emitters");
        }
    }
}

/// What the crate docs promise of housing space, held over every sample rather
/// than one fixture: the origin is the fixture's own tilt pivot, else its pan
/// pivot, else the middle of its box; a pan bearing stands straight above the
/// tilt; the fixture's own pan and tilt read `-Y` and `-X`; and a luminaire
/// built at joints 0 beams down.
#[test]
fn every_sample_is_built_in_housing_space() {
    let mut moving_heads = 0;
    for (id, text) in common::sample() {
        let f = Fixture::from_json(&text).unwrap();
        let b = build(&f).unwrap();
        let w = b.world_matrices(&[]);
        let (lo, hi) = b.bounds().unwrap();
        let pivot = |j: &Joint| w[j.node].w_axis.xyz();
        let axis = |j: &Joint| w[j.node].transform_vector3(j.axis);
        // A deflector's joints move a mirror, not the fixture.
        let own = |kind: JointKind| {
            b.joints
                .iter()
                .find(|j| j.kind == kind && j.element.is_none())
                .filter(|_| f.template != Template::Deflector)
        };
        let (tilt, pan) = (own(JointKind::Tilt), own(JointKind::Pan));

        let origin = tilt.or(pan).map_or((lo + hi) / 2.0, pivot);
        assert!(
            origin.length() < 1e-5,
            "{id}: housing space is {origin} away from where its origin belongs"
        );
        if let Some(tilt) = tilt {
            assert!(axis(tilt).dot(Vec3::NEG_X) > 0.9999, "{id}: tilt axis");
        }
        if let Some(pan) = pan {
            assert!(axis(pan).dot(Vec3::NEG_Y) > 0.9999, "{id}: pan axis");
        }
        if let (Some(tilt), Some(pan)) = (tilt, pan) {
            moving_heads += 1;
            let up = pivot(pan) - pivot(tilt);
            assert!(
                up.x.abs() < 1e-5 && up.z.abs() < 1e-5 && up.y > 0.0,
                "{id}: the pan bearing is not straight above the tilt pivot: {up}"
            );
        }
        if f.template == Template::Luminaire {
            for h in &b.heads {
                let beam = w[h.node].transform_vector3(h.beam).normalize();
                assert!(beam.dot(Vec3::NEG_Y) > 0.9999, "{id}: beams {beam}");
            }
        }
    }
    assert!(moving_heads > 0, "no sample is a moving head");
}

/// A cell or a bearing outside the box is a part built in the wrong frame.
#[test]
fn every_sample_holds_its_cells_and_pivots_inside_its_box() {
    const SLACK: f32 = 1e-5;
    for (id, text) in common::sample() {
        let b = build(&Fixture::from_json(&text).unwrap()).unwrap();
        let w = b.world_matrices(&[]);
        let (lo, hi) = b.bounds().unwrap();
        assert!(
            lo.is_finite() && hi.is_finite() && (hi - lo).min_element() > 0.0,
            "{id}: the box {lo}..{hi} is degenerate"
        );
        let inside = |p: Vec3| p.cmpge(lo - SLACK).all() && p.cmple(hi + SLACK).all();
        for c in &b.cells {
            let Some(node) = c.node else { continue };
            let at = w[node].transform_point3(c.centre);
            assert!(inside(at), "{id}: cell {} at {at}", c.index);
        }
        for j in &b.joints {
            let at = w[j.node].w_axis.xyz();
            assert!(inside(at), "{id}: {:?} pivot at {at}", j.kind);
        }
    }
}

#[test]
fn every_emitter_mesh_lights_a_cell_that_lists_it() {
    for (id, text) in common::sample() {
        let b = build(&Fixture::from_json(&text).unwrap()).unwrap();
        for n in &b.nodes {
            for m in n.meshes.iter().filter(|m| m.cell.is_some()) {
                let cell = &b.cells[m.cell.unwrap() as usize];
                assert!(
                    !cell.emitters.is_empty(),
                    "{id}: cell {} has a mesh but no emitters",
                    cell.index
                );
            }
        }
        for m in b.nodes.iter().flat_map(|n| &n.meshes) {
            assert_eq!(m.positions.len(), m.normals.len(), "{id}");
            assert!(
                m.indices.iter().all(|&i| (i as usize) < m.positions.len()),
                "{id}"
            );
        }
    }
}

#[test]
fn the_same_spec_builds_the_same_fixture() {
    for (id, text) in common::sample() {
        let f = Fixture::from_json(&text).unwrap();
        assert_eq!(build(&f).unwrap(), build(&f).unwrap(), "{id}");
    }
}

#[test]
fn a_spec_round_trips() {
    for (id, text) in common::sample() {
        let f = Fixture::from_json(&text).unwrap();
        let again = Fixture::from_json(&f.to_json()).unwrap();
        assert_eq!(f, again, "{id}");
        let original: Value = serde_json::from_str(&text).unwrap();
        let written: Value = serde_json::from_str(&f.to_json()).unwrap();
        for key in ["control", "optics"] {
            assert_eq!(original.get(key), written.get(key), "{id}: {key}");
        }
        assert_eq!(
            original.pointer("/meta/provenance"),
            written.pointer("/meta/provenance"),
            "{id}"
        );
    }
}

#[test]
fn a_spec_that_is_not_luma_fixture_0_is_refused() {
    let text = common::sample()
        .remove(0)
        .1
        .replace("luma-fixture/0", "luma-fixture/9");
    assert!(matches!(
        Fixture::from_json(&text),
        Err(luma_fixture::Error::Format(_))
    ));
}

#[test]
fn a_flat_led_panel_paints_the_leds_its_cell_lists() {
    let mut panels = 0;
    for (id, text) in common::sample() {
        let b = build(&Fixture::from_json(&text).unwrap()).unwrap();
        let worlds = b.world_matrices(&[]);
        for (n, node) in b.nodes.iter().enumerate() {
            for m in &node.meshes {
                let Some(pattern) = m.pattern else { continue };
                assert_eq!(m.uvs.len(), m.positions.len(), "{id}");
                let cell = &b.cells[m.cell.expect("a panel lights a cell") as usize];
                let into = worlds[n].inverse() * worlds[cell.node.unwrap()];
                for q in 0..m.positions.len() / 4 {
                    panels += 1;
                    let p = |i: usize| Vec3::from(m.positions[4 * q + i]);
                    let t = |i: usize| Vec2::from(m.uvs[4 * q + i]);
                    let (eu, ev) = (p(1) - p(0), p(3) - p(0));
                    let span = t(2) - t(0);
                    let pitch_u = eu.length() / span.x;
                    let mut on = 0;
                    for e in &cell.emitters {
                        let at = into.transform_point3(e.centre) - p(0);
                        let (a, c) = (
                            at.dot(eu) / eu.length_squared(),
                            at.dot(ev) / ev.length_squared(),
                        );
                        if !(-0.01..=1.01).contains(&a) || !(-0.01..=1.01).contains(&c) {
                            continue;
                        }
                        on += 1;
                        let uv = t(0) + span * Vec2::new(a, c);
                        assert!(pattern.lit(uv.into()), "{id}: an LED at {uv} is dark");
                        if pattern.fill[0] < 0.95 {
                            let past = uv + Vec2::new(0.525 * e.size[0] / pitch_u, 0.0);
                            assert!(!pattern.lit(past.into()), "{id}: no gap at {past}");
                        }
                    }
                    // Rows whose LED centres (half a pitch into each row) it holds.
                    let rows = ((t(2).y - 0.5).floor() - (t(0).y - 0.5).ceil() + 1.0) as u32;
                    assert_eq!(on, rows * pattern.cols, "{id}: LEDs on face {q}");
                }
            }
        }
    }
    assert!(panels > 0, "no sample fixture has a flat LED panel");
}

#[test]
fn a_count_no_fixture_has_is_refused_before_it_is_built() {
    use serde_json::json;
    let huge = json!(4_000_000_000_u32);
    let led = json!({ "emitter": { "kind": "led", "colour": "rgb" } });
    let grid = |rows: &serde_json::Value, child: &serde_json::Value| {
        json!([{ "root": { "layout": { "kind": "grid", "rows": rows, "cols": rows },
                           "child": child } }])
    };
    // Each level asks for little; together they ask for 100^4.
    let nested = (0..3).fold(led.clone(), |child, _| {
        json!({ "cell": true, "layout": { "kind": "grid", "rows": 10, "cols": 10 },
                "child": child })
    });
    let faces = [
        grid(&huge, &led),
        json!([{ "root": { "layout": { "kind": "line", "n": huge }, "child": led } }]),
        grid(&json!(10), &nested),
        json!([{ "zones": [{ "region": [0, 0, 1, 1], "cells": { "rows": huge, "cols": huge },
                             "emitter": { "kind": "led", "rows": huge, "cols": huge } }] }]),
        // 5,000 cells of one LED: fewer LEDs than the limit, more cells.
        json!([{ "root": { "layout": { "kind": "line", "n": 5000 },
                           "child": { "cell": true, "emitter": led["emitter"] } } }]),
    ];
    let (_, text) = common::sample().remove(0);
    for face in faces {
        let mut spec: serde_json::Value = serde_json::from_str(&text).unwrap();
        spec["faces"] = face;
        let built = build(&Fixture::from_json(&spec.to_string()).unwrap());
        assert!(
            matches!(built, Err(luma_fixture::Error::Build(_))),
            "{}",
            spec["faces"]
        );
    }
}
