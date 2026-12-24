use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use glam::Vec3;
use luma_scene::mesh::{load, Glb, MeshBounds, MeshData};

#[derive(Clone)]
pub struct HdrImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed linear RGB32F pixels.
    pub rgb: Arc<[f32]>,
}

/// Loads and caches GLBs by path so repeated fixtures share one parse.
#[derive(Default)]
pub struct Library {
    root: PathBuf,
    loaded: HashMap<String, Glb>,
    environments: HashMap<String, HdrImage>,
    procedural: HashMap<String, MeshData>,
    floors: HashMap<(String, bool), crate::floor::Maps>,
    footprints: HashMap<[u32; 2], crate::panel::Footprint>,
    fixtures: HashMap<String, Option<std::sync::Arc<luma_fixture::Built>>>,
    /// Model-space bounds by mesh key, `None` for a mesh with no vertices.
    mesh_bounds: HashMap<String, Option<(Vec3, Vec3)>>,
    housings: HashMap<String, Arc<[MeshData]>>,
    ceiling: Option<(CeilingOf, crate::house::Ceiling)>,
}

/// What a modelled ceiling was measured from. It holds the models, so an equal
/// address is the same model.
struct CeilingOf {
    models: Vec<(Arc<Glb>, glam::Mat4)>,
    points: Vec<glam::Vec2>,
    rig_top: f32,
}

impl CeilingOf {
    fn same(&self, other: &Self) -> bool {
        self.rig_top == other.rig_top
            && self.points == other.points
            && self.models.len() == other.models.len()
            && (self.models.iter().zip(&other.models))
                .all(|(a, b)| Arc::ptr_eq(&a.0, &b.0) && a.1 == b.1)
    }
}

