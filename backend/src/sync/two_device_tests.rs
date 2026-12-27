//! Raw-table statements, upload triggers and the PostgREST translation only
//! agree with each other through a real server, so these are the only tests
//! that can prove the client layer right. Every device here uploads through
//! the production [`Connector`], signed in with a minted token, so what is
//! tested is the translation that ships. They need the containers
//! `deploy/test-stack/run.py` brings up, and skip without them:
//!
//! ```text
//! python3 deploy/test-stack/run.py --test sync::two_device_tests
//! ```

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use luma_sync::powersync::{sdk::SyncOptions, Database, HttpClient};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::connector::Connector;
use super::fake_storage::FakeStorage;
use super::schema::schema;
use super::service::{refused, DOWNLOAD_APPLIES};
use super::venue_files::{Availability, VenueFiles};

/// The two accounts `deploy/test-stack/run.py` puts in `auth.users`
/// before it runs these tests. Fixed rather than minted here because the
/// server's foreign keys are real: a row whose `uid` is nobody is refused.
const USER: &str = "00000000-0000-0000-0000-0000000000aa";
const OTHER: &str = "00000000-0000-0000-0000-0000000000bb";
/// A third account that joins nothing. Every row it can see or write is a hole
/// in the policies.
const STRANGER: &str = "00000000-0000-0000-0000-0000000000cc";
const CONVERGE: Duration = Duration::from_secs(30);

/// The key id in `deploy/test-stack/service.yaml`'s inline JWKS.
const JWT_KID: &str = "luma-row-model-test";

struct Containers {
    powersync: String,
    postgrest: String,
    secret: String,
    /// Postgres itself, as its superuser: what an admin in the SQL editor is.
    postgres: String,
}

impl Containers {
    fn from_env() -> Option<Self> {
        Some(Self {
            powersync: std::env::var("LUMA_TEST_POWERSYNC_URL").ok()?,
            postgrest: std::env::var("LUMA_TEST_POSTGREST_URL").ok()?,
            secret: std::env::var("LUMA_TEST_JWT_SECRET").ok()?,
            postgres: std::env::var("LUMA_TEST_PG_URI").ok()?,
        })
    }
}

/// HMAC-SHA256, by hand. One test does not justify a dependency, and the
/// construction is five lines: pad the key to the block size, hash the inner
/// message, hash the outer.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner: Vec<u8> = block.iter().map(|byte| byte ^ 0x36).collect();
    let outer: Vec<u8> = block.iter().map(|byte| byte ^ 0x5c).collect();
    let mut hash = Sha256::new();
    hash.update(&inner);
    hash.update(message);
    let digest = hash.finalize();
    let mut hash = Sha256::new();
    hash.update(&outer);
    hash.update(digest);
    hash.finalize().into()
}

/// The Supabase-shaped access token `run.py`'s `mint_jwt` produces.
fn mint_jwt(secret: &str, user: &str) -> String {
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        + 3600;
    // The `kid` names the key in the service's inline JWKS — see
    // `deploy/test-stack/service.yaml`. PowerSync refuses a token whose
    // header names no key it knows.
    let header = URL_SAFE_NO_PAD
        .encode(serde_json::json!({ "alg": "HS256", "kid": JWT_KID, "typ": "JWT" }).to_string());
    let claims = URL_SAFE_NO_PAD.encode(
        serde_json::json!({
            "sub": user,
            "role": "authenticated",
            "aud": "authenticated",
            "iat": expires - 3600,
            "exp": expires,
        })
        .to_string(),
    );
    let signed = format!("{header}.{claims}");
    let signature = URL_SAFE_NO_PAD.encode(hmac_sha256(secret.as_bytes(), signed.as_bytes()));
    format!("{signed}.{signature}")
}

/// One app database, opened exactly the way the app opens it: the real
/// migrations, the real upload triggers, the real PowerSync connection pair.
///
/// `directory` is an app config directory, so the file inside it is `luma.db`
/// and two devices are two directories.
async fn device(directory: &Path, containers: &Containers, user: &str) -> Database {
    let database = offline_device(directory, user).await;
    connect(&database, containers, user).await;
    database
}

async fn offline_device(directory: &Path, user: &str) -> Database {
    let (_db, connections) = crate::database::local::database::open_app_db_at(directory)
        .await
        .expect("app database");
    crate::database::local::auth::arm_write_admission(connections.sql(), Some(user))
        .await
        .expect("write admission");
    connections
        .start(schema(), HttpClient::new())
        .await
        .expect("powersync")
}

/// Point a device at the stack and start syncing, through the production
/// connector: a test mints its token rather than driving a Supabase sign-in,
/// and nothing else about the upload differs from the app's.
async fn connect(database: &Database, containers: &Containers, user: &str) {
    database
        .sync
        .connect(SyncOptions::new(Connector::with_token(
            database.sync.clone(),
            database.sql.clone(),
            mint_jwt(&containers.secret, user),
            containers.postgrest.clone(),
            containers.powersync.clone(),
        )))
        .await;
}

async fn not_saved(pool: &SqlitePool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT op || ' ' || table_name || ' ' || row_id || ' (' || status || '): '
                || COALESCE(body, '')
         FROM sync_rejections ORDER BY at, rowid",
    )
    .fetch_all(pool)
    .await
    .expect("refusals")
}

async fn settles(pool: &SqlitePool, query: &str, expected: &str, what: &str) {
    let deadline = Instant::now() + CONVERGE;
    let mut last = String::new();
    while Instant::now() < deadline {
        last = sqlx::query_scalar::<_, Option<String>>(sqlx::AssertSqlSafe(query.to_owned()))
            .fetch_one(pool)
            .await
            .expect("query")
            .unwrap_or_default();
        if last == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!(
        "{what} never converged: saw {last:?}, wanted {expected:?}\n{}",
        inventory(pool).await
    );
}

/// What this device actually holds, for a failure that would otherwise only
/// say "nothing arrived".
async fn inventory(pool: &SqlitePool) -> String {
    let mut lines = Vec::new();
    for table in [
        "venues",
        "venue_members",
        "tracks",
        "scores",
        "clips",
        "drafts",
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(pool)
                .await
                .unwrap_or(-1);
        lines.push(format!("{table}={count}"));
    }
    for (table, column) in [
        ("ps_crud", "id"),
        ("ps_buckets", "id"),
        ("ps_oplog", "bucket"),
    ] {
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT({column}) FROM {table}"
        )))
        .fetch_one(pool)
        .await
        .unwrap_or(-1);
        lines.push(format!("{table}={count}"));
    }
    lines.push(refused(pool).await);
    lines.push(format!("not saved: {:?}", not_saved(pool).await));
    format!("device holds: {}", lines.join(" "))
}

async fn until(
    pool: &SqlitePool,
    query: &str,
    what: &str,
    predicate: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + CONVERGE;
    let mut last;
    loop {
        last = sqlx::query_scalar::<_, Option<String>>(sqlx::AssertSqlSafe(query.to_owned()))
            .fetch_one(pool)
            .await
            .expect("query")
            .unwrap_or_default();
        if predicate(&last) {
            return last;
        }
        if Instant::now() >= deadline {
            panic!("{what} never converged: saw {last:?}");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// A track, a venue, a score, and `clips` clips on it — the smallest library
/// with something in it. Written with the real upload triggers, so every row here
/// is also an upload.
async fn seed(pool: &SqlitePool, user: &str, venue: &str, score: &str, clips: &[(&str, f64)]) {
    sqlx::query(
        "INSERT INTO venues (id, uid, name, role)
         VALUES (?, ?, 'Test Room', 'owner')",
    )
    .bind(venue)
    .bind(user)
    .execute(pool)
    .await
    .expect("venue");
    let track = format!("{venue}-track");
    sqlx::query(
        "INSERT INTO tracks (id, uid, track_hash, title, file_path)
         VALUES (?, ?, ?, 'Aurora', '/nowhere.wav')",
    )
    .bind(&track)
    .bind(user)
    .bind(&track)
    .execute(pool)
    .await
    .expect("track");
    sqlx::query(
        "INSERT INTO scores (id, uid, track_id, venue_id, name)
         VALUES (?, ?, ?, ?, 'Opening')",
    )
    .bind(score)
    .bind(user)
    .bind(&track)
    .bind(venue)
    .execute(pool)
    .await
    .expect("score");
    for (label, start) in clips {
        clip(pool, user, score, &id(), label, *start, 8.0).await;
    }
}

/// One clip under `id`, which says nothing about it: a test names a clip by
/// its label.
async fn clip(
    pool: &SqlitePool,
    user: &str,
    score: &str,
    id: &str,
    label: &str,
    start: f64,
    duration: f64,
) {
    sqlx::query(
        "INSERT INTO clips (id, uid, score_id, label, name, graph_json, graph, start, duration,
             seed, selection_json, z_index, blend_mode)
         VALUES (?, ?, ?, ?, 'Strobe', '{\"version\":1,\"nodes\":{\"strobe1\":{\"kind\":\"strobe\"}}}', '', ?, ?, '1', '{\"all\":true}', 0,
                 'replace')",
    )
    .bind(id)
    .bind(user)
    .bind(score)
    .bind(label)
    .bind(start)
    .bind(duration)
    .execute(pool)
    .await
    .expect("clip");
}

async fn clip_id(pool: &SqlitePool, score: &str, label: &str) -> String {
    sqlx::query_scalar("SELECT id FROM clips WHERE score_id = ? AND label = ?")
        .bind(score)
        .bind(label)
        .fetch_one(pool)
        .await
        .expect("the labelled clip")
}

/// Scoped to one score because the containers outlive one test run: two runs
/// against a kept stack share a database, and an unscoped count would be a
/// test of how many times it had been run.
fn clip_shape(score: &str) -> String {
    format!(
        "SELECT group_concat(label || '=' || CAST(duration AS TEXT), ',') FROM (
             SELECT label, duration FROM clips WHERE score_id = '{score}' ORDER BY label)"
    )
}

/// A venue's stage and patch: a root, a node under it with a parameter and a
/// constraint, a fixture, and a group the fixture is in. One row of every
/// shape that hangs off another.
struct Rig {
    child: String,
    fixture: String,
    group: String,
}

async fn rig(pool: &SqlitePool, user: &str, venue: &str) -> Rig {
    let rig = Rig {
        child: id(),
        fixture: id(),
        group: id(),
    };
    let Rig {
        child,
        fixture,
        group,
    } = &rig;
    let root = id();
    for statement in [
        format!(
            "INSERT INTO venue_nodes
                 (id, uid, venue_id, kind, parent_id, my_socket, their_socket, roll)
             VALUES ('{root}', '{user}', '{venue}', 'venue', NULL, NULL, NULL, NULL),
                    ('{child}', '{user}', '{venue}', 'run', '{root}', 'base', 'top', 0.0)"
        ),
        format!(
            "INSERT INTO venue_node_params (id, uid, venue_id, node_id, key, value)
             VALUES ('{}', '{user}', '{venue}', '{child}', 'length', 3.0)",
            id()
        ),
        format!(
            "INSERT INTO venue_constraints
                 (id, uid, venue_id, node_id, my_socket, target_node, target_socket)
             VALUES ('{}', '{user}', '{venue}', '{child}', 'base', '{root}', 'top')",
            id()
        ),
        format!(
            "INSERT INTO fixtures
                 (id, uid, venue_id, address, num_channels, manufacturer, model,
                  mode_name, fixture_path)
             VALUES ('{fixture}', '{user}', '{venue}', 1, 8, 'Luma', 'Mover',
                     'Default', 'lib:luma/mover')"
        ),
        format!(
            "INSERT INTO fixture_groups (id, uid, venue_id, name)
             VALUES ('{group}', '{user}', '{venue}', 'front_wash')"
        ),
        format!(
            "INSERT INTO fixture_group_members (id, uid, venue_id, group_id, fixture_id)
             VALUES ('{}', '{user}', '{venue}', '{group}', '{fixture}')",
            id()
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
            .execute(pool)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    rig
}

/// Postgres as its superuser, to read what the server keeps and no device
/// is sent.
async fn admin(containers: &Containers) -> sqlx::PgPool {
    sqlx::PgPool::connect(&containers.postgres)
        .await
        .expect("postgres")
}

/// The onboarding demo must reach the server whole, including the fixtures
/// restored before their structural parents in the local transaction.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn the_demo_upload_preserves_the_whole_venue_transaction() {
    use luma_sync::powersync::sdk::BackendConnector;

    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().expect("temp dir");
    let a = offline_device(directory.path(), USER).await;
    let template = crate::services::venue_template::demo().expect("demo");
    let expected_nodes = template.rows.nodes.len() as i64;
    let expected_params = template
        .rows
        .params
        .values()
        .map(|p| p.len())
        .sum::<usize>() as i64;
    let venue = crate::services::venue_template::create(&a.sql, template)
        .await
        .expect("create demo");
    let connector = Connector::with_token(
        a.sync.clone(),
        a.sql.clone(),
        mint_jwt(&containers.secret, USER),
        containers.postgrest.clone(),
        containers.powersync.clone(),
    );
    connector.upload_data().await.expect("upload demo");
    let refusals = not_saved(&a.sql).await;
    assert!(
        refusals.is_empty(),
        "demo upload refused {} rows: {:?}",
        refusals.len(),
        refusals.first()
    );
    let server = admin(&containers).await;
    for (table, expected) in [
        ("venue_nodes", expected_nodes),
        ("venue_node_params", expected_params),
    ] {
        let actual: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM public.{table} WHERE venue_id = $1 AND deleted_at IS NULL"
        )))
        .bind(&venue.id)
        .fetch_one(&server)
        .await
        .expect("server rows");
        assert_eq!(actual, expected, "all {table} reached the server");
    }
    let local: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, parent_id FROM venue_nodes WHERE venue_id = ? ORDER BY id")
            .bind(&venue.id)
            .fetch_all(&a.sql)
            .await
            .expect("local placements");
    let remote: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT id, parent_id FROM public.venue_nodes WHERE venue_id = $1 AND deleted_at IS NULL ORDER BY id"
    ).bind(&venue.id).fetch_all(&server).await.expect("server placements");
    assert_eq!(local, remote, "every demo node keeps its parent");
    a.close().await;
}

