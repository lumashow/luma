use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use glam::Vec3;
use luma_scene::mesh::{Glb, MeshBounds, MeshData, load};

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
    housings: Housings,
    floors: HashMap<(String, bool), crate::floor::Maps>,
    footprints: HashMap<[u32; 2], crate::panel::Footprint>,
    fixtures: HashMap<String, Option<std::sync::Arc<luma_fixture::Built>>>,
}

impl Library {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            loaded: HashMap::new(),
            environments: HashMap::new(),
            procedural: HashMap::new(),
            housings: Housings::default(),
            floors: HashMap::new(),
            footprints: HashMap::new(),
            fixtures: HashMap::new(),
        }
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

    /// Only now do we know which meshes this frame still needs.
    pub(crate) fn finish_frame(&mut self) {
        self.housings.finish_frame();
    }

    /// Mesh `index` of the fixture `key` as its spec's `revision` built it.
    pub(crate) fn housing(
        &mut self,
        key: &str,
        revision: u64,
        index: (usize, usize),
        build: impl FnOnce() -> MeshData,
    ) -> MeshData {
        self.housings.mesh(key, revision, index, build)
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

/// How many fixtures' meshes are kept once nothing draws them, and how many
/// bytes. A venue has a handful of fixtures and the largest is some 25 MB, so
/// going back to a venue finds its meshes, and browsing the library does not
/// fill memory.
const MOST_HOUSINGS: usize = 256;
const MOST_HOUSING_BYTES: usize = 256 * 1024 * 1024;

/// The meshes of library and venue fixtures, by fixture. One is kept in one
/// revision: a venue corrects its own fixture under the path it has, and the
/// meshes of the spec it replaced are never asked for again.
#[derive(Default)]
struct Housings {
    frame: u64,
    bytes: usize,
    held: HashMap<String, Housing>,
}

#[derive(Default)]
struct Housing {
    revision: u64,
    /// The last frame that drew it.
    drawn: u64,
    bytes: usize,
    meshes: HashMap<(usize, usize), MeshData>,
}

impl Housings {
    fn mesh(
        &mut self,
        key: &str,
        revision: u64,
        index: (usize, usize),
        build: impl FnOnce() -> MeshData,
    ) -> MeshData {
        if !self.held.contains_key(key) {
            self.held.insert(key.to_owned(), Housing::default());
        }
        let housing = self.held.get_mut(key).expect("inserted above");
        housing.drawn = self.frame;
        if housing.revision != revision {
            self.bytes -= housing.bytes;
            *housing = Housing {
                revision,
                drawn: self.frame,
                ..Housing::default()
            };
        }
        if let Some(mesh) = housing.meshes.get(&index) {
            return mesh.clone();
        }
        let mesh = build();
        let bytes = size_of_val(&*mesh.vertices) + size_of_val(&*mesh.indices);
        housing.meshes.insert(index, mesh.clone());
        housing.bytes += bytes;
        self.bytes += bytes;
        mesh
    }

    /// Drop the fixtures longest undrawn until both bounds hold. Keep the
    /// current frame's working set so a large rig doesn't rebuild every frame.
    fn finish_frame(&mut self) {
        self.frame += 1;
        while self.held.len() > MOST_HOUSINGS || self.bytes > MOST_HOUSING_BYTES {
            let oldest = self
                .held
                .iter()
                .filter(|(_, housing)| housing.drawn + 1 < self.frame)
                .min_by_key(|(_, housing)| housing.drawn)
                .map(|(key, _)| key.clone());
            let Some(housing) = oldest.and_then(|key| self.held.remove(&key)) else {
                return;
            };
            self.bytes -= housing.bytes;
        }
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

    fn mesh(vertices: usize) -> MeshData {
        let vertex = luma_scene::mesh::Vertex {
            position: [0.0; 3],
            normal: [0.0; 3],
            uv: [0.0; 2],
            tangent: [0.0; 4],
        };
        MeshData {
            key: String::new(),
            vertices: vec![vertex; vertices].into(),
            indices: Arc::from([]),
        }
    }

    #[test]
    fn a_corrected_fixture_leaves_none_of_its_old_meshes() {
        let mut housings = Housings::default();
        for index in 0..3 {
            housings.mesh("custom:a", 1, (index, 0), || mesh(10));
        }
        let one = housings.bytes / 3;
        let corrected = housings.mesh("custom:a", 2, (0, 0), || mesh(20));
        assert_eq!(corrected.vertices.len(), 20);
        assert_eq!(housings.bytes, 2 * one);
        assert_eq!(housings.held.len(), 1);
        // The same revision is built once.
        housings.mesh("custom:a", 2, (0, 0), || unreachable!());
    }

    #[test]
    fn undrawn_fixtures_go_oldest_first_and_drawn_ones_stay() {
        let mut housings = Housings::default();
        for n in 0..MOST_HOUSINGS + 5 {
            housings.mesh("stage", 1, (0, 0), || mesh(1));
            housings.mesh(&format!("browsed:{n}"), 1, (0, 0), || mesh(1));
            housings.finish_frame();
        }
        assert_eq!(housings.held.len(), MOST_HOUSINGS);
        assert!(housings.held.contains_key("stage"));
        assert!(!housings.held.contains_key("browsed:0"));

        // One frame that draws more than the bound keeps all of it.
        for n in 0..MOST_HOUSINGS + 5 {
            housings.mesh(&format!("big rig:{n}"), 1, (0, 0), || mesh(1));
        }
        housings.finish_frame();
        assert_eq!(housings.held.len(), MOST_HOUSINGS + 5);

        // Even switching to an empty scene must release the excess.
        housings.finish_frame();
        assert_eq!(housings.held.len(), MOST_HOUSINGS);
    }
}
