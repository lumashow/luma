//! `luma_scene::patch`'s own tests pin the rule over a stub socket table; these
//! pin the *chain* — rows to graph to solve to allocation to rows again —
//! because that is where the pieces are wired together and where a wrong
//! column or a lost pin would actually show up.

use std::path::PathBuf;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::SqlitePool;

use super::*;
use crate::database::local::venue_access::{Read, VenueResource};

const VENUE: &str = "venue-under-test";

/// The shipped fixture library; the real mesh catalog is its sibling.
fn resources_root() -> PathBuf {
    crate::resources::source_resources_root().expect("the shipped bundle")
}

async fn test_pool() -> (tempfile::TempDir, SqlitePool) {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("patch.db");
    // Migrations run with foreign keys off — `20260323000000` rebuilds tables
    // in an order that a live FK graph would refuse — then the real pool turns
    // them back on.
    let migrating = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .journal_mode(SqliteJournalMode::Wal)
                .create_if_missing(true)
                .foreign_keys(false),
        )
        .await
        .expect("migration pool");
    sqlx::migrate!("./migrations")
        .run(&migrating)
        .await
        .expect("migrations");
    migrating.close().await;
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .journal_mode(SqliteJournalMode::Wal)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("pool");
    crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
        .await
        .expect("arm alice");
    sqlx::query("INSERT INTO venues (id, uid, name) VALUES (?, 'alice', 'Patch test')")
        .bind(VENUE)
        .execute(&pool)
        .await
        .expect("venue");
    (directory, pool)
}

/// The catalog's straight truss carries one host socket at its origin whose
/// tangent runs along the span (`luma_scene::catalog::procedural_sockets`), so
/// `u` *is* `along(t)` in metres, which is the number the rule sorts by.
struct Hung {
    id: &'static str,
    run: &'static str,
    along: f64,
    channels: i64,
    pinned: Option<(i64, i64)>,
}

/// Two runs, eight movers on one and six bars on the other, hung in an order
/// that has nothing to do with where they end up — plus one bar whose address
/// the rental company already printed.
fn rig() -> Vec<Hung> {
    let mut rig = Vec::new();
    for (index, along) in [3.5, 0.5, 2.5, 1.5, 3.0, 1.0, 2.0, 0.0]
        .into_iter()
        .enumerate()
    {
        rig.push(Hung {
            id: MOVERS[index],
            run: "run-downstage",
            along,
            channels: 16,
            pinned: None,
        });
    }
    for (index, along) in [1.2, 0.0, 3.6, 2.4, 4.8, 6.0].into_iter().enumerate() {
        rig.push(Hung {
            id: BARS[index],
            run: "run-upstage",
            along,
            channels: 9,
            pinned: (index == 2).then_some((2, 300)),
        });
    }
    rig
}

const MOVERS: [&str; 8] = [
    "mover-0", "mover-1", "mover-2", "mover-3", "mover-4", "mover-5", "mover-6", "mover-7",
];
const BARS: [&str; 6] = ["bar-0", "bar-1", "bar-2", "bar-3", "bar-4", "bar-5"];

async fn seed(pool: &SqlitePool) {
    let root = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES (?, 'alice', ?, 'venue')",
    )
    .bind(&root)
    .bind(VENUE)
    .execute(pool)
    .await
    .expect("root");

    for run in ["run-downstage", "run-upstage"] {
        sqlx::query(
            "INSERT INTO venue_nodes
                 (id, uid, venue_id, kind, catalog_ref, label,
                  parent_id, my_socket, their_socket, roll)
             VALUES (?, 'alice', ?, 'run', 'truss/straight', ?, ?, 'grab', 'floor', 0.0)",
        )
        .bind(run)
        .bind(VENUE)
        .bind(run)
        .bind(&root)
        .execute(pool)
        .await
        .expect("run node");
        sqlx::query(
            "INSERT INTO venue_node_params (id, node_id, key, value) VALUES (?, ?, 'span', 8.0)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(run)
        .execute(pool)
        .await
        .expect("span");
    }

    for fixture in rig() {
        let (universe, address) = fixture.pinned.unwrap_or((1, 1));
        sqlx::query(
            "INSERT INTO fixtures
                (id, uid, venue_id, universe, address, num_channels, manufacturer, model,
                 mode_name, fixture_path, label, address_pinned)
             VALUES (?, 'alice', ?, ?, ?, ?, 'Test', 'Fixture', 'Mode', 'lib:test/fixture', ?, ?)",
        )
        .bind(fixture.id)
        .bind(VENUE)
        .bind(universe)
        .bind(address)
        .bind(fixture.channels)
        .bind(fixture.id)
        .bind(i64::from(fixture.pinned.is_some()))
        .execute(pool)
        .await
        .expect("fixture row");

        sqlx::query(
            "INSERT INTO venue_nodes
                 (id, uid, venue_id, kind, catalog_ref, label,
                  parent_id, my_socket, their_socket, roll)
             VALUES (?, 'alice', ?, 'fixture', ?, ?, ?, 'clamp', 'grab', 0.0)",
        )
        .bind(fixture.id)
        .bind(VENUE)
        .bind(fixture.id)
        .bind(fixture.id)
        .bind(fixture.run)
        .execute(pool)
        .await
        .expect("fixture node");
        sqlx::query(
            "INSERT INTO venue_node_params (id, node_id, key, value) VALUES (?, ?, 'u', ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(fixture.id)
        .bind(fixture.along)
        .execute(pool)
        .await
        .expect("u");
    }
}

async fn seeded() -> (tempfile::TempDir, SqlitePool) {
    let (directory, pool) = test_pool().await;
    seed(&pool).await;
    (directory, pool)
}

async fn read(pool: &SqlitePool) -> VenueAccess<'_, Read> {
    VenueAccess::<Read>::read(pool, VenueResource::Venue(VENUE))
        .await
        .expect("read scope")
}

async fn write(pool: &SqlitePool) -> VenueAccess<'_, Write> {
    VenueAccess::<Write>::write(pool, VenueResource::Venue(VENUE))
        .await
        .expect("write scope")
}

#[tokio::test]
async fn old_socketed_lights_use_the_patch_definition_even_if_the_node_is_stale() {
    let (_dir, pool) = seeded().await;
    sqlx::query("UPDATE venue_nodes SET catalog_ref = NULL WHERE id = ?")
        .bind(MOVERS[0])
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE venue_nodes SET catalog_ref = 'lib:old/fixture' WHERE id = ?")
        .bind(MOVERS[1])
        .execute(&pool)
        .await
        .unwrap();
    let mut access = read(&pool).await;
    let graph = crate::venue_graph::graph(&mut access).await.unwrap();
    for id in &MOVERS[..3] {
        assert_eq!(
            graph.node(id).unwrap().catalog_ref.as_deref(),
            Some("lib:test/fixture")
        );
    }
}

/// The patch as the database holds it: `(id, universe, address, pinned)`.
async fn stored(pool: &SqlitePool) -> Vec<(String, i64, i64, bool)> {
    let mut access = read(pool).await;
    let mut rows: Vec<(String, i64, i64, bool)> = fixtures_db::get_patched_fixtures(&mut access)
        .await
        .expect("patch")
        .into_iter()
        .filter_map(|row| {
            let at = row.footprint()?;
            let (universe, address) = (at.universe().into(), at.address().into());
            Some((row.id, universe, address, row.address_pinned))
        })
        .collect();
    rows.sort();
    rows
}

/// The whole chain on the seeded rows: every row is patched once, on the run
/// it was hung from, as wide as its mode, pinned only if it was pinned; and
/// each run's unpinned fixtures are one gap-free block in the order they hang.
#[tokio::test]
async fn the_plan_patches_every_row_on_its_run_in_hanging_order() {
    let (_dir, pool) = seeded().await;
    let mut access = read(&pool).await;
    let (_, allocation) = plan(&mut access, &resources_root()).await.expect("plan");

    assert!(allocation.notes.is_empty(), "{:?}", allocation.notes);
    assert_eq!(allocation.assignments.len(), rig().len());
    for hung in rig() {
        let assignment = allocation
            .get(hung.id, 0)
            .unwrap_or_else(|| panic!("{} has no address", hung.id));
        assert_eq!(assignment.run.as_deref(), Some(hung.run), "{}", hung.id);
        assert_eq!(i64::from(assignment.footprint.channels()), hung.channels);
        assert_eq!(assignment.pinned, hung.pinned.is_some(), "{}", hung.id);
    }
    for (i, a) in allocation.assignments.iter().enumerate() {
        for b in &allocation.assignments[i + 1..] {
            assert!(
                !a.footprint.overlaps(&b.footprint),
                "{} overlaps {}",
                a.block.fixture,
                b.block.fixture
            );
        }
    }

    for run in ["run-downstage", "run-upstage"] {
        let mut hung: Vec<Hung> = rig()
            .into_iter()
            .filter(|f| f.run == run && f.pinned.is_none())
            .collect();
        hung.sort_by(|a, b| a.along.partial_cmp(&b.along).expect("finite"));
        for pair in hung.windows(2) {
            let at = |id: &str| allocation.get(id, 0).expect("allocated").footprint;
            let (before, after) = (at(pair[0].id), at(pair[1].id));
            assert_eq!(
                (after.universe(), after.address()),
                (before.universe(), before.last() + 1),
                "on {run}, {} does not follow {}",
                pair[1].id,
                pair[0].id
            );
        }
    }
}