/// Like the demo import, this writes a child before its structural parent,
/// with another table between them. A valid local transaction must arrive whole.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_child_before_its_parent_uploads_as_one_transaction() {
    use luma_sync::powersync::sdk::BackendConnector;

    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().expect("temp dir");
    let a = offline_device(directory.path(), USER).await;
    let (venue, root, child, parent, parameter) = (id(), id(), id(), id(), id());
    let mut tx = a.sql.begin().await.expect("transaction");
    for statement in [
        format!("INSERT INTO venues (id, uid, name) VALUES ('{venue}', '{USER}', 'Demo ordering')"),
        format!("INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES ('{root}', '{USER}', '{venue}', 'venue')"),
        format!("INSERT INTO venue_nodes (id, uid, venue_id, kind, parent_id, my_socket, their_socket, roll)
                 VALUES ('{child}', '{USER}', '{venue}', 'run', '{parent}', 'base', 'top', 0)"),
        format!("INSERT INTO venue_node_params (id, uid, venue_id, node_id, key, value)
                 VALUES ('{parameter}', '{USER}', '{venue}', '{child}', 'length', 3)"),
        format!("INSERT INTO venue_nodes (id, uid, venue_id, kind, parent_id, my_socket, their_socket, roll)
                 VALUES ('{parent}', '{USER}', '{venue}', 'run', '{root}', 'base', 'top', 0)"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement)).execute(&mut *tx).await.expect("local write");
    }
    tx.commit().await.expect("valid local transaction");
    let unavailable = Connector::with_token(
        a.sync.clone(),
        a.sql.clone(),
        mint_jwt(&containers.secret, USER),
        format!("{}/not_deployed", containers.postgrest),
        containers.powersync.clone(),
    );
    assert!(unavailable.upload_data().await.is_err());
    assert!(
        not_saved(&a.sql).await.is_empty(),
        "an undeployed RPC is not a refusal"
    );
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM ps_crud")
        .fetch_one(&a.sql)
        .await
        .expect("queue");
    assert!(queued > 0, "keep uploads until the server is deployed");
    let connector = Connector::with_token(
        a.sync.clone(),
        a.sql.clone(),
        mint_jwt(&containers.secret, USER),
        containers.postgrest.clone(),
        containers.powersync.clone(),
    );
    connector.upload_data().await.expect("upload transaction");
    let refusals = not_saved(&a.sql).await;
    assert!(
        refusals.is_empty(),
        "valid transaction was refused: {refusals:?}"
    );
    let server = admin(&containers).await;
    let placement: (String, String, f64) = sqlx::query_as(
        "SELECT child.parent_id, parent.parent_id, param.value
         FROM public.venue_nodes child
         JOIN public.venue_nodes parent ON parent.id = child.parent_id
         JOIN public.venue_node_params param ON param.node_id = child.id
         WHERE child.id = $1 AND param.id = $2",
    )
    .bind(&child)
    .bind(&parameter)
    .fetch_one(&server)
    .await
    .expect("whole graph on server");
    assert_eq!(placement, (parent, root, 3.0));
    a.close().await;
}

/// A valid local transaction can lose its parent remotely while offline. A
/// refusal must roll back even its unrelated writes and retain the full input.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_refused_transaction_rolls_back_and_keeps_its_recovery_payload() {
    use super::triggers::{AttributedWrite, Attribution};
    use luma_sync::powersync::sdk::BackendConnector;

    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().expect("temp dir");
    let a = offline_device(directory.path(), USER).await;
    let (venue, root, child) = (id(), id(), id());
    let connector = Connector::with_token(
        a.sync.clone(),
        a.sql.clone(),
        mint_jwt(&containers.secret, USER),
        containers.postgrest.clone(),
        containers.powersync.clone(),
    );
    sqlx::query("INSERT INTO venues (id, uid, name) VALUES (?, ?, 'Before')")
        .bind(&venue)
        .bind(USER)
        .execute(&a.sql)
        .await
        .expect("venue");
    sqlx::query("INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES (?, ?, ?, 'venue')")
        .bind(&root)
        .bind(USER)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("root");
    connector.upload_data().await.expect("initial upload");
    let server = admin(&containers).await;
    // Remove the server copy only: the offline device still has its parent.
    sqlx::query("DELETE FROM public.venue_nodes WHERE id = $1")
        .bind(&root)
        .execute(&server)
        .await
        .expect("remote deletion");
    let mut tx = AttributedWrite::begin(&a.sql, Attribution::actor("app:import"))
        .await
        .expect("attributed transaction");
    sqlx::query("UPDATE venues SET name = 'After' WHERE id = ?")
        .bind(&venue)
        .execute(tx.connection())
        .await
        .expect("rename");
    sqlx::query("INSERT INTO venue_nodes (id, uid, venue_id, kind, parent_id, my_socket, their_socket, roll)
                 VALUES (?, ?, ?, 'run', ?, 'base', 'top', 0)")
        .bind(&child).bind(USER).bind(&venue).bind(&root)
        .execute(tx.connection()).await.expect("child");
    tx.commit().await.expect("valid offline transaction");
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM ps_crud")
        .fetch_one(&a.sql)
        .await
        .expect("queue");
    sqlx::query("ALTER TABLE sync_rejected_transactions RENAME TO unavailable_archive")
        .execute(&a.sql)
        .await
        .expect("simulate unavailable recovery storage");
    assert!(
        connector.upload_data().await.is_err(),
        "a refusal cannot be discarded if archiving fails"
    );
    let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM ps_crud")
        .fetch_one(&a.sql)
        .await
        .expect("retained queue");
    assert_eq!(
        retained, queued,
        "a failed archive must keep the whole upload queued"
    );
    assert!(
        not_saved(&a.sql).await.is_empty(),
        "archive and notices are atomic"
    );
    sqlx::query("ALTER TABLE unavailable_archive RENAME TO sync_rejected_transactions")
        .execute(&a.sql)
        .await
        .expect("restore recovery storage");
    connector.upload_data().await.expect("record refusal");
    let name: String = sqlx::query_scalar("SELECT name FROM public.venues WHERE id = $1")
        .bind(&venue)
        .fetch_one(&server)
        .await
        .expect("server venue");
    assert_eq!(name, "Before", "the earlier rename must roll back too");
    let history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.history WHERE row_id = $1 AND \"after\" ->> 'name' = 'After'",
    )
    .bind(&venue)
    .fetch_one(&server)
    .await
    .expect("history");
    assert_eq!(history, 0, "rolled-back work leaves no history");
    let (payload, status, body): (String, i64, String) =
        sqlx::query_as("SELECT operations_json, status, body FROM sync_rejected_transactions")
            .fetch_one(&a.sql)
            .await
            .expect("recovery payload");
    assert_eq!(status, 409);
    assert!(
        body.contains("23503"),
        "keep the original server error: {body}"
    );
    let payload: serde_json::Value = serde_json::from_str(&payload).expect("ordered operations");
    let operations = payload.as_array().expect("operations");
    assert_eq!(
        operations.len() as i64,
        queued,
        "archive every original operation"
    );
    assert_eq!(operations[0]["id"], venue);
    assert_eq!(operations[0]["data"]["name"], "After");
    assert!(operations
        .iter()
        .all(|operation| operation["metadata"]["actor"] == "app:import"));
    assert!(operations.iter().any(|operation| operation["id"] == child));
    assert_eq!(not_saved(&a.sql).await.len() as i64, queued);
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM ps_crud")
        .fetch_one(&a.sql)
        .await
        .expect("remaining queue");
    assert_eq!(
        remaining, 0,
        "a recorded refusal does not stall future work"
    );
    a.close().await;
}

/// The RPC is an invoker, including zero-row RLS refusals. Mixing one allowed
/// write with one forbidden write must not let the allowed half commit.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn transaction_upload_obeys_rls_and_rejects_non_sync_tables_and_columns() {
    use serde_json::json;
    let containers = Containers::from_env().expect("test stack environment");
    let (own, other) = (id(), id());
    for (user, venue) in [(USER, &own), (OTHER, &other)] {
        rest(
            &containers,
            user,
            reqwest::Method::POST,
            "/venues",
            Some(&json!({
                "id": venue, "uid": user, "name": "Before"
            })),
        )
        .await;
    }
    for bad in [
        json!({"table": "venues", "id": other, "op": "PATCH", "data": {"name": "Intrusion"}}),
        json!({"table": "venues", "id": other, "op": "PUT", "data": {"uid": OTHER, "name": "Intrusion"}}),
        json!({"table": "profiles", "id": USER, "op": "PATCH", "data": {"name": "Intrusion"}}),
        json!({"table": "venues", "id": own, "op": "PATCH", "data": {"missing_column": 1}}),
        json!({"table": "venues", "id": own, "op": "PATCH", "data": {"id": other}}),
        json!({"table": "venues; delete from venues", "id": own, "op": "DELETE"}),
    ] {
        let (status, body) = try_rest(
            &containers,
            USER,
            reqwest::Method::POST,
            "/rpc/upload_transaction",
            Some(&json!({"operations": [
                {"table": "venues", "id": own, "op": "PATCH", "data": {"name": "After"}}, bad
            ]})),
        )
        .await;
        assert!(
            status.is_client_error(),
            "invalid transaction accepted: {status} {body}"
        );
        let rows = get(
            &containers,
            USER,
            &format!("/venues?id=eq.{own}&select=name"),
        )
        .await;
        assert_eq!(
            rows[0]["name"], "Before",
            "a refused transaction committed its first operation"
        );
    }
    let rows = get(
        &containers,
        OTHER,
        &format!("/venues?id=eq.{other}&select=name"),
    )
    .await;
    assert_eq!(rows[0]["name"], "Before", "the RPC bypassed RLS");
}

/// A report reaches the table through the real PostgREST, by the function
/// alone: no account reads one back, its own included, and an account that
/// keeps sending is stopped.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_report_is_filed_and_no_client_reads_it() {
    use serde_json::json;
    let containers = Containers::from_env().expect("test stack environment");
    let admin = admin(&containers).await;
    let server = super::supabase::Postgrest::new(containers.postgrest.clone(), String::new());
    let token = mint_jwt(&containers.secret, USER);
    let send = |note: String| {
        let (server, token) = (&server, &token);
        async move {
            let report = json!({ "note": note, "details": null });
            server.rpc::<()>("report_problem", &report, token).await
        }
    };
    let note = id();
    send(note.clone()).await.expect("the report is taken");
    let filed: String =
        sqlx::query_scalar("select uid::text from public.problem_reports where note = $1")
            .bind(&note)
            .fetch_one(&admin)
            .await
            .expect("the report is in the table");
    assert_eq!(filed, USER);
    let (status, body) = try_rest(
        &containers,
        USER,
        reqwest::Method::GET,
        "/problem_reports",
        None,
    )
    .await;
    assert!(status.is_client_error(), "a client read {body}");

    let mut refused = false;
    for _ in 0..100 {
        refused |= send(id()).await.is_err();
    }
    assert!(refused, "one account can fill the table");
}

/// Replaying an acknowledged request must leave the same rows. Within each
/// request, mixed operations stay ordered and attribution belongs to each row.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn transaction_upload_preserves_order_attribution_and_replay_results() {
    use serde_json::json;
    let containers = Containers::from_env().expect("test stack environment");
    let (venue, track, genres) = (id(), id(), id());
    let payload = json!({"operations": [
        {"table": "venues", "id": venue, "op": "PUT", "data": {"uid": USER, "name": "First"},
         "metadata": {"actor": "app:import", "thread": "test-thread", "message": "test-message", "group": "test-group"}},
        {"table": "venues", "id": venue, "op": "PATCH", "data": {"name": "Second"}},
        {"table": "venues", "id": venue, "op": "DELETE"},
        {"table": "venues", "id": venue, "op": "PUT", "data": {"uid": USER, "name": "Final"}},
        {"table": "tracks", "id": track, "op": "PUT", "data": {"uid": USER, "track_hash": track, "title": "Song"}},
        {"table": "track_genres", "id": genres, "op": "PUT",
         "data": {"uid": USER, "track_id": track, "genres_json": "[]", "labels_json": "[]"}},
        {"table": "track_genres", "id": genres, "op": "DELETE"},
        {"table": "track_genres", "id": genres, "op": "DELETE"}
    ]});
    for _ in 0..2 {
        rest(
            &containers,
            USER,
            reqwest::Method::POST,
            "/rpc/upload_transaction",
            Some(&payload),
        )
        .await;
        let rows = get(
            &containers,
            USER,
            &format!("/venues?id=eq.{venue}&select=name,deleted_at"),
        )
        .await;
        assert_eq!(rows.as_array().expect("venues").len(), 1);
        assert_eq!(
            rows[0]["name"], "Final",
            "preserve the order of mixed operations"
        );
        assert!(
            rows[0]["deleted_at"].is_null(),
            "an upsert restores a source row"
        );
        let rows = get(&containers, USER, &format!("/track_genres?id=eq.{genres}")).await;
        assert!(
            rows.as_array().expect("genres").is_empty(),
            "derived rows are deleted for real"
        );
    }
    let server = admin(&containers).await;
    use sqlx::Row;
    let history = sqlx::query(
        "SELECT actor, thread_id, message_id, change_group_id, actor_type FROM public.history
         WHERE table_name = 'venues' AND row_id = $1 ORDER BY seq",
    )
    .bind(&venue)
    .fetch_all(&server)
    .await
    .expect("attributed history");
    assert_eq!(history[0].get::<String, _>("actor"), "app:import");
    assert_eq!(history[0].get::<String, _>("thread_id"), "test-thread");
    assert_eq!(history[0].get::<String, _>("message_id"), "test-message");
    assert_eq!(history[0].get::<String, _>("change_group_id"), "test-group");
    assert_eq!(history[0].get::<String, _>("actor_type"), "app");
    assert_eq!(history[1].get::<String, _>("actor"), format!("user:{USER}"));
    assert_eq!(
        history[1].get::<Option<String>, _>("thread_id"),
        None,
        "the next operation does not inherit the thread"
    );
    assert_eq!(
        history[1].get::<Option<String>, _>("message_id"),
        None,
        "the next operation does not inherit the message"
    );
    assert_ne!(
        history[1]
            .get::<Option<String>, _>("change_group_id")
            .as_deref(),
        Some("test-group")
    );
    assert_eq!(history[1].get::<String, _>("actor_type"), "person");
}

/// Whether the server's row is flagged, and by whom. Panics if the server
/// does not have the row: a source row is never removed.
async fn flag(admin: &sqlx::PgPool, table: &str, id: &str) -> (bool, Option<String>) {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select deleted_at is not null, deleted_by::text from public.{table} where id = $1"
    )))
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap_or_else(|error| panic!("the server has no {table} {id}: {error}"))
}

fn count(table: &str, column: &str, scope: &str) -> String {
    format!("SELECT CAST(COUNT(*) AS TEXT) FROM {table} WHERE {column} = '{scope}'")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn powersync_two_devices() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0), ("two", 8.0)]).await;

    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "2",
        "B did not receive A's clips",
    )
    .await;

    sqlx::query("UPDATE clips SET duration = 16.0 WHERE score_id = ? AND label = 'one'")
        .bind(&score)
        .execute(&b.sql)
        .await
        .expect("edit");
    sqlx::query("DELETE FROM clips WHERE score_id = ? AND label = 'two'")
        .bind(&score)
        .execute(&a.sql)
        .await
        .expect("delete");

    for (name, pool) in [("A", &a.sql), ("B", &b.sql)] {
        settles(
            pool,
            &clip_shape(&score),
            "one=16.0",
            &format!("{name} did not converge on the edit and the delete"),
        )
        .await;
    }

    a.close().await;
    b.close().await;
}

