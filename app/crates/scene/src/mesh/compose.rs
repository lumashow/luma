//! Models put together as one GLB, each standing where it is placed.
//!
//! The sources are joined as files rather than decoded and written again, so
//! their data, materials and pictures stay as their authors made them, what
//! the stage does not draw included. What a static model has no use for is
//! left out: animations, skins, cameras, the scenes a file does not open on,
//! and extensions of anything but a material.

use std::collections::BTreeSet;

use anyhow::{ensure, Context, Result};
use glam::Mat4;
use gltf::binary::{Glb, Header};
use serde_json::{json, Map, Value};

use super::import::{buffers, chunks, parse, sibling, Siblings};

/// The other files a GLB takes pictures from, by name. One with none can stand
/// for itself.
pub fn outside_pictures(bytes: &[u8]) -> Result<Vec<String>> {
    let (json, _) = chunks(bytes)?;
    let document = parse(json)?;
    let uris = document
        .as_json()
        .images
        .iter()
        .filter_map(|i| i.uri.as_deref());
    Ok(uris
        .filter(|uri| !uri.starts_with("data:"))
        .map(|uri| urlencoding::decode(uri).map_or_else(|_| uri.into(), |name| name.into_owned()))
        .collect())
}

/// One GLB of `copies`, each a source by index and where it stands. A source
/// is in the file once however many copies there are, and the pictures it
/// names among `siblings` are put in with it. The same input gives the same
/// bytes.
///
/// # Errors
/// A source is not a GLB [`super::import`] can open.
pub fn compose(
    sources: &[&[u8]],
    siblings: &Siblings,
    copies: &[(usize, Mat4)],
) -> Result<Vec<u8>> {
    let mut out = Merged::default();
    let mut read: Vec<Option<Tree>> = sources.iter().map(|_| None).collect();
    let mut roots = Vec::new();
    for &(source, at) in copies {
        let tree = match &mut read[source] {
            Some(tree) => tree,
            slot => slot.insert(out.add(sources[source], siblings)?),
        };
        let nodes = out.list("nodes");
        let first = nodes.len() + 1;
        roots.push(nodes.len());
        let mut root = Map::new();
        if at != Mat4::IDENTITY {
            root.insert("matrix".into(), json!(at.to_cols_array()));
        }
        if !tree.roots.is_empty() {
            let roots: Vec<usize> = tree.roots.iter().map(|root| root + first).collect();
            root.insert("children".into(), json!(roots));
        }
        nodes.push(root.into());
        for node in &tree.nodes {
            let mut node = node.clone();
            shift_all(node.get_mut("children"), first);
            nodes.push(node);
        }
    }
    out.finish(&roots)
}

/// A source's nodes, whose children are numbered from its own first.
struct Tree {
    nodes: Vec<Value>,
    roots: Vec<usize>,
}

#[derive(Default)]
struct Merged {
    lists: Map<String, Value>,
    bin: Vec<u8>,
    extensions: BTreeSet<String>,
    copyright: BTreeSet<String>,
}

impl Merged {
    fn list(&mut self, name: &str) -> &mut Vec<Value> {
        self.lists
            .entry(name)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("every list starts as one")
    }

    /// Where `data` is in the file, on a four-byte boundary.
    fn store(&mut self, data: &[u8]) -> usize {
        let at = self.bin.len().next_multiple_of(4);
        self.bin.resize(at, 0);
        self.bin.extend_from_slice(data);
        at
    }

