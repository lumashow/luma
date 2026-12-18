//! Keep the application identifier and platform paths stable so existing
//! libraries, caches, and authored history remain available.

use std::path::{Path, PathBuf};

/// Stable application identifier used by existing installations.
const APP_IDENTIFIER: &str = "com.luma.luma";

/// Root of Luma's durable on-disk data (the platform app config directory).
///
/// macOS: `~/Library/Application Support/com.luma.luma`
/// Linux: `~/.config/com.luma.luma`
/// Windows: `%APPDATA%\com.luma.luma`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageRoot(PathBuf);

impl StorageRoot {
    pub fn from_path(p: PathBuf) -> Self {
        Self(p)
    }

    /// The library this process opens: `LUMA_CONFIG_DIR` when it is set, so a
    /// disposable copy can be pointed at without touching the real one, and
    /// the [platform directory](Self::platform) otherwise.
    pub fn from_env_default() -> Result<Self, String> {
        match std::env::var_os("LUMA_CONFIG_DIR") {
            Some(path) => Ok(Self(PathBuf::from(path))),
            None => Self::platform(),
        }
    }

    pub fn platform() -> Result<Self, String> {
        let base = dirs::config_dir()
            .ok_or_else(|| "Failed to locate the user config directory".to_string())?;
        Ok(Self(base.join(APP_IDENTIFIER)))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// `<root>/fixture-library`: fixture libraries downloaded since the app
    /// was installed, a directory per version.
    pub fn fixture_library_dir(&self) -> PathBuf {
        self.0.join("fixture-library")
    }

    pub fn luma_db_path(&self) -> PathBuf {
        self.0.join("luma.db")
    }

    /// `<root>/tracks` — imported audio files live directly here as `<hash>.<ext>`.
    pub fn tracks_dir(&self) -> PathBuf {
        self.0.join("tracks")
    }

    pub fn art_dir(&self) -> PathBuf {
        self.tracks_dir().join("art")
    }

    /// `<root>/tracks/stems` — parent of the per-track stem directories.
    pub fn stems_root(&self) -> PathBuf {
        self.tracks_dir().join("stems")
    }

    /// `<root>/tracks/mert` — MERT-95M layer-7 feature `.npy` cache.
    pub fn mert_dir(&self) -> PathBuf {
        self.tracks_dir().join("mert")
    }

    /// Recoverable staging area for track deletion. A manifest lets startup
    /// roll files back when SQLite still contains the track, or finish removal
    /// after the catalog transaction committed.
    pub fn track_deletion_trash_dir(&self) -> PathBuf {
        self.tracks_dir().join(".deleting")
    }

    /// `<root>/tracks/cache/<hash>.pcm` — the full stereo-interleaved decode at
    /// [`crate::audio::SAMPLE_RATE`].
    ///
    /// Note this is also what [`crate::audio::cache`] derives file-relatively
    /// from a track under `tracks/` — see that module's `cache_dir_for_track`.
    pub fn mix_pcm_path(&self, track_hash: &str) -> PathBuf {
        self.tracks_dir()
            .join("cache")
            .join(format!("{track_hash}.pcm"))
    }

    /// `<root>/tracks/cache/<hash>_eval_mono.pcm` — mono audio at
    /// [`crate::audio::SAMPLE_RATE`] for the eval engine (skips decode + downmix
    /// on subsequent sessions).
    pub fn eval_mono_pcm_path(&self, track_hash: &str) -> PathBuf {
        self.tracks_dir()
            .join("cache")
            .join(format!("{track_hash}_eval_mono.pcm"))
    }

    pub fn stems_dir(&self, track_hash: &str) -> PathBuf {
        self.stems_root().join(track_hash)
    }

    /// `<root>/tracks/stems/<hash>/cache/<hash>_stem_<stem>.pcm` — the decoded
    /// stem PCM. The doubled hash is not redundant by accident: the stem cache is
    /// written by [`crate::audio::cache`] keyed on the synthetic tag
    /// `"{hash}_stem_{name}"` relative to the stem file's own directory.
    pub fn stem_pcm_path(&self, track_hash: &str, stem_name: &str) -> PathBuf {
        self.stems_dir(track_hash)
            .join("cache")
            .join(format!("{track_hash}_stem_{stem_name}.pcm"))
    }

    /// The compressed stem source on disk, probing `.ogg` → `.flac` → `.wav`
    /// (older runs wrote the latter two). `None` when the stem isn't separated.
    pub fn stem_source_path(&self, track_hash: &str, stem_name: &str) -> Option<PathBuf> {
        find_stem_file(&self.stems_dir(track_hash), stem_name)
    }

    pub fn mert_fullmix_path(&self, track_hash: &str) -> PathBuf {
        self.mert_dir().join(format!("{track_hash}.fullmix.npy"))
    }

    pub fn mert_drum_path(&self, track_hash: &str) -> PathBuf {
        self.mert_dir().join(format!("{track_hash}.drum.npy"))
    }

    /// `<root>/deck-media/audio` — tracks copied from a DJ player, most recently
    /// used kept. Never part of the library or synced.
    pub fn deck_audio_dir(&self) -> PathBuf {
        self.0.join("deck-media").join("audio")
    }

    /// `<root>/deck-media/light` — light the light model made from deck
    /// tracks, most recently used kept. Never part of the library or synced.
    pub fn deck_light_dir(&self) -> PathBuf {
        self.0.join("deck-media").join("light")
    }

    /// `<root>/deck-media/libraries/<key>` — a copy of one player library's
    /// database, laid out as an Engine Library folder.
    pub fn deck_library_dir(&self, key: &str) -> PathBuf {
        self.0.join("deck-media").join("libraries").join(key)
    }

    /// `<root>/models` — model weights Luma cannot *ship* but may fetch from
    /// their source on first use. Currently just the genre worker's
    /// `discogs-effnet-bsdynamic-1.onnx` (CC BY-NC-SA, so never bundled or
    /// committed; `genre::process::ensure_model` downloads it checksum-pinned
    /// from MTG's server). A manually dropped-in file is honored and skips the
    /// download.
    pub fn models_dir(&self) -> PathBuf {
        self.0.join("models")
    }

    /// `<root>/model-catalogs/<provider>.json` — the last model list a gateway
    /// published, so the model picker has rows to show before the refresh
    /// lands. A cache only: deleting it costs one network read.
    pub fn model_catalog_path(&self, provider: &str) -> PathBuf {
        self.0
            .join("model-catalogs")
            .join(format!("{provider}.json"))
    }

    /// `<root>/agent-workspaces` — parent of the per-thread python workspaces
    /// (`<thread-id>/{inputs,scratch,outputs}`).
    pub fn agent_workspaces_dir(&self) -> PathBuf {
        self.0.join("agent-workspaces")
    }

    /// `<root>/agent-figures/<sha>.png` — a python figure's bytes, by the
    /// SHA-256 of the PNG. See [`crate::agent::figures`].
    pub fn agent_figure_path(&self, sha: &str) -> PathBuf {
        self.0.join("agent-figures").join(format!("{sha}.png"))
    }

    /// `<root>/attachments/<sha>` — the PDF, or the original of the picture, a
    /// person attached to a chat message, by the SHA-256 of its bytes. Nothing
    /// uploads the file. See
    /// [`crate::agent::attachment`].
    pub fn attachment_path(&self, sha: &str) -> PathBuf {
        self.0.join("attachments").join(sha)
    }

    /// `<root>/fixture-sources/<sha>` — a manual or photo a venue's own
    /// fixture was written from, by the SHA-256 of its bytes. See
    /// [`crate::fixtures::sources`].
    pub fn fixture_source_path(&self, sha: &str) -> PathBuf {
        self.0.join("fixture-sources").join(sha)
    }

    pub fn ensure_track_storage(&self) -> Result<(), String> {
        for dir in [
            self.tracks_dir(),
            self.art_dir(),
            self.stems_root(),
            self.mert_dir(),
        ] {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        }
        Ok(())
    }
}

/// The file extension album art of `mime` is stored under, locally and in
/// storage. Unknown art is most often JPEG, so that is the fallback.
pub fn art_extension(mime: Option<&str>) -> &'static str {
    match mime {
        Some("image/png") => "png",
        Some("image/gif") => "gif",
        Some("image/bmp") => "bmp",
        _ => "jpg",
    }
}