/// The upload queue is a table in the same SQLite file, so closing the database
/// and opening it again is the interesting part: if the queue did not survive
/// the restart, the edit would be lost in a way nothing else in this suite
/// would notice.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn an_offline_edit_survives_a_restart() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let path = directory.path().join("b");
    let b = device(&path, &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "1",
        "B did not receive the clip",
    )
    .await;

    b.sync.disconnect().await;
    sqlx::query("UPDATE clips SET duration = 32.0 WHERE score_id = ? AND label = 'one'")
        .bind(&score)
        .execute(&b.sql)
        .await
        .expect("offline edit");
    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_crud")
        .fetch_one(&b.sql)
        .await
        .expect("queue");
    assert!(queued > 0, "an offline edit left nothing to upload");

    // Reopen the same queue as the first format-seven reader would after
    // the last format-six build quit offline.
    sqlx::raw_sql("PRAGMA user_version = 6")
        .execute(&b.sql)
        .await
        .expect("mark the older library");
    b.close().await;
    let b = device(&path, &containers, USER).await;

    for (name, pool) in [("A", &a.sql), ("B", &b.sql)] {
        settles(
            pool,
            &clip_shape(&score),
            "one=32.0",
            &format!("{name} did not see the edit B made offline"),
        )
        .await;
    }

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn the_sharing_service_admits_with_a_code_and_revoking_it_admits_nobody() {
    use crate::services::venue_sharing::{self, Refusal, ShareCodeServer};

    struct Minted(crate::sync::supabase::Postgrest, String);

    #[async_trait::async_trait]
    impl ShareCodeServer for Minted {
        async fn redeem(&self, code: &str) -> Result<String, Refusal> {
            venue_sharing::redeem_with_token(&self.0, &self.1, code).await
        }
    }

    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let server = |user: &str| {
        let token = mint_jwt(&containers.secret, user);
        Minted(
            crate::sync::supabase::Postgrest::new(containers.postgrest.clone(), token.clone()),
            token,
        )
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    // A join waits for the venue's root, as every venue written today has.
    sqlx::query("INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES (?, ?, ?, 'venue')")
        .bind(unique("root"))
        .bind(USER)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("root");
    let code = venue_sharing::rotate_share_code(&a.sql, &venue)
        .await
        .expect("mint a code");
    wait_for_upload(&a.sql).await;

    let joined_id = venue_sharing::join(&b.sql, &server(OTHER), &code)
        .await
        .expect("join with the code");
    assert_eq!(joined_id, venue);
    let deadline = std::time::Instant::now() + CONVERGE;
    let joined = loop {
        if let Some(joined) = venue_sharing::arrived(&b.sql, &joined_id).await {
            break joined;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the joined venue never downloaded"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(joined.is_member());
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "1",
        "B joined but the venue's score never arrived",
    )
    .await;
    settles(
        &a.sql,
        &count("venue_members", "venue_id", &venue),
        "1",
        "the owner never saw the membership",
    )
    .await;
    let members = venue_sharing::members(&a.sql, &venue)
        .await
        .expect("the owner lists members");
    assert_eq!(
        members
            .iter()
            .map(|member| member.uid.as_str())
            .collect::<Vec<_>>(),
        [USER, OTHER]
    );

    venue_sharing::revoke_share_code(&a.sql, &venue)
        .await
        .expect("revoke");
    wait_for_upload(&a.sql).await;
    assert_eq!(
        server(STRANGER).redeem(&code).await,
        Err(Refusal::UnknownCode),
        "a revoked code still admitted someone"
    );
    assert_eq!(
        get(
            &containers,
            STRANGER,
            &format!("/venues?id=eq.{venue}&select=id")
        )
        .await,
        serde_json::json!([])
    );

    venue_sharing::remove_member(&a.sql, &venue, OTHER)
        .await
        .expect("remove the member");
    settles(
        &b.sql,
        &count("venues", "id", &venue),
        "0",
        "B kept the venue after the owner removed them",
    )
    .await;

    a.close().await;
    b.close().await;
}

/// The draft itself syncs — it is the agent's workspace and it follows its
/// owner — but what the other device shows is the merge: the live rows the
/// merge wrote.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_merged_draft_arrives_as_clips() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "1",
        "B did not receive the score",
    )
    .await;

    let thread = unique("thread");
    sqlx::query(
        "INSERT INTO agent_threads (id, uid, agent_kind, subject_kind, subject_id, score_id)
         VALUES (?, ?, 'track', 'score', ?, ?)",
    )
    .bind(&thread)
    .bind(USER)
    .bind(&score)
    .bind(&score)
    .execute(&a.sql)
    .await
    .expect("thread");
    let mut writer = a.sql.acquire().await.expect("writer");
    let draft = crate::services::drafts::create(&mut writer, &score, &thread, USER)
        .await
        .expect("draft");

    let mut state = crate::services::drafts::state(&mut writer, &draft)
        .await
        .expect("draft state");
    state.clips.insert(
        "two".into(),
        luma_patterns::Clip {
            name: "Strobe".into(),
            label: None,
            graph: serde_json::from_value(serde_json::json!(
                {"version": 3, "nodes": {"strobe1": {"kind": "strobe"}}}
            ))
            .expect("a strobe graph"),
            start: 8.0,
            duration: 4.0,
            seed: 7,
            selection: luma_patterns::Selection::all(),
            z_index: 0,
            blend_mode: luma_patterns::BlendMode::Replace,
        },
    );
    crate::services::drafts::apply(&mut writer, &draft, &state)
        .await
        .expect("draft apply");
    crate::services::drafts::merge(&mut writer, &draft)
        .await
        .expect("merge");
    drop(writer);

    settles(
        &b.sql,
        &format!(
            "SELECT group_concat(CAST(duration AS TEXT), ',') FROM (
                 SELECT duration FROM clips WHERE score_id = '{score}' ORDER BY start)"
        ),
        "8.0,4.0",
        "the merged draft never reached the other device",
    )
    .await;
    // The draft is gone on both: merge deletes it, and the delete uploads.
    settles(
        &b.sql,
        &count("drafts", "score_id", &score),
        "0",
        "the merged draft was not cleaned up on the other device",
    )
    .await;

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_conversation_follows_its_owner() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let thread = conversation(&a.sql, USER, "About the drop").await;
    say(&a.sql, USER, &thread, 0, "user").await;
    say(&a.sql, USER, &thread, 1, "assistant").await;

    settles(
        &b.sql,
        &format!(
            "SELECT group_concat(role, ',') FROM (SELECT role FROM agent_thread_messages
                 WHERE created_in_thread_id = '{thread}' ORDER BY depth)"
        ),
        "user,assistant",
        "the conversation did not follow its owner",
    )
    .await;
    settles(
        &b.sql,
        &format!("SELECT title FROM agent_threads WHERE id = '{thread}'"),
        "About the drop",
        "the thread itself did not arrive",
    )
    .await;

    a.close().await;
    b.close().await;
}

/// A thread of `uid`'s, started on this device.
async fn conversation(pool: &SqlitePool, uid: &str, title: &str) -> String {
    let thread = unique("thread");
    sqlx::query(
        "INSERT INTO agent_threads (id, uid, agent_kind, subject_kind, subject_id, title)
         VALUES (?, ?, 'track', 'none', NULL, ?)",
    )
    .bind(&thread)
    .bind(uid)
    .bind(title)
    .execute(pool)
    .await
    .expect("thread");
    thread
}

/// The thread's message at `depth`, under the one before it, and the
/// thread's head moved onto it.
async fn say(pool: &SqlitePool, uid: &str, thread: &str, depth: i64, role: &str) {
    let id = format!("{thread}-m{depth}");
    sqlx::query(
        "INSERT INTO agent_thread_messages
             (id, uid, principal_key, created_in_thread_id, parent_message_id, depth, role,
              parts_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, '[]', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
    )
    .bind(&id)
    .bind(uid)
    .bind(crate::database::local::auth::principal_key(uid))
    .bind(thread)
    .bind((depth > 0).then(|| format!("{thread}-m{}", depth - 1)))
    .bind(depth)
    .bind(role)
    .execute(pool)
    .await
    .expect("message");
    sqlx::query(
        "UPDATE agent_thread_transcript_heads
         SET head_message_id = ?, message_count = ? WHERE thread_id = ?",
    )
    .bind(&id)
    .bind(depth + 1)
    .bind(thread)
    .execute(pool)
    .await
    .expect("head");
}

/// While its account keeps chats off the server, a conversation the server
/// already has goes on syncing, and one started then never leaves its
/// device, whatever the account chooses later.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_conversation_started_while_chats_are_kept_never_leaves_its_device() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, STRANGER).await;
    let b = device(&directory.path().join("b"), &containers, STRANGER).await;
    let admin = admin(&containers).await;
    let token = mint_jwt(&containers.secret, STRANGER);
    let server = super::supabase::Postgrest::new(containers.postgrest.clone(), token.clone());
    let choose = async |sync_chats: bool| {
        let change = serde_json::json!({ "sync_chats": sync_chats });
        let chosen = super::chats::choices(&server, &a.sql, STRANGER, &token, &change)
            .await
            .expect("the choice");
        assert_eq!(chosen.sync_chats, sync_chats);
    };

    let shared = conversation(&a.sql, STRANGER, "Already out").await;
    say(&a.sql, STRANGER, &shared, 0, "user").await;
    wait_for_upload(&a.sql).await;

    choose(false).await;
    let kept = conversation(&a.sql, STRANGER, "Between us").await;
    say(&a.sql, STRANGER, &kept, 0, "user").await;
    choose(true).await;
    say(&a.sql, STRANGER, &kept, 1, "assistant").await;
    say(&a.sql, STRANGER, &shared, 1, "assistant").await;

    // Written last, so everything before it has had its turn to upload.
    settles(
        &b.sql,
        &format!(
            "SELECT group_concat(role, ',') FROM (SELECT role FROM agent_thread_messages
                 WHERE created_in_thread_id = '{shared}' ORDER BY depth)"
        ),
        "user,assistant",
        "a conversation the server has stopped syncing",
    )
    .await;
    wait_for_upload(&a.sql).await;
    let on_server: i64 = sqlx::query_scalar(
        "select (select count(*) from public.agent_threads where id = $1)
              + (select count(*) from public.agent_thread_messages
                 where created_in_thread_id = $1)
              + (select count(*) from public.agent_thread_transcript_heads
                 where thread_id = $1)",
    )
    .bind(&kept)
    .fetch_one(&admin)
    .await
    .expect("server rows");
    assert_eq!(on_server, 0, "the kept conversation uploaded");

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn the_record_keeps_the_build_the_venue_version_and_a_verdict() {
    use crate::database::local::feedback::{self, Target, Verdict};

    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;
    let admin = admin(&containers).await;

    let (venue, score) = (unique("venue"), unique("score"));
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    wait_for_upload(&a.sql).await;
    let one = clip_id(&a.sql, &score, "one").await;

    sqlx::query("UPDATE venues SET name = 'Main Room' WHERE id = ?")
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("rename");
    wait_for_upload(&a.sql).await;
    clip(&a.sql, USER, &score, &id(), "two", 8.0, 8.0).await;
    wait_for_upload(&a.sql).await;
    let entries: Vec<(String, Option<String>, Option<i64>)> = sqlx::query_as(
        "select after ->> 'label', client_build, venue_seq from public.history
         where table_name = 'clips' and scope_id = $1 order by seq",
    )
    .bind(&score)
    .fetch_all(&admin)
    .await
    .expect("history");
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.0.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    for (label, build, _) in &entries {
        assert_eq!(build.as_deref(), Some(crate::build().as_str()), "{label}");
    }
    let newest_venue_entry: i64 =
        sqlx::query_scalar("select max(seq) from public.history where scope_id = $1")
            .bind(&venue)
            .fetch_one(&admin)
            .await
            .expect("venue history");
    assert!(entries[0].2.expect("the first clip's venue") < newest_venue_entry);
    assert_eq!(entries[1].2, Some(newest_venue_entry));

    let copy = crate::services::catalog::duplicate_score(&a.sql, &score, "Copy")
        .await
        .expect("copy");
    wait_for_upload(&a.sql).await;
    let source: Option<String> =
        sqlx::query_scalar("select copied_from_score_id from public.scores where id = $1")
            .bind(&copy.id)
            .fetch_one(&admin)
            .await
            .expect("the copy");
    assert_eq!(source.as_deref(), Some(score.as_str()));

    let target = Target::Clip {
        clip_id: one.clone(),
    };
    feedback::set(&a.sql, &target, Some(Verdict::Bad), Some("too busy"), USER)
        .await
        .expect("verdict");
    let held = format!("SELECT group_concat(rating) FROM feedback WHERE clip_id = '{one}'");
    settles(
        &b.sql,
        &held,
        "-1",
        "the verdict did not reach the other device",
    )
    .await;
    feedback::set(&b.sql, &target, Some(Verdict::Good), None, USER)
        .await
        .expect("a changed mind");
    settles(&a.sql, &held, "1", "the changed verdict did not come back").await;
    feedback::set(&a.sql, &target, None, None, USER)
        .await
        .expect("taken back");
    settles(
        &b.sql,
        &count("feedback", "clip_id", &one),
        "0",
        "the verdict taken back stayed on the other device",
    )
    .await;
    let (rows, flagged, in_scope): (i64, i64, i64) = sqlx::query_as(
        "select count(*), count(deleted_at),
                (select count(*) from public.history
                 where table_name = 'feedback' and scope_id = $2)
         from public.feedback where clip_id = $1",
    )
    .bind(&one)
    .bind(&score)
    .fetch_one(&admin)
    .await
    .expect("the server's verdict");
    assert_eq!((rows, flagged), (1, 1), "one row, kept and flagged");
    assert!(
        in_scope >= 3,
        "made, changed and taken back are all in the score's history"
    );

    use crate::database::local::agent_threads::{record_thread_usage, thread_usage};
    use crate::models::agent_threads::AgentThreadUsage;
    let thread = unique("thread");
    sqlx::query(
        "INSERT INTO agent_threads (id, uid, agent_kind, subject_kind, subject_id, title)
         VALUES (?, ?, 'track', 'none', NULL, 'Costly')",
    )
    .bind(&thread)
    .bind(USER)
    .execute(&a.sql)
    .await
    .expect("thread");
    let mut spend = AgentThreadUsage {
        thread_id: thread.clone(),
        model: Some("claude-opus-5-5".into()),
        turns: 1,
        input_tokens: 1200,
        output_tokens: 80,
        cost_usd: Some(0.02),
        ..AgentThreadUsage::default()
    };
    record_thread_usage(&a.sql, &spend).await.expect("usage");
    spend.turns = 2;
    spend.output_tokens = 200;
    record_thread_usage(&a.sql, &spend)
        .await
        .expect("more usage");
    settles(
        &b.sql,
        &format!(
            "SELECT group_concat(turns || ':' || output_tokens) FROM agent_thread_usage
             WHERE thread_id = '{thread}'"
        ),
        "2:200",
        "the conversation's cost did not reach the other device",
    )
    .await;
    let seeded = thread_usage(&b.sql, &thread)
        .await
        .expect("read")
        .expect("a row");
    assert_eq!(seeded.cost_usd, Some(0.02));
    let steps: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "select op, actor_type, actor, after ->> 'output_tokens' from public.history
         where table_name = 'agent_thread_usage' and scope_id = $1 order by seq",
    )
    .bind(&thread)
    .fetch_all(&admin)
    .await
    .expect("usage history");
    let step = |op: &str, tokens: &str| {
        (
            op.to_owned(),
            "app".to_owned(),
            "app:usage".to_owned(),
            Some(tokens.to_owned()),
        )
    };
    assert_eq!(steps, [step("insert", "80"), step("update", "200")]);

    a.close().await;
    b.close().await;
}

