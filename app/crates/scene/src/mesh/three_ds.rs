//! Reading the static geometry of a `.3ds` file, the other model format an MVR
//! carries.
//!
//! Nothing in the file is believed and no other file is opened. What comes out
//! is a [`Glb`] in glTF's frame, metres and Y-up, read from 3DS's millimetres
//! and Z-up: `(x, y, z)` becomes `(x, z, -y) / 1000`.
//!
//! Only the triangles are read, as one plain-material mesh. Materials, texture
//! coordinates, smoothing groups (the GLB reader's crease angle stands in),
//! lights, cameras and animation are all left out, and so are the master scale
//! and each mesh's local matrix: vertices are taken where the file stores them.
//! A part that relies on its matrix to be mirrored therefore stays unmirrored.

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

use super::{Glb, Material, Node, Primitive, Vertex, creased_normals, generated_tangents};

/// The largest file read.
pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

/// Triangles in one file. Each may take three vertices of its own, and a single
/// buffer of them all stays under the 256 MiB every GPU takes.
const MAX_TRIANGLES: usize = 1_000_000;

/// How far from the model's origin a vertex may lie, millimetres.
const MAX_REACH: f32 = 1e12;

const MAIN: u16 = 0x4D4D;
const EDITOR: u16 = 0x3D3D;
const OBJECT: u16 = 0x4000;
const TRIANGLE_MESH: u16 = 0x4100;
const VERTICES: u16 = 0x4110;
const FACES: u16 = 0x4120;

const CUT_SHORT: &str = "the file is cut short";

/// Read a model from the bytes of a `.3ds` file, off the UI thread.
pub fn from_slice(bytes: &[u8]) -> Result<Glb> {
    ensure!(
        bytes.len() <= MAX_FILE_BYTES,
        "the file is larger than {} MB",
        MAX_FILE_BYTES / (1024 * 1024)
    );
    let mut file = bytes;
    let main = match chunk(&mut file)? {
        Some((MAIN, main)) => main,
        _ => anyhow::bail!("this is not a 3DS file"),
    };
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for editor in children(main, EDITOR)? {
        for object in children(editor, OBJECT)? {
            let name = object.iter().position(|&b| b == 0).context(CUT_SHORT)?;
            for mesh in children(&object[name + 1..], TRIANGLE_MESH)? {
                read_mesh(mesh, &mut vertices, &mut indices)?;
            }
        }
    }
    ensure!(!indices.is_empty(), "the model has nothing to draw");
    let glb = Glb {
        nodes: vec![Node {
            name: None,
            parent: None,
            local: Mat4::IDENTITY,
            primitives: vec![0],
        }],
        primitives: vec![Primitive {
            vertices: vertices.into(),
            indices: indices.into(),
            material: Material::default(),
            material_name: None,
            base_color_image: None,
            normal_image: None,
            metallic_roughness_image: None,
            occlusion_image: None,
            emissive_image: None,
        }],
        images: Vec::new(),
        primitive_keys: Vec::new(),
        image_keys: Vec::new(),
        measured: std::sync::OnceLock::new(),
        node_measured: std::sync::OnceLock::new(),
    };
    // Measured here, as the GLB reader does, so frame assembly never waits.
    let _ = (glb.bounds(), glb.node_bounds(0));
    Ok(glb)
}

/// The next chunk's id and body, taken off the front of `bytes`. A chunk never
/// reaches past the one that holds it.
fn chunk<'a>(bytes: &mut &'a [u8]) -> Result<Option<(u16, &'a [u8])>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let &[a, b, c, d, e, f] = bytes.first_chunk().context(CUT_SHORT)?;
    let length = u32::from_le_bytes([c, d, e, f]) as usize;
    let body = bytes.get(6..length).context(CUT_SHORT)?;
    *bytes = &bytes[length..];
    Ok(Some((u16::from_le_bytes([a, b]), body)))
}

/// The bodies of the chunks in `bytes` with this id. All of `bytes` is checked.
fn children(mut bytes: &[u8], id: u16) -> Result<Vec<&[u8]>> {
    let mut found = Vec::new();
    while let Some((kind, body)) = chunk(&mut bytes)? {
        if kind == id {
            found.push(body);
        }
    }
    Ok(found)
}

/// The fixed-size records a chunk holds, after their count.
fn records<const N: usize>(body: &[u8]) -> Result<&[[u8; N]]> {
    let (&count, rest) = body.split_first_chunk().context(CUT_SHORT)?;
    let length = usize::from(u16::from_le_bytes(count)) * N;
    Ok(rest.get(..length).context(CUT_SHORT)?.as_chunks().0)
}

