use std::path::PathBuf;

use luma_render::{scene_desc::Scene, Catalogue};

fn catalogue() -> Catalogue {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("goldens/scenes.json");
    Catalogue::load(&path).expect("golden catalogue should load")
}

#[test]
fn scene_contract_round_trips_in_canonical_form() {
    let catalogue = catalogue();
    let scene = &catalogue.scenes[0];

    let canonical = serde_json::to_value(scene).expect("scene should serialize");
    let restored: Scene =
        serde_json::from_value(canonical.clone()).expect("serialized scene should deserialize");

    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        canonical,
        "the serialized contract must be a stable round trip"
    );
    assert!(canonical["render"].get("goldenShadowEye").is_none());
}