    /// Put a source's lists after those already there, every index in them
    /// moved along.
    fn add(&mut self, bytes: &[u8], siblings: &Siblings) -> Result<Tree> {
        let (json, bin) = chunks(bytes)?;
        // Every index is checked here, so the moved ones are good too.
        let document = parse(json)?;
        let scene = document
            .default_scene()
            .or_else(|| document.scenes().next());
        let roots = scene.context("the file has no scene")?;
        let roots = roots.nodes().map(|node| node.index()).collect();
        let stored = buffers(&document, bin)?
            .iter()
            .map(|buffer| self.store(buffer))
            .collect::<Vec<_>>();

        let mut source: Value = serde_json::from_slice(json)?;
        let mut take = |name: &str| match source.get_mut(name).map(Value::take) {
            Some(Value::Array(list)) => list,
            _ => Vec::new(),
        };
        let [accessors, views, samplers, textures, images, materials, meshes] = [
            "accessors",
            "bufferViews",
            "samplers",
            "textures",
            "images",
            "materials",
            "meshes",
        ]
        .map(|name| self.list(name).len());

        for mut view in take("bufferViews") {
            let buffer = view["buffer"].as_u64().context("a view has no buffer")?;
            let base = *stored.get(buffer as usize).context("no such buffer")?;
            view["buffer"] = json!(0);
            view["byteOffset"] = json!(view["byteOffset"].as_u64().unwrap_or(0) + base as u64);
            strip(&mut view);
            self.list("bufferViews").push(view);
        }
        for mut accessor in take("accessors") {
            shift(accessor.get_mut("bufferView"), views);
            if let Some(sparse) = accessor.get_mut("sparse") {
                for part in ["indices", "values"] {
                    shift(sparse[part].get_mut("bufferView"), views);
                }
            }
            strip(&mut accessor);
            self.list("accessors").push(accessor);
        }
        self.list("samplers").extend(take("samplers"));
        for mut texture in take("textures") {
            shift(texture.get_mut("sampler"), samplers);
            shift(texture.get_mut("source"), images);
            strip(&mut texture);
            self.list("textures").push(texture);
        }
        let mut pictures = take("images");
        for image in &mut pictures {
            shift(image.get_mut("bufferView"), views);
            strip(image);
            let outside = |uri: &&str| !uri.starts_with("data:");
            let Some(uri) = image["uri"].as_str().filter(outside) else {
                continue;
            };
            let data = sibling(siblings, uri)
                .with_context(|| format!("the model refers to another file, {uri}"))?;
            let kind = match image::guess_format(data) {
                Ok(image::ImageFormat::Jpeg) => "image/jpeg",
                _ => "image/png",
            };
            let offset = self.store(data);
            let views = self.list("bufferViews");
            *image = json!({"bufferView": views.len(), "mimeType": kind});
            views.push(json!({"buffer": 0, "byteOffset": offset, "byteLength": data.len()}));
        }
        self.list("images").extend(pictures);
        for mut material in take("materials") {
            shift_textures(&mut material, textures);
            named_extensions(&material, &mut self.extensions);
            self.list("materials").push(material);
        }
        for mut mesh in take("meshes") {
            for primitive in mesh["primitives"].as_array_mut().into_iter().flatten() {
                shift(primitive.get_mut("indices"), accessors);
                shift(primitive.get_mut("material"), materials);
                shift_all(primitive.get_mut("attributes"), accessors);
                for target in primitive["targets"].as_array_mut().into_iter().flatten() {
                    shift_all(Some(target), accessors);
                }
                // Indexing above may have put nulls in.
                strip(primitive);
            }
            strip(&mut mesh);
            self.list("meshes").push(mesh);
        }
        let mut nodes = take("nodes");
        for node in &mut nodes {
            shift(node.get_mut("mesh"), meshes);
            if let Some(node) = node.as_object_mut() {
                node.retain(|key, _| !matches!(key.as_str(), "skin" | "camera" | "weights"));
            }
            strip(node);
        }
        let copyright = source["asset"]["copyright"].as_str();
        self.copyright.extend(copyright.map(str::to_owned));
        Ok(Tree { nodes, roots })
    }