/// The sharing-service test covers the member's happy path. These are the refusals
/// beside it: a stranger sees nothing of the venue, cannot write into it, and
/// cannot talk their way in with a code that is not the code. Asserted over
/// PostgREST rather than over a device, because a refusal is the server's
/// answer and a client that never asked would pass either way.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_stranger_reaches_nothing_of_a_shared_venue() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;

    let venue = unique("venue");
    let score = unique("score");
    let code = unique("code");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    let track = format!("{venue}-track");
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;

    for path in [
        format!("/venues?id=eq.{venue}&select=id"),
        format!("/tracks?id=eq.{track}&select=id"),
        format!("/clips?score_id=eq.{score}&select=id"),
    ] {
        assert_eq!(
            get(&containers, STRANGER, &path).await,
            serde_json::json!([]),
            "a stranger read {path}"
        );
    }

    let (status, body) = try_rest(
        &containers,
        STRANGER,
        reqwest::Method::POST,
        "/clips",
        Some(&serde_json::json!({
            "id": unique("clip"), "score_id": score, "graph": "strobe",
            "start": 0.0, "duration": 1.0, "seed": "1",
            "selection_json": "{\"all\":true}",
        })),
    )
    .await;
    assert_eq!(
        status, 403,
        "a stranger wrote into the shared score: {body}"
    );

    let (status, body) = try_rest(
        &containers,
        STRANGER,
        reqwest::Method::POST,
        "/rpc/join_venue",
        Some(&serde_json::json!({ "code": format!("{code}-not") })),
    )
    .await;
    assert!(
        status.is_client_error() || status.is_server_error(),
        "a wrong share code joined the venue: {status} {body}"
    );

    // The member's side of the same policies, so a stranger seeing nothing is
    // not merely a venue nobody can reach.
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);
    settles(
        &b.sql,
        &count("tracks", "id", &track),
        "1",
        "the track behind the shared score never reached the member",
    )
    .await;

    a.close().await;
    b.close().await;
}

/// One operation, sent the way the app sends a local transaction.
async fn upload(
    containers: &Containers,
    user: &str,
    operation: serde_json::Value,
) -> reqwest::StatusCode {
    try_rest(
        containers,
        user,
        reqwest::Method::POST,
        "/rpc/upload_transaction",
        Some(&serde_json::json!({ "operations": [operation] })),
    )
    .await
    .0
}

/// A score reaches every member of its venue, so its author has to be one of
/// them when it is written. Someone removed from the venue keeps what they
/// wrote there: they read it and may delete it, and that is all.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_score_enters_only_a_venue_its_author_can_open() {
    use serde_json::json;
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let put = |table: &str, row: String, data: serde_json::Value| json!({ "table": table, "id": row, "op": "PUT", "data": data });
    let score = |row: &str, user: &str, track: &str, venue: &str| {
        put(
            "scores",
            row.to_string(),
            json!({ "uid": user, "track_id": track, "venue_id": venue, "name": "Opening" }),
        )
    };
    let patch = |row: &str, data: serde_json::Value| json!({ "table": "scores", "id": row, "op": "PATCH", "data": data });
    let in_venue =
        |venue: &str| format!("/scores?venue_id=eq.{venue}&deleted_at=is.null&select=id");

    let (venue, elsewhere, code) = (id(), id(), unique("code"));
    let (members_track, strangers_track) = (id(), id());
    for (user, operation) in [
        (
            USER,
            put(
                "venues",
                venue.clone(),
                json!({ "uid": USER, "name": "Shared", "share_code": code }),
            ),
        ),
        (
            STRANGER,
            put(
                "venues",
                elsewhere.clone(),
                json!({ "uid": STRANGER, "name": "Elsewhere" }),
            ),
        ),
        (
            OTHER,
            put(
                "tracks",
                members_track.clone(),
                json!({ "uid": OTHER, "track_hash": members_track, "title": "Aurora" }),
            ),
        ),
        (
            STRANGER,
            put(
                "tracks",
                strangers_track.clone(),
                json!({ "uid": STRANGER, "track_hash": strangers_track, "title": "Aurora" }),
            ),
        ),
    ] {
        let status = upload(&containers, user, operation).await;
        assert!(status.is_success(), "setting up: {status}");
    }

    // An account that never joined: its score goes into its own venue and
    // into no other, whether it is inserted there or moved there.
    let (stray, intruder) = (id(), id());
    let status = upload(
        &containers,
        STRANGER,
        score(&stray, STRANGER, &strangers_track, &elsewhere),
    )
    .await;
    assert!(
        status.is_success(),
        "a score in its author's own venue: {status}"
    );
    for (what, operation) in [
        (
            "inserted a score into",
            score(&intruder, STRANGER, &strangers_track, &venue),
        ),
        (
            "moved a score into",
            patch(&stray, json!({ "venue_id": venue })),
        ),
        (
            "moved a deleted score into",
            patch(
                &stray,
                json!({ "venue_id": venue, "deleted_at": "2026-12-15T00:00:00.000Z" }),
            ),
        ),
    ] {
        assert_eq!(
            upload(&containers, STRANGER, operation).await,
            403,
            "a stranger {what} a venue it cannot open"
        );
    }
    assert_eq!(
        get(&containers, USER, &in_venue(&venue)).await,
        json!([]),
        "the venue holds a stranger's score"
    );
    assert_eq!(
        get(&containers, STRANGER, &in_venue(&elsewhere)).await,
        json!([{ "id": stray }]),
        "a refused move changed the score"
    );

    // A member's own score, written and edited.
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);
    let kept = id();
    for operation in [
        score(&kept, OTHER, &members_track, &venue),
        patch(&kept, json!({ "name": "Opening, again" })),
    ] {
        let status = upload(&containers, OTHER, operation).await;
        assert!(status.is_success(), "a member's own score: {status}");
    }
    assert_eq!(
        get(&containers, USER, &in_venue(&venue)).await,
        json!([{ "id": kept }]),
        "a member's score never reached the venue"
    );

    // Removed, the member still reads the score and may delete it. An edit,
    // another score and bringing the deleted one back are all refused.
    let membership = get(
        &containers,
        USER,
        &format!("/venue_members?venue_id=eq.{venue}&uid=eq.{OTHER}&select=id"),
    )
    .await[0]["id"]
        .as_str()
        .expect("the membership's id")
        .to_string();
    let status = upload(
        &containers,
        USER,
        json!({ "table": "venue_members", "id": membership, "op": "DELETE" }),
    )
    .await;
    assert!(status.is_success(), "removing the member: {status}");

    let own = format!("/scores?id=eq.{kept}&select=name,deleted_at");
    assert_eq!(
        get(&containers, OTHER, &own).await,
        json!([{ "name": "Opening, again", "deleted_at": null }]),
        "a removed member cannot read the score they left"
    );
    for (what, operation) in [
        (
            "edited the score they left in",
            patch(&kept, json!({ "name": "Still here" })),
        ),
        (
            "added a score to",
            score(&id(), OTHER, &members_track, &venue),
        ),
    ] {
        assert_eq!(
            upload(&containers, OTHER, operation).await,
            403,
            "a removed member {what} the venue"
        );
    }
    let status = upload(
        &containers,
        OTHER,
        json!({ "table": "scores", "id": kept, "op": "DELETE" }),
    )
    .await;
    assert!(
        status.is_success(),
        "a removed member could not delete their own score: {status}"
    );
    assert_eq!(
        get(&containers, USER, &in_venue(&venue)).await,
        json!([]),
        "the deleted score is still in the venue"
    );
    assert_eq!(
        upload(
            &containers,
            OTHER,
            score(&kept, OTHER, &members_track, &venue)
        )
        .await,
        403,
        "a removed member brought a deleted score back into the venue"
    );
}

/// This is what evaluates each query in `deploy/powersync/sync-config.yaml` against real
/// data: a rule that names a column the table does not have, or a subquery the
/// service refuses, fails the whole stream, and the only symptom is rows that
/// never arrive.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn every_venue_child_shape_reaches_a_member() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;

    let venue = unique("venue");
    let score = unique("score");
    let code = unique("code");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    let track = format!("{venue}-track");
    for statement in [
        format!("UPDATE venues SET share_code = '{code}' WHERE id = '{venue}'"),
        format!(
            "INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json)
             VALUES ('{}', '{track}', '{USER}', '[]', '[]')",
            id()
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
            .execute(&a.sql)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    rig(&a.sql, USER, &venue).await;
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);

    for (table, column, scope) in [
        ("venues", "id", venue.as_str()),
        ("venue_members", "venue_id", venue.as_str()),
        ("venue_nodes", "venue_id", venue.as_str()),
        ("venue_node_params", "venue_id", venue.as_str()),
        ("venue_constraints", "venue_id", venue.as_str()),
        ("fixtures", "venue_id", venue.as_str()),
        ("fixture_groups", "venue_id", venue.as_str()),
        ("fixture_group_members", "venue_id", venue.as_str()),
        ("scores", "venue_id", venue.as_str()),
        ("clips", "score_id", score.as_str()),
        ("tracks", "id", track.as_str()),
        ("track_beats", "track_id", track.as_str()),
    ] {
        settles(
            &b.sql,
            &count(table, column, scope),
            if table == "venue_nodes" { "2" } else { "1" },
            &format!("{table} never reached the member"),
        )
        .await;
    }

    a.close().await;
    b.close().await;
}
/// PowerSync stops syncing an account that needs more than 1000 buckets, or
/// whose parameter queries return more than 1000 rows. What an account costs
/// may grow with the venues it opens, never with what is in them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_big_venue_costs_its_members_no_more_buckets() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;

    let (venue, score, code) = (unique("venue"), unique("score"), unique("code"));
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "1",
        "the venue",
    )
    .await;

    // Past both limits, with a clip on every score: an import of a library.
    let admin = admin(&containers).await;
    for statement in [
        "INSERT INTO tracks (id, uid, track_hash, title)
         SELECT $1 || '-' || n, $2::uuid, $1 || '-' || n, 'Song' FROM generate_series(1, 1100) n",
        "INSERT INTO scores (id, uid, track_id, venue_id)
         SELECT $1 || '-s' || n, $2::uuid, $1 || '-' || n, $1 FROM generate_series(1, 1100) n",
        "INSERT INTO clips (id, uid, score_id, label, name, graph_json, graph, start, duration,
             seed, selection_json, z_index, blend_mode)
         SELECT $1 || '-c' || n, $2::uuid, $1 || '-s' || n, 'c', 'Strobe',
                '{\"version\":1,\"nodes\":{}}', '', 0, 4, '1', '{\"all\":true}', 0, 'replace'
         FROM generate_series(1, 1100) n",
    ] {
        sqlx::query(statement)
            .bind(&venue)
            .bind(USER)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    for device in [&a, &b] {
        for (table, column) in [("tracks", "id"), ("scores", "id"), ("clips", "id")] {
            settles(
                &device.sql,
                &format!(
                    "SELECT CAST(COUNT(*) AS TEXT) FROM {table} WHERE {column} LIKE '{venue}-%'"
                ),
                if table == "tracks" { "1101" } else { "1100" },
                &format!("the venue's {table}"),
            )
            .await;
        }
    }
    // One for each venue the account opens, one for the account, and the one
    // the SDK keeps for itself. Other tests share the accounts, so the venues
    // are counted here and not assumed.
    for device in [&a, &b] {
        settles(
            &device.sql,
            "SELECT CAST((SELECT COUNT(*) FROM ps_buckets)
                 <= (SELECT COUNT(*) FROM venues) + 2 AS TEXT)",
            "1",
            "a bucket for each venue",
        )
        .await;
    }

    a.close().await;
    b.close().await;
}

/// A song is a member's to see while a score of it stands in a venue they can
/// open, with its beat grid and clips, and is theirs in no other way: the
/// venues a row names are the server's to write.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_song_follows_its_scores_between_venues() {
    use serde_json::json;
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;

    let (private, shared) = (unique("private"), unique("shared"));
    let (score, code) = (unique("score"), unique("code"));
    seed(&a.sql, USER, &private, &score, &[("one", 0.0)]).await;
    let track = format!("{private}-track");
    for statement in [
        format!(
            "INSERT INTO venues (id, uid, name, role, share_code)
             VALUES ('{shared}', '{USER}', 'Shared', 'owner', '{code}')"
        ),
        format!(
            "INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json)
             VALUES ('{}', '{track}', '{USER}', '[]', '[]')",
            id()
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
            .execute(&a.sql)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, shared);
    settles(
        &b.sql,
        &count("venues", "id", &shared),
        "1",
        "the shared venue",
    )
    .await;

    // Naming the venue on the row is not a way in.
    let (status, _) = try_rest(
        &containers,
        USER,
        reqwest::Method::PATCH,
        &format!("/tracks?id=eq.{track}"),
        Some(&json!({ "venue_ids": [shared], "title": "Borealis" })),
    )
    .await;
    assert!(status.is_success(), "renaming the track: {status}");
    let named: Vec<String> = sqlx::query_scalar("SELECT venue_ids FROM tracks WHERE id = $1")
        .bind(&track)
        .fetch_one(&admin(&containers).await)
        .await
        .expect("the track's venues");
    assert_eq!(named, [private.clone()]);

    let move_to = |venue: String| {
        let (pool, score) = (a.sql.clone(), score.clone());
        async move {
            sqlx::query("UPDATE scores SET venue_id = ? WHERE id = ?")
                .bind(venue)
                .bind(score)
                .execute(&pool)
                .await
                .expect("move the score");
            wait_for_upload(&pool).await;
        }
    };
    let shapes = [
        ("scores", "id", score.as_str()),
        ("clips", "score_id", score.as_str()),
        ("tracks", "id", track.as_str()),
        ("track_beats", "track_id", track.as_str()),
    ];
    for (venue, held) in [(&shared, "1"), (&private, "0")] {
        move_to(venue.clone()).await;
        for (table, column, scope) in shapes {
            settles(
                &b.sql,
                &count(table, column, scope),
                held,
                &format!("{table} with the score in {venue}"),
            )
            .await;
        }
    }
    for (table, column, scope) in shapes {
        settles(&a.sql, &count(table, column, scope), "1", "the owner's own").await;
    }

    a.close().await;
    b.close().await;
}

/// The server renames `venue`, and `device` hears of it: a device that was
/// sent a row it cannot apply hears nothing more, and says nothing.
async fn still_hears(admin: &sqlx::PgPool, device: &Database, venue: &str, who: &str) {
    let name = unique("renamed");
    sqlx::query("UPDATE venues SET name = $1 WHERE id = $2")
        .bind(&name)
        .bind(venue)
        .execute(admin)
        .await
        .expect("rename the venue");
    settles(
        &device.sql,
        &format!("SELECT ifnull((SELECT name FROM venues WHERE id = '{venue}'), '')"),
        &name,
        &format!("what {who} hears"),
    )
    .await;
}

const CLIP: &str = "INSERT INTO clips
        (id, uid, score_id, label, name, graph_json, graph, start, duration, seed,
         selection_json, z_index, blend_mode)
     VALUES ($1, $2::uuid, $3, 'c', 'Strobe', '{\"version\":1,\"nodes\":{}}', '', 0, 4, '1',
             '{\"all\":true}', 0, 'replace')";