/// Take a light out of the patch, as an import writes one the file gives no
/// address. `set_mode` reads its definition, so it is made a real one.
async fn unpatch(pool: &SqlitePool, id: &str) {
    sqlx::query(
        "UPDATE fixtures SET universe = NULL, address = NULL,
             fixture_path = 'lib:chauvet/slimpar-64' WHERE id = ?",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("unpatch");
}

/// A light nobody has patched holds no channels, so others may have them, and
/// nothing gives it an address but a hand.
#[tokio::test]
async fn a_light_that_is_not_patched_holds_nothing_and_is_given_nothing() {
    let (_dir, pool) = seeded().await;
    unpatch(&pool, MOVERS[0]).await;
    let is_out = |rows: Vec<(String, i64, i64, bool)>| !rows.iter().any(|r| r.0 == MOVERS[0]);

    let mut access = write(&pool).await;
    auto_patch(&mut access, &resources_root()).await.unwrap();
    let solved = crate::venue_graph::resolved(&mut access, &resources_root())
        .await
        .unwrap();
    crate::services::distribute::readdress_run(&mut access, &solved, "run-downstage")
        .await
        .unwrap();
    access.commit().await.unwrap();
    assert!(is_out(stored(&pool).await));

    // The truss is packed as if it were not there.
    let mut access = read(&pool).await;
    let rows = fixtures_db::get_patched_fixtures(&mut access)
        .await
        .unwrap();
    let held: i64 = rows
        .iter()
        .filter(|row| row.footprint().is_some())
        .map(|row| row.num_channels)
        .sum();
    let mut cells = 0;
    for universe in universes_in_use(&mut access).await.unwrap() {
        let cell = universe_occupancy(&mut access, universe).await.unwrap();
        assert!(cell
            .iter()
            .all(|c| c.fixture_id.as_deref() != Some(MOVERS[0])));
        cells += cell.iter().filter(|c| c.fixture_id.is_some()).count();
    }
    assert_eq!(cells as i64, held, "an occupied slot with no light on it");
    drop(access);

    // A pin is on an address.
    let mut access = write(&pool).await;
    assert!(matches!(
        set_pinned(&mut access, MOVERS[0], true).await,
        Err(PatchError::Unpatched(_))
    ));
    // Another mode is another width, and still no address.
    let modes = crate::fixtures::definition(&resources_root(), "lib:chauvet/slimpar-64")
        .unwrap()
        .modes
        .clone();
    for mode in &modes {
        let row = set_mode(&mut access, &resources_root(), MOVERS[0], &mode.name, true)
            .await
            .unwrap();
        assert_eq!(row.num_channels, mode.channels.len() as i64);
        assert_eq!(row.patch, Patch::Unpatched);
    }

    let refused = set_address(&mut access, MOVERS[0], 2, 300).await;
    assert!(matches!(refused, Err(PatchError::Collision { .. })));
    set_address(&mut access, MOVERS[0], 5, 10).await.unwrap();
    access.commit().await.unwrap();
    assert!(stored(&pool)
        .await
        .contains(&(MOVERS[0].to_string(), 5, 10, true)));
}

/// An address is whole or absent, whoever writes the row.
#[tokio::test]
async fn the_database_holds_no_half_of_an_address() {
    let (_dir, pool) = seeded().await;
    for half in [
        "UPDATE fixtures SET universe = NULL WHERE id = 'mover-0'",
        "UPDATE fixtures SET address = NULL WHERE id = 'mover-0'",
        "UPDATE fixtures SET universe = NULL, address = NULL, address_pinned = 1 WHERE id = 'mover-0'",
    ] {
        assert!(sqlx::query(half).execute(&pool).await.is_err(), "{half}");
    }
}

#[tokio::test]
async fn auto_patch_writes_physical_order_through_to_the_rows() {
    let (_dir, pool) = seeded().await;
    let before = stored(&pool).await;

    let mut access = write(&pool).await;
    let report = auto_patch(&mut access, &resources_root())
        .await
        .expect("auto");
    access.commit().await.expect("commit");

    let after = stored(&pool).await;
    assert_ne!(before, after, "auto-patch changed nothing at all");
    assert!(report.moved > 0);
    let pinned = |rows: &[(String, i64, i64, bool)]| -> Vec<(String, i64, i64)> {
        rows.iter()
            .filter(|(.., pinned)| *pinned)
            .map(|(id, universe, address, _)| (id.clone(), *universe, *address))
            .collect()
    };
    assert_eq!(pinned(&before).len(), 1);
    assert_eq!(
        pinned(&before),
        pinned(&after),
        "auto-patch moved or unpinned a hand-set address"
    );

    let hung: Vec<&'static str> = {
        let mut downstage: Vec<Hung> = rig()
            .into_iter()
            .filter(|f| f.run == "run-downstage")
            .collect();
        downstage.sort_by(|a, b| a.along.partial_cmp(&b.along).expect("finite"));
        downstage.iter().map(|f| f.id).collect()
    };
    let mut addressed: Vec<(i64, &str)> = after
        .iter()
        .filter(|(id, ..)| hung.contains(&id.as_str()))
        .map(|(id, universe, address, _)| (*universe * 1024 + *address, id.as_str()))
        .collect();
    addressed.sort();
    let by_address: Vec<&str> = addressed.iter().map(|(_, id)| *id).collect();
    assert_eq!(by_address, hung);
}

#[tokio::test]
async fn a_pinned_address_survives_an_allocation_and_the_rest_flow_around_it() {
    let (_dir, pool) = seeded().await;
    let mut access = read(&pool).await;
    let (_, allocation) = plan(&mut access, &resources_root()).await.expect("plan");

    let pinned = allocation.get("bar-2", 0).expect("bar-2 allocated");
    assert!(pinned.pinned);
    assert_eq!(
        (pinned.footprint.universe(), pinned.footprint.address()),
        (2, 300),
        "the printed address moved"
    );
    for other in &allocation.assignments {
        if other.block.fixture != "bar-2" {
            assert!(!other.footprint.overlaps(&pinned.footprint));
        }
    }
}

#[tokio::test]
async fn each_run_is_one_block_and_the_rig_packs_into_one_universe() {
    let (_dir, pool) = seeded().await;
    let mut access = read(&pool).await;
    let (_, allocation) = plan(&mut access, &resources_root()).await.expect("plan");

    let universe_of = |fixture: &str| {
        allocation
            .get(fixture, 0)
            .expect("allocated")
            .footprint
            .universe()
    };
    let movers: std::collections::BTreeSet<u16> = MOVERS.iter().map(|id| universe_of(id)).collect();
    let bars: std::collections::BTreeSet<u16> = BARS
        .iter()
        .filter(|id| **id != "bar-2")
        .map(|id| universe_of(id))
        .collect();
    assert_eq!(movers.len(), 1);
    assert_eq!(bars.len(), 1);
    assert_eq!(movers, bars, "a rig that fits in one universe uses one");
}

#[tokio::test]
async fn a_colliding_address_is_refused_and_the_row_does_not_move() {
    let (_dir, pool) = seeded().await;
    {
        let mut access = write(&pool).await;
        auto_patch(&mut access, &resources_root())
            .await
            .expect("auto");
        access.commit().await.expect("commit");
    }
    let before = stored(&pool).await;
    let victim = before
        .iter()
        .find(|(id, ..)| id == "mover-0")
        .cloned()
        .expect("mover-0");
    let onto = before
        .iter()
        .find(|(id, universe, ..)| id != "mover-0" && *universe == victim.1)
        .cloned()
        .expect("a neighbour in the same universe");

    // A name that is not the id, because the whole claim below is that the
    // sentence carries the one and not the other. The seed labels every row
    // with its own id, which would make the two indistinguishable.
    sqlx::query("UPDATE fixtures SET label = 'Downstage Wash' WHERE id = ?")
        .bind(&onto.0)
        .execute(&pool)
        .await
        .expect("rename the neighbour");

    let mut access = write(&pool).await;
    let refused = set_address(
        &mut access,
        "mover-0",
        u16::try_from(onto.1).expect("universe"),
        u16::try_from(onto.2).expect("address"),
    )
    .await;
    access.commit().await.expect("commit");

    match refused {
        Err(error @ PatchError::Collision { .. }) => {
            let PatchError::Collision {
                conflict_id,
                conflict_label,
                ..
            } = &error
            else {
                unreachable!()
            };
            assert_eq!(conflict_id, &onto.0);
            assert_eq!(conflict_label, "Downstage Wash");
            // What a person reads names the fixture; the id is carried for the
            // page to select by, and never shown.
            let sentence = error.to_string();
            assert!(
                sentence.contains("Downstage Wash"),
                "the refusal did not name the fixture in the way: {sentence}"
            );
            assert!(
                !sentence.contains(&onto.0),
                "the refusal put a uuid in front of a person: {sentence}"
            );
        }
        other => panic!("expected a named collision, got {other:?}"),
    }
    assert_eq!(
        stored(&pool).await,
        before,
        "a refused edit wrote something"
    );
}

