//! Builds a [`Scene`] (one [`CompiledAnnotation`] per score row) for a
//! `(track, venue)` pair and installs it on the render engine. The Scene IS the
//! reusable compiled form — every annotation's pattern is lowered to an eval
//! [`Plan`] once, then `Scene::render` evaluates per-frame (cheap, seek-safe).

use std::path::Path;

use crate::controls::ControlBanks;
use crate::database::local::venue_access::{AuthorizedVenue, Read, VenueAccess, VenueResource};
use crate::eval::aim::LookAhead;
use crate::eval::Scene;
use crate::render_engine::{Built, RenderEngine};
use crate::storage::StorageRoot;

/// A no-op unless `score_id` is the score the engine was last asked to show,
/// so it is safe after the score's row is gone and after another score opened.
/// The closed editor's audio is its session's to release.
pub(crate) fn leave_track(render_engine: &RenderEngine, score_id: &str) {
    render_engine.leave_score(score_id);
}

/// The venue comes back inside the access ([`AuthorizedVenue::venue_id`]), so
/// this is the whole `(track, venue)` scope a score implies — resolved *under*
/// the score's own authorization rather than taken on trust from a caller.
async fn score_scope<'a>(
    pool: &'a sqlx::SqlitePool,
    score_id: &str,
) -> Result<(VenueAccess<'a, Read>, String), String> {
    let mut access = VenueAccess::<Read>::read(pool, VenueResource::Score(score_id)).await?;
    let track_id: String = sqlx::query_scalar("SELECT track_id FROM scores WHERE id = ?")
        .bind(score_id)
        .fetch_one(access.connection())
        .await
        .map_err(|error| format!("Failed to resolve the score's track: {error}"))?;
    Ok((access, track_id))
}

/// The score is the subject, not the `(track, venue)` pair it sits on: a pair
/// carries as many scores as there are people who annotated it, and blending
/// them would light the rig with a document nobody is looking at. Which one is
/// on screen is the caller's fact. Building a candidate never changes another
/// render slot, and installation rejects an update superseded while compiling.
///
/// `graph_score` is the editor's working copy when it has one, and `None` for
/// a caller that is only *watching* the score, which then reads the score's own
/// rows.
pub(crate) async fn install_score_scene(
    pool: &sqlx::SqlitePool,
    storage: &StorageRoot,
    resources_root: &Path,
    controls: &ControlBanks,
    render_engine: &RenderEngine,
    score_id: &str,
    graph_score: Option<luma_patterns::Score>,
) -> Result<(), String> {
    let update = render_engine.begin_score_update(score_id);
    // Light shows as soon as the clips compile, and only the clips an edit
    // changed compile: the scene on show already holds the rest. When each
    // head is lit, which move in black looks ahead through, is sampled
    // after, and only where an edit changed it.
    let showing = render_engine.active_scene();
    let scene = score_scene(
        pool,
        storage,
        resources_root,
        controls,
        score_id,
        graph_score,
        LookAhead::Deferred,
        showing.as_ref(),
    )
    .await?;
    if let Some(showing) = &showing {
        scene.keep_look_ahead(showing);
    }
    render_engine.finish_update(update, Built::Scene(scene.clone()));
    scene.look_ahead();
    Ok(())
}