/// A clip says who wrote it in a column its writer fills in. It goes where its
/// score goes, whatever that says.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_clip_goes_to_whom_its_score_does_and_not_to_whom_it_names() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;
    let admin = admin(&containers).await;
    let (venue, keep) = (unique("venue"), unique("keep"));
    let (score, code) = (unique("score"), unique("code"));
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    seed(&a.sql, USER, &keep, &unique("score"), &[]).await;
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share the venue");
    wait_for_upload(&a.sql).await;
    rpc_join(&containers, OTHER, &code).await;

    // A stranger's private score, with a clip in the owner's name.
    let (track, theirs, forged) = (unique("track"), unique("theirs"), unique("forged"));
    let (status, body) = try_rest(
        &containers,
        STRANGER,
        reqwest::Method::POST,
        "/rpc/upload_transaction",
        Some(&serde_json::json!({ "operations": [
            { "table": "tracks", "id": track, "op": "PUT",
              "data": { "uid": STRANGER, "track_hash": track, "title": "x" } },
            { "table": "scores", "id": theirs, "op": "PUT",
              "data": { "uid": STRANGER, "track_id": track, "name": "p" } },
            { "table": "clips", "id": forged, "op": "PUT",
              "data": { "uid": USER, "score_id": theirs, "name": "x", "label": "c",
                        "graph_json": "{\"version\":1,\"nodes\":{}}", "graph": "",
                        "start": 0, "duration": 4, "seed": "1",
                        "selection_json": "{\"all\":true}", "z_index": 0,
                        "blend_mode": "replace" } },
        ]})),
    )
    .await;
    assert!(
        status.is_success(),
        "a clip in another's name: {status} {body}"
    );

    // And one from before the write rules: a member's clip on the owner's
    // score, which then leaves the venue.
    sqlx::query(CLIP)
        .bind(unique("clip"))
        .bind(OTHER)
        .bind(&score)
        .execute(&admin)
        .await
        .expect("a member's clip");
    let clips = count("clips", "score_id", &score);
    settles(&b.sql, &clips, "2", "the member's view of the score").await;
    sqlx::query("UPDATE scores SET venue_id = NULL WHERE id = ?")
        .bind(&score)
        .execute(&a.sql)
        .await
        .expect("take the score out of the venue");
    wait_for_upload(&a.sql).await;
    settles(&b.sql, &clips, "0", "the member's view once it left").await;
    settles(&a.sql, &clips, "2", "the owner's private score").await;

    let fresh = device(&directory.path().join("fresh"), &containers, USER).await;
    still_hears(&admin, &a, &keep, "the owner").await;
    still_hears(&admin, &b, &venue, "the member").await;
    still_hears(&admin, &fresh, &keep, "the owner's new device").await;
    settles(
        &fresh.sql,
        &count("clips", "id", &forged),
        "0",
        "the stranger's clip",
    )
    .await;
    for device in [a, b, fresh] {
        device.close().await;
    }
}

/// Two devices at once: one changes a score while the other adds a clip to it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_clip_written_while_its_score_changes_goes_where_the_score_went() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let admin = admin(&containers).await;
    let (venue, other) = (unique("venue"), unique("other"));
    let (deleted, moved) = (unique("deleted"), unique("moved"));
    seed(&a.sql, USER, &venue, &deleted, &[]).await;
    seed(&a.sql, USER, &other, &moved, &[]).await;
    wait_for_upload(&a.sql).await;

    for (score, change, goes) in [
        (&deleted, "deleted_at = now()".to_owned(), None),
        (&moved, format!("venue_id = '{venue}'"), Some(venue.clone())),
    ] {
        let mut first = admin.begin().await.expect("a transaction");
        let mut second = admin.begin().await.expect("a transaction");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE scores SET {change} WHERE id = '{score}'"
        )))
        .execute(&mut *first)
        .await
        .expect("change the score");
        let clip = unique("clip");
        let writes = tokio::spawn({
            let (clip, score) = (clip.clone(), score.clone());
            async move {
                sqlx::query(CLIP)
                    .bind(clip)
                    .bind(USER)
                    .bind(score)
                    .execute(&mut *second)
                    .await
                    .expect("add a clip");
                second.commit().await.expect("commit the clip");
            }
        });
        // It waits for the change it would have missed.
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
             WHERE wait_event_type = 'Lock' AND query LIKE 'INSERT INTO clips%')";
        while !writes.is_finished()
            && !sqlx::query_scalar::<_, bool>(waiting)
                .fetch_one(&admin)
                .await
                .expect("who waits")
        {
            tokio::task::yield_now().await;
        }
        first.commit().await.expect("commit the change");
        writes.await.expect("the clip");
        let (named, private): (Option<String>, bool) =
            sqlx::query_as("SELECT venue_id, private_to IS NOT NULL FROM clips WHERE id = $1")
                .bind(&clip)
                .fetch_one(&admin)
                .await
                .expect("whom the clip is for");
        assert_eq!((named, private), (goes, false), "after {change}");
    }
    still_hears(&admin, &a, &venue, "the owner").await;
    let fresh = device(&directory.path().join("fresh"), &containers, USER).await;
    still_hears(&admin, &fresh, &venue, "a new device").await;
    a.close().await;
    fresh.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_member_edits_the_venue_but_not_its_door() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, OTHER).await;

    let venue = unique("venue");
    let score = unique("score");
    let code = unique("code");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);
    settles(
        &b.sql,
        &count("venues", "id", &venue),
        "1",
        "the venue never reached the member",
    )
    .await;

    // The member's device uploads the edits; waiting for the upload fails the
    // test on any refusal.
    let environment = r#"{"mode":"indoor","houseLevel":0.25}"#;
    let haze = r#"{"enabled":false,"density":0.1}"#;
    sqlx::query("UPDATE venues SET environment = ?, haze = ? WHERE id = ?")
        .bind(environment)
        .bind(haze)
        .bind(&venue)
        .execute(&b.sql)
        .await
        .expect("member venue edit");
    let fixture = unique("fixture");
    sqlx::query(
        "INSERT INTO fixtures
             (id, uid, venue_id, address, num_channels, manufacturer, model,
              mode_name, fixture_path)
         VALUES (?, ?, ?, 1, 8, 'Luma', 'Mover', 'Default', 'lib:luma/mover')",
    )
    .bind(&fixture)
    .bind(OTHER)
    .bind(&venue)
    .execute(&b.sql)
    .await
    .expect("member fixture");
    wait_for_upload(&b.sql).await;
    settles(
        &a.sql,
        &format!("SELECT environment || haze FROM venues WHERE id = '{venue}'"),
        &format!("{environment}{haze}"),
        "the owner never saw the member's environment and haze",
    )
    .await;
    settles(
        &a.sql,
        &count("fixtures", "id", &fixture),
        "1",
        "the owner never saw the member's fixture",
    )
    .await;

    for (column, value) in [
        ("share_code", serde_json::json!(unique("taken"))),
        ("uid", serde_json::json!(OTHER)),
    ] {
        let (status, body) = try_rest(
            &containers,
            OTHER,
            reqwest::Method::PATCH,
            &format!("/venues?id=eq.{venue}"),
            Some(&serde_json::json!({ column: value })),
        )
        .await;
        assert!(
            status.is_client_error(),
            "a member changed the venue's {column}: {status} {body}"
        );
    }
    // Deleting the venue is the owner's too, in either spelling: the flag a
    // delete uploads as, and the DELETE no account is granted any more.
    for (method, body) in [
        (
            reqwest::Method::PATCH,
            Some(serde_json::json!({ "deleted_at": "2026-11-12T00:00:00.000Z" })),
        ),
        (reqwest::Method::DELETE, None),
    ] {
        let (status, text) = try_rest(
            &containers,
            OTHER,
            method.clone(),
            &format!("/venues?id=eq.{venue}"),
            body.as_ref(),
        )
        .await;
        assert!(
            status.is_client_error(),
            "a member's {method} of the venue was not refused: {status} {text}"
        );
    }
    assert_eq!(
        get(
            &containers,
            USER,
            &format!("/venues?id=eq.{venue}&select=uid,share_code,deleted_at"),
        )
        .await,
        serde_json::json!([{ "uid": USER, "share_code": code, "deleted_at": null }]),
        "a member moved the venue's door"
    );

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn an_owner_restores_only_a_membership_they_removed() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let venue = unique("venue");
    seed(&a.sql, USER, &venue, &unique("score"), &[]).await;
    let code = unique("door");
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;
    rpc_join(&containers, OTHER, &code).await;
    let membership = get(
        &containers,
        USER,
        &format!("/venue_members?venue_id=eq.{venue}&uid=eq.{OTHER}"),
    )
    .await[0]
        .clone();
    let member = membership["id"].as_str().expect("the membership's id");
    let flag = serde_json::json!({ "deleted_at": "2026-11-12T00:00:00.000Z" });
    let row = format!("/venue_members?id=eq.{member}");
    let insert = |user: &'static str, row: serde_json::Value| {
        let containers = &containers;
        async move {
            let token = mint_jwt(&containers.secret, user);
            let response = reqwest::Client::new()
                .post(format!(
                    "{}/venue_members",
                    containers.postgrest.trim_end_matches('/')
                ))
                .header("apikey", &token)
                .header("Authorization", format!("Bearer {token}"))
                .header(super::supabase::FORMAT_HEADER, FORMAT)
                .header("Prefer", "resolution=merge-duplicates,return=minimal")
                .json(&row)
                .send()
                .await
                .expect("postgrest");
            response.status()
        }
    };
    let live = || async {
        get(&containers, USER, &format!("{row}&select=deleted_at")).await[0]["deleted_at"].is_null()
    };

    rest(&containers, USER, reqwest::Method::PATCH, &row, Some(&flag)).await;
    assert!(
        !live().await,
        "the owner's removal did not flag the membership"
    );
    let status = insert(USER, membership.clone()).await;
    assert!(
        status.is_success(),
        "the owner's undo was refused: {status}"
    );
    assert!(live().await, "the owner's undo left the membership removed");

    rest(
        &containers,
        OTHER,
        reqwest::Method::PATCH,
        &row,
        Some(&flag),
    )
    .await;
    for user in [USER, OTHER] {
        let status = insert(user, membership.clone()).await;
        assert!(
            status.is_client_error(),
            "{user} restored a membership the member ended: {status}"
        );
    }
    assert!(!live().await, "a membership its member ended is live again");

    let mut stranger = membership.clone();
    stranger["id"] = serde_json::json!(id());
    let status = insert(USER, stranger).await;
    assert!(
        status.is_client_error(),
        "the owner made a member without a code: {status}"
    );

    a.close().await;
}

/// A write the server's policies refuse is not lost in silence. A member may
/// read the owner's track but not retitle it: the update is filtered to no row
/// and PostgREST answers 204. The production connector counts the rows its
/// update changed, records the refusal once, takes it off the queue, and the
/// next download puts the owner's title back. The status bar says so.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_refused_write_is_one_rejection_and_reads_not_saved() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let venue = unique("venue");
    let score = unique("score");
    let code = unique("code");
    let track = format!("{venue}-track");
    seed(&a.sql, USER, &venue, &score, &[]).await;
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);

    let b = offline_device(&directory.path().join("b"), OTHER).await;
    let sync = b.sync.clone();
    let state = SqlitePool::connect("sqlite::memory:").await.expect("state");
    let service = super::service::Service::start(b, state, crate::events::Events::discard())
        .expect("service");
    sync.connect(SyncOptions::new(Connector::with_token(
        sync.clone(),
        service.pool().clone(),
        mint_jwt(&containers.secret, OTHER),
        containers.postgrest.clone(),
        containers.powersync.clone(),
    )))
    .await;
    let pool = service.pool().clone();
    settles(
        &pool,
        &count("tracks", "id", &track),
        "1",
        "the owner's song never reached the member",
    )
    .await;

    sqlx::query("UPDATE tracks SET title = 'Retitled' WHERE id = ?")
        .bind(&track)
        .execute(&pool)
        .await
        .expect("member retitles the owner's song");
    drained(&pool).await;
    settles(
        &pool,
        &format!("SELECT title FROM tracks WHERE id = '{track}'"),
        "Aurora",
        "the server's title never came back",
    )
    .await;

    let status = service.status().await.expect("status");
    assert_eq!(
        status
            .refused
            .iter()
            .map(|refusal| (
                refusal.table.as_str(),
                refusal.row_id.as_str(),
                refusal.op.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![("tracks", track.as_str(), "PATCH")],
        "the refusal is recorded once"
    );
    assert_eq!(status.summary().to_string(), "1 not saved");

    service.dismiss_refusals().await.expect("dismiss");
    assert!(service.status().await.expect("status").refused.is_empty());

    service.stop();
    a.close().await;
}

/// Even a writer ahead of the server may only send graphs the oldest
/// admitted reader understands. Exercise every place a graph can sync.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn synced_graph_fields_follow_the_server_reader_minimum() {
    use serde_json::json;
    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().unwrap();
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let (venue, score) = (unique("venue"), unique("score"));
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    wait_for_upload(&a.sql).await;
    let clip = clip_id(&a.sql, &score, "one").await;
    let server: i32 = sqlx::query_scalar("select public.data_format()")
        .fetch_one(&admin(&containers).await)
        .await
        .unwrap();
    for extended in [false, true] {
        let mut graph = json!({"version":5,"nodes":{"wash":{"kind":"color"}}});
        if extended {
            graph["effect_controls"] = json!([{"node":"wash","input":"color","label":"Color"}]);
        }
        let draft = json!({"clips":{"one":{"graph":graph}}}).to_string();
        for operation in [
            json!({"table":"clips","op":"PATCH","id":clip,"data":{"graph_json":graph.to_string()}}),
            json!({"table":"perform_patterns","op":"PUT","id":id(),"data":{
                "uid":USER,"venue_id":venue,"selection_json":"{\"all\":true}",
                "blend_mode":"replace","seed":"1","graph_json":graph.to_string()}}),
            json!({"table":"drafts","op":"PUT","id":id(),"data":{
                "uid":USER,"score_id":score,"base_json":draft,"state_json":"{}"}}),
            json!({"table":"drafts","op":"PUT","id":id(),"data":{
                "uid":USER,"score_id":score,"base_json":"{}","state_json":draft}}),
        ] {
            let (status, body) = try_rest(
                &containers,
                USER,
                reqwest::Method::POST,
                "/rpc/upload_transaction",
                Some(&json!({"operations":[operation]})),
            )
            .await;
            if extended && server < 7 {
                assert!(
                    status.is_client_error() && body.contains("23514"),
                    "{operation}: {status} {body}"
                );
            } else {
                assert!(status.is_success(), "{operation}: {status} {body}");
            }
        }
    }
    a.close().await;
}

/// A node held by a transform has no sockets, which a format-seven build's own
/// table requires. The server takes one only once every reader it admits can.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_free_placement_follows_the_server_reader_minimum() {
    use serde_json::json;
    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().unwrap();
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let venue = unique("venue");
    seed(&a.sql, USER, &venue, &unique("score"), &[]).await;
    let root = id();
    sqlx::query("INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES (?, ?, ?, 'venue')")
        .bind(&root)
        .bind(USER)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .unwrap();
    wait_for_upload(&a.sql).await;
    let server: i32 = sqlx::query_scalar("select public.data_format()")
        .fetch_one(&admin(&containers).await)
        .await
        .unwrap();
    let mated = json!({"my_socket":"bottom","their_socket":"floor","roll":0.0});
    let free = json!({"transform":"[0.0,1.0,0.0,0.0,0.0,0.0,1.0]"});
    let invalid_rotation = json!({"transform":"[0.0,1.0,0.0,0.0,0.0,0.0,0.0]"});
    for (placement, stands) in [
        (&mated, true),
        (&free, server >= 8),
        (&invalid_rotation, false),
    ] {
        let node = id();
        let mut data = json!({
            "uid": USER, "venue_id": venue, "kind": "piece", "parent_id": root,
        });
        data.as_object_mut()
            .unwrap()
            .extend(placement.as_object().unwrap().clone());
        let (status, body) = try_rest(
            &containers,
            USER,
            reqwest::Method::POST,
            "/rpc/upload_transaction",
            Some(&json!({"operations":[
                {"table":"venue_nodes","op":"PUT","id":node,"data":data}
            ]})),
        )
        .await;
        assert_eq!(status.is_success(), stands, "{placement}: {status} {body}");
        assert!(stands || body.contains("23514"), "{placement}: {body}");
        if stands && placement.get("transform").is_some() {
            // Once the reader minimum rises, exercise both directions. The
            // second device replaces a transform with a socket in one edit.
            let b = device(&directory.path().join("b"), &containers, USER).await;
            settles(
                &b.sql,
                &format!("SELECT max(transform) FROM venue_nodes WHERE id = '{node}'"),
                free["transform"].as_str().unwrap(),
                "the other device must get the free placement",
            )
            .await;
            sqlx::query(
                "UPDATE venue_nodes SET transform = NULL, my_socket = 'bottom',
                        their_socket = 'floor', roll = 0.0 WHERE id = ?",
            )
            .bind(&node)
            .execute(&b.sql)
            .await
            .unwrap();
            wait_for_upload(&b.sql).await;
            settles(
                &a.sql,
                &format!("SELECT max(their_socket) FROM venue_nodes WHERE id = '{node}' AND transform IS NULL"),
                "floor",
                "reattaching must clear the transform on the first device",
            )
            .await;
            b.close().await;
        }
    }
    a.close().await;
}