impl Library {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            loaded: HashMap::new(),
            environments: HashMap::new(),
            procedural: HashMap::new(),
            floors: HashMap::new(),
            footprints: HashMap::new(),
            fixtures: HashMap::new(),
            mesh_bounds: HashMap::new(),
            housings: HashMap::new(),
            ceiling: None,
        }
    }

    /// The ceiling the venue's own models put over its house rig. Every frame
    /// asks and a model can have millions of triangles, so the last answer is
    /// kept until a model, or what is rigged, moves.
    pub(crate) fn modelled_ceiling(
        &mut self,
        scene: &crate::scene_desc::Scene,
        room: luma_scene::Aabb,
    ) -> crate::house::Ceiling {
        let models = scene.models();
        if models.is_empty() {
            return crate::house::Ceiling::Open;
        }
        let of = CeilingOf {
            models,
            points: crate::house::points(room),
            rig_top: scene.rig_top(),
        };
        if let Some((_, ceiling)) = self.ceiling.as_ref().filter(|(was, _)| was.same(&of)) {
            return ceiling.clone();
        }
        let triangles = of.models.iter().flat_map(|(glb, at)| glb.triangles(*at));
        let ceiling = crate::house::ceiling_over(&of.points, of.rig_top, triangles);
        self.ceiling = Some((of, ceiling.clone()));
        ceiling
    }

    /// The meshes of the library fixture `key`, in node order, each keyed
    /// `<key>#<node>.<mesh>`. Every frame draws every fixture, and naming its
    /// meshes again cost a string or two a mesh.
    pub(crate) fn housing(&mut self, key: &str, built: &luma_fixture::Built) -> Arc<[MeshData]> {
        let count = built
            .nodes
            .iter()
            .map(|node| node.meshes.len())
            .sum::<usize>();
        if let Some(meshes) = self
            .housings
            .get(key)
            .filter(|meshes| meshes.len() == count)
        {
            return Arc::clone(meshes);
        }
        let mut meshes = Vec::with_capacity(count);
        for (n, node) in built.nodes.iter().enumerate() {
            for (m, mesh) in node.meshes.iter().enumerate() {
                let key = format!("{key}#{n}.{m}");
                let data = self.procedural(&key, || crate::library_housing::mesh_data(mesh));
                meshes.push(MeshData { key, ..data });
            }
        }
        let meshes: Arc<[MeshData]> = meshes.into();
        self.housings.insert(key.to_string(), Arc::clone(&meshes));
        meshes
    }

    /// The bounds of `mesh`'s vertices, measured once per key: a key names
    /// one geometry for the renderer's lifetime ([`MeshData::key`]), and the
    /// cables' measure of a lattice rig walked every vertex of it each frame.
    pub(crate) fn mesh_bounds(&mut self, mesh: &MeshData) -> Option<(Vec3, Vec3)> {
        if let Some(known) = self.mesh_bounds.get(&mesh.key) {
            return *known;
        }
        let (lo, hi) = mesh.vertices.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), vertex| {
                let p = Vec3::from(vertex.position);
                (lo.min(p), hi.max(p))
            },
        );
        let bounds = lo.x.is_finite().then_some((lo, hi));
        self.mesh_bounds.insert(mesh.key.clone(), bounds);
        bounds
    }

    /// A rig's faces
    /// share a handful of beams, and the table behind one is thousands of
    /// samples of the profile: a venue of sixty bars spent 3 ms of every
    /// frame's build on theirs.
    pub(crate) fn footprint(&mut self, cos_beam: f32, cos_field: f32) -> crate::panel::Footprint {
        self.footprints
            .entry([cos_beam.to_bits(), cos_field.to_bits()])
            .or_insert_with(|| crate::panel::Footprint::of(cos_beam, cos_field))
            .clone()
    }

    pub(crate) fn fixture(&mut self, id: &str) -> Option<std::sync::Arc<luma_fixture::Built>> {
        if let Some(known) = self.fixtures.get(id) {
            return known.clone();
        }
        let built = (|| {
            let shipped = self.root.parent()?.join("fixture-library");
            let library = luma_fixture::library::root(Some(&shipped))?;
            let spec = library.join("fixtures").join(format!("{id}.json"));
            let text = std::fs::read_to_string(&spec)
                .inspect_err(|error| log::warn!("{}: {error}", spec.display()))
                .ok()?;
            let fixture = luma_fixture::Fixture::from_json(&text)
                .inspect_err(|error| log::warn!("{}: {error}", spec.display()))
                .ok()?;
            luma_fixture::build(&fixture)
                .inspect_err(|error| log::warn!("{}: {error}", spec.display()))
                .ok()
                .map(std::sync::Arc::new)
        })();
        self.fixtures.insert(id.to_owned(), built.clone());
        built
    }

    /// The frame's own mesh bank is rebuilt per frame, so without this the
    /// lattice of every truss in the venue is baked again for every frame
    /// drawn. The data is immutable and `MeshData` is two `Arc`s, so a hit
    /// costs a hash and two refcounts.
    pub fn procedural(&mut self, key: &str, build: impl FnOnce() -> MeshData) -> MeshData {
        if let Some(mesh) = self.procedural.get(key) {
            return mesh.clone();
        }
        let mesh = build();
        self.procedural.insert(key.to_string(), mesh.clone());
        mesh
    }

    pub fn get(&mut self, rel: &str) -> anyhow::Result<&Glb> {
        if !self.loaded.contains_key(rel) {
            let mut glb = load(&self.root.join(rel))?;
            crate::materials::apply(rel, &mut glb);
            self.loaded.insert(rel.to_string(), glb);
        }
        Ok(&self.loaded[rel])
    }

    pub fn floor(&mut self, name: &str, half: bool) -> anyhow::Result<crate::floor::Maps> {
        let key = (name.to_string(), half);
        if !self.floors.contains_key(&key) {
            let maps = crate::floor::load(&self.root, name, half)?;
            self.floors.insert(key.clone(), maps);
        }
        Ok(self.floors[&key].clone())
    }

    pub fn environment(&mut self, rel: &str) -> anyhow::Result<&HdrImage> {
        if !self.environments.contains_key(rel) {
            let path = self.root.join(rel);
            let image = image::load(
                std::io::BufReader::new(std::fs::File::open(&path)?),
                image::ImageFormat::Hdr,
            )?
            .into_rgb32f();
            let (width, height) = image.dimensions();
            anyhow::ensure!(
                width > 0 && height > 0,
                "empty HDR environment: {}",
                path.display()
            );
            let rgb = image
                .into_raw()
                .into_iter()
                .map(|channel| {
                    if channel.is_finite() {
                        channel.max(0.0)
                    } else {
                        0.0
                    }
                })
                .collect::<Vec<_>>()
                .into();
            self.environments
                .insert(rel.to_string(), HdrImage { width, height, rgb });
        }
        Ok(&self.environments[rel])
    }
}

impl MeshBounds for Library {
    fn bounds(&mut self, mesh: &str) -> anyhow::Result<(Vec3, Vec3)> {
        Ok(self.get(mesh)?.bounds())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_scene::mesh::Vertex;

    fn mesh(key: &str, points: &[[f32; 3]]) -> MeshData {
        MeshData {
            key: key.into(),
            vertices: points
                .iter()
                .map(|&position| Vertex {
                    position,
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0; 2],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                })
                .collect(),
            indices: Arc::from([]),
        }
    }

    #[test]
    fn mesh_bounds_span_the_vertices_and_an_empty_mesh_has_none() {
        let mut lib = Library::new("");
        let tube = mesh(
            "tube",
            &[[-1.0, 0.0, 2.0], [3.0, -4.0, 0.5], [0.0, 5.0, 1.0]],
        );
        assert_eq!(
            lib.mesh_bounds(&tube),
            Some((Vec3::new(-1.0, -4.0, 0.5), Vec3::new(3.0, 5.0, 2.0)))
        );
        assert_eq!(lib.mesh_bounds(&mesh("nothing", &[])), None);
    }
}