#[tokio::test]
async fn an_address_whose_footprint_leaves_the_universe_is_refused() {
    let (_dir, pool) = seeded().await;
    let before = stored(&pool).await;

    let mut access = write(&pool).await;
    // mover-0 is 16 channels wide, so it cannot start on the last channel.
    let refused = set_address(&mut access, "mover-0", 1, luma_scene::patch::UNIVERSE_SIZE).await;
    access.commit().await.expect("commit");

    assert!(
        matches!(refused, Err(PatchError::OutOfRange { .. })),
        "expected a range refusal, got {refused:?}"
    );
    assert_eq!(stored(&pool).await, before);
}

#[tokio::test]
async fn the_database_refuses_an_out_of_range_footprint_even_without_the_service() {
    // The invariant is the table's, not the service's: this is what makes the
    // DMX engine's truncation branch unreachable rather than merely unused.
    let (_dir, pool) = seeded().await;
    // A legal move first, so the refusal below is the range check answering and
    // not write admission refusing every raw statement.
    sqlx::query("UPDATE fixtures SET address = 400 WHERE id = 'mover-0'")
        .execute(&pool)
        .await
        .expect("400 + 16 - 1 = 415 fits");
    let refused = sqlx::query("UPDATE fixtures SET address = 500 WHERE id = 'mover-0'")
        .execute(&pool)
        .await;
    assert!(
        refused.is_err(),
        "500 + 16 - 1 = 515 was written to the patch"
    );
}

#[tokio::test]
async fn setting_an_address_by_hand_pins_it() {
    let (_dir, pool) = seeded().await;
    {
        let mut access = write(&pool).await;
        auto_patch(&mut access, &resources_root())
            .await
            .expect("auto");
        access.commit().await.expect("commit");
    }
    let mut access = write(&pool).await;
    set_address(&mut access, "mover-0", 9, 100)
        .await
        .expect("a free address in an empty universe");
    access.commit().await.expect("commit");

    let row = stored(&pool)
        .await
        .into_iter()
        .find(|(id, ..)| id == "mover-0")
        .expect("mover-0");
    assert_eq!((row.1, row.2, row.3), (9, 100, true));

    let mut access = read(&pool).await;
    let (_, allocation) = plan(&mut access, &resources_root()).await.expect("plan");
    let assignment = allocation.get("mover-0", 0).expect("allocated");
    assert!(assignment.pinned);
    assert_eq!(
        (
            assignment.footprint.universe(),
            assignment.footprint.address()
        ),
        (9, 100)
    );
}

#[tokio::test]
async fn universe_occupancy_is_the_footprint_of_what_is_stored() {
    let (_dir, pool) = seeded().await;
    {
        let mut access = write(&pool).await;
        auto_patch(&mut access, &resources_root())
            .await
            .expect("auto");
        access.commit().await.expect("commit");
    }
    let stored = stored(&pool).await;
    let (id, universe, address, _) = stored
        .iter()
        .find(|(id, ..)| id == "mover-0")
        .cloned()
        .expect("mover-0");

    let mut access = read(&pool).await;
    let cells = universe_occupancy(&mut access, u16::try_from(universe).expect("universe"))
        .await
        .expect("cells");

    assert_eq!(cells.len(), usize::from(luma_scene::patch::UNIVERSE_SIZE));
    let first = &cells[usize::try_from(address).expect("address") - 1];
    assert_eq!(first.fixture_id.as_deref(), Some(id.as_str()));
    assert_eq!(first.channel, 0);
    assert_eq!(first.label.as_deref(), Some("mover-0"));
    assert!(!first.collision);
    let occupied = cells
        .iter()
        .filter(|cell| cell.fixture_id.as_deref() == Some(id.as_str()))
        .count();
    assert_eq!(occupied, 16);
    assert!(cells.iter().all(|cell| !cell.collision));
}

#[tokio::test]
async fn universes_in_use_names_every_universe_the_patch_touches() {
    let (_dir, pool) = seeded().await;
    let mut access = read(&pool).await;
    let universes = universes_in_use(&mut access).await.expect("universes");
    let stored: std::collections::BTreeSet<u16> = stored(&pool)
        .await
        .iter()
        .map(|(_, universe, ..)| u16::try_from(*universe).expect("universe"))
        .collect();
    assert_eq!(universes, stored.into_iter().collect::<Vec<_>>());
}

#[tokio::test]
async fn distributions_and_rebuilds_preserve_other_runs_stored_patch() {
    use crate::services::distribute::{distribute, Request};
    use luma_scene::distribute::Layout;

    for order in [
        ["run-downstage", "run-upstage"],
        ["run-upstage", "run-downstage"],
    ] {
        let (_dir, pool) = seeded().await;
        // A valid stored patch that differs from a full auto-patch, as happens
        // after removing and rebuilding a row in the live venue builder.
        let mut access = write(&pool).await;
        let mut address = 1;
        for mut row in fixtures_db::get_patched_fixtures(&mut access)
            .await
            .unwrap()
        {
            if !row.address_pinned {
                row.patch = Footprint::new(1, address as u16, row.num_channels as u16)
                    .unwrap()
                    .into();
                row.address_pinned = false;
                fixtures_db::update_fixture_patch(&mut access, &row)
                    .await
                    .unwrap();
                address += row.num_channels;
            }
        }
        access.commit().await.unwrap();

        for (step, run) in order.into_iter().cycle().take(4).enumerate() {
            let mut access = write(&pool).await;
            let before = fixtures_db::get_patched_fixtures(&mut access)
                .await
                .unwrap();
            let solved = crate::venue_graph::resolved(&mut access, &resources_root())
                .await
                .unwrap();
            let membership = luma_scene::patch::allocate(&solved, &inputs(&before));
            let request = Request {
                host_node: Some(run),
                host_socket: Some("face_-y"),
                fixture_path: "lib:chauvet/rogue-r2-spot",
                mode_name: "18ch",
                count: 2,
                layout: Layout::At(if step < 2 { -2.0 } else { -3.0 }),
                across_m: 0.0,
                trim_m: 0.0,
                label_prefix: None,
                relay: &[],
            };
            let report = distribute(&mut access, &resources_root(), request.clone())
                .await
                .unwrap();
            assert!(report.refusal.is_none(), "{report:?}");
            assert_eq!(report.fixtures.len(), 2);
            let after = fixtures_db::get_patched_fixtures(&mut access)
                .await
                .unwrap();
            for row in &before {
                if row.address_pinned
                    || membership.get(&row.id, 0).unwrap().run.as_deref() != Some(run)
                {
                    let preserved = after.iter().find(|other| other.id == row.id).unwrap();
                    assert_eq!(
                        (&preserved.patch, preserved.address_pinned),
                        (&row.patch, row.address_pinned),
                        "untouched fixture {} moved",
                        row.id
                    );
                }
            }
            for (index, row) in after.iter().enumerate() {
                for other in &after[index + 1..] {
                    assert!(
                        !row.footprint()
                            .unwrap()
                            .overlaps(&other.footprint().unwrap()),
                        "{} overlaps {} after step {step} on {run}",
                        row.id,
                        other.id
                    );
                }
            }
            if step >= 2 {
                let new_last = report
                    .fixtures
                    .iter()
                    .map(|f| f.address.expect("a DMX fixture is patched"))
                    .max()
                    .unwrap();
                let old_first = before
                    .iter()
                    .filter(|f| {
                        f.fixture_path == request.fixture_path
                            && membership.get(&f.id, 0).unwrap().run.as_deref() == Some(run)
                    })
                    .map(|f| {
                        after
                            .iter()
                            .find(|row| row.id == f.id)
                            .unwrap()
                            .footprint()
                            .map(|at| at.address())
                    })
                    .min()
                    .unwrap();
                assert!(Some(new_last) < old_first);
            }
            let refused = distribute(&mut access, &resources_root(), request.clone())
                .await
                .unwrap();
            assert!(refused.refusal.is_some());
            assert_eq!(
                serde_json::to_value(&after).unwrap(),
                serde_json::to_value(
                    fixtures_db::get_patched_fixtures(&mut access)
                        .await
                        .unwrap()
                )
                .unwrap()
            );
            let ids: Vec<String> = report.fixtures.iter().map(|f| f.id.clone()).collect();
            for id in &ids {
                fixtures_db::delete_fixture(&mut access, id).await.unwrap();
            }
            crate::database::local::venue_graph::delete_nodes(&mut access, &ids)
                .await
                .unwrap();
            let rebuilt = distribute(&mut access, &resources_root(), request)
                .await
                .unwrap();
            assert!(rebuilt.refusal.is_none());
            let rebuilt_rows = fixtures_db::get_patched_fixtures(&mut access)
                .await
                .unwrap();
            for row in after.iter().filter(|row| !ids.contains(&row.id)) {
                let preserved = rebuilt_rows
                    .iter()
                    .find(|other| other.id == row.id)
                    .unwrap();
                assert_eq!(
                    (&preserved.patch, preserved.address_pinned),
                    (&row.patch, row.address_pinned)
                );
            }
            access.commit().await.unwrap();
        }
    }
}

