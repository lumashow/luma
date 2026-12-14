//! Every Hue light is drawn as this one lamp, whatever shade the real one
//! sits in: the bridge says what colour a lamp takes, not what it looks
//! like.

use glam::{Mat4, Vec3};
use luma_scene::definition::Definition;
use luma_scene::mesh::{Material, MeshData, Vertex};

use crate::frame::{Bank, Draw, EditorObject, MaterialTextures};
use crate::materials::{ALUMINIUM, POWDER_COAT};

const FROSTED: Material = Material {
    base_color: Vec3::splat(0.82),
    roughness: 0.45,
    ..POWDER_COAT
};

/// How far ahead of the mount, along its normal, the middle of the globe
/// is: where the lamp's light leaves from.
#[must_use]
pub(crate) fn globe_centre_m(def: &Definition) -> f32 {
    let [width, height, _] = def.dimensions_m();
    height - width / 2.0
}

pub(crate) fn draws(
    def: &Definition,
    base: Mat4,
    bank: &mut Bank,
    editor_object: Option<&EditorObject>,
    glow: Vec3,
) -> Vec<Draw> {
    let [width, _, _] = def.dimensions_m();
    let radius = width / 2.0;
    let centre = globe_centre_m(def);
    // The quarter turn puts the lamp's length along the mount axis: its cap
    // on the mount, its globe on the normal.
    let body = base * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
    let mut part = |key: String, build: &dyn Fn() -> MeshData, at: f32, material: Material| Draw {
        mesh: bank.insert(key, build),
        textures: MaterialTextures::default(),
        model: body * Mat4::from_translation(Vec3::Z * at),
        material,
        editor_object: editor_object.cloned(),
    };
    let cap = (radius * 0.45, centre);
    vec![
        part(
            format!("::hue-cap:{}:{}", cap.0, cap.1),
            &|| cylinder(cap.0, cap.1),
            cap.1 / 2.0,
            ALUMINIUM,
        ),
        part(
            format!("::hue-globe:{radius}"),
            &|| globe(radius),
            centre,
            Material {
                emissive: glow,
                ..FROSTED
            },
        ),
    ]
}

fn vertex(position: Vec3, normal: Vec3, tangent: Vec3) -> Vertex {
    Vertex {
        position: position.to_array(),
        normal: normal.to_array(),
        uv: [0.0, 0.0],
        tangent: tangent.extend(1.0).to_array(),
    }
}

fn mesh(vertices: Vec<Vertex>, indices: Vec<u32>) -> MeshData {
    MeshData {
        key: String::new(),
        vertices: vertices.into(),
        indices: indices.into(),
    }
}

fn globe(radius: f32) -> MeshData {
    const AROUND: u32 = 24;
    const DOWN: u32 = 12;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for ring in 0..=DOWN {
        let (sin_polar, cos_polar) = (ring as f32 / DOWN as f32 * std::f32::consts::PI).sin_cos();
        for step in 0..=AROUND {
            let (sin, cos) = (step as f32 / AROUND as f32 * std::f32::consts::TAU).sin_cos();
            let out = Vec3::new(sin_polar * cos, sin_polar * sin, cos_polar);
            vertices.push(vertex(out * radius, out, Vec3::new(-sin, cos, 0.0)));
        }
    }
    for ring in 0..DOWN {
        for step in 0..AROUND {
            let a = ring * (AROUND + 1) + step;
            let b = a + AROUND + 1;
            // Wound to face out.
            indices.extend([a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    mesh(vertices, indices)
}

/// Its ends are
/// inside the mount and the globe, so it has none.
fn cylinder(radius: f32, length: f32) -> MeshData {
    const SIDES: u32 = 20;
    let half = length / 2.0;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for i in 0..=SIDES {
        let (sin, cos) = (i as f32 / SIDES as f32 * std::f32::consts::TAU).sin_cos();
        let out = Vec3::new(cos, sin, 0.0);
        for z in [-half, half] {
            vertices.push(vertex(out * radius + Vec3::Z * z, out, Vec3::Z));
        }
    }
    for i in 0..SIDES {
        let a = i * 2;
        indices.extend([a, a + 2, a + 3, a, a + 3, a + 1]);
    }
    mesh(vertices, indices)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every triangle of a part faces away from its axis: the pipeline culls
    /// back faces, so one wound the other way would be a hole.
    #[test]
    fn every_face_of_a_lamp_faces_out() {
        for (name, part) in [("globe", globe(0.03)), ("cap", cylinder(0.014, 0.08))] {
            for face in part.indices.chunks_exact(3) {
                let [a, b, c] =
                    [0, 1, 2].map(|i| Vec3::from(part.vertices[face[i] as usize].position));
                let normal = (b - a).cross(c - a);
                if normal.length_squared() < 1e-16 {
                    continue; // a pole's sliver
                }
                let mut out = (a + b + c) / 3.0;
                if name == "cap" {
                    out.z = 0.0;
                }
                assert!(normal.dot(out) > 0.0, "{name}: {face:?}");
            }
        }
    }
}