    fn finish(self, roots: &[usize]) -> Result<Vec<u8>> {
        let mut json = self.lists;
        json.retain(|_, list| list.as_array().is_some_and(|list| !list.is_empty()));
        let mut asset = json!({"version": "2.0", "generator": "Luma"});
        if !self.copyright.is_empty() {
            let all: Vec<_> = self.copyright.into_iter().collect();
            asset["copyright"] = json!(all.join("; "));
        }
        json.insert("asset".into(), asset);
        json.insert("scene".into(), json!(0));
        json.insert("scenes".into(), json!([{"nodes": roots}]));
        if !self.bin.is_empty() {
            json.insert("buffers".into(), json!([{"byteLength": self.bin.len()}]));
        }
        if !self.extensions.is_empty() {
            json.insert("extensionsUsed".into(), json!(self.extensions));
        }
        let size = self.bin.len() as u64;
        ensure!(
            size <= super::import::MAX_FILE_BYTES,
            "the models are too large together"
        );
        let glb = Glb {
            header: Header {
                magic: *b"glTF",
                version: 2,
                // Counted by the writer.
                length: 0,
            },
            json: Value::Object(json).to_string().into_bytes().into(),
            bin: (!self.bin.is_empty()).then(|| self.bin.into()),
        };
        Ok(glb.to_vec()?)
    }
}

/// Move an index along by `by`.
fn shift(index: Option<&mut Value>, by: usize) {
    if let Some(index) = index.filter(|index| index.is_u64()) {
        *index = json!(index.as_u64().unwrap_or(0) + by as u64);
    }
}

/// [`shift`] for every value of a list or a map of indices.
fn shift_all(indices: Option<&mut Value>, by: usize) {
    match indices {
        Some(Value::Array(list)) => list.iter_mut().for_each(|i| shift(Some(i), by)),
        Some(Value::Object(map)) => map.values_mut().for_each(|i| shift(Some(i), by)),
        _ => {}
    }
}

/// Every `...Texture` of a material names its texture by `index`, those of its
/// extensions as well.
fn shift_textures(value: &mut Value, by: usize) {
    let Value::Object(map) = value else { return };
    for (key, value) in map {
        if key.ends_with("Texture") {
            shift(value.get_mut("index"), by);
        }
        shift_textures(value, by);
    }
}

fn named_extensions(value: &Value, into: &mut BTreeSet<String>) {
    let Value::Object(map) = value else { return };
    for (key, value) in map {
        if let (true, Value::Object(extensions)) = (key == "extensions", value) {
            into.extend(extensions.keys().cloned());
        }
        named_extensions(value, into);
    }
}

/// An extension may hold indices this does not know to move.
fn strip(value: &mut Value) {
    if let Some(map) = value.as_object_mut() {
        map.retain(|key, value| key != "extensions" && !value.is_null());
    }
}

#[cfg(test)]
mod tests {
    use glam::Vec3;

    use super::super::import::{from_slice, from_slice_with_siblings, tests::Model, Omission};
    use super::*;

    /// The corners of every triangle drawn, with its colour.
    fn drawn(bytes: &[u8]) -> Vec<([Vec3; 3], Vec3)> {
        let glb = from_slice(bytes).unwrap().glb;
        let worlds = glb.world_matrices(Mat4::IDENTITY, &Default::default());
        let mut out = Vec::new();
        for (node, world) in glb.nodes.iter().zip(&worlds) {
            for primitive in node.primitives.iter().map(|&p| &glb.primitives[p]) {
                for t in primitive.indices.as_chunks::<3>().0 {
                    let at = |i: u32| {
                        let vertex = primitive.vertices[i as usize].position;
                        world.transform_point3(vertex.into())
                    };
                    out.push((t.map(at), primitive.material.base_color));
                }
            }
        }
        out
    }