/// The rig here is packed sequentially into universe 1 in the reverse of
/// creation order — a venue nobody has pressed Auto Patch on — so the stored
/// patch and the derived one genuinely disagree. An offer computed against
/// the derivation alone lands on a channel a row is sitting in, and [`admit`]
/// refuses it.
#[tokio::test]
async fn every_offered_slot_is_one_admit_accepts_even_before_an_auto_patch() {
    let (_dir, pool) = seeded().await;
    {
        let mut address = 1i64;
        let mut access = write(&pool).await;
        for mut row in fixtures_db::get_patched_fixtures(&mut access)
            .await
            .expect("patch")
            .into_iter()
            .rev()
        {
            row.patch = Footprint::new(1, address as u16, row.num_channels as u16)
                .unwrap()
                .into();
            row.address_pinned = false;
            fixtures_db::update_fixture_patch(&mut access, &row)
                .await
                .expect("repack");
            address += row.num_channels;
        }
        access.commit().await.expect("commit");
    }

    let mut access = read(&pool).await;
    let occupancy = occupancy(&mut access).await.expect("occupancy");
    // The rule and the rows disagree, or this would prove nothing.
    let (_, derived) = plan(&mut access, &resources_root()).await.expect("plan");
    let stored = fixtures_db::get_patched_fixtures(&mut access)
        .await
        .expect("patch");
    assert!(
        derived.assignments.iter().any(|a| {
            stored
                .iter()
                .any(|row| row.id == a.block.fixture && row.footprint() != Some(a.footprint))
        }),
        "the rule orders the rig by where it hangs; the rows do not"
    );

    for run in [None, Some("run-downstage"), Some("run-upstage")] {
        let slots = next_addresses(&mut access, &resources_root(), run, 16, 3)
            .await
            .expect("slots");
        assert_eq!(slots.len(), 3);
        for slot in &slots {
            occupancy
                .admit(None, slot.universe(), slot.address(), slot.channels())
                .unwrap_or_else(|error| {
                    panic!("{run:?} was offered {slot:?}, which is refused: {error}")
                });
        }
    }
}

#[tokio::test]
async fn next_addresses_hands_out_slots_nothing_else_holds() {
    let (_dir, pool) = seeded().await;
    {
        let mut access = write(&pool).await;
        auto_patch(&mut access, &resources_root())
            .await
            .expect("auto");
        access.commit().await.expect("commit");
    }
    let mut access = read(&pool).await;
    let slots = next_addresses(&mut access, &resources_root(), Some("run-downstage"), 12, 4)
        .await
        .expect("slots");
    assert_eq!(slots.len(), 4);

    let occupancy = occupancy(&mut access).await.expect("occupancy");
    for slot in &slots {
        assert_eq!(occupancy.conflict(slot), None, "{slot:?} is already taken");
    }
    for pair in slots.windows(2) {
        assert!(!pair[0].overlaps(&pair[1]));
    }
}

#[tokio::test]
async fn stage_restore_only_changes_different_rows() {
    let (_directory, pool) = seeded().await;
    let fixtures = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &fixtures, VENUE);
    let original = stage.rows().await.unwrap();
    let patch = patched(&pool).await;
    // `updated_at` is what a write moves now; an untouched row keeps its own.
    let versions = |pool: SqlitePool| async move {
        sqlx::query_as::<_, (String, String)>(
            "SELECT 'node:' || id, updated_at FROM venue_nodes
             UNION ALL SELECT 'param:' || node_id || ':' || key, updated_at FROM venue_node_params
             ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let before = versions(pool.clone()).await;
    stage.restore(&original, &patch).await.unwrap();
    assert_eq!(
        versions(pool.clone()).await,
        before,
        "no-op undo must not rewrite rows"
    );

    let mut edited = original.clone();
    edited
        .params
        .get_mut("run-downstage")
        .unwrap()
        .insert("span".into(), 6.0);
    stage.restore(&edited, &patch).await.unwrap();
    let after = versions(pool.clone()).await;
    let changed: Vec<_> = before.iter().zip(&after).filter(|(a, b)| a != b).collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].1 .0, "param:run-downstage:span");
    stage.restore(&original, &patch).await.unwrap();
    assert_eq!(stage.rows().await.unwrap().params, original.params);
    // A snapshot that drops a parent and keeps its children reparents them
    // before the parent goes, so the delete takes nothing the snapshot keeps.
    let mut reduced = original.clone();
    reduced.nodes.retain(|node| node.id != "run-downstage");
    reduced.params.remove("run-downstage");
    for node in &mut reduced.nodes {
        if let Some(placement) = node.placement.as_mut() {
            if placement.parent == "run-downstage" {
                placement.parent = "run-upstage".into();
            }
        }
    }
    stage.restore(&reduced, &patch).await.unwrap();
    let restored = stage.rows().await.unwrap();
    assert_eq!(restored.nodes, reduced.nodes);
    assert_eq!(restored.params, reduced.params);
    assert_eq!(
        paperwork(&patched(&pool).await),
        paperwork(&patch),
        "every light kept its patch row"
    );
    stage.restore(&original, &patch).await.unwrap();
    let restored = stage.rows().await.unwrap();
    assert_eq!(restored.nodes, original.nodes);
    assert_eq!(restored.params, original.params);
}

#[tokio::test]
async fn deleting_a_truss_deletes_its_lights_and_undo_restores_them() {
    let (_directory, pool) = seeded().await;
    // The seed stacks every light on 1/1; a real patch never overlaps, and
    // undo checks the address it brings a light back to.
    let mut access = write(&pool).await;
    auto_patch(&mut access, &resources_root())
        .await
        .expect("auto");
    access.commit().await.expect("commit");
    let fixtures = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &fixtures, VENUE);
    let snapshot = stage.rows().await.unwrap();
    let patch = patched(&pool).await;

    stage
        .delete_subtrees(&["run-downstage".to_string()])
        .await
        .unwrap();
    let after = stage.rows().await.unwrap();
    let left = patched(&pool).await;
    for mover in MOVERS {
        assert!(
            !after.nodes.iter().any(|node| node.id == mover),
            "{mover} left with its truss"
        );
        assert!(
            !left.iter().any(|row| row.id == mover),
            "{mover}'s patch row left with it"
        );
    }
    assert!(
        left.iter()
            .all(|row| after.nodes.iter().any(|node| node.id == row.id)),
        "no patch row is left without a node"
    );

    stage.restore(&snapshot, &patch).await.unwrap();
    assert_eq!(stage.rows().await.unwrap().nodes, snapshot.nodes);
    assert_eq!(
        paperwork(&patched(&pool).await),
        paperwork(&patch),
        "the lights came back where they were patched"
    );
}

/// Lights that return together are held to the rule among themselves too, and
/// to a light patched where one of them was; a refusal brings none of them back.
#[tokio::test]
async fn undo_brings_back_no_light_onto_taken_channels() {
    let (_directory, pool) = seeded().await;
    let mut access = write(&pool).await;
    auto_patch(&mut access, &resources_root())
        .await
        .expect("auto");
    access.commit().await.expect("commit");
    let fixtures = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &fixtures, VENUE);
    let snapshot = stage.rows().await.unwrap();
    let patch = patched(&pool).await;
    let place = |id: &str| {
        let row = patch.iter().find(|row| row.id == id).unwrap();
        row.patch.clone()
    };
    stage
        .delete_subtrees(&["run-downstage".to_string()])
        .await
        .unwrap();
    let left = patched(&pool).await;
    assert!(MOVERS.iter().all(|id| !left.iter().any(|r| r.id == *id)));

    for taken in [MOVERS[0], left[0].id.as_str()] {
        let mut overlapping = patch.clone();
        let last = overlapping.iter_mut().find(|row| row.id == MOVERS[5]);
        let last = last.unwrap();
        last.patch = place(taken);
        let refused = stage.restore(&snapshot, &overlapping).await.unwrap_err();
        assert!(
            matches!(refused, crate::services::stage_ops::StageError::Refused(_)),
            "{refused}"
        );
        assert_eq!(paperwork(&patched(&pool).await), paperwork(&left));
    }

    stage.restore(&snapshot, &patch).await.unwrap();
    assert_eq!(paperwork(&patched(&pool).await), paperwork(&patch));
}

