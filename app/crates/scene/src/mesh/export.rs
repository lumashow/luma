//! Writing a generated mesh as a GLB, for a program that cannot generate it.

use gltf::binary::{Glb, Header};
use serde_json::json;

use super::{Material, MeshData};

/// The mesh as one static node of one primitive: positions, normals and
/// triangles, and `material`'s colour, metalness, roughness and glow. Its texture
/// coordinates and tangents are left out, there being no map to lay on them.
/// The same mesh gives the same bytes.
///
/// # Panics
/// The mesh is past the 4 GiB a GLB can say it holds.
#[must_use]
pub fn glb(mesh: &MeshData, material: &Material) -> Vec<u8> {
    let positions: Vec<_> = mesh.vertices.iter().map(|v| v.position).collect();
    let normals: Vec<_> = mesh.vertices.iter().map(|v| v.normal).collect();
    let (lo, hi) = positions.iter().fold(
        ([f32::MAX; 3], [f32::MIN; 3]),
        |(lo, hi): ([f32; 3], [f32; 3]), p| {
            (
                std::array::from_fn(|i| lo[i].min(p[i])),
                std::array::from_fn(|i| hi[i].max(p[i])),
            )
        },
    );
    // All four-byte numbers, so little-endian is the host's order and every
    // view starts aligned.
    let views: [&[u8]; 3] = [
        bytemuck::cast_slice(&positions),
        bytemuck::cast_slice(&normals),
        bytemuck::cast_slice(&mesh.indices),
    ];
    let bin = views.concat();
    let mut offset = 0;
    let views = views.map(|view| {
        offset += view.len();
        json!({"buffer": 0, "byteOffset": offset - view.len(), "byteLength": view.len()})
    });
    let [r, g, b] = material.base_color.to_array();
    let vertices = mesh.vertices.len();
    let json = json!({
        "asset": {"version": "2.0", "generator": "Luma"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [
            {"attributes": {"POSITION": 0, "NORMAL": 1}, "indices": 2, "material": 0},
        ]}],
        "materials": [{"pbrMetallicRoughness": {
            "baseColorFactor": [r, g, b, 1.0],
            "metallicFactor": material.metallic,
            "roughnessFactor": material.roughness,
        }, "emissiveFactor": material.emissive.to_array()}],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": views,
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": vertices, "type": "VEC3",
             "min": lo, "max": hi},
            {"bufferView": 1, "componentType": 5126, "count": vertices, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5125, "count": mesh.indices.len(), "type": "SCALAR"},
        ],
    });
    Glb {
        header: Header {
            magic: *b"glTF",
            version: 2,
            // Counted by the writer.
            length: 0,
        },
        json: json.to_string().into_bytes().into(),
        bin: Some(bin.into()),
    }
    .to_vec()
    .expect("a mesh a GLB can hold")
}
