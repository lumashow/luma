//! The slow bakes, kept on disk: a stage is baked once, however often it is
//! opened.
//!
//! A file is named by a hash of everything its bake read, so a changed stage
//! never finds an old one, and holds the bake's arrays as they are in memory.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use bytemuck::{Pod, Zeroable};

use super::stage::{Input, Solved};

/// Part of every file's name: raise it when a bake of the same stage comes out
/// different or is laid out differently.
const VERSION: u32 = 2;
/// The most that is kept. Past either, the bakes longest unused go.
const MOST_FILES: usize = 64;
const MOST_BYTES: u64 = 512 << 20;
const EXTENSION: &str = "bake";

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keep slow bakes in `dir`, from now on. Without this none is kept.
pub fn keep_bakes_in(dir: PathBuf) {
    let _ = DIR.set(dir);
}

fn path(input: &Input) -> Option<PathBuf> {
    let name = input.digest(&VERSION.to_le_bytes());
    Some(DIR.get()?.join(name).with_extension(EXTENSION))
}

pub(super) fn load(input: &Input) -> Option<Solved> {
    let path = path(input)?;
    let solved = read(&path)
        .inspect_err(|error| {
            if error.kind() != io::ErrorKind::NotFound {
                log::warn!("a kept bake could not be read: {error}");
            }
        })
        .ok()?;
    // Its place among the last used.
    let used = File::options().append(true).open(&path);
    let _ = used.and_then(|file| file.set_modified(SystemTime::now()));
    Some(solved)
}

pub(super) fn save(input: &Input, solved: &Solved) {
    let Some(path) = path(input) else { return };
    let kept = write(&path, solved).and_then(|()| prune(path.parent().unwrap_or(&path)));
    if let Err(error) = kept {
        log::warn!("a bake could not be kept: {error}");
    }
}

fn write(path: &Path, solved: &Solved) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    // Whole or not at all, whoever else writes the same one.
    let part = path.with_extension(format!("{}.part", std::process::id()));
    let mut out = BufWriter::new(File::create(&part)?);
    let baked = &solved.baked;
    let written = put(&mut out, &baked.discs)
        .and_then(|()| put(&mut out, &baked.patches))
        .and_then(|()| put(&mut out, &baked.groups))
        .and_then(|()| put(&mut out, &baked.starts))
        .and_then(|()| put(&mut out, &baked.links))
        .and_then(|()| put(&mut out, &baked.air_sky))
        .and_then(|()| put(&mut out, &solved.fog_sky))
        .and_then(|()| out.flush())
        .and_then(|()| fs::rename(&part, path));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

fn put<T: Pod>(out: &mut impl Write, items: &[T]) -> io::Result<()> {
    out.write_all(&(items.len() as u64).to_le_bytes())?;
    out.write_all(bytemuck::cast_slice(items))
}

fn read(path: &Path) -> io::Result<Solved> {
    let file = File::open(path)?;
    let mut left = file.metadata()?.len();
    let mut from = BufReader::new(file);
    let mut solved = Solved::default();
    let baked = &mut solved.baked;
    baked.discs = take(&mut from, &mut left)?;
    baked.patches = take(&mut from, &mut left)?;
    baked.groups = take(&mut from, &mut left)?;
    baked.starts = take(&mut from, &mut left)?;
    baked.links = take(&mut from, &mut left)?;
    baked.air_sky = take(&mut from, &mut left)?;
    solved.fog_sky = take(&mut from, &mut left)?;
    if left != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(solved)
}

fn take<T: Pod + Zeroable>(from: &mut impl Read, left: &mut u64) -> io::Result<Vec<T>> {
    let mut count = [0; 8];
    from.read_exact(&mut count)?;
    let count = u64::from_le_bytes(count);
    // Before anything that big is asked for.
    *left = count
        .checked_mul(std::mem::size_of::<T>() as u64)
        .and_then(|bytes| left.checked_sub(bytes)?.checked_sub(8))
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut items = vec![T::zeroed(); count as usize];
    from.read_exact(bytemuck::cast_slice_mut(&mut items))?;
    Ok(items)
}

fn prune(dir: &Path) -> io::Result<()> {
    let mut kept = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path
            .extension()
            // And what a save that never ended left behind.
            .is_some_and(|extension| extension == EXTENSION || extension == "part")
        {
            let meta = fs::metadata(&path)?;
            kept.push((meta.modified()?, meta.len(), path));
        }
    }
    kept.sort_by_key(|kept| std::cmp::Reverse(kept.0));
    let mut bytes = 0;
    for (index, (_, len, path)) in kept.into_iter().enumerate() {
        bytes += len;
        // The newest stays, however big: it was just made.
        if index > 0 && (index >= MOST_FILES || bytes > MOST_BYTES) {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounce::bake::tests::{baked, room};
    use glam::Vec3;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("luma-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_kept_bake_comes_back_whole_and_a_cut_one_not_at_all() {
        let dir = Dir::new("bake-round");
        let path = dir.0.join("a.bake");
        let solved = Solved {
            baked: baked(
                &room(Vec3::ZERO, Vec3::splat(4.0)),
                &[Vec3::splat(2.0)],
                0.5,
            ),
            fog_sky: Vec::new(),
        };
        write(&path, &solved).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.baked.starts, solved.baked.starts);
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&back.baked.links),
            bytemuck::cast_slice::<_, u8>(&solved.baked.links)
        );
        assert_eq!(back.baked.air_sky, solved.baked.air_sky);
        let whole = fs::read(&path).unwrap();
        for cut in [0, 5, whole.len() / 2, whole.len() - 1] {
            fs::write(&path, &whole[..cut]).unwrap();
            assert!(read(&path).is_err(), "{cut} bytes of {}", whole.len());
        }
    }

    #[test]
    fn the_longest_unused_go_first() {
        let dir = Dir::new("bake-prune");
        let at = |i: usize| dir.0.join(format!("{i}.bake"));
        for i in 0..MOST_FILES + 3 {
            let file = File::create(at(i)).unwrap();
            let age = std::time::Duration::from_secs(1000 - i as u64);
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        prune(&dir.0).unwrap();
        assert!((0..3).all(|i| !at(i).exists()));
        assert!((3..MOST_FILES + 3).all(|i| at(i).exists()));
    }
}