/// A truss of lights taken off the floor and held by a transform, through the
/// database and back: it stands where it stood, its lights still hang on it,
/// and it follows its new parent. Undo puts the joint back.
#[tokio::test]
async fn a_piece_held_by_a_transform_is_stored_and_follows_its_parent() {
    use luma_scene::venue::{Edge, LocalTransform, ResolvedVenue};

    let (_directory, pool) = seeded().await;
    let mut access = write(&pool).await;
    auto_patch(&mut access, &resources_root())
        .await
        .expect("auto");
    access.commit().await.expect("commit");
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &resources, VENUE);
    // Read afresh each time, so what is asserted is what was stored.
    let solved = || async {
        crate::venue_graph::resolved(&mut read(&pool).await, &resources)
            .await
            .expect("the venue resolves")
    };
    let world = |solved: &ResolvedVenue, id: &str| solved.pose(id).expect("placed").world;

    let before = solved().await;
    let (snapshot, patch) = (stage.rows().await.unwrap(), patched(&pool).await);
    let carried = ["run-downstage", MOVERS[0], MOVERS[5]];
    let transform = LocalTransform::between(
        world(&before, "run-upstage"),
        world(&before, "run-downstage"),
    )
    .unwrap();
    stage
        .rehang("run-downstage", Edge::free("run-upstage", transform))
        .await
        .unwrap();
    let held = solved().await;
    for id in carried {
        assert!(
            world(&held, id).abs_diff_eq(world(&before, id), 1e-9),
            "{id} moved when its truss changed hands"
        );
    }
    assert_eq!(paperwork(&patched(&pool).await), paperwork(&patch));

    // The surface it left says nothing about it any more, and cannot be used
    // to move it.
    for key in ["u", "trim", "yaw"] {
        stage
            .set_params(
                "run-downstage",
                [(key.to_string(), 1.0)].into(),
                None,
                crate::services::stage_ops::Frame::Stored,
            )
            .await
            .expect_err("a transform is the one thing that places it");
    }

    stage
        .set_params(
            "run-upstage",
            [("u".to_string(), 3.0), ("yaw".to_string(), 0.8)].into(),
            None,
            crate::services::stage_ops::Frame::Stored,
        )
        .await
        .unwrap();
    let moved = solved().await;
    let motion = world(&moved, "run-upstage") * world(&held, "run-upstage").inverse();
    for id in carried {
        assert!(
            world(&moved, id).abs_diff_eq(motion * world(&held, id), 1e-9),
            "{id} did not follow"
        );
        assert!(!world(&moved, id).abs_diff_eq(world(&held, id), 0.1));
    }

    // A placement that cannot be leaves the stored one alone.
    let stored = stage.rows().await.unwrap();
    for (node, parent) in [
        ("run-upstage", "run-downstage"),
        ("run-upstage", MOVERS[0]),
        ("run-downstage", "another venue's node"),
    ] {
        stage
            .rehang(node, Edge::free(parent, LocalTransform::IDENTITY))
            .await
            .expect_err("that parent cannot hold it");
    }
    assert_eq!(stage.rows().await.unwrap().nodes, stored.nodes);

    stage.restore(&snapshot, &patch).await.unwrap();
    assert_eq!(stage.rows().await.unwrap().nodes, snapshot.nodes);
    let undone = solved().await;
    for id in carried {
        assert_eq!(world(&undone, id), world(&before, id));
    }
    stage.restore(&stored, &patch).await.unwrap();
    assert!(world(&solved().await, MOVERS[0]).abs_diff_eq(world(&moved, MOVERS[0]), 1e-12));
}

/// A light held by a transform keeps its patch, is in no row, and goes back on
/// a truss by the ordinary move.
#[tokio::test]
async fn a_light_held_by_a_transform_can_be_hung_again() {
    use crate::models::distribute::DistributeLayout;
    use luma_scene::venue::{Edge, LocalTransform};

    let (_directory, pool) = seeded().await;
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &resources, VENUE);
    let patch = patched(&pool).await;
    let askew = LocalTransform::new(
        glam::DVec3::new(1.0, -2.0, 0.5),
        glam::DQuat::from_euler(glam::EulerRot::XYZ, 0.7, -1.2, 2.3),
    )
    .unwrap();
    stage
        .rehang(MOVERS[0], Edge::free("run-upstage", askew))
        .await
        .unwrap();
    let along = DistributeLayout::At {
        metres: 1.0,
        across: 0.0,
    };
    for refusal in [
        stage
            .redistribute(MOVERS[0], 2, DistributeLayout::Even)
            .await
            .err(),
        stage.move_light(MOVERS[0], None, along).await.err(),
    ] {
        let refusal = refusal.expect("it is on no face").to_string();
        assert!(refusal.contains("hangs on no face"), "{refusal}");
    }

    let moved = stage
        .move_light(MOVERS[0], Some((Some("run-upstage"), "face_-y")), along)
        .await
        .unwrap();
    assert!(moved.rehung);
    let rows = stage.rows().await.unwrap();
    let light = rows.nodes.iter().find(|node| node.id == MOVERS[0]).unwrap();
    assert!(light
        .placement
        .as_ref()
        .unwrap()
        .is_on("run-upstage", "face_-y"));
    assert_eq!(paperwork(&patched(&pool).await), paperwork(&patch));
}

/// A drag writes new transforms for nodes that already hang by one, all of
/// them or none, and turns no joint into a transform.
#[tokio::test]
async fn only_nodes_held_by_a_transform_are_moved_and_together() {
    use luma_scene::venue::{Edge, LocalTransform};

    let (_directory, pool) = seeded().await;
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &resources, VENUE);
    for node in [MOVERS[0], MOVERS[1]] {
        stage
            .rehang(node, Edge::free("run-upstage", LocalTransform::IDENTITY))
            .await
            .unwrap();
    }
    let held = stage.rows().await.unwrap();
    let to = |x| LocalTransform::new(glam::DVec3::new(x, 0.5, 0.0), glam::DQuat::IDENTITY).unwrap();

    stage
        .move_free(&[(MOVERS[0].into(), to(1.0)), (MOVERS[2].into(), to(2.0))])
        .await
        .expect_err("the second is on a socket");
    assert_eq!(stage.rows().await.unwrap().nodes, held.nodes);

    stage
        .move_free(&[(MOVERS[0].into(), to(1.0)), (MOVERS[1].into(), to(2.0))])
        .await
        .unwrap();
    let moved = stage.rows().await.unwrap();
    for (id, x) in [(MOVERS[0], 1.0), (MOVERS[1], 2.0)] {
        let node = moved.nodes.iter().find(|node| node.id == id).unwrap();
        assert_eq!(node.placement, Some(Edge::free("run-upstage", to(x))));
    }
}

/// [`seeded`] with addresses that do not overlap, and one chain of lights:
/// `mover-1` hangs on `mover-0`, `mover-2` on a speaker on `mover-1`.
async fn carrying(pool: &SqlitePool) -> String {
    use luma_scene::venue::{Edge, LocalTransform};

    let mut access = write(pool).await;
    auto_patch(&mut access, &resources_root()).await.unwrap();
    access.commit().await.unwrap();
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(pool, &resources, VENUE);
    let off = |x| LocalTransform::new(glam::DVec3::new(x, -0.4, 0.1), glam::DQuat::IDENTITY);
    let speaker = stage
        .place_free(
            "piece",
            Some("stage_lab/speaker_dbr15.glb"),
            None,
            None,
            None,
            None,
            20.0,
            0.0,
            0.0,
            0.0,
            Default::default(),
        )
        .await
        .unwrap()
        .node_id;
    for (node, parent, x) in [
        (MOVERS[1], MOVERS[0], 0.2),
        (speaker.as_str(), MOVERS[1], 0.3),
        (MOVERS[2], speaker.as_str(), 0.4),
    ] {
        let edge = Edge::free(parent, off(x).unwrap());
        stage.rehang(node, edge).await.unwrap();
    }
    speaker
}