/// A build behind the server's data format is turned away at both ends: its
/// writes are refused with a 426 on every synced table, and it does not open
/// a sync stream, so nothing it would misread reaches it. The status says an
/// update is required. So is a build from before the header, which reads
/// format 1. A build at the server's format, or ahead of it, is served as
/// ever.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_build_behind_the_servers_format_neither_writes_nor_reads() {
    let Some(containers) = Containers::from_env() else {
        eprintln!(
            "skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET / _PG_URI unset"
        );
        return;
    };
    let admin = admin(&containers).await;
    let server: i32 = sqlx::query_scalar("select public.data_format()")
        .fetch_one(&admin)
        .await
        .expect("the server's format");
    assert_eq!(
        server, 7,
        "publishing the format-eight reader must leave format-seven clients online"
    );
    let guarded: Vec<String> = sqlx::query_scalar(
        "select event_object_table::text from information_schema.triggers
         where trigger_schema = 'public' and trigger_name like '%\\_client\\_format'",
    )
    .fetch_all(&admin)
    .await
    .expect("triggers");
    for table in super::schema::SYNCED_TABLES {
        assert!(
            guarded.iter().any(|name| name == table.name),
            "{} takes writes from a build of any format",
            table.name
        );
    }

    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    wait_for_upload(&a.sql).await;

    let rename = |format: Option<i64>| {
        let containers = &containers;
        let venue = &venue;
        async move {
            let token = mint_jwt(&containers.secret, USER);
            let mut request = reqwest::Client::new()
                .patch(format!(
                    "{}/venues?id=eq.{venue}",
                    containers.postgrest.trim_end_matches('/')
                ))
                .header("apikey", &token)
                .header("Authorization", format!("Bearer {token}"))
                .json(&serde_json::json!({ "name": "Renamed" }));
            if let Some(format) = format {
                request = request.header(super::supabase::FORMAT_HEADER, format);
            }
            request.send().await.expect("postgrest").status().as_u16()
        }
    };
    let server = i64::from(server);
    assert_eq!(rename(Some(server - 1)).await, 426, "a build behind");
    let name: String = sqlx::query_scalar("select name from public.venues where id = $1")
        .bind(&venue)
        .fetch_one(&admin)
        .await
        .expect("venue");
    assert_eq!(name, "Test Room", "the refused write changed the row");
    assert!(
        rename(Some(FORMAT)).await < 300,
        "the shipping reader can upload"
    );
    assert!(rename(Some(server)).await < 300, "a build at the format");
    assert!(rename(Some(server + 1)).await < 300, "a build ahead");
    assert_eq!(
        rename(None).await,
        426,
        "a build from before the header reads format 1"
    );

    let b = offline_device(&directory.path().join("b"), USER).await;
    let sync = b.sync.clone();
    let state = SqlitePool::connect("sqlite::memory:").await.expect("state");
    let service = super::service::Service::start(b, state, crate::events::Events::discard())
        .expect("service");
    sync.connect(SyncOptions::new(
        Connector::with_token(
            sync.clone(),
            service.pool().clone(),
            mint_jwt(&containers.secret, USER),
            containers.postgrest.clone(),
            containers.powersync.clone(),
        )
        .reading(server - 1, service.outdated()),
    ))
    .await;
    let deadline = Instant::now() + CONVERGE;
    while !service.status().await.expect("status").update_required {
        assert!(
            Instant::now() < deadline,
            "the build behind never learned it was"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let status = service.status().await.expect("status");
    assert_eq!(status.summary().to_string(), "Update required");
    let held: String = sqlx::query_scalar(sqlx::AssertSqlSafe(count("clips", "score_id", &score)))
        .fetch_one(service.pool())
        .await
        .expect("count");
    assert_eq!(held, "0", "the build behind applied rows it cannot read");

    service.stop();
    a.close().await;
}

/// A member's fixture outlives the member: nothing cascades from `auth.users`
/// into a shared venue, so deleting the member's auth user is refused while
/// they authored anything there, and the fixture stays in the owner's venue.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_members_fixtures_survive_deleting_the_member() {
    let Some(containers) = Containers::from_env() else {
        eprintln!(
            "skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET / _PG_URI unset"
        );
        return;
    };
    let admin = admin(&containers).await;
    // An account of its own: this test deletes it.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let member = format!("00000000-0000-0000-0000-{:012x}", nanos & 0xffff_ffff_ffff);
    sqlx::query("INSERT INTO auth.users (id) VALUES ($1::uuid)")
        .bind(&member)
        .execute(&admin)
        .await
        .expect("the member's auth user");

    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, &member).await;

    let venue = unique("venue");
    let score = unique("score");
    let code = unique("code");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, &member, &code).await, venue);
    settles(
        &b.sql,
        &count("venues", "id", &venue),
        "1",
        "the venue never reached the member",
    )
    .await;

    let fixture = unique("fixture");
    sqlx::query(
        "INSERT INTO fixtures
             (id, uid, venue_id, address, num_channels, manufacturer, model,
              mode_name, fixture_path)
         VALUES (?, ?, ?, 1, 8, 'Luma', 'Mover', 'Default', 'lib:luma/mover')",
    )
    .bind(&fixture)
    .bind(&member)
    .bind(&venue)
    .execute(&b.sql)
    .await
    .expect("member fixture");
    wait_for_upload(&b.sql).await;
    settles(
        &a.sql,
        &count("fixtures", "id", &fixture),
        "1",
        "the owner never saw the member's fixture",
    )
    .await;

    // An admin deleting the auth user outright is refused: the fixture names
    // its author, and nothing cascades from auth.users into a shared venue.
    let refused = sqlx::query("DELETE FROM auth.users WHERE id = $1::uuid")
        .bind(&member)
        .execute(&admin)
        .await
        .expect_err("deleting an author's auth user must be refused");
    assert!(
        refused
            .as_database_error()
            .is_some_and(|error| error.code().as_deref() == Some("23503")),
        "refused for the wrong reason: {refused}"
    );

    assert_eq!(
        get(
            &containers,
            USER,
            &format!("/fixtures?id=eq.{fixture}&select=uid"),
        )
        .await,
        serde_json::json!([{ "uid": member }]),
        "the member's fixture did not survive deleting their auth user"
    );
    for (table, column, scope) in [
        ("fixtures", "id", fixture.as_str()),
        ("venue_members", "venue_id", venue.as_str()),
    ] {
        settles(
            &a.sql,
            &count(table, column, scope),
            "1",
            &format!("{table} left the owner's device with the member's auth user"),
        )
        .await;
    }

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_deleted_row_leaves_the_other_device_and_stays_on_the_server_flagged() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let admin = admin(&containers).await;
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0), ("two", 8.0)]).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "2",
        "B did not receive A's clips",
    )
    .await;
    let kept = clip_id(&a.sql, &score, "one").await;
    let deleted = clip_id(&a.sql, &score, "two").await;

    sqlx::query("DELETE FROM clips WHERE id = ?")
        .bind(&deleted)
        .execute(&a.sql)
        .await
        .expect("delete");
    wait_for_upload(&a.sql).await;
    for (name, pool) in [("A", &a.sql), ("B", &b.sql)] {
        settles(
            pool,
            &clip_shape(&score),
            "one=8.0",
            &format!("{name} still holds the deleted clip"),
        )
        .await;
    }

    assert_eq!(
        flag(&admin, "clips", &deleted).await,
        (true, Some(USER.to_owned())),
        "the server keeps the deleted clip, flagged by who deleted it"
    );
    assert_eq!(flag(&admin, "clips", &kept).await, (false, None));

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn deleting_a_score_takes_its_clips_off_both_devices() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let admin = admin(&containers).await;
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0), ("two", 8.0)]).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "2",
        "B did not receive A's clips",
    )
    .await;
    let clips = [
        clip_id(&a.sql, &score, "one").await,
        clip_id(&a.sql, &score, "two").await,
    ];

    sqlx::query("DELETE FROM scores WHERE id = ?")
        .bind(&score)
        .execute(&a.sql)
        .await
        .expect("delete the score");
    wait_for_upload(&a.sql).await;
    for (name, pool) in [("A", &a.sql), ("B", &b.sql)] {
        for (table, column) in [("scores", "id"), ("clips", "score_id")] {
            settles(
                pool,
                &count(table, column, &score),
                "0",
                &format!("{name} kept the deleted score's {table}"),
            )
            .await;
        }
    }

    assert!(
        flag(&admin, "scores", &score).await.0,
        "the score is flagged"
    );
    for clip in &clips {
        assert_eq!(
            flag(&admin, "clips", clip).await,
            (true, Some(USER.to_owned())),
            "the score's clip is flagged with it"
        );
    }
    assert_eq!(flag(&admin, "venues", &venue).await, (false, None));

    a.close().await;
    b.close().await;
}

/// Undo is inserting the row again under its id: the upsert clears the
/// server's flag, and the row comes back on both devices as the row it was.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn reinserting_a_deleted_row_under_its_id_brings_it_back() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let admin = admin(&containers).await;
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "1",
        "B did not receive the clip",
    )
    .await;
    let clip_one = clip_id(&a.sql, &score, "one").await;

    sqlx::query("DELETE FROM clips WHERE id = ?")
        .bind(&clip_one)
        .execute(&a.sql)
        .await
        .expect("delete");
    wait_for_upload(&a.sql).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "0",
        "B kept the deleted clip",
    )
    .await;
    assert!(flag(&admin, "clips", &clip_one).await.0);

    // The same id, and a different length so the row that returns is known
    // to be the one re-inserted.
    clip(&a.sql, USER, &score, &clip_one, "one", 0.0, 4.0).await;
    wait_for_upload(&a.sql).await;
    for (name, pool) in [("A", &a.sql), ("B", &b.sql)] {
        settles(
            pool,
            &format!(
                "SELECT group_concat(id || '=' || CAST(duration AS TEXT), ',')
                 FROM clips WHERE score_id = '{score}'"
            ),
            &format!("{clip_one}=4.0"),
            &format!("{name} did not get the clip back under its id"),
        )
        .await;
    }
    assert_eq!(
        flag(&admin, "clips", &clip_one).await,
        (false, None),
        "the re-insert cleared the flag and who set it"
    );

    a.close().await;
    b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn an_offline_edit_to_a_row_deleted_meanwhile_is_not_saved() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let admin = admin(&containers).await;
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "1",
        "B did not receive the clip",
    )
    .await;
    let clip_one = clip_id(&a.sql, &score, "one").await;

    b.sync.disconnect().await;
    sqlx::query("UPDATE clips SET duration = 32.0 WHERE id = ?")
        .bind(&clip_one)
        .execute(&b.sql)
        .await
        .expect("offline edit");
    sqlx::query("DELETE FROM clips WHERE id = ?")
        .bind(&clip_one)
        .execute(&a.sql)
        .await
        .expect("delete");
    wait_for_upload(&a.sql).await;
    assert!(flag(&admin, "clips", &clip_one).await.0);

    connect(&b, &containers, USER).await;
    drained(&b.sql).await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "0",
        "B kept the clip A deleted",
    )
    .await;
    let refused: Vec<(String, String, String)> =
        sqlx::query_as("SELECT table_name, row_id, op FROM sync_rejections")
            .fetch_all(&b.sql)
            .await
            .expect("refusals");
    assert_eq!(
        refused,
        [("clips".to_owned(), clip_one.clone(), "PATCH".to_owned())],
        "B's edit is one refused write"
    );
    let (flagged, duration): (bool, f64) =
        sqlx::query_as("select deleted_at is not null, duration from public.clips where id = $1")
            .bind(&clip_one)
            .fetch_one(&admin)
            .await
            .expect("the server's clip");
    assert!(flagged, "B's edit brought the clip back");
    assert!(
        (duration - 8.0).abs() < f64::EPSILON,
        "B's edit reached the flagged row: {duration}"
    );

    a.close().await;
    b.close().await;
}

/// A row written offline under a parent another device deleted meanwhile is
/// refused, as the foreign key refused it when a delete removed the parent.
/// Accepted, it would be a live row under a parent no device holds.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn an_offline_child_of_a_parent_deleted_meanwhile_is_not_saved() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let admin = admin(&containers).await;
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[]).await;
    let rig = rig(&a.sql, USER, &venue).await;
    settles(
        &b.sql,
        &count("venue_nodes", "venue_id", &venue),
        "2",
        "B did not receive the stage",
    )
    .await;

    b.sync.disconnect().await;
    let param = id();
    sqlx::query(
        "INSERT INTO venue_node_params (id, uid, venue_id, node_id, key, value)
         VALUES (?, ?, ?, ?, 'width', 2.0)",
    )
    .bind(&param)
    .bind(USER)
    .bind(&venue)
    .bind(&rig.child)
    .execute(&b.sql)
    .await
    .expect("offline parameter");
    sqlx::query("DELETE FROM venue_nodes WHERE id = ?")
        .bind(&rig.child)
        .execute(&a.sql)
        .await
        .expect("delete the node");
    wait_for_upload(&a.sql).await;
    assert!(flag(&admin, "venue_nodes", &rig.child).await.0);

    connect(&b, &containers, USER).await;
    drained(&b.sql).await;
    for (table, rows) in [("venue_nodes", "1"), ("venue_node_params", "0")] {
        settles(
            &b.sql,
            &count(table, "venue_id", &venue),
            rows,
            &format!("{table} on B after A deleted the node"),
        )
        .await;
    }
    let refused: Vec<(String, String, String)> =
        sqlx::query_as("SELECT table_name, row_id, op FROM sync_rejections")
            .fetch_all(&b.sql)
            .await
            .expect("refusals");
    assert_eq!(
        refused,
        [(
            "venue_node_params".to_owned(),
            param.clone(),
            "PUT".to_owned()
        )],
        "B's parameter is one refused write"
    );
    let kept: i64 =
        sqlx::query_scalar("select count(*) from public.venue_node_params where id = $1")
            .bind(&param)
            .fetch_one(&admin)
            .await
            .expect("the server's parameters");
    assert_eq!(kept, 0, "the server took a parameter under a deleted node");

    a.close().await;
    b.close().await;
}