/// Rendering, performance decks and agent previews share this format boundary.
/// Its faders and buttons read the venue's bank of `controls`.
pub async fn build_score_scene(
    pool: &sqlx::SqlitePool,
    storage: &StorageRoot,
    resources_root: &Path,
    controls: &ControlBanks,
    score_id: &str,
    graph_score: Option<luma_patterns::Score>,
) -> Result<Scene, String> {
    score_scene(
        pool,
        storage,
        resources_root,
        controls,
        score_id,
        graph_score,
        LookAhead::UpFront,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn score_scene(
    pool: &sqlx::SqlitePool,
    storage: &StorageRoot,
    resources_root: &Path,
    controls: &ControlBanks,
    score_id: &str,
    graph_score: Option<luma_patterns::Score>,
    look: LookAhead,
    previous: Option<&Scene>,
) -> Result<Scene, String> {
    let (mut access, track_id) = score_scope(pool, score_id).await?;
    let score = match graph_score {
        Some(score) => score,
        None => {
            crate::database::local::scores::rows::load_score(access.connection(), score_id).await?
        }
    };
    crate::services::graph_scores::prepare_scene(
        &mut access,
        resources_root,
        storage,
        controls,
        crate::database::local::tracks::Grid::of_score(&track_id, score_id),
        &score,
        look,
        previous,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::{score_scene, score_scope, LookAhead, Scene};
    use crate::database::local::groups as groups_db;
    use crate::database::local::venue_access::{VenueAccess, VenueResource, Write};
    use crate::dispatch::{dispatch, AppServices};
    use crate::eval::{Arena, Scope};

    #[tokio::test]
    async fn track_cleanup_derives_the_track_from_an_admitted_score() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(":memory:")
                    .foreign_keys(false),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO venues (id, uid, name) VALUES ('venue', 'alice', 'Venue');
             INSERT INTO scores (id, uid, track_id, venue_id) VALUES ('score', 'alice', 'track', 'venue')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let (access, track_id) = score_scope(&pool, "score").await.unwrap();
        assert_eq!(access.venue_id(), "venue");
        assert_eq!(track_id, "track");
        drop(access);

        crate::database::local::auth::arm_write_admission(&pool, Some("bob"))
            .await
            .unwrap();
        let unauthorized = score_scope(&pool, "score").await.err().unwrap();
        assert_eq!(unauthorized, "Venue resource not found");
    }

    /// A venue with two lamps, `left` and `right`, each its own group, and a
    /// beat-gridded track with one score on it.
    async fn scored_venue() -> (tempfile::TempDir, AppServices, String) {
        let directory = tempfile::tempdir().unwrap();
        let fixtures =
            crate::resources::source_resources_root().expect("a bundled fixture library");
        let services = crate::test_support::signed_in(directory.path(), fixtures).await;
        let venue = dispatch(
            &services,
            "create_venue",
            &json!({ "name": "Room", "description": null }),
        )
        .await
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let uid: Option<String> = sqlx::query_scalar("SELECT uid FROM venues WHERE id = ?")
            .bind(&venue)
            .fetch_one(&services.db.0)
            .await
            .unwrap();
        let beats: Vec<f32> = (0..64).map(|i| i as f32 * 0.5).collect();
        sqlx::query(
            "INSERT INTO tracks (id, uid, track_hash, file_path, title, artist)
             VALUES ('track', ?, 'h', '/t.wav', 'Strobe', 'deadmau5');
             INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json, bpm, beats_per_bar)
             VALUES ('beats', 'track', ?, ?, '[0.0]', 120.0, 4)",
        )
        .bind(&uid)
        .bind(&uid)
        .bind(json!(beats).to_string())
        .execute(&services.db.0)
        .await
        .unwrap();
        let root: String =
            sqlx::query_scalar("SELECT id FROM venue_nodes WHERE venue_id = ? AND kind = 'venue'")
                .bind(&venue)
                .fetch_one(&services.db.0)
                .await
                .unwrap();
        for (i, id) in ["left", "right"].iter().enumerate() {
            sqlx::query(
                "INSERT INTO fixtures (id, venue_id, universe, address, num_channels,
                    manufacturer, model, mode_name, fixture_path, label)
                 VALUES (?, ?, 1, ?, 7, 'Chauvet', 'SlimPAR 64', '7ch',
                    'lib:chauvet/slimpar-64', ?);
                 INSERT INTO venue_nodes
                     (id, venue_id, kind, catalog_ref, label, parent_id, my_socket, their_socket, roll)
                 VALUES (?, ?, 'fixture', 'lib:chauvet/slimpar-64', ?, ?, 'clamp', 'rig', 0.0)",
            )
            .bind(id)
            .bind(&venue)
            .bind(1 + i as i64 * 8)
            .bind(id)
            .bind(id)
            .bind(&venue)
            .bind(id)
            .bind(&root)
            .execute(&services.db.0)
            .await
            .unwrap();
            let mut access =
                VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(&venue))
                    .await
                    .unwrap();
            let group = groups_db::create_group(&mut access, Some(id), None, None, None)
                .await
                .unwrap();
            groups_db::add_member_to_group(&mut access, id, &group.id, groups_db::WHOLE_FIXTURE)
                .await
                .unwrap();
            access.commit().await.unwrap();
        }
        let score = dispatch(
            &services,
            "create_score",
            &json!({ "trackId": "track", "venueId": venue, "name": "Two" }),
        )
        .await
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        (directory, services, score)
    }

    /// The group `name`'s id.
    async fn group(services: &AppServices, name: &str) -> String {
        sqlx::query_scalar("SELECT id FROM fixture_groups WHERE name = ?")
            .bind(name)
            .fetch_one(&services.db.0)
            .await
            .unwrap()
    }

    /// One color clip on the whole venue, `a`, under one on the group `left`,
    /// `b`, of `color`.
    fn two_clips(left: &str, color: [f64; 3]) -> luma_patterns::Score {
        let clip = |z: i64, selection, rgb: [f64; 3]| luma_patterns::Clip {
            name: "Wash".into(),
            label: None,
            start: 0.,
            duration: 16.,
            seed: 1,
            selection,
            z_index: z,
            blend_mode: luma_patterns::BlendMode::Replace,
            graph: serde_json::from_value(json!({"version": 5, "nodes": {
                "color1": {"kind": "color", "inputs": {"color": rgb}}}}))
            .unwrap(),
        };
        luma_patterns::Score {
            clips: [
                (
                    "a".into(),
                    clip(0, luma_patterns::Selection::all(), [0., 0., 1.]),
                ),
                (
                    "b".into(),
                    clip(1, luma_patterns::Selection::groups([left]), color),
                ),
            ]
            .into(),
        }
    }

    #[tokio::test]
    async fn a_stored_clip_that_fails_its_checks_leaves_the_rest_lit() {
        let (_directory, services, score) = scored_venue().await;
        let left = group(&services, "left").await;
        let mut clips = two_clips(&left, [1., 0., 0.]);
        // Stored before a rule it now breaks: `@` names belong to the editor.
        clips.clips.get_mut("a").unwrap().label = Some("@wash".into());
        let scene = score_scene(
            &services.db.0,
            &services.storage,
            &services.resources_root,
            &services.controls,
            &score,
            Some(clips),
            LookAhead::UpFront,
            None,
        )
        .await
        .unwrap();
        assert_eq!(scene.annotations.len(), 1);
    }

    #[tokio::test]
    async fn a_rebuild_compiles_only_what_changed_and_lights_as_one_from_scratch() {
        let (_directory, services, score) = scored_venue().await;
        let build = |clips, previous| {
            score_scene(
                &services.db.0,
                &services.storage,
                &services.resources_root,
                &services.controls,
                &score,
                Some(clips),
                LookAhead::UpFront,
                previous,
            )
        };
        let lit =
            |scene: &Scene| scene.render(&[1.0, 5.0], Scope::Composite, &mut Arena::default());
        let left = group(&services, "left").await;
        let red = build(two_clips(&left, [1., 0., 0.]), None).await.unwrap();
        assert_eq!(red.annotations.len(), 2);

        // The clip the edit changed compiles again; the other keeps its plan.
        let green = build(two_clips(&left, [0., 1., 0.]), Some(&red))
            .await
            .unwrap();
        let same = |a: &Scene, b: &Scene, at: usize| {
            Arc::ptr_eq(&a.annotations[at].plan, &b.annotations[at].plan)
        };
        assert!(same(&red, &green, 0));
        assert!(!same(&red, &green, 1));
        let scratch = build(two_clips(&left, [0., 1., 0.]), None).await.unwrap();
        assert_eq!(lit(&green), lit(&scratch));
        assert_ne!(lit(&green), lit(&red));

        // An unchanged clip whose group now holds another lamp lights it too,
        // once the rig says it moved, as a saved group does.
        let mut access = VenueAccess::<Write>::write(&services.db.0, VenueResource::Score(&score))
            .await
            .unwrap();
        groups_db::add_member_to_group(&mut access, "right", &left, groups_db::WHOLE_FIXTURE)
            .await
            .unwrap();
        access.commit().await.unwrap();
        crate::database::local::venue_graph::rig_changed();
        let regrouped = build(two_clips(&left, [0., 1., 0.]), Some(&green))
            .await
            .unwrap();
        assert!(same(&green, &regrouped, 0));
        assert!(!same(&green, &regrouped, 1));
        let scratch = build(two_clips(&left, [0., 1., 0.]), None).await.unwrap();
        assert_eq!(lit(&regrouped), lit(&scratch));
        assert_ne!(lit(&regrouped), lit(&green));
    }
}