/// Every way out of the room takes what a light carries with it, patch rows
/// and all, however the selection overlaps; undo brings the chain back whole.
#[tokio::test]
async fn a_light_leaves_with_all_it_carries_and_undo_brings_it_back() {
    let (_directory, pool) = seeded().await;
    let speaker = carrying(&pool).await;
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &resources, VENUE);
    let (snapshot, patch) = (stage.rows().await.unwrap(), patched(&pool).await);
    // The server refuses a row under a parent it has as deleted, so an undo
    // writes the parent first. SQLite's own key is only asked at the commit.
    sqlx::query(
        "CREATE TRIGGER parent_first BEFORE INSERT ON venue_nodes
         WHEN NOT EXISTS (SELECT 1 FROM venue_nodes WHERE id = NEW.parent_id)
         BEGIN SELECT RAISE(ABORT, 'a child before its parent'); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let one = vec![MOVERS[0].to_string()];
    let overlapping = [MOVERS[2], MOVERS[0], &speaker, "gone"].map(String::from);
    for ids in [one.clone(), overlapping.to_vec()] {
        for unpatch in [false, true] {
            if unpatch {
                let mut access = write(&pool).await;
                crate::services::fixture_create::delete(&mut access, &ids)
                    .await
                    .unwrap();
                access.commit().await.unwrap();
            } else {
                stage.delete_subtrees(&ids).await.unwrap();
            }
            let rows = stage.rows().await.unwrap();
            let left = patched(&pool).await;
            for id in [MOVERS[0], MOVERS[1], &speaker, MOVERS[2]] {
                assert!(!rows.nodes.iter().any(|node| node.id == id), "{id}");
                assert!(!left.iter().any(|row| row.id == id), "{id}");
            }
            assert_eq!(left.len(), patch.len() - 3);

            stage.restore(&snapshot, &patch).await.unwrap();
            assert_eq!(stage.rows().await.unwrap().nodes, snapshot.nodes);
            assert_eq!(paperwork(&patched(&pool).await), paperwork(&patch));
        }
    }
}

/// The patch can take lights out of the room, never the room.
#[tokio::test]
async fn unpatching_the_room_takes_nothing() {
    let (_directory, pool) = seeded().await;
    let mut access = write(&pool).await;
    let graph = crate::venue_graph::graph(&mut access).await.unwrap();
    crate::services::fixture_create::delete(&mut access, &[graph.root().to_string()])
        .await
        .unwrap();
    access.commit().await.unwrap();
    let mut access = read(&pool).await;
    let after = crate::venue_graph::graph(&mut access).await.unwrap();
    assert_eq!(after.nodes().count(), graph.nodes().count());
    assert_eq!(after.root(), graph.root());
}

/// Undoing the light that something was hung on takes the light alone: what
/// was there before it goes back where it hung.
#[tokio::test]
async fn undoing_a_light_keeps_what_was_hung_on_it() {
    use crate::models::distribute::DistributeLayout;
    use luma_scene::venue::{Edge, LocalTransform};

    let (_directory, pool) = seeded().await;
    let speaker = carrying(&pool).await;
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &resources, VENUE);
    let (snapshot, patch) = (stage.rows().await.unwrap(), patched(&pool).await);

    let along = DistributeLayout::At {
        metres: 2.0,
        across: 0.0,
    };
    let added = stage
        .duplicate(BARS[0], "run-downstage", "face_-y", false)
        .await
        .unwrap()
        .node_id;
    stage.move_light(&added, None, along).await.unwrap();
    for node in [MOVERS[1], MOVERS[3]] {
        stage
            .rehang(node, Edge::free(added.as_str(), LocalTransform::IDENTITY))
            .await
            .unwrap();
    }
    let rows = stage.rows().await.unwrap();
    let parent = |id: &str| {
        let node = rows.nodes.iter().find(|node| node.id == id).unwrap();
        node.placement.clone().unwrap().parent
    };
    assert_eq!(
        (parent(MOVERS[1]), parent(&speaker)),
        (added, MOVERS[1].into())
    );

    stage.restore(&snapshot, &patch).await.unwrap();
    let restored = stage.rows().await.unwrap();
    assert_eq!(restored.nodes, snapshot.nodes);
    assert_eq!(restored.params, snapshot.params);
    // A light in both keeps the address it has now.
    let ids = |rows: &[PatchedFixture]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&patched(&pool).await), ids(&patch));
}

/// A copy of a light is a copy of the chain it carries, each light in it
/// patched; and no light hangs on something it carries.
#[tokio::test]
async fn a_light_is_copied_with_what_it_carries_and_never_hangs_on_it() {
    use luma_scene::venue::{Edge, LocalTransform};

    let (_directory, pool) = seeded().await;
    let speaker = carrying(&pool).await;
    let resources = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &resources, VENUE);
    let before = patched(&pool).await;

    for parent in [MOVERS[1], speaker.as_str(), MOVERS[2]] {
        let edge = Edge::free(parent, LocalTransform::IDENTITY);
        let refused = stage.rehang(MOVERS[0], edge).await.unwrap_err();
        assert!(refused.to_string().contains("would loop"), "{refused}");
    }

    let copy = stage
        .duplicate(MOVERS[0], "run-upstage", "face_-y", false)
        .await
        .unwrap()
        .node_id;
    assert_eq!(patched(&pool).await.len(), before.len() + 3);
    let graph = stage.rows().await.unwrap().to_graph().unwrap();
    let chain = |id: &str| {
        let ids = graph.subtree(id);
        let held = |id: &String| graph.edge(id).unwrap().attachment.clone();
        (ids.len(), ids[1..].iter().map(held).collect::<Vec<_>>())
    };
    assert_eq!(chain(&copy), chain(MOVERS[0]));
    assert_eq!(chain(&copy).0, 4);
}

/// The table itself refuses a placement that is neither a joint nor a
/// transform, whoever writes it, so no reader has to guess.
#[tokio::test]
async fn the_schema_holds_one_whole_placement_per_node() {
    let (_directory, pool) = seeded().await;
    for (columns, stands) in [
        (
            "my_socket = NULL, their_socket = NULL, roll = NULL, transform = '[0,1,2.5,0,0,0,1]'",
            true,
        ),
        ("roll = 0.5", false),
        ("transform = NULL", false),
        ("transform = '[0,0,0,0,0,1]'", false),
        ("transform = '[null,0,0,0,0,0,1]'", false),
        ("transform = '{}'", false),
        ("transform = 'nope'", false),
        ("parent_id = NULL", false),
        (
            "my_socket = 'end_a', their_socket = 'floor', roll = 0.0, transform = NULL",
            true,
        ),
        ("transform = '[0,0,0,0,0,0,1]'", false),
    ] {
        let written = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE venue_nodes SET {columns} WHERE id = 'run-upstage'"
        )))
        .execute(&pool)
        .await;
        assert_eq!(written.is_ok(), stands, "{columns}: {written:?}");
    }
}

async fn patched(pool: &SqlitePool) -> Vec<crate::models::fixtures::PatchedFixture> {
    let mut access = read(pool).await;
    let mut rows = crate::database::local::fixtures::get_patched_fixtures(&mut access)
        .await
        .unwrap();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    rows
}

fn paperwork(
    rows: &[crate::models::fixtures::PatchedFixture],
) -> Vec<(
    String,
    Option<(u16, u16)>,
    i64,
    String,
    Option<String>,
    bool,
)> {
    rows.iter()
        .map(|row| {
            (
                row.id.clone(),
                row.footprint().map(|at| (at.universe(), at.address())),
                row.num_channels,
                row.mode_name.clone(),
                row.label.clone(),
                row.address_pinned,
            )
        })
        .collect()
}

#[tokio::test]
async fn lights_on_the_floor_land_where_asked_and_only_collide_in_place() {
    use crate::services::distribute::{distribute, Request};
    use luma_scene::distribute::Layout;

    let (_dir, pool) = seeded().await;
    let mut access = write(&pool).await;
    let at = |across_m: f64| Request {
        host_node: None,
        host_socket: None,
        fixture_path: "lib:chauvet/rogue-r2-spot",
        mode_name: "18ch",
        count: 1,
        layout: Layout::At(1.5),
        across_m,
        trim_m: 0.0,
        label_prefix: None,
        relay: &[],
    };
    let mut placed = Vec::new();
    for across in [2.0, -3.0] {
        let report = distribute(&mut access, &resources_root(), at(across))
            .await
            .unwrap();
        assert!(report.refusal.is_none(), "{report:?}");
        placed.push((report.fixtures[0].id.clone(), across));
    }
    let graph = crate::venue_graph::graph(&mut access).await.unwrap();
    for (id, across) in &placed {
        let params = &graph.node(id).unwrap().params;
        assert_eq!((params.get("u", 0.0), params.get("v", 0.0)), (1.5, *across));
    }
    let again = distribute(&mut access, &resources_root(), at(2.0))
        .await
        .unwrap();
    assert!(again.refusal.is_some(), "{again:?}");
}

#[tokio::test]
async fn an_incomplete_allocation_cannot_displace_a_light_it_could_not_fit() {
    let (_dir, pool) = seeded().await;
    let before = stored(&pool).await;
    let mut access = write(&pool).await;
    let (blocks, mut allocation) = plan(&mut access, &resources_root()).await.unwrap();
    let last = allocation.assignments.pop().unwrap();
    allocation
        .notes
        .push(luma_scene::patch::Note::NoRoom { block: last.block });
    assert!(apply(&mut access, blocks, &allocation).await.is_err());
    access.commit().await.unwrap();
    assert_eq!(stored(&pool).await, before);
}