/// A parent and its children leave a device in one checkpoint. Locally a
/// child's foreign key is real, so a parent removed in an earlier checkpoint
/// than its child, or a child that outlives it, is a download the device
/// refuses whole. First a node and a group go with what hangs off them, then
/// the venue with everything in it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_parent_and_its_children_deleted_together_arrive_without_a_refusal() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let admin = admin(&containers).await;
    let directory = tempfile::tempdir().expect("temp dir");
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;

    let venue = unique("venue");
    let score = unique("score");
    seed(&a.sql, USER, &venue, &score, &[("one", 0.0)]).await;
    let rig = rig(&a.sql, USER, &venue).await;
    let holds = |expected: [(&'static str, &'static str); 7], why: &'static str| {
        let venue = venue.clone();
        let pool = b.sql.clone();
        async move {
            for (table, rows) in expected {
                settles(
                    &pool,
                    &count(table, "venue_id", &venue),
                    rows,
                    &format!("{table} on B {why}"),
                )
                .await;
            }
            assert_eq!(refused(&pool).await, DOWNLOAD_APPLIES, "{why}");
        }
    };
    holds(
        [
            ("venue_nodes", "2"),
            ("venue_node_params", "1"),
            ("venue_constraints", "1"),
            ("fixtures", "1"),
            ("fixture_groups", "1"),
            ("fixture_group_members", "1"),
            ("scores", "1"),
        ],
        "before anything is deleted",
    )
    .await;

    for (table, id) in [("venue_nodes", &rig.child), ("fixture_groups", &rig.group)] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE id = ?"
        )))
        .bind(id)
        .execute(&a.sql)
        .await
        .expect("delete a parent");
    }
    wait_for_upload(&a.sql).await;
    holds(
        [
            ("venue_nodes", "1"),
            ("venue_node_params", "0"),
            ("venue_constraints", "0"),
            ("fixtures", "1"),
            ("fixture_groups", "0"),
            ("fixture_group_members", "0"),
            ("scores", "1"),
        ],
        "after a node and a group were deleted",
    )
    .await;
    assert!(flag(&admin, "venue_nodes", &rig.child).await.0);

    sqlx::query("DELETE FROM venues WHERE id = ?")
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("delete the venue");
    wait_for_upload(&a.sql).await;
    holds(
        [
            ("venue_nodes", "0"),
            ("venue_node_params", "0"),
            ("venue_constraints", "0"),
            ("fixtures", "0"),
            ("fixture_groups", "0"),
            ("fixture_group_members", "0"),
            ("scores", "0"),
        ],
        "after the venue was deleted",
    )
    .await;
    settles(
        &b.sql,
        &count("venues", "id", &venue),
        "0",
        "B kept the deleted venue",
    )
    .await;
    settles(
        &b.sql,
        &count("clips", "score_id", &score),
        "0",
        "B kept the deleted venue's clips",
    )
    .await;
    for (table, id) in [
        ("venues", &venue),
        ("fixtures", &rig.fixture),
        ("scores", &score),
    ] {
        assert!(
            flag(&admin, table, id).await.0,
            "the server did not flag the venue's {table}"
        );
    }

    a.close().await;
    b.close().await;
}

/// A device's venue files, transferring through `storage` as its account.
async fn venue_files(
    database: &Database,
    directory: &Path,
    user: &str,
    storage: &FakeStorage,
) -> VenueFiles {
    let state = crate::database::local::state::init_state_db_at(directory)
        .await
        .expect("state database")
        .0;
    crate::database::local::auth::install_test_session(&state, user).await;
    let root = crate::storage::StorageRoot::from_path(directory.to_owned());
    VenueFiles::new(database.sql.clone(), state, &root).with_remote(storage.url.clone())
}

async fn upload_files(files: &VenueFiles, containers: &Containers, user: &str) -> usize {
    let mut stats = super::files::FileSyncStats::default();
    files
        .upload_pending(
            user,
            &mint_jwt(&containers.secret, user),
            &mut stats,
            &super::progress::Progress::default(),
        )
        .await
        .expect("upload pass");
    assert_eq!(stats.errors, Vec::<String>::new());
    stats.venue_files_uploaded
}

/// A venue's file goes from the owner's disk to a member's through the
/// shipped policies: the fake Storage asks them of every object, as the
/// account that sent the request.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_venues_file_reaches_its_members_and_nobody_else() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let (at_a, at_b) = (directory.path().join("a"), directory.path().join("b"));
    let a = device(&at_a, &containers, USER).await;
    let b = device(&at_b, &containers, OTHER).await;
    let admin = admin(&containers).await;
    let storage = FakeStorage::start(Some(admin.clone())).await;
    let owner = venue_files(&a, &at_a, USER, &storage).await;
    let member = venue_files(&b, &at_b, OTHER, &storage).await;

    let (venue, score, code) = (unique("venue"), unique("score"), unique("code"));
    seed(&a.sql, USER, &venue, &score, &[]).await;
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .expect("share code");
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);
    let mesh = vec![7u8; 3 * 1024 * 1024];
    let stage = |bytes: &[u8]| std::io::Cursor::new(bytes.to_vec());
    const GLB: &str = "model/gltf-binary";

    // The record first, then the bytes, then where they are.
    let file = owner
        .import(
            &venue,
            "stage.glb",
            GLB,
            stage(&mesh),
            crate::sync::triggers::Attribution::PERSON,
        )
        .await
        .expect("import");
    let rows = count("venue_files", "venue_id", &venue);
    settles(&b.sql, &rows, "1", "the file's record").await;
    assert_eq!(
        member
            .resolve(&venue, &file.hash)
            .await
            .expect("record")
            .availability,
        Availability::Pending
    );
    wait_for_upload(&a.sql).await;
    assert_eq!(upload_files(&owner, &containers, USER).await, 1);
    let object = format!("{venue}/{}", file.hash);
    let place = format!(
        "SELECT storage_path FROM venue_files WHERE id = '{venue}:{}'",
        file.hash
    );
    settles(
        &b.sql,
        &place,
        &format!("venue-files/{object}"),
        "where the bytes are",
    )
    .await;
    let fetched = member
        .fetch(&venue, &file.hash)
        .await
        .expect("a member's fetch");
    assert_eq!(std::fs::read(fetched).expect("fetched"), mesh);

    // A member importing it again has the owner's file, not a second one, and
    // the row still says where its bytes are.
    let again = member
        .import(
            &venue,
            "copy.glb",
            GLB,
            stage(&mesh),
            crate::sync::triggers::Attribution::PERSON,
        )
        .await
        .expect("import again");
    assert_eq!(
        (again.name.as_str(), &again.hash),
        ("stage.glb", &file.hash)
    );

    // Both bring the same new file to the venue before either hears of it.
    a.sync.disconnect().await;
    b.sync.disconnect().await;
    let both = owner
        .import(
            &venue,
            "truss.glb",
            GLB,
            stage(b"truss"),
            crate::sync::triggers::Attribution::PERSON,
        )
        .await
        .expect("the owner's")
        .hash;
    member
        .import(
            &venue,
            "truss (1).glb",
            GLB,
            stage(b"truss"),
            crate::sync::triggers::Attribution::PERSON,
        )
        .await
        .expect("the member's");
    connect(&a, &containers, USER).await;
    wait_for_upload(&a.sql).await;
    assert_eq!(upload_files(&owner, &containers, USER).await, 1);
    wait_for_upload(&a.sql).await;
    connect(&b, &containers, OTHER).await;
    wait_for_upload(&b.sql).await;
    let held = format!(
        "SELECT name || ' ' || uid || ' ' || storage_path FROM venue_files WHERE id = '{venue}:{both}'"
    );
    let expected = format!("truss.glb {USER} venue-files/{venue}/{both}");
    settles(&a.sql, &held, &expected, "the owner's import stands").await;
    settles(&b.sql, &held, &expected, "the member's import joined it").await;
    settles(&b.sql, &rows, "2", "one row a file").await;

    // Storage's own answers. An object is neither replaced nor put where no
    // row names it, and a stranger sees nothing.
    let client = super::supabase::Storage::new(storage.url.clone(), "test-key".into());
    let put = async |object: &str, user: &str| {
        let path = directory.path().join("other");
        std::fs::write(&path, b"other").expect("other bytes");
        let bytes = tokio::fs::File::open(path).await.expect("other bytes");
        let token = mint_jwt(&containers.secret, user);
        client
            .create_object("venue-files", object, bytes, 5, GLB, &token)
            .await
    };
    let reads = async |user: &str| {
        let token = mint_jwt(&containers.secret, user);
        client
            .object_exists("venue-files", &object, &token)
            .await
            .expect("an answer")
    };
    assert!(put(&object, OTHER).await.unwrap_err().is_existing_object());
    let unnamed = format!("{venue}/{}", "0".repeat(64));
    assert!(put(&unnamed, USER).await.is_err(), "an object no row names");
    assert!(put(&object, STRANGER).await.is_err());
    assert!(reads(USER).await && reads(OTHER).await && !reads(STRANGER).await);
    let theirs = format!("/venue_files?venue_id=eq.{venue}&select=id");
    assert_eq!(
        get(&containers, STRANGER, &theirs).await,
        serde_json::json!([])
    );
    let claimed = "1".repeat(64);
    let status = upload(
        &containers,
        STRANGER,
        serde_json::json!({
            "table": "venue_files", "id": format!("{venue}:{claimed}"), "op": "PUT",
            "data": { "uid": STRANGER, "venue_id": venue, "sha256": claimed, "byte_size": 5,
                      "name": "x", "media_type": GLB },
        }),
    )
    .await;
    assert_eq!(status, 403, "a stranger put a file in the venue");

    // Deleting takes it off both devices and out of reach. Importing it again
    // brings it back with nothing to send.
    member.remove(&venue, &file.hash).await.expect("remove");
    wait_for_upload(&b.sql).await;
    settles(&a.sql, &rows, "1", "the deleted file").await;
    assert!(!reads(USER).await, "a deleted file is still served");
    let uploads = storage.count("POST");
    owner
        .import(
            &venue,
            "stage.glb",
            GLB,
            stage(&mesh),
            crate::sync::triggers::Attribution::PERSON,
        )
        .await
        .expect("import it back");
    wait_for_upload(&a.sql).await;
    settles(
        &b.sql,
        &place,
        &format!("venue-files/{object}"),
        "the file brought back",
    )
    .await;
    assert_eq!(storage.count("POST"), uploads);

    crate::services::venue_sharing::remove_member(&a.sql, &venue, OTHER)
        .await
        .expect("remove the member");
    settles(&b.sql, &rows, "0", "a removed member's records").await;
    assert!(!reads(OTHER).await, "a removed member still reads the file");
    assert!(member.fetch(&venue, &file.hash).await.is_err());

    a.close().await;
    b.close().await;
}

/// Standalone GLBs must sync even with the server minimum at 7, where a
/// free transform would cause the whole placement to be refused.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_glb_stands_on_another_members_floor() {
    use crate::services::stage_ops::Stage;
    use crate::stage_render::VenueGeometry;
    use luma_scene::mesh::{box_mesh, export::glb, Material};
    use luma_scene::venue::SurfacePlacement;

    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().unwrap();
    let (at_a, at_b) = (directory.path().join("a"), directory.path().join("b"));
    let a = device(&at_a, &containers, USER).await;
    let b = device(&at_b, &containers, OTHER).await;
    let storage = FakeStorage::start(Some(admin(&containers).await)).await;
    let owner = venue_files(&a, &at_a, USER, &storage).await;
    let member = venue_files(&b, &at_b, OTHER, &storage).await;
    let (venue, code) = (unique("venue"), unique("code"));
    seed(&a.sql, USER, &venue, &unique("score"), &[]).await;
    sqlx::query("INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES (?, ?, ?, 'venue')")
        .bind(unique("root"))
        .bind(USER)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .unwrap();
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .unwrap();
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);

    let resources = crate::resources::source_resources_root().unwrap();
    let path = directory.path().join("booth.glb");
    let bytes = glb(&box_mesh(glam::Vec3::ONE), &Material::default());
    std::fs::write(&path, &bytes).unwrap();
    let hash = luma_scene::asset::FileHash::of(&bytes);
    let at = SurfacePlacement {
        u: 2.0,
        v: -3.0,
        trim: 1.5,
        yaw: 0.4,
    };
    let placed = Stage::new(&a.sql, &resources, &venue)
        .place_model(&owner, &path, None, at)
        .await
        .unwrap();
    wait_for_upload(&a.sql).await;
    assert_eq!(upload_files(&owner, &containers, USER).await, 1);
    settles(
        &b.sql,
        &format!("SELECT storage_path FROM venue_files WHERE id = '{venue}:{hash}'"),
        &format!("venue-files/{venue}/{hash}"),
        "shared GLB",
    )
    .await;
    let fetched = member.fetch(&venue, &hash).await.unwrap();
    assert_eq!(std::fs::read(fetched).unwrap(), bytes);
    let scene = VenueGeometry::load(&b.sql, &member, &resources, &venue)
        .await
        .unwrap();
    let pose = scene.venue.pose(&placed.node_id).unwrap();
    assert_eq!(
        pose.catalog_ref.as_deref(),
        Some(format!("glb:{hash}").as_str())
    );
    let expected = glam::DMat4::from_rotation_translation(
        glam::DQuat::from_rotation_y(0.4),
        glam::DVec3::new(2.0, 1.5, 3.0),
    );
    assert!(pose.world.abs_diff_eq(expected, 1e-9), "{:?}", pose.world);
    a.close().await;
    b.close().await;
}