pub fn cache_dir() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("LUMA_CACHE_DIR") {
        return Ok(PathBuf::from(path));
    }
    dirs::cache_dir()
        .map(|path| path.join(APP_IDENTIFIER))
        .ok_or_else(|| "could not locate a cache directory".to_string())
}

/// Find a stem file by name under `stems_dir`, checking `.ogg` first then
/// `.flac` / `.wav` for backwards compatibility with older runs.
pub fn find_stem_file(stems_dir: &Path, stem_name: &str) -> Option<PathBuf> {
    ["ogg", "flac", "wav"]
        .iter()
        .map(|ext| stems_dir.join(format!("{stem_name}.{ext}")))
        .find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> StorageRoot {
        StorageRoot::from_path(PathBuf::from("/fake/com.luma.luma"))
    }

    /// These literals are the exact strings the pre-centralization call sites
    /// built by hand. Changing one silently orphans every existing cache file.
    #[test]
    fn paths_match_the_legacy_hardcoded_layout() {
        let r = root();
        let h = "abc123";
        assert_eq!(r.tracks_dir(), PathBuf::from("/fake/com.luma.luma/tracks"));
        assert_eq!(r.art_dir(), PathBuf::from("/fake/com.luma.luma/tracks/art"));
        assert_eq!(
            r.stems_root(),
            PathBuf::from("/fake/com.luma.luma/tracks/stems")
        );
        assert_eq!(
            r.mix_pcm_path(h),
            PathBuf::from("/fake/com.luma.luma/tracks/cache/abc123.pcm")
        );
        assert_eq!(
            r.eval_mono_pcm_path(h),
            PathBuf::from("/fake/com.luma.luma/tracks/cache/abc123_eval_mono.pcm")
        );
        assert_eq!(
            r.stems_dir(h),
            PathBuf::from("/fake/com.luma.luma/tracks/stems/abc123")
        );
        assert_eq!(
            r.stem_pcm_path(h, "drums"),
            PathBuf::from("/fake/com.luma.luma/tracks/stems/abc123/cache/abc123_stem_drums.pcm")
        );
        assert_eq!(
            r.mert_fullmix_path(h),
            PathBuf::from("/fake/com.luma.luma/tracks/mert/abc123.fullmix.npy")
        );
        assert_eq!(
            r.mert_drum_path(h),
            PathBuf::from("/fake/com.luma.luma/tracks/mert/abc123.drum.npy")
        );
        assert_eq!(r.models_dir(), PathBuf::from("/fake/com.luma.luma/models"));
        assert_eq!(
            r.agent_workspaces_dir(),
            PathBuf::from("/fake/com.luma.luma/agent-workspaces")
        );
        assert_eq!(
            r.luma_db_path(),
            PathBuf::from("/fake/com.luma.luma/luma.db")
        );
    }

    #[test]
    fn stem_source_probes_ogg_then_flac_then_wav() {
        let tmp = std::env::temp_dir().join(format!("luma-storage-{}", std::process::id()));
        let r = StorageRoot::from_path(tmp.clone());
        let stems = r.stems_dir("h");
        std::fs::create_dir_all(&stems).unwrap();

        assert_eq!(r.stem_source_path("h", "drums"), None);

        std::fs::write(stems.join("drums.wav"), b"x").unwrap();
        assert_eq!(
            r.stem_source_path("h", "drums"),
            Some(stems.join("drums.wav"))
        );

        std::fs::write(stems.join("drums.ogg"), b"x").unwrap();
        assert_eq!(
            r.stem_source_path("h", "drums"),
            Some(stems.join("drums.ogg"))
        );

        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn the_platform_root_ends_in_the_bundle_identifier() {
        let r = StorageRoot::platform().unwrap();
        assert_eq!(
            r.path().file_name().and_then(|s| s.to_str()),
            Some("com.luma.luma")
        );
    }
}