/// What a 24-channel fixture's `dmx_blocks` may and may not say. The server's
/// `valid_dmx_blocks` must agree: see the migration.
const BLOCKS: [(&str, bool); 24] = [
    ("[[0,1,1,8],[1,1,9,16]]", true),
    ("[[0,1,505,8],[1,2,1,8],[7,65535,1,8]]", true),
    ("[[1,1,1,24]]", true),
    ("[[0,1,1,8]]", true),
    ("[[4294967295,0,512,1]]", true),
    ("[[0,1,1,24]]", false),
    ("[]", false),
    ("{}", false),
    ("null", false),
    ("7", false),
    ("[7]", false),
    ("[[0,1,1]]", false),
    ("[[0,1,1,8,9]]", false),
    ("[[0,1,1,\"8\"]]", false),
    ("[[0,1,1.5,8]]", false),
    ("[[-1,1,1,8]]", false),
    ("[[4294967296,1,1,8]]", false),
    ("[[0,65536,1,8]]", false),
    ("[[0,1,0,8]]", false),
    ("[[0,1,1,0]]", false),
    ("[[0,1,506,8]]", false),
    ("[[0,1,1,8],[1,1,8,8]]", false),
    ("[[1,1,1,8],[0,2,1,8]]", false),
    ("[[0,1,1,16],[1,2,1,9]]", false),
];

async fn write_blocks(pool: &SqlitePool, id: &str, channels: i64, blocks: &str) -> bool {
    sqlx::query(
        "UPDATE fixtures SET universe = NULL, address = NULL, address_pinned = 0,
             num_channels = ?, dmx_blocks = ? WHERE id = ?",
    )
    .bind(channels)
    .bind(blocks)
    .bind(id)
    .execute(pool)
    .await
    .is_ok()
}

fn places(row: &PatchedFixture) -> Vec<(u32, u16, u16)> {
    let blocks = row.patch.blocks().iter();
    blocks
        .map(|(n, at)| (*n, at.universe(), at.address()))
        .collect()
}

#[tokio::test]
async fn the_database_and_the_codec_take_the_same_blocks() {
    let (_dir, pool) = seeded().await;
    let mut wire = serde_json::to_value(&patched(&pool).await[0]).unwrap();
    assert!(
        wire.get("dmxBlocks").is_none(),
        "older readers see no change"
    );
    wire["universe"] = serde_json::Value::Null;
    wire["address"] = serde_json::Value::Null;
    wire["numChannels"] = 24.into();
    wire["fixtureNumber"] = "A012".into();
    wire["multipatchOf"] = "another".into();
    wire["invertPan"] = true.into();
    for (blocks, valid) in BLOCKS {
        assert_eq!(
            write_blocks(&pool, MOVERS[0], 24, blocks).await,
            valid,
            "the database on {blocks}"
        );
        wire["dmxBlocks"] = blocks.into();
        let read = serde_json::from_value::<PatchedFixture>(wire.clone());
        assert_eq!(read.is_ok(), valid, "the codec on {blocks}");
        if let Ok(read) = read {
            assert_eq!(serde_json::to_value(&read).unwrap(), wire, "{blocks}");
            assert!(read.footprint().is_none(), "{blocks} is not one address");
        }
    }
    // Two answers, and a pin on nothing.
    for edit in [
        "universe = 1, address = 1, dmx_blocks = '[[1,1,1,24]]'",
        "universe = NULL, address = NULL, dmx_blocks = NULL, address_pinned = 1",
    ] {
        let edit = format!("UPDATE fixtures SET num_channels = 24, {edit} WHERE id = 'mover-0'");
        assert!(sqlx::query(sqlx::AssertSqlSafe(edit))
            .execute(&pool)
            .await
            .is_err());
    }
}

/// A stored patch that does not read leaves its light dark and its venue open.
#[tokio::test]
async fn an_unreadable_patch_is_no_patch() {
    let (_dir, pool) = seeded().await;
    let before = stored(&pool).await.len();
    sqlx::query("UPDATE fixtures SET universe = -1 WHERE id = 'mover-0'")
        .execute(&pool)
        .await
        .unwrap();
    let rows = patched(&pool).await;
    let row = rows.iter().find(|row| row.id == "mover-0").unwrap();
    assert_eq!(row.patch, Patch::Unpatched);
    assert_eq!(stored(&pool).await.len(), before - 1);
}

#[tokio::test]
async fn every_dmx_break_is_patched_and_they_are_written_together() {
    let (_dir, pool) = seeded().await;
    assert!(write_blocks(&pool, MOVERS[7], 16, "[[0,1,200,10],[2,7,1,6]]").await);
    sqlx::query(
        "UPDATE fixtures SET fixture_number = 'A012', multipatch_of = 'gone',
             invert_pan = 1, invert_tilt = 1 WHERE id = ?",
    )
    .bind(MOVERS[7])
    .execute(&pool)
    .await
    .unwrap();
    let find = |rows: Vec<PatchedFixture>| rows.into_iter().find(|r| r.id == MOVERS[7]).unwrap();

    // It hangs first on the first run.
    let mut access = write(&pool).await;
    auto_patch(&mut access, &resources_root()).await.unwrap();
    access.commit().await.unwrap();
    let row = find(patched(&pool).await);
    assert_eq!(places(&row), [(0, 1, 1), (2, 1, 11)]);
    assert!(!row.address_pinned);

    // Each break holds its channels against everybody, its own fixture too.
    let mut access = write(&pool).await;
    let cells = universe_occupancy(&mut access, 1).await.unwrap();
    assert_eq!((cells[10].dmx_break, cells[10].channel), (Some(2), 0));
    assert!(cells.iter().all(|cell| !cell.collision));
    for (dmx_break, address) in [(0, 11), (2, 17), (2, 5)] {
        let refused =
            edit_address(&mut access, MOVERS[7], Some(dmx_break), None, Some(address)).await;
        assert!(
            matches!(refused, Err(PatchError::Collision { .. })),
            "{refused:?}"
        );
    }
    let missing = edit_address(&mut access, MOVERS[7], Some(1), Some(9), Some(1)).await;
    assert!(matches!(missing, Err(PatchError::NoBreak { .. })));

    // Moving one pins the fixture, and then nothing moves either.
    let moved = edit_address(&mut access, MOVERS[7], Some(2), Some(4), None)
        .await
        .unwrap();
    assert_eq!((moved.universe(), moved.address()), (4, 11));
    edit_address(&mut access, MOVERS[7], Some(2), None, Some(100))
        .await
        .unwrap();
    auto_patch(&mut access, &resources_root()).await.unwrap();
    access.commit().await.unwrap();
    let row = find(patched(&pool).await);
    assert_eq!(places(&row), [(0, 1, 1), (2, 4, 100)]);
    assert!(row.address_pinned);

    let of = (row.fixture_number.as_deref(), row.multipatch_of.as_deref());
    assert_eq!(of, (Some("A012"), Some("gone")));
    assert!(row.invert_pan && row.invert_tilt);

    // Deleted and brought back, it has both, and all else it had.
    let fixtures = resources_root();
    let stage = crate::services::stage_ops::Stage::new(&pool, &fixtures, VENUE);
    let snapshot = stage.rows().await.unwrap();
    let patch = patched(&pool).await;
    stage.delete_subtrees(&[MOVERS[7].into()]).await.unwrap();
    stage.restore(&snapshot, &patch).await.unwrap();
    let back = find(patched(&pool).await);
    let wire = |row: &PatchedFixture| serde_json::to_value(row).unwrap();
    assert_eq!(wire(&back), wire(&row));

    // And not where something else has since taken one of them.
    stage.delete_subtrees(&[MOVERS[7].into()]).await.unwrap();
    let mut access = write(&pool).await;
    set_address(&mut access, BARS[0], 4, 98).await.unwrap();
    access.commit().await.unwrap();
    stage.restore(&snapshot, &patch).await.unwrap_err();
}

/// What knows only one address leaves a fixture with several as it is.
#[tokio::test]
async fn an_edit_of_one_address_is_refused_for_a_fixture_with_several() {
    let (_dir, pool) = seeded().await;
    sqlx::query("UPDATE fixtures SET fixture_path = 'lib:chauvet/slimpar-64' WHERE id = 'mover-0'")
        .execute(&pool)
        .await
        .unwrap();
    let root = resources_root();
    let mode = crate::fixtures::definition(&root, "lib:chauvet/slimpar-64")
        .unwrap()
        .modes[0]
        .name
        .clone();
    assert!(write_blocks(&pool, MOVERS[0], 16, "[[0,8,1,10],[1,9,1,6]]").await);
    let before = patched(&pool).await;

    let mut access = write(&pool).await;
    let edits = [
        set_address(&mut access, MOVERS[0], 10, 1).await,
        set_mode(&mut access, &root, MOVERS[0], &mode, true)
            .await
            .map(|_| ()),
    ];
    for refused in edits {
        assert!(matches!(refused, Err(PatchError::Breaks(_))), "{refused:?}");
    }
    access.commit().await.unwrap();
    let stage = crate::services::stage_ops::Stage::new(&pool, &root, VENUE);
    let refused = stage
        .duplicate(MOVERS[0], "run-upstage", "top", false)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("DMX break"), "{refused}");
    assert_eq!(paperwork(&patched(&pool).await), paperwork(&before));
}