/// The other account has never seen the original file, and no device keeps it.
/// After downloading what the venue holds, even an offline edit must export
/// there and reach the owner on reconnect.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn an_mvr_round_trips_through_another_members_device() {
    use crate::services::{mvr_export, mvr_venue, stage_ops::Stage};
    use luma_scene::venue::LocalTransform;

    let containers = Containers::from_env().expect("test stack environment");
    let directory = tempfile::tempdir().unwrap();
    let (at_a, at_b) = (directory.path().join("a"), directory.path().join("b"));
    let a = device(&at_a, &containers, USER).await;
    let server = admin(&containers).await;
    let storage = FakeStorage::start(Some(server.clone())).await;
    let owner = venue_files(&a, &at_a, USER, &storage).await;
    let source = mvr_venue::tests::rig();
    let made = mvr_venue::import(&a.sql, &owner, USER, "Rig", source.clone())
        .await
        .unwrap();
    let venue = made.venue.id;
    let resources = crate::resources::source_resources_root().unwrap();
    let export = async |pool: &SqlitePool, files: &VenueFiles| {
        mvr_export::export(pool, files, &resources, &venue, false)
            .await
            .unwrap()
            .mvr
            .bytes()
            .to_vec()
    };
    let format: i32 = sqlx::query_scalar("select public.data_format()")
        .fetch_one(&server)
        .await
        .unwrap();
    if format < 10 {
        // The venue uses transforms, unpatched lights and a stretched model.
        // Even an older server must refuse the import as a whole.
        drained(&a.sql).await;
        let refusals = not_saved(&a.sql).await;
        assert!(
            refusals.iter().any(|r| r.contains("requires sync format")),
            "{refusals:?}"
        );
        if format == 8 {
            assert!(
                refusals
                    .iter()
                    .any(|r| r.contains("requires sync format 9")),
                "{refusals:?}"
            );
        }
        if format == 9 {
            assert!(
                refusals
                    .iter()
                    .any(|r| r.contains("requires sync format 10")),
                "{refusals:?}"
            );
        }
        eprintln!("Skipping the offline round trip until server format 10");
        let saved: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.venues WHERE id = $1)")
                .bind(&venue)
                .fetch_one(&server)
                .await
                .unwrap();
        assert!(!saved);
        a.close().await;
        return;
    }

    let code = unique("code");
    sqlx::query("UPDATE venues SET share_code = ? WHERE id = ?")
        .bind(&code)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .unwrap();
    wait_for_upload(&a.sql).await;
    assert_eq!(upload_files(&owner, &containers, USER).await, 3);
    wait_for_upload(&a.sql).await;
    assert_eq!(rpc_join(&containers, OTHER, &code).await, venue);
    let b = device(&at_b, &containers, OTHER).await;
    let member = venue_files(&b, &at_b, OTHER, &storage).await;
    settles(
        &b.sql,
        &count("venue_files", "venue_id", &venue),
        "3",
        "both GDTFs and the one shared model",
    )
    .await;
    let before = export(&b.sql, &member).await;
    let tree = mvr_venue::tests::hierarchy(&source);
    // The two copies use the same bytes but sit and stretch differently.
    let original = mvr_venue::tests::said(&source);
    let received = mvr_venue::tests::said(&before);
    for name in ["riser", "twin"] {
        original[name].draws(&received[name]);
    }
    assert_eq!(tree, mvr_venue::tests::hierarchy(&before));
    // The truss on a part of a light is on it, and where it was, at each end.
    let hood = |mvr: &[u8]| mvr_venue::tests::mounting(mvr).remove("hood").unwrap();
    assert!(hood(&source).0.is_some());
    assert_eq!(hood(&source), hood(&before));
    assert!(before == export(&a.sql, &owner).await);

    b.sync.disconnect().await;
    drop(storage);
    let (id, pose): (String, String) = sqlx::query_as(
        "SELECT id, transform FROM venue_nodes WHERE venue_id = ? AND label = 'right'",
    )
    .bind(&venue)
    .fetch_one(&b.sql)
    .await
    .unwrap();
    let from: LocalTransform = serde_json::from_str(&pose).unwrap();
    let to = glam::DMat4::from_translation(glam::DVec3::Y) * from.matrix();
    Stage::new(&b.sql, &resources, &venue)
        .move_free(&[(id.clone(), LocalTransform::from_matrix(to).unwrap())])
        .await
        .unwrap();
    let moved = export(&b.sql, &member).await;
    assert_eq!(tree, mvr_venue::tests::hierarchy(&moved));
    assert_eq!(hood(&source), hood(&moved));
    let right = |mvr: &[u8]| mvr_venue::tests::said(mvr)["right"].at.translation;
    let delta = right(&moved) - right(&source);
    assert!(delta.abs_diff_eq(glam::DVec3::Z, 1e-9));

    connect(&b, &containers, OTHER).await;
    wait_for_upload(&b.sql).await;
    let position = format!("SELECT transform FROM venue_nodes WHERE id = '{id}'");
    until(
        &a.sql,
        &position,
        "the owner's fixture never moved",
        |value| value != pose,
    )
    .await;
    assert!(export(&a.sql, &owner).await == moved);

    // A member deletes a carrier, including a second patched light below it,
    // then undoes the edit. Both transactions must also work on the server.
    use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
    let stage = Stage::new(&b.sql, &resources, &venue);
    let rows = stage.rows().await.unwrap();
    let light = rows.nodes.iter().find(|node| node.id == id).unwrap();
    let target = rows
        .nodes
        .iter()
        .find(|node| node.label.as_deref() == Some("target"))
        .unwrap();
    assert_eq!(
        target.role,
        Some(crate::models::venue_graph::NodeRole::FocusPoint)
    );
    assert_eq!(light.focus.as_ref(), Some(&target.id));
    let patch = {
        let mut access = VenueAccess::<Read>::read(&b.sql, VenueResource::Venue(&venue))
            .await
            .unwrap();
        crate::database::local::fixtures::get_patched_fixtures(&mut access)
            .await
            .unwrap()
    };
    let unpatched = patch
        .iter()
        .filter(|row| row.patch == crate::models::fixtures::Patch::Unpatched);
    assert_eq!(unpatched.count(), 4);
    assert!(patch.iter().any(|row| row.label.as_deref() == Some("right")
        && row.fixture_number.as_deref() == Some("A001")));
    let lost = patch
        .iter()
        .find(|row| row.label.as_deref() == Some("undriven"))
        .unwrap();
    assert!(crate::fixtures::imported::parse(&lost.fixture_path).is_some());
    assert_eq!(lost.num_channels, 0);
    let rider = patch
        .iter()
        .find(|f| f.label.as_deref() == Some("rider"))
        .unwrap();
    let light = count("fixtures", "id", &rider.id);
    let place = count("venue_nodes", "id", &rider.id);
    stage.delete_subtrees(&[id]).await.unwrap();
    wait_for_upload(&b.sql).await;
    settles(&a.sql, &light, "0", "the carried light's patch removal").await;
    settles(&a.sql, &place, "0", "the carried light's removal").await;
    stage.restore(&rows, &patch).await.unwrap();
    wait_for_upload(&b.sql).await;
    settles(&a.sql, &light, "1", "the carried light's patch restored").await;
    settles(&a.sql, &place, "1", "the carried light restored").await;
    assert!(export(&a.sql, &owner).await == moved);
    a.close().await;
    b.close().await;
}

/// Insert nodes in one write, each its id, parent, kind, role and focus.
async fn nodes(
    pool: &SqlitePool,
    venue: &str,
    rows: &[(&str, &str, &str, Option<&str>, Option<&str>)],
) {
    let mut transaction = pool.begin().await.unwrap();
    for (id, parent, kind, role, focus) in rows {
        sqlx::query(
            "INSERT INTO venue_nodes
                 (id, uid, venue_id, kind, parent_id, transform, role, focus_id)
             VALUES (?, ?, ?, ?, ?, '[0,0,0,0,0,0,1]', ?, ?)",
        )
        .bind(id)
        .bind(USER)
        .bind(venue)
        .bind(kind)
        .bind(parent)
        .bind(role)
        .bind(focus)
        .execute(&mut *transaction)
        .await
        .unwrap();
    }
    transaction.commit().await.unwrap();
}

/// A device that was away deletes a focus point. Of the lights it knew to be
/// aimed at it, one is deleted by now and one is aimed elsewhere, and neither
/// is its to write. Then it takes down a truss on which somebody has hung a
/// point and the light aimed at it. Last, a delete that is refused gives the
/// light its point back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn a_focus_point_deleted_offline_takes_nothing_from_the_other_device() {
    use crate::database::local::venue_access::{VenueAccess, VenueResource, Write};
    use crate::database::local::venue_graph::{delete_nodes, set_focus, set_label};

    async fn writing<'a>(pool: &'a SqlitePool, venue: &'a str) -> VenueAccess<'a, Write> {
        VenueAccess::<Write>::write(pool, VenueResource::Venue(venue))
            .await
            .unwrap()
    }

    let containers = Containers::from_env().expect("test stack environment");
    let admin = admin(&containers).await;
    let format: i32 = sqlx::query_scalar("select public.data_format()")
        .fetch_one(&admin)
        .await
        .unwrap();
    if format < 10 {
        eprintln!("skipping: focus points wait for server format 10");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let a = device(&directory.path().join("a"), &containers, USER).await;
    let b = device(&directory.path().join("b"), &containers, USER).await;
    let venue = unique("venue");
    seed(&a.sql, USER, &venue, &unique("score"), &[]).await;
    let [root, point, other, gone, moved, kept] = std::array::from_fn(|_| id());
    let [truss, wing, hung, bar, light] = std::array::from_fn(|_| id());
    sqlx::query("INSERT INTO venue_nodes (id, uid, venue_id, kind) VALUES (?, ?, ?, 'venue')")
        .bind(&root)
        .bind(USER)
        .bind(&venue)
        .execute(&a.sql)
        .await
        .unwrap();
    let aimed = Some("focus_point");
    let rows = [
        (point.as_str(), root.as_str(), "piece", aimed, None),
        (&other, &root, "piece", aimed, None),
        (&truss, &root, "piece", None, None),
        (&gone, &root, "fixture", None, Some(point.as_str())),
        (&moved, &root, "fixture", None, Some(&point)),
        (&kept, &root, "fixture", None, Some(&point)),
    ];
    nodes(&a.sql, &venue, &rows).await;
    wait_for_upload(&a.sql).await;
    let in_venue = count("venue_nodes", "venue_id", &venue);
    settles(&b.sql, &in_venue, "7", "the rig on the other device").await;
    let focus =
        |id: &str| format!("SELECT coalesce(focus_id, '-') FROM venue_nodes WHERE id = '{id}'");

    a.sync.disconnect().await;
    let mut access = writing(&b.sql, &venue).await;
    delete_nodes(&mut access, std::slice::from_ref(&gone))
        .await
        .unwrap();
    set_focus(&mut access, &moved, Some(&other)).await.unwrap();
    access.commit().await.unwrap();
    let rows = [
        (wing.as_str(), truss.as_str(), "piece", None, None),
        (&hung, &wing, "piece", aimed, None),
        (&bar, &wing, "piece", None, None),
        (&light, &bar, "fixture", None, Some(hung.as_str())),
    ];
    nodes(&b.sql, &venue, &rows).await;
    wait_for_upload(&b.sql).await;
    for id in [&point, &truss] {
        let mut access = writing(&a.sql, &venue).await;
        delete_nodes(&mut access, std::slice::from_ref(id))
            .await
            .unwrap();
        access.commit().await.unwrap();
    }
    connect(&a, &containers, USER).await;
    drained(&a.sql).await;
    assert_eq!(not_saved(&a.sql).await, Vec::<String>::new());
    for id in [&point, &gone, &truss, &wing, &hung, &bar, &light] {
        assert!(flag(&admin, "venue_nodes", id).await.0, "{id} stands");
    }
    for pool in [&a.sql, &b.sql] {
        settles(pool, &in_venue, "4", "what is left").await;
        settles(pool, &focus(&moved), &other, "the light aimed elsewhere").await;
        settles(pool, &focus(&kept), "-", "the light left as it was").await;
    }

    // The label is an edit of a light the other device has deleted.
    let mut access = writing(&b.sql, &venue).await;
    set_focus(&mut access, &kept, Some(&other)).await.unwrap();
    access.commit().await.unwrap();
    settles(&a.sql, &focus(&kept), &other, "the light aimed again").await;
    a.sync.disconnect().await;
    let mut access = writing(&b.sql, &venue).await;
    delete_nodes(&mut access, std::slice::from_ref(&moved))
        .await
        .unwrap();
    access.commit().await.unwrap();
    wait_for_upload(&b.sql).await;
    let mut access = writing(&a.sql, &venue).await;
    set_label(&mut access, &moved, Some("late")).await.unwrap();
    delete_nodes(&mut access, std::slice::from_ref(&other))
        .await
        .unwrap();
    access.commit().await.unwrap();
    settles(&a.sql, &focus(&kept), "-", "the light released here").await;
    connect(&a, &containers, USER).await;
    drained(&a.sql).await;
    assert_eq!(not_saved(&a.sql).await.len(), 2);
    settles(
        &a.sql,
        &focus(&kept),
        &other,
        "the light and its point again",
    )
    .await;
    a.close().await;
    b.close().await;
}

/// The sync rules ship before the client that has the table, so a device on
/// the older build is sent its rows first and updates later.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the PowerSync test containers; see deploy/test-stack/run.py"]
async fn rows_sent_to_a_build_without_their_table_are_there_after_it_updates() {
    let Some(containers) = Containers::from_env() else {
        eprintln!("skipping: LUMA_TEST_POWERSYNC_URL / _POSTGREST_URL / _JWT_SECRET unset");
        return;
    };
    let directory = tempfile::tempdir().expect("temp dir");
    let (at_a, at_b) = (directory.path().join("a"), directory.path().join("b"));
    let a = device(&at_a, &containers, USER).await;
    let storage = FakeStorage::start(None).await;
    let files = venue_files(&a, &at_a, USER, &storage).await;
    let (venue, score) = (unique("venue"), unique("score"));
    seed(&a.sql, USER, &venue, &score, &[]).await;

    let (_db, connections) = crate::database::local::database::open_app_db_at(&at_b)
        .await
        .expect("app database");
    crate::database::local::auth::arm_write_admission(connections.sql(), Some(USER))
        .await
        .expect("write admission");
    let mut older = schema();
    older.raw_tables.retain(|table| table.name != "venue_files");
    let b = connections
        .start(older, HttpClient::new())
        .await
        .expect("powersync");
    connect(&b, &containers, USER).await;
    files
        .import(
            &venue,
            "stage.glb",
            "model/gltf-binary",
            &b"mesh"[..],
            crate::sync::triggers::Attribution::PERSON,
        )
        .await
        .expect("import");
    // This venue's: the account holds other tests' files too.
    let parked = &format!(
        "SELECT COUNT(*) || '' FROM ps_untyped WHERE type = 'venue_files' AND id LIKE '{venue}:%'"
    );
    settles(&b.sql, parked, "1", "the row the older build cannot place").await;
    b.close().await;

    // Nothing changes on the server from here on.
    let b = device(&at_b, &containers, USER).await;
    let rows = count("venue_files", "venue_id", &venue);
    settles(&b.sql, &rows, "1", "the row, after the update").await;
    settles(&b.sql, parked, "0", "its parked copy").await;

    a.close().await;
    b.close().await;
}

async fn get(containers: &Containers, user: &str, path: &str) -> serde_json::Value {
    rest(containers, user, reqwest::Method::GET, path, None).await
}

async fn rest(
    containers: &Containers,
    user: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<&serde_json::Value>,
) -> serde_json::Value {
    let (status, text) = try_rest(containers, user, method, path, body).await;
    assert!(status.is_success(), "{path} {status}: {text}");
    serde_json::from_str(text.trim()).unwrap_or(serde_json::Value::Null)
}

/// The data format this build reads, which every request of its says: the
/// server turns away a write that does not.
const FORMAT: i64 = crate::database::local::database::SYNC_FORMAT;

async fn try_rest(
    containers: &Containers,
    user: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<&serde_json::Value>,
) -> (reqwest::StatusCode, String) {
    let token = mint_jwt(&containers.secret, user);
    let url = format!("{}{path}", containers.postgrest.trim_end_matches('/'));
    let mut request = reqwest::Client::new()
        .request(method, &url)
        .header("apikey", &token)
        .header("Authorization", format!("Bearer {token}"))
        .header(super::supabase::FORMAT_HEADER, FORMAT);
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.expect("postgrest");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// A row id as the app writes one: random, and saying nothing about the row.
fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A fresh name that says what it is for, so two runs against a kept stack
/// do not collide and a failure is readable.
fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    )
}

async fn wait_for_upload(pool: &SqlitePool) {
    drained(pool).await;
    let refused = not_saved(pool).await;
    assert!(refused.is_empty(), "the server refused {refused:?}");
}

async fn drained(pool: &SqlitePool) {
    until(
        pool,
        "SELECT CAST(COUNT(*) AS TEXT) FROM ps_crud",
        "the upload queue never drained",
        |count| count == "0",
    )
    .await;
}

async fn rpc_join(containers: &Containers, user: &str, code: &str) -> String {
    let token = mint_jwt(&containers.secret, user);
    let response = reqwest::Client::new()
        .post(format!(
            "{}/rpc/join_venue",
            containers.postgrest.trim_end_matches('/')
        ))
        .header("apikey", &token)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .header(super::supabase::FORMAT_HEADER, FORMAT)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .expect("join_venue");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert!(status.is_success(), "join_venue {status}: {body}");
    serde_json::from_str::<String>(body.trim()).expect("join_venue returns the venue id")
}
