//! `sample-library DIR`: write a made-up library into `DIR` to open the app on.
//!
//! ```sh
//! cargo run -p luma-app --features sample --bin sample-library -- DIR
//! LUMA_CONFIG_DIR=DIR LUMA_FIXTURE_LIBRARY_ROOT=DIR/fixture-library/2026.01.01 LUMA_CLOUD=off \
//!     cargo run -p luma-app -- --inspect-socket DIR/inspect.sock
//! ```
//!
//! `scripts/inspect/open` does both. The library looks like a working one:
//! a venue, "Halcyon Hall", with two rows of moving heads and four laser
//! projectors over a stage of decks; eight tracks with cover art, and one of
//! them, "Night Bloom", with audio, a busy score and a finished conversation
//! with the agent about it; three more with scores written part of the way
//! through; two more venues. Every name is made up, so its screens can be
//! published.
//!
//! It is signed in as a made-up account with a session written here, and has
//! DMX and audio output off. Run the app on it with `LUMA_CLOUD=off`: the
//! session proves nothing to a server. `DIR` must not exist or be empty.

mod session;
mod showcase;

use std::path::{Path, PathBuf};

fn main() {
    let dir = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [dir] if !dir.starts_with('-') => PathBuf::from(dir),
        _ => {
            eprintln!("usage: sample-library DIR");
            std::process::exit(2);
        }
    };
    if std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_some()) {
        eprintln!("sample-library: {} is not empty", dir.display());
        std::process::exit(2);
    }
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| fail("create the library", error));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|error| fail("start a runtime", error));
    runtime.block_on(write(&dir));
    println!("{}", dir.display());
}

async fn write(dir: &Path) {
    showcase::copy_assets(dir);
    let db = luma_lib::database::local::database::init_app_db_at(dir)
        .await
        .unwrap_or_else(|error| fail("create the library database", error));
    showcase::rows(&db.0, dir).await;
    db.0.close().await;

    session::signed_in(dir).await;

    let services = luma_lib::boot::open(luma_lib::boot::Boot {
        storage: luma_lib::storage::StorageRoot::from_path(dir.to_path_buf()),
        // The folder holds the sample's own `fixture-library/`.
        resources_root: dir.to_path_buf(),
        cache_dir: None,
        events: luma_lib::events::Events::discard(),
        identity: luma_lib::boot::Identity::Stored,
        sync: false,
        output: false,
        audio: false,
        usage: false,
    })
    .await
    .unwrap_or_else(|error| fail("open the library", error))
    .services;
    let score = showcase::scores(&services).await;
    showcase::conversation(&services, &score).await;
}

fn fail(what: &str, error: impl std::fmt::Display) -> ! {
    eprintln!("sample-library: could not {what}: {error}");
    std::process::exit(1);
}
