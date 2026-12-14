//! Scenes that differ in one authored input, rendered and compared with each
//! other: each test asserts what that input must do to the picture.
//!
//! Every scene is a `luma.renderer-frame/1` descriptor in `goldens/contracts/`:
//! the whole scene, its fixture definitions, clock, output size and subframe
//! count. They are frozen data, edited by hand; `serde_records` also reads
//! every one as a stored record.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;

use luma_render::scene_desc::Scene;
use luma_render::{build_frame, Frame, Renderer};
use luma_scene::definition::Definition;
use serde::Deserialize;

use crate::common::{capture, mean_rgb};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    output_size: [u32; 2],
    subframes: u32,
    time_seconds: f32,
    scene: Scene,
    definitions: BTreeMap<String, Definition>,
}

fn descriptor(id: &str) -> Descriptor {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("goldens/contracts/{id}-1.370.json"));
    let file = File::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let descriptor: Descriptor =
        serde_json::from_reader(file).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(descriptor.scene.id, id);
    descriptor
}

fn build(descriptor: &Descriptor, library: &mut luma_render::assets::Library) -> Frame {
    build_frame(
        &descriptor.scene,
        &descriptor.definitions,
        descriptor.time_seconds,
        library,
    )
    .unwrap()
}

fn render<const N: usize>(ids: [&str; N]) -> [Vec<u8>; N] {
    let mut library = crate::common::library();
    let mut renderer = Renderer::new().unwrap();
    ids.map(|id| {
        let descriptor = descriptor(id);
        let [width, height] = descriptor.output_size;
        let pixels = renderer
            .render(
                &build(&descriptor, &mut library),
                width,
                height,
                descriptor.subframes,
            )
            .unwrap();
        capture(id, &pixels, width, height);
        pixels
    })
}

fn changed_pixels(a: &[u8], b: &[u8]) -> usize {
    a.chunks_exact(4)
        .zip(b.chunks_exact(4))
        .filter(|(a, b)| a[..3] != b[..3])
        .count()
}

#[test]
fn moving_the_sun_changes_the_frame_and_removing_it_darkens_it() {
    let [left, right, off] = render(["sun-direction-left", "sun-direction-right", "sun-off"]);
    assert_ne!(left, right, "moving the sun left the frame unchanged");
    assert!(mean_rgb(&off) < mean_rgb(&left));
}

#[test]
fn shadow_softness_changes_the_shadow() {
    let [hard, soft] = render(["sun-shadow-hard", "sun-shadow-soft"]);
    let changed = changed_pixels(&hard, &soft);
    assert!(
        changed > 1_000,
        "authored hard and soft shadows changed only {changed} pixels"
    );
}

#[test]
fn a_gobo_dims_the_beam_and_meets_itself_across_its_wrap() {
    let [open, negative, positive] =
        render(["one-beam", "gobo-seam-negative", "gobo-seam-positive"]);
    assert_eq!(
        negative, positive,
        "equivalent angles on opposite sides of the gobo wrap must meet without a seam"
    );
    assert!(
        mean_rgb(&negative) < mean_rgb(&open),
        "a gobo must block part of the beam"
    );
}

#[test]
fn fixture_shadows_remove_occluded_in_scatter() {
    let [open, shadowed] = render(["fixture-shadow-open", "fixture-shadowed-beam"]);
    let changed = changed_pixels(&open, &shadowed);
    assert!(
        changed > 500,
        "fixture-cast volumetric shadows changed only {changed} pixels"
    );
    assert!(
        mean_rgb(&shadowed) < mean_rgb(&open),
        "fixture shadows must remove occluded in-scatter"
    );
}

#[test]
fn a_textured_gltf_brings_its_texture_into_the_frame() {
    let frame = build(&descriptor("textured-pbr"), &mut crate::common::library());
    assert!(frame.images.iter().any(|texture| {
        texture.image.width > 1
            && texture.image.height > 1
            && texture
                .image
                .rgba
                .chunks_exact(4)
                .any(|pixel| pixel != &texture.image.rgba[0..4])
    }));
}