/// Append one triangle mesh to the model.
fn read_mesh(mut mesh: &[u8], vertices: &mut Vec<Vertex>, indices: &mut Vec<u32>) -> Result<()> {
    let (mut points, mut faces) = (None, None);
    while let Some((id, body)) = chunk(&mut mesh)? {
        let repeated = match id {
            VERTICES => points.replace(records::<12>(body)?).is_some(),
            FACES => faces.replace(records::<8>(body)?).is_some(),
            _ => false,
        };
        ensure!(!repeated, "a mesh lists its vertices or faces twice");
    }
    let faces = faces.unwrap_or_default();
    ensure!(
        indices.len() / 3 + faces.len() <= MAX_TRIANGLES,
        "the model has too many triangles"
    );
    let positions = points
        .unwrap_or_default()
        .iter()
        .map(|point| {
            let [x, y, z] = [0, 4, 8]
                .map(|at| f32::from_le_bytes(std::array::from_fn(|byte| point[at + byte])));
            // `all`, not a maximum, which would pass over a NaN.
            ensure!(
                [x, y, z].iter().all(|v| v.abs() <= MAX_REACH),
                "the model reaches too far from its origin"
            );
            Ok((Vec3::new(x, z, -y) / 1000.0).to_array())
        })
        .collect::<Result<Vec<_>>>()?;
    // The fourth word of a face says which of its edges a wireframe shows.
    let corners = faces
        .iter()
        .flat_map(|&[a, b, c, d, e, f, ..]| [[a, b], [c, d], [e, f]])
        .map(|corner| {
            let index = u32::from(u16::from_le_bytes(corner));
            ensure!(
                (index as usize) < positions.len(),
                "a face refers to a vertex the mesh does not have"
            );
            Ok(index)
        })
        .collect::<Result<Vec<_>>>()?;

    let uvs = vec![[0.0; 2]; positions.len()];
    let (positions, uvs, normals, corners) = creased_normals(&positions, &uvs, &corners);
    let tangents = generated_tangents(&positions, &normals, &uvs, &corners);
    let base = u32::try_from(vertices.len())?;
    indices.extend(corners.into_iter().map(|index| base + index));
    vertices.extend(
        positions
            .into_iter()
            .zip(normals)
            .zip(uvs)
            .zip(tangents)
            .map(|(((position, normal), uv), tangent)| Vertex {
                position,
                normal,
                uv,
                tangent,
            }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use glam::Vec3;

    use super::*;
    use crate::coords::world_from_three;

    fn packed(id: u16, body: &[u8]) -> Vec<u8> {
        let length = u32::try_from(body.len() + 6).unwrap();
        [&id.to_le_bytes()[..], &length.to_le_bytes(), body].concat()
    }

    fn counted(id: u16, count: usize, records: impl IntoIterator<Item = u8>) -> Vec<u8> {
        let count = u16::try_from(count).unwrap().to_le_bytes();
        packed(id, &count.into_iter().chain(records).collect::<Vec<_>>())
    }

    fn points(points: &[[f32; 3]]) -> Vec<u8> {
        let bytes = points.iter().flatten().flat_map(|v| v.to_le_bytes());
        counted(VERTICES, points.len(), bytes)
    }

    fn faces(faces: &[[u16; 3]]) -> Vec<u8> {
        let bytes = faces
            .iter()
            .flat_map(|&[a, b, c]| [a, b, c, 7])
            .flat_map(u16::to_le_bytes);
        counted(FACES, faces.len(), bytes)
    }

    fn object(mesh: &[Vec<u8>]) -> Vec<u8> {
        let mesh = packed(TRIANGLE_MESH, &mesh.concat());
        packed(OBJECT, &[&b"part\0"[..], &mesh].concat())
    }

    fn file(objects: &[Vec<u8>]) -> Vec<u8> {
        packed(MAIN, &packed(EDITOR, &objects.concat()))
    }

    /// A right triangle on the floor, 2 m along x and 3 m along y, facing up.
    const FLOOR: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [2000.0, 0.0, 0.0], [0.0, 3000.0, 0.0]];
    /// One facing -y, standing on the same corner.
    const WALL: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], [0.0, 0.0, 1000.0]];

    fn triangle(at: &[[f32; 3]]) -> Vec<u8> {
        object(&[points(at), faces(&[[0, 1, 2]])])
    }

    fn refusal(bytes: &[u8]) -> String {
        from_slice(bytes).err().expect("accepted").to_string()
    }

    fn world(vertex: &Vertex) -> (Vec3, Vec3) {
        (
            world_from_three(vertex.position.into()),
            world_from_three(vertex.normal.into()),
        )
    }

    #[test]
    fn millimetres_z_up_arrive_as_metres_y_up() {
        let glb = from_slice(&file(&[triangle(&FLOOR)])).unwrap();
        let primitive = &glb.primitives[0];
        for (&index, stored) in primitive.indices.iter().zip(FLOOR) {
            let vertex = &primitive.vertices[index as usize];
            let (position, normal) = world(vertex);
            assert!(position.abs_diff_eq(Vec3::from(stored) / 1000.0, 1e-6));
            assert!(normal.abs_diff_eq(Vec3::Z, 1e-6));
            let tangent = Vec3::from_slice(&vertex.tangent);
            assert!((tangent.length() - 1.0).abs() < 1e-5);
            assert!(tangent.dot(vertex.normal.into()).abs() < 1e-5);
        }
        let (lo, hi) = glb.bounds();
        assert!(lo.abs_diff_eq(Vec3::new(0.0, 0.0, -3.0), 1e-6));
        assert!(hi.abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-6));
    }

    #[test]
    fn meshes_join_into_one_and_keep_their_own_edges() {
        let glb = from_slice(&file(&[triangle(&FLOOR), triangle(&WALL)])).unwrap();
        assert_eq!((glb.nodes.len(), glb.primitives.len()), (1, 1));
        let primitive = &glb.primitives[0];
        let normals: Vec<Vec3> = primitive
            .indices
            .iter()
            .map(|&i| world(&primitive.vertices[i as usize]).1)
            .collect();
        assert_eq!(normals.len(), 6);
        assert!(normals[..3].iter().all(|n| n.abs_diff_eq(Vec3::Z, 1e-6)));
        assert!(normals[3..].iter().all(|n| n.abs_diff_eq(-Vec3::Y, 1e-6)));
    }

    #[test]
    fn what_is_not_geometry_is_passed_over() {
        let mut mesh = faces(&[[0, 1, 2]]);
        // A material group after the faces, inside their chunk.
        mesh.extend(packed(0x4130, b"paint\0\0\0"));
        let length = u32::try_from(mesh.len()).unwrap();
        mesh[2..6].copy_from_slice(&length.to_le_bytes());
        // Faces before vertices, a local matrix, and a light beside the mesh.
        let object = object(&[mesh, packed(0x4160, &[0; 48]), points(&FLOOR)]);
        let light = packed(
            OBJECT,
            &[&b"lamp\0"[..], &packed(0x4600, &[0; 12])].concat(),
        );
        let mut bytes = file(&[packed(0x0100, &[0; 4]), light, object]);
        bytes.extend(b"padding");
        let glb = from_slice(&bytes).unwrap();
        assert_eq!(glb.primitives[0].indices.len(), 3);
    }

    #[test]
    fn a_file_cut_anywhere_is_refused() {
        let bytes = file(&[triangle(&FLOOR)]);
        for length in 0..bytes.len() {
            assert!(from_slice(&bytes[..length]).is_err(), "{length}");
        }
    }

    #[test]
    fn a_broken_file_is_refused_with_its_reason() {
        let one_mesh = |mesh: &[Vec<u8>]| file(&[object(mesh)]);
        let face = || faces(&[[0, 1, 2]]);
        let mut short_length = file(&[triangle(&FLOOR)]);
        short_length[8..12].copy_from_slice(&5u32.to_le_bytes());
        // The file has the bytes, but the object holding the mesh does not.
        let mut past_parent = file(&[triangle(&FLOOR), triangle(&WALL)]);
        // Past the main, editor and object headers, the name and the mesh id.
        let mesh_length = 6 + 6 + 6 + 5 + 2;
        past_parent[mesh_length] += 1;
        let mut overcounted = points(&FLOOR);
        overcounted[6] = 4;
        let cases = [
            (b"glTF\x02\0\0\0".to_vec(), "cut short"),
            (packed(EDITOR, &[]), "not a 3DS file"),
            (file(&[]), "nothing to draw"),
            (one_mesh(&[points(&FLOOR)]), "nothing to draw"),
            (short_length, "cut short"),
            (past_parent, "cut short"),
            (one_mesh(&[overcounted, face()]), "cut short"),
            (one_mesh(&[points(&FLOOR[..2]), face()]), "does not have"),
            (one_mesh(&[face()]), "does not have"),
            (one_mesh(&[points(&FLOOR), face(), face()]), "twice"),
        ];
        for (bytes, reason) in cases {
            let refusal = refusal(&bytes);
            assert!(refusal.contains(reason), "{reason}: {refusal}");
        }
        for bad in [f32::NAN, f32::INFINITY, 2e12] {
            let at = [[bad, 0.0, 0.0], FLOOR[1], FLOOR[2]];
            assert!(refusal(&file(&[triangle(&at)])).contains("too far"));
        }
    }

    #[test]
    fn a_file_cannot_ask_for_more_triangles_than_the_budget() {
        let mut vertices = Vec::new();
        let mut indices = vec![0; (MAX_TRIANGLES - 1) * 3];
        let body = [points(&FLOOR), faces(&[[0, 1, 2]; 2])].concat();
        let error = read_mesh(&body, &mut vertices, &mut indices).unwrap_err();
        assert!(error.to_string().contains("too many triangles"));
        let oversized = vec![0; MAX_FILE_BYTES + 1];
        assert!(refusal(&oversized).contains("larger than"));
    }
}
