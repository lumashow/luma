//! Decoding is shared by import, the viewport and agent previews. Only look up
//! a venue file after checking that this account can still fetch it.

use super::{Budget, FileHash, Glb};
use luma_scene::mesh::import::{self, Omission};
use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

type Result<T> = std::result::Result<T, String>;

const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 256 * 1024 * 1024;
static KEPT: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

struct Entry {
    hash: FileHash,
    glb: Arc<Glb>,
    omitted: BTreeSet<Omission>,
    cost: Budget,
    bytes: usize,
}

pub(super) fn load(hash: &FileHash, path: &Path, budget: &mut Budget) -> Result<Arc<Glb>> {
    if let Some((glb, _)) = hit(hash, budget)? {
        return Ok(glb);
    }
    let bytes = crate::sync::venue_files::read_file(path).map_err(|e| e.to_string())?;
    if FileHash::of(&bytes) != *hash {
        return Err("model file changed on disk".into());
    }
    Ok(decode(hash, &bytes, budget)?.0)
}

/// What its maker should know of a model that can be read, each a sentence
/// about it without its name.
pub(crate) fn validate(bytes: &[u8]) -> Result<Vec<String>> {
    let hash = FileHash::of(bytes);
    let mut budget = Budget::default();
    let (glb, omitted) = match hit(&hash, &mut budget)? {
        Some(model) => model,
        None => decode(&hash, bytes, &mut budget)?,
    };
    let mut notes: Vec<String> = omitted
        .iter()
        .map(|omission| format!("is drawn without {omission}"))
        .collect();
    if let Some(area) = glb.plain_glow() {
        notes.push(format!(
            "has {area:.0} m2 of plain emissive surface, which lights the room like a lamp. \
             Set emissive to black on ordinary walls, floors and ceilings, and light them with \
             fixtures or the house level"
        ));
    }
    Ok(notes)
}

type Model = (Arc<Glb>, BTreeSet<Omission>);

fn hit(hash: &FileHash, budget: &mut Budget) -> Result<Option<Model>> {
    let mut cache = KEPT.lock().unwrap();
    let Some(index) = cache.iter().position(|entry| entry.hash == *hash) else {
        return Ok(None);
    };
    // A warm cache must never let a venue exceed its combined import limits.
    *budget = budget.minus(cache[index].cost).map_err(|e| e.to_string())?;
    let entry = cache.remove(index).unwrap();
    let model = (entry.glb.clone(), entry.omitted.clone());
    cache.push_back(entry);
    Ok(Some(model))
}

fn decode(hash: &FileHash, data: &[u8], budget: &mut Budget) -> Result<Model> {
    let before = *budget;
    let model = import::from_slice_within(data, budget).map_err(|e| format!("{e:#}"))?;
    let glb = Arc::new(model.glb);
    let bytes = glb.bytes()
        + size_of_val(glb.nodes.as_slice())
        + size_of_val(glb.primitives.as_slice())
        + glb
            .nodes
            .iter()
            .map(|n| {
                n.name.as_ref().map_or(0, String::capacity) + size_of_val(n.primitives.as_slice())
            })
            .sum::<usize>()
        + glb
            .primitives
            .iter()
            .map(|p| {
                p.material_name.as_ref().map_or(0, String::capacity) + size_of_val(&*p.indices)
            })
            .sum::<usize>(); // reserve for mirrored indices
    if bytes <= MAX_BYTES {
        let entry = Entry {
            hash: hash.clone(),
            glb: glb.clone(),
            omitted: model.omitted.clone(),
            cost: before.minus(*budget).map_err(|e| e.to_string())?,
            bytes,
        };
        let mut cache = KEPT.lock().unwrap();
        if let Some(old) = cache.iter().find(|old| old.hash == *hash) {
            return Ok((old.glb.clone(), old.omitted.clone()));
        }
        let mut total = bytes + cache.iter().map(|e| e.bytes).sum::<usize>();
        while cache.len() >= MAX_ENTRIES || total > MAX_BYTES {
            total -= cache.pop_front().unwrap().bytes;
        }
        cache.push_back(entry);
    }
    Ok((glb, model.omitted))
}