    fn colored(color: [f32; 3]) -> Vec<u8> {
        let mut model = Model::triangle();
        let [r, g, b] = color;
        model.json["materials"] =
            json!([{"pbrMetallicRoughness": {"baseColorFactor": [r, g, b, 1.0]}}]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        model.glb()
    }

    #[test]
    fn copies_stand_where_they_are_placed_and_share_their_source() {
        let (red, blue) = (colored([1.0, 0.0, 0.0]), colored([0.0, 0.0, 1.0]));
        let at = [
            Mat4::from_translation(Vec3::X * 3.0),
            Mat4::from_scale(Vec3::new(-2.0, 1.0, 1.0)),
            Mat4::from_rotation_y(0.5),
        ];
        let copies = [(0, at[0]), (1, at[1]), (0, at[2])];
        let sources = [&red[..], &blue[..]];
        let made = compose(&sources, &Siblings::new(), &copies).unwrap();
        assert_eq!(
            made,
            compose(&sources, &Siblings::new(), &copies).unwrap(),
            "the same input, the same bytes"
        );
        assert!(from_slice(&made).unwrap().omitted.is_empty());

        let got = drawn(&made);
        assert_eq!(got.len(), 3);
        for ((corners, color), (source, at)) in got.iter().zip(copies) {
            let (mut want, want_color) = drawn(sources[source])[0];
            if at.determinant() < 0.0 {
                want.swap(1, 2);
            }
            for (got, want) in corners.iter().zip(want) {
                assert!(got.abs_diff_eq(at.transform_point3(want), 1e-5));
            }
            assert_eq!(*color, want_color);
        }
        let twice = compose(&[&red], &Siblings::new(), &[(0, at[0]), (0, at[2])]).unwrap();
        let once = compose(&[&red], &Siblings::new(), &[(0, at[0])]).unwrap();
        assert!(twice.len() - once.len() < red.len() / 2, "stored once");
    }

    #[test]
    fn what_came_with_a_model_is_put_in_the_file() {
        let mut picture = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([9, 8, 7, 255]))
            .write_to(&mut picture, image::ImageFormat::Png)
            .unwrap();
        let picture = picture.into_inner();
        let siblings = Siblings::from([("paint.png", &picture[..])]);
        let mut model = Model::triangle();
        model.json["images"] = json!([{"uri": "paint.png"}]);
        model.json["textures"] = json!([{"source": 0}]);
        model.json["materials"] = json!([{"emissiveTexture": {"index": 0}}]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        let textured = model.glb();
        assert_eq!(outside_pictures(&textured).unwrap(), ["paint.png"]);
        assert!(compose(&[&textured], &Siblings::new(), &[(0, Mat4::IDENTITY)]).is_err());

        // After another source, so that every index has to move.
        let plain = colored([1.0; 3]);
        let copies = [(0, Mat4::IDENTITY), (1, Mat4::IDENTITY)];
        let made = compose(&[&plain, &textured], &siblings, &copies).unwrap();
        assert!(outside_pictures(&made).unwrap().is_empty());
        let read = from_slice(&made).unwrap().glb;
        let was = from_slice_with_siblings(&textured, &siblings).unwrap().glb;
        assert_eq!(read.primitives[1].emissive_image, Some(0));
        assert_eq!(read.images[0].rgba, was.images[0].rgba);
        assert!(read.primitives[0].emissive_image.is_none());
    }

    #[test]
    fn a_static_model_keeps_its_looks_and_drops_its_motion() {
        let mut model = Model::triangle();
        model.json["cameras"] =
            json!([{"type": "perspective", "perspective": {"yfov": 1.0, "znear": 0.1}}]);
        model.json["nodes"][0]["camera"] = json!(0);
        model.json["materials"] = json!([{
            "alphaMode": "BLEND",
            "extensions": {"KHR_materials_ior": {"ior": 1.4}},
        }]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        model.json["extensionsUsed"] = json!(["KHR_materials_ior"]);
        model.json["asset"]["copyright"] = json!("Someone");
        let made = compose(
            &[&model.glb()],
            &Siblings::new(),
            &[(0, Mat4::from_translation(Vec3::X))],
        )
        .unwrap();
        let omitted = from_slice(&made).unwrap().omitted;
        assert!(omitted.contains(&Omission::Transparency));
        assert!(omitted.contains(&Omission::Extension("KHR_materials_ior".into())));
        assert!(!omitted.contains(&Omission::Cameras));
        let (json, _) = chunks(&made).unwrap();
        let json: Value = serde_json::from_slice(json).unwrap();
        assert_eq!(json["asset"]["copyright"], "Someone");
    }
}
