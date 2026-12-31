//! Layout:
//!
//! ```text
//! agent-workspaces/<thread-id>/
//!   inputs/    host-placed data for the worker
//!   scratch/   the worker's cwd
//!   outputs/   host-registered generated artifacts (figures, exports)
//! ```
//!
//! Artifact references are workspace-relative. Imports resolve symlinks first and land as
//! hard links when the filesystem allows it, falling back to a copy.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::agent_execution::artifacts::codecs;
use crate::agent_execution::bindings::manifest::ArtifactId;
use crate::agent_execution::error::{err, Result};

pub const INPUTS_DIR: &str = "inputs";
pub const SCRATCH_DIR: &str = "scratch";
pub const OUTPUTS_DIR: &str = "outputs";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Tensor,
    Figure,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactEncoding {
    RawLe,
    Npy,
    PcmF32,
    Png,
    Utf8,
}

impl ArtifactEncoding {
    pub fn as_str(self) -> &'static str {
        match self {
            ArtifactEncoding::RawLe => "raw_le",
            ArtifactEncoding::Npy => "npy",
            ArtifactEncoding::PcmF32 => "pcm_f32",
            ArtifactEncoding::Png => "png",
            ArtifactEncoding::Utf8 => "utf8",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            ArtifactEncoding::RawLe => "bin",
            ArtifactEncoding::Npy => "npy",
            ArtifactEncoding::PcmF32 => "pcm",
            ArtifactEncoding::Png => "png",
            ArtifactEncoding::Utf8 => "txt",
        }
    }
}

/// `id` is the map key on the wire, so
/// it is not serialized inside the value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactDescriptor {
    #[serde(skip)]
    pub id: ArtifactId,
    pub kind: ArtifactKind,
    pub encoding: ArtifactEncoding,
    /// Always workspace-relative, always forward-slashed.
    pub rel_path: String,
    pub byte_len: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate_hz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u16>,
}

pub struct ImportRequest<'a> {
    pub source: &'a Path,
    pub kind: ArtifactKind,
    pub encoding: ArtifactEncoding,
}

