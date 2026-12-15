use std::path::{Path, PathBuf};

use crate::boot::{Boot, Identity};
use crate::database::local::{auth, state};
use crate::dispatch::AppServices;
use crate::events::Events;
use crate::storage::StorageRoot;

/// The principal a signed-in test library belongs to. Every synced row has an
/// owner, and rows a test expects to see must carry this one.
pub(crate) const TEST_OWNER: &str = "11111111-2222-3333-4444-555555555555";

pub(crate) async fn signed_in(directory: &Path, resources_root: PathBuf) -> AppServices {
    let state_db = state::init_state_db_at(directory).await.unwrap();
    auth::install_test_session(&state_db.0, TEST_OWNER).await;
    state_db.0.close().await;
    open(directory, resources_root).await
}

pub(crate) async fn signed_out(directory: &Path, resources_root: PathBuf) -> AppServices {
    open(directory, resources_root).await
}

async fn open(directory: &Path, resources_root: PathBuf) -> AppServices {
    crate::boot::open(Boot {
        storage: StorageRoot::from_path(directory.to_path_buf()),
        resources_root,
        cache_dir: None,
        events: Events::discard(),
        identity: Identity::Stored,
        sync: false,
        output: false,
        audio: false,
        usage: false,
    })
    .await
    .unwrap()
    .services
}

/// A resources root under `directory` whose fixture library holds copies of
/// the shipped specs `ids` and nothing else: for a test that needs a library
/// of its own, or one it can edit.
pub(crate) fn resources_with(directory: &Path, ids: &[&str]) -> PathBuf {
    let shipped = crate::resources::fixture_library_root(
        crate::resources::source_resources_root().as_deref(),
    )
    .expect("the shipped library");
    let resources = directory.join("resources");
    let library = resources.join("fixture-library/2026.01.01");
    for id in ids {
        let to = crate::fixtures::library::spec_path(&library, id);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(crate::fixtures::library::spec_path(&shipped, id), to).unwrap();
    }
    resources
}

/// The repository root: this crate sits at `<repo>/backend`.
pub(crate) fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate has a parent directory")
        .to_path_buf()
}

pub(crate) fn write_wav(path: &Path, seconds: u32) {
    let data_len = seconds * 16_000;
    let mut bytes = Vec::with_capacity((44 + data_len) as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&8_000_u32.to_le_bytes());
    bytes.extend_from_slice(&16_000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize((44 + data_len) as usize, 0);
    std::fs::write(path, bytes).unwrap();
}