/// Makes `id` a light of `mode` of `file`, with no address.
async fn import_as(
    pool: &SqlitePool,
    folder: &std::path::Path,
    id: &str,
    file: &[u8],
    mode: &str,
    channels: i64,
) {
    let hash = crate::sync::venue_files::FileHash::of(file);
    std::fs::create_dir_all(folder.join(VENUE)).unwrap();
    std::fs::write(folder.join(VENUE).join(hash.as_str()), file).unwrap();
    imported::read_from(folder.to_owned());
    rename(pool, id, &imported::fixture_path(VENUE, &hash, mode), mode).await;
    sqlx::query("UPDATE fixtures SET num_channels = ? WHERE id = ?")
        .bind(channels)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

async fn rename(pool: &SqlitePool, id: &str, path: &str, mode: &str) {
    sqlx::query(
        "UPDATE fixtures SET universe = NULL, address = NULL, dmx_blocks = NULL,
             address_pinned = 0, fixture_path = ?, mode_name = ? WHERE id = ?",
    )
    .bind(path)
    .bind(mode)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

async fn row(access: &mut VenueAccess<'_, Write>, id: &str) -> PatchedFixture {
    let rows = fixtures_db::get_patched_fixtures(access).await.unwrap();
    rows.into_iter().find(|row| row.id == id).unwrap()
}

#[tokio::test]
async fn a_missing_break_is_patched_at_the_width_its_file_has_for_it() {
    use crate::fixtures::gdtf::tests::breaks::wide_file;

    let (_dir, pool) = seeded().await;
    let files = tempfile::tempdir().unwrap();
    let (wide, stray) = (MOVERS[0], MOVERS[1]);
    import_as(&pool, files.path(), wide, &wide_file(), "Wide", 701).await;
    import_as(&pool, files.path(), stray, &wide_file(), "Stray", 8).await;
    assert!(write_blocks(&pool, wide, 701, "[[1,20,101,301]]").await);
    // Luma cannot light this one.
    assert!(write_blocks(&pool, stray, 8, "[[0,21,1,1]]").await);

    let mut access = write(&pool).await;
    set_pinned(&mut access, wide, true).await.unwrap();
    set_pinned(&mut access, wide, false).await.unwrap();
    assert_eq!(places(&row(&mut access, wide).await), [(1, 20, 101)]);

    // It holds its channels against the fixture's other break, and needs both
    // halves of an address.
    let refused = edit_address(&mut access, wide, Some(0), Some(20), Some(1)).await;
    assert!(matches!(refused, Err(PatchError::Collision { .. })));
    let refused = edit_address(&mut access, wide, Some(0), None, Some(1)).await;
    assert!(matches!(refused, Err(PatchError::Unpatched(_))));
    let refused = edit_address(&mut access, wide, Some(0), Some(22), Some(114)).await;
    assert!(matches!(refused, Err(PatchError::OutOfRange { .. })));
    for (id, number) in [(wide, 2), (stray, 1)] {
        let refused = edit_address(&mut access, id, Some(number), Some(22), Some(1)).await;
        assert!(matches!(refused, Err(PatchError::NoBreak { .. })));
    }
    for id in [wide, stray] {
        let refused = edit_address(&mut access, id, None, Some(22), Some(1)).await;
        assert!(matches!(refused, Err(PatchError::Breaks(_))));
    }
    assert_eq!(places(&row(&mut access, wide).await), [(1, 20, 101)]);

    let at = edit_address(&mut access, wide, Some(0), Some(22), Some(113)).await;
    assert_eq!(at.unwrap().channels(), 400);
    let at = edit_address(&mut access, stray, Some(2), Some(21), Some(2)).await;
    assert_eq!(at.unwrap().channels(), 7);
    let patched = row(&mut access, wide).await;
    assert_eq!(places(&patched), [(0, 22, 113), (1, 20, 101)]);
    assert!(patched.address_pinned && patched.num_channels == 701);
    assert_eq!(
        places(&row(&mut access, stray).await),
        [(0, 21, 1), (2, 21, 2)]
    );
}

#[tokio::test]
async fn a_mode_of_several_breaks_is_never_patched_as_one() {
    use crate::fixtures::gdtf::tests::breaks::wide_file;

    let (_dir, pool) = seeded().await;
    let files = tempfile::tempdir().unwrap();
    let root = resources_root();
    let before = patched(&pool).await.len();
    for (id, mode, channels) in [(MOVERS[0], "Wide", 701), (MOVERS[1], "Stray", 8)] {
        import_as(&pool, files.path(), id, &wide_file(), mode, channels).await;
        let mut access = write(&pool).await;
        let one = set_address(&mut access, id, 20, 1).await;
        assert!(matches!(one, Err(PatchError::Breaks(_))), "{one:?}");
        let mode = set_mode(&mut access, &root, id, mode, true).await;
        assert!(matches!(mode, Err(PatchError::Breaks(_))), "{mode:?}");
        // Servers of today would refuse the first of them.
        let first = edit_address(&mut access, id, Some(0), Some(20), Some(1)).await;
        assert!(matches!(first, Err(PatchError::NoBreak { .. })));
        let pin = set_pinned(&mut access, id, true).await;
        assert!(matches!(pin, Err(PatchError::Unpatched(_))));
        auto_patch(&mut access, &root).await.unwrap();
        assert_eq!(row(&mut access, id).await.patch, Patch::Unpatched);
    }
    assert_eq!(patched(&pool).await.len(), before);
}

#[tokio::test]
async fn no_width_is_guessed_for_a_file_that_is_missing_or_disagrees() {
    use crate::fixtures::gdtf::tests::breaks::wide_file;

    let (_dir, pool) = seeded().await;
    let files = tempfile::tempdir().unwrap();
    let id = MOVERS[0];
    for (channels, blocks) in [
        (700, "[[1,20,1,301]]"),
        (701, "[[1,20,1,300]]"),
        (701, "[[2,20,1,301]]"),
    ] {
        import_as(&pool, files.path(), id, &wide_file(), "Wide", channels).await;
        assert!(write_blocks(&pool, id, channels, blocks).await);
        let mut access = write(&pool).await;
        let refused = edit_address(&mut access, id, Some(0), Some(22), Some(1)).await;
        assert!(
            matches!(refused, Err(PatchError::Layout { .. })),
            "{refused:?}"
        );
    }

    let away = crate::sync::venue_files::FileHash::of(b"not here");
    let away = imported::fixture_path(VENUE, &away, "Wide");
    rename(&pool, id, &away, "Wide").await;
    let mut access = write(&pool).await;
    let refused = set_address(&mut access, id, 22, 1).await.unwrap_err();
    assert!(refused.to_string().contains("downloaded"), "{refused}");
    access.commit().await.unwrap();

    // An address it has already is moved without the file.
    assert!(write_blocks(&pool, id, 701, "[[1,20,1,301]]").await);
    let mut access = write(&pool).await;
    let moved = edit_address(&mut access, id, Some(1), None, Some(9)).await;
    assert_eq!(moved.unwrap().channels(), 301);
}

#[tokio::test]
async fn an_import_at_one_address_is_patched_as_before() {
    use crate::fixtures::gdtf::tests::breaks::{shared_slot_file, wide_file};

    let (_dir, pool) = seeded().await;
    let files = tempfile::tempdir().unwrap();
    let par = imported::test_file("Par", &[("Dim", 4)]);
    for (id, file, mode, channels) in [
        (MOVERS[0], par, "Dim", 4),
        (MOVERS[1], shared_slot_file(), "Shared", 9),
        (MOVERS[2], wide_file(), "Plain", 1),
    ] {
        import_as(&pool, files.path(), id, &file, mode, channels).await;
        let mut access = write(&pool).await;
        set_address(&mut access, id, 20, 1).await.unwrap();
        let at = row(&mut access, id).await.footprint().unwrap();
        assert_eq!(i64::from(at.channels()), channels);
    }
    // One of them is still set to the mode it has.
    import_as(
        &pool,
        files.path(),
        MOVERS[3],
        &imported::test_file("Par", &[("Dim", 4)]),
        "Dim",
        4,
    )
    .await;
    let mut access = write(&pool).await;
    let set = set_mode(&mut access, &resources_root(), MOVERS[3], "Dim", true).await;
    assert_eq!(set.unwrap().num_channels, 4);
}