impl<'a> ImportRequest<'a> {
    pub fn new(source: &'a Path, kind: ArtifactKind, encoding: ArtifactEncoding) -> Self {
        Self {
            source,
            kind,
            encoding,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FileStamp {
    byte_len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn from_metadata(meta: &fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                byte_len: meta.len(),
                modified,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                byte_len: meta.len(),
                modified,
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ImportKey {
    source: PathBuf,
    stamp: FileStamp,
    kind: ArtifactKind,
    encoding: ArtifactEncoding,
}

pub struct ArtifactStore {
    root: PathBuf,
    /// What each unchanged source was already imported as.
    imported: BTreeMap<ImportKey, ArtifactDescriptor>,
}

impl ArtifactStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        for sub in [INPUTS_DIR, SCRATCH_DIR, OUTPUTS_DIR] {
            fs::create_dir_all(root.join(sub))?;
        }
        Ok(Self {
            root,
            imported: BTreeMap::new(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn inputs_dir(&self) -> PathBuf {
        self.root.join(INPUTS_DIR)
    }

    pub fn scratch_dir(&self) -> PathBuf {
        self.root.join(SCRATCH_DIR)
    }

    pub fn outputs_dir(&self) -> PathBuf {
        self.root.join(OUTPUTS_DIR)
    }

    pub fn resolve(&self, rel_path: &str) -> Result<PathBuf> {
        let rel = Path::new(rel_path);
        if rel.is_absolute() {
            return err(format!("artifact path '{rel_path}' must be relative"));
        }
        for component in rel.components() {
            match component {
                Component::Normal(_) => {}
                Component::CurDir => {}
                _ => {
                    return err(format!(
                        "artifact path '{rel_path}' must not traverse outside the workspace"
                    ))
                }
            }
        }
        let joined = self.root.join(rel);
        // Canonicalize the existing prefix so a symlinked component cannot point
        // outside the workspace.
        let anchor = joined.parent().unwrap_or(&self.root);
        let anchor = fs::canonicalize(anchor)
            .map_err(|e| dpe(format!("cannot resolve '{rel_path}': {e}")))?;
        if !anchor.starts_with(&self.root) {
            return err(format!(
                "artifact path '{rel_path}' resolves outside the workspace"
            ));
        }
        let name = joined
            .file_name()
            .ok_or_else(|| dpe(format!("artifact path '{rel_path}' has no file name")))?;
        Ok(anchor.join(name))
    }

    pub fn import(&mut self, request: ImportRequest<'_>) -> Result<ArtifactDescriptor> {
        let source = fs::canonicalize(request.source)
            .map_err(|e| dpe(format!("cannot import '{}': {e}", request.source.display())))?;
        // canonicalize resolved every symlink; whatever it landed on must be a
        // real file, and must not be inside the workspace itself.
        let meta = fs::symlink_metadata(&source)?;
        if !meta.is_file() {
            return err(format!(
                "cannot import '{}': not a regular file",
                request.source.display()
            ));
        }
        if source.starts_with(&self.root) {
            return err(format!(
                "cannot import '{}': source is inside the workspace",
                request.source.display()
            ));
        }

        let import_key = FileStamp::from_metadata(&meta).map(|stamp| ImportKey {
            source: source.clone(),
            stamp,
            kind: request.kind,
            encoding: request.encoding,
        });
        if let Some(existing) = import_key.as_ref().and_then(|key| self.imported.get(key)) {
            if self.resolve(&existing.rel_path).is_ok_and(|p| p.exists()) {
                return Ok(existing.clone());
            }
        }

        let id = ArtifactId::new();
        let file_name = format!("{}.{}", id, request.encoding.extension());
        let dest = self.inputs_dir().join(&file_name);
        place(&source, &dest)?;

        let byte_len = fs::metadata(&dest)?.len();
        let (sample_rate_hz, channels) = if request.encoding == ArtifactEncoding::PcmF32 {
            match crate::audio::read_pcm_header(&dest) {
                Ok(h) => (Some(h.sample_rate), Some(h.channels)),
                Err(e) => {
                    let _ = fs::remove_file(&dest);
                    return Err(e.into());
                }
            }
        } else {
            (None, None)
        };
        if request.encoding == ArtifactEncoding::Npy {
            if let Err(e) = codecs::read_npy_header(&dest) {
                let _ = fs::remove_file(&dest);
                return Err(e);
            }
        }

        let descriptor = ArtifactDescriptor {
            id,
            kind: request.kind,
            encoding: request.encoding,
            rel_path: format!("{INPUTS_DIR}/{file_name}"),
            byte_len,
            sample_rate_hz,
            channels,
        };
        if let Some(key) = import_key {
            self.imported.insert(key, descriptor.clone());
        }
        Ok(descriptor)
    }

    pub fn write_raw_f32(&mut self, data: &[f32]) -> Result<ArtifactDescriptor> {
        self.write_raw(|path| codecs::raw_le::write_f32(path, data))
    }

    pub fn write_raw_f64(&mut self, data: &[f64]) -> Result<ArtifactDescriptor> {
        self.write_raw(|path| codecs::raw_le::write_f64(path, data))
    }

    pub fn write_raw_i64(&mut self, data: &[i64]) -> Result<ArtifactDescriptor> {
        self.write_raw(|path| codecs::raw_le::write_i64(path, data))
    }

    fn write_raw(
        &mut self,
        write: impl FnOnce(&Path) -> Result<u64>,
    ) -> Result<ArtifactDescriptor> {
        let encoding = ArtifactEncoding::RawLe;
        let id = ArtifactId::new();
        let file_name = format!("{}.{}", id, encoding.extension());
        let byte_len = write(&self.inputs_dir().join(&file_name))?;
        Ok(ArtifactDescriptor {
            id,
            kind: ArtifactKind::Tensor,
            encoding,
            rel_path: format!("{INPUTS_DIR}/{file_name}"),
            byte_len,
            sample_rate_hz: None,
            channels: None,
        })
    }

    /// The
    /// worker reports a workspace-relative path; nothing else is trusted.
    pub fn register_output(
        &mut self,
        rel_path: &str,
        kind: ArtifactKind,
        encoding: ArtifactEncoding,
    ) -> Result<ArtifactDescriptor> {
        let expected_prefix = format!("{OUTPUTS_DIR}/");
        if !rel_path.starts_with(&expected_prefix) {
            return err(format!(
                "generated artifact '{rel_path}' must live under '{OUTPUTS_DIR}/'"
            ));
        }
        let abs = self.resolve(rel_path)?;
        let meta = fs::symlink_metadata(&abs)
            .map_err(|e| dpe(format!("generated artifact '{rel_path}': {e}")))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return err(format!(
                "generated artifact '{rel_path}' is not a regular file"
            ));
        }
        let byte_len = if encoding == ArtifactEncoding::Png {
            codecs::read_png_info(&abs)?.byte_len
        } else {
            meta.len()
        };

        let id = ArtifactId::new();
        Ok(ArtifactDescriptor {
            id,
            kind,
            encoding,
            rel_path: rel_path.to_string(),
            byte_len,
            sample_rate_hz: None,
            channels: None,
        })
    }

    pub fn write_manifest(
        &self,
        manifest: &crate::agent_execution::bindings::manifest::BindingManifest,
    ) -> Result<String> {
        let rel = manifest.rel_path();
        let path = self.inputs_dir().join(manifest.file_name());
        fs::write(path, manifest.to_json()?)?;
        Ok(rel)
    }
}

fn place(source: &Path, dest: &Path) -> Result<()> {
    if fs::hard_link(source, dest).is_err() {
        fs::copy(source, dest).map_err(|e| {
            dpe(format!(
                "failed to copy '{}' into the workspace: {e}",
                source.display()
            ))
        })?;
    }
    Ok(())
}

fn dpe(msg: String) -> crate::agent_execution::error::DataPlaneError {
    crate::agent_execution::error::DataPlaneError::new(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ArtifactStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(dir.path().join("thread-1")).unwrap();
        (dir, store)
    }

    fn source_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn open_creates_the_d6_layout() {
        let (_d, s) = store();
        assert!(s.inputs_dir().is_dir());
        assert!(s.scratch_dir().is_dir());
        assert!(s.outputs_dir().is_dir());
    }

    #[test]
    fn import_places_the_file_under_inputs() {
        let (d, mut s) = store();
        let src = source_file(d.path(), "beats.bin", &[0u8; 16]);
        let desc = s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe,
            ))
            .unwrap();
        assert!(desc.rel_path.starts_with("inputs/"));
        assert_eq!(desc.byte_len, 16);

        let abs = s.resolve(&desc.rel_path).unwrap();
        assert!(abs.exists());
        assert_eq!(fs::read(&abs).unwrap(), vec![0u8; 16]);
        assert!(abs.starts_with(s.root()));
    }

    #[test]
    fn import_falls_back_to_copy_when_linking_fails() {
        let (d, s) = store();
        let src = source_file(d.path(), "a.bin", &[1u8; 8]);
        // Pre-create the destination name is not possible (ids are random), so
        // exercise `place` directly against an existing destination, which is
        // what a cross-device link error looks like from the caller's side.
        let dest = s.inputs_dir().join("dest.bin");
        fs::write(&dest, b"placeholder").unwrap();
        place(&src, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), vec![1u8; 8]);
    }

    #[test]
    fn importing_pcm_fills_sample_rate_and_channels() {
        let (d, mut s) = store();
        let src = d.path().join("mix.pcm");
        crate::audio::write_pcm_file(&src, &[0.0; 8], 48000, 2).unwrap();
        let desc = s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::PcmF32,
            ))
            .unwrap();
        assert_eq!(desc.sample_rate_hz, Some(48000));
        assert_eq!(desc.channels, Some(2));
        assert_eq!(desc.byte_len, 18 + 32);
    }

    #[test]
    fn importing_a_corrupt_pcm_fails_and_leaves_nothing_behind() {
        let (d, mut s) = store();
        let src = source_file(d.path(), "bad.pcm", &[0u8; 10]);
        assert!(s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::PcmF32
            ))
            .is_err());
        assert_eq!(fs::read_dir(s.inputs_dir()).unwrap().count(), 0);
    }

    #[test]
    fn importing_a_corrupt_npy_fails() {
        let (d, mut s) = store();
        let src = source_file(d.path(), "bad.npy", b"nope");
        assert!(s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::Npy
            ))
            .is_err());
        assert_eq!(fs::read_dir(s.inputs_dir()).unwrap().count(), 0);
    }

    #[test]
    #[cfg(unix)]
    fn import_resolves_symlinks_to_their_target() {
        let (d, mut s) = store();
        let real = source_file(d.path(), "real.bin", &[7u8; 4]);
        let link = d.path().join("link.bin");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let desc = s
            .import(ImportRequest::new(
                &link,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe,
            ))
            .unwrap();
        let abs = s.resolve(&desc.rel_path).unwrap();
        assert!(!fs::symlink_metadata(&abs).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(abs).unwrap(), vec![7u8; 4]);
    }

    #[test]
    #[cfg(unix)]
    fn import_rejects_dangling_symlinks_and_directories() {
        let (d, mut s) = store();
        let link = d.path().join("dangling");
        std::os::unix::fs::symlink(d.path().join("nope"), &link).unwrap();
        assert!(s
            .import(ImportRequest::new(
                &link,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe
            ))
            .is_err());

        let sub = d.path().join("adir");
        fs::create_dir(&sub).unwrap();
        let e = s
            .import(ImportRequest::new(
                &sub,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe,
            ))
            .unwrap_err();
        assert!(e.message().contains("not a regular file"), "{e}");
    }

    #[test]
    fn import_rejects_sources_inside_the_workspace() {
        let (_d, mut s) = store();
        let inside = s.scratch_dir().join("agent-wrote-this.bin");
        fs::write(&inside, b"x").unwrap();
        let e = s
            .import(ImportRequest::new(
                &inside,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe,
            ))
            .unwrap_err();
        assert!(e.message().contains("inside the workspace"), "{e}");
    }

    #[test]
    fn resolve_rejects_traversal_and_absolute_paths() {
        let (_d, s) = store();
        for bad in [
            "../outside.bin",
            "inputs/../../outside.bin",
            "inputs/../../../etc/passwd",
        ] {
            let e = s.resolve(bad).unwrap_err();
            assert!(e.message().contains("traverse outside"), "{bad}: {e}");
        }
        assert!(s
            .resolve("/etc/passwd")
            .unwrap_err()
            .message()
            .contains("relative"));
    }

    #[test]
    #[cfg(unix)]
    fn resolve_rejects_paths_through_a_symlinked_directory() {
        let (d, s) = store();
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.bin"), b"s").unwrap();
        std::os::unix::fs::symlink(&outside, s.inputs_dir().join("escape")).unwrap();
        let e = s.resolve("inputs/escape/secret.bin").unwrap_err();
        assert!(e.message().contains("resolves outside"), "{e}");
    }

    #[test]
    fn register_output_accepts_only_files_under_outputs() {
        let (_d, mut s) = store();
        let fig = s.outputs_dir().join("fig-1.png");
        let mut png = Vec::new();
        png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1200u32.to_be_bytes());
        png.extend_from_slice(&400u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        fs::write(&fig, &png).unwrap();

        let desc = s
            .register_output(
                "outputs/fig-1.png",
                ArtifactKind::Figure,
                ArtifactEncoding::Png,
            )
            .unwrap();
        assert_eq!(desc.rel_path, "outputs/fig-1.png");
        assert_eq!(desc.byte_len, png.len() as u64);

        let e = s
            .register_output(
                "inputs/fig-1.png",
                ArtifactKind::Figure,
                ArtifactEncoding::Png,
            )
            .unwrap_err();
        assert!(e.message().contains("must live under 'outputs/'"), "{e}");
        assert!(s
            .register_output(
                "outputs/../inputs/fig-1.png",
                ArtifactKind::Figure,
                ArtifactEncoding::Png
            )
            .is_err());
    }

    #[test]
    #[cfg(unix)]
    fn register_output_rejects_symlinked_files() {
        let (d, mut s) = store();
        let real = source_file(d.path(), "real.png", b"whatever");
        std::os::unix::fs::symlink(&real, s.outputs_dir().join("fig.png")).unwrap();
        let e = s
            .register_output(
                "outputs/fig.png",
                ArtifactKind::Figure,
                ArtifactEncoding::Png,
            )
            .unwrap_err();
        assert!(e.message().contains("not a regular file"), "{e}");
    }

    #[test]
    fn fresh_vectors_can_be_materialized_as_inputs() {
        let (_d, mut s) = store();
        let desc = s.write_raw_f32(&[1.0, 2.0, 3.0]).unwrap();
        assert_eq!(desc.byte_len, 12);
        assert_eq!(desc.encoding, ArtifactEncoding::RawLe);
        let abs = s.resolve(&desc.rel_path).unwrap();
        assert_eq!(
            codecs::raw_le::read_f32(&abs, 0, 3).unwrap(),
            [1.0, 2.0, 3.0]
        );
    }

    #[test]
    fn manifest_is_written_into_inputs() {
        use crate::agent_execution::bindings::assembler::BindingBuilder;
        use crate::agent_execution::bindings::manifest::{AgentKind, AnalysisScope};

        let (_d, mut s) = store();
        let a = s.write_raw_f32(&[1.0, 2.0]).unwrap();
        let mut builder = BindingBuilder::new(AgentKind::TrackCopilot, AnalysisScope::default());
        builder.artifact(a.clone()).unwrap();
        builder
            .tensor(
                "features.beats",
                crate::agent_execution::bindings::manifest::TensorRef::new(
                    a.id.clone(),
                    crate::agent_execution::bindings::manifest::DType::F32,
                    vec![2],
                    vec![crate::agent_execution::bindings::manifest::AxisSpec::index(
                        "event", 2,
                    )],
                    crate::agent_execution::bindings::manifest::Provenance::new("beat_this"),
                ),
            )
            .unwrap();
        let manifest = builder.build().unwrap();
        let rel = s.write_manifest(&manifest).unwrap();
        assert!(rel.starts_with("inputs/manifest-r-"));
        let text = fs::read_to_string(s.resolve(&rel).unwrap()).unwrap();
        assert_eq!(text, manifest.to_json().unwrap());
    }

    #[test]
    fn importing_unchanged_file_reuses_existing_artifact() {
        let (d, mut s) = store();
        let src = d.path().join("mix.pcm");
        crate::audio::write_pcm_file(&src, &[0.25; 8], 48000, 2).unwrap();

        let first = s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::PcmF32,
            ))
            .unwrap();

        let second = s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::PcmF32,
            ))
            .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(first.rel_path, second.rel_path);
        assert_eq!(fs::read_dir(s.inputs_dir()).unwrap().count(), 1);
    }

    #[test]
    fn importing_modified_file_creates_a_new_artifact() {
        let (d, mut s) = store();
        let src = source_file(d.path(), "stem.bin", &[1u8; 8]);
        let first = s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe,
            ))
            .unwrap();

        fs::write(&src, &[2u8; 16]).unwrap();
        let second = s
            .import(ImportRequest::new(
                &src,
                ArtifactKind::Tensor,
                ArtifactEncoding::RawLe,
            ))
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(second.byte_len, 16);
        assert_eq!(fs::read_dir(s.inputs_dir()).unwrap().count(), 2);
    }
}
