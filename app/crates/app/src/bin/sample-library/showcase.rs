//! What the sample library holds. The fixture definitions, the art and the
//! audio are in `harness/showcase/`, made by `scripts/screenshots/make_assets.py`.

use std::path::Path;

use luma_lib::dispatch::AppServices;
use luma_patterns::Selection;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::fail;
use crate::session::PRINCIPAL;

const ASSETS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../harness/showcase");

const VENUE: &str = "venue-main";
const TRACK: &str = "track-night-bloom";
/// Night Bloom's beat grid: 120 bpm, so a bar of four is two seconds.
const BEATS_PER_SECOND: f64 = 2.0;
const TRACK_SECONDS: f64 = 96.0;

const BEAM: &str = "lib:northlight/arc-beam";
/// The made-up fixture library the sample is patched from, under the
/// library folder: its index and its one fixture.
pub const FIXTURE_LIBRARY: &str = "fixture-library/2026.01.01";
const LASER: &str = "builtin:laser-projector";
const DECK: &str = "stage_lab/stage_praticavel_2x1x1.glb";

/// id, title, artist, art, bpm, seconds. Only Night Bloom has audio.
const TRACKS: [(&str, &str, &str, &str, f64, f64); 7] = [
    (
        "t-glass",
        "Glass Harbour",
        "Mira Vance",
        "glass-harbour",
        122.,
        236.,
    ),
    (
        "t-undertow",
        "Undertow",
        "Kesh & Lorne",
        "undertow",
        174.,
        268.,
    ),
    (
        "t-orbit",
        "Low Orbit",
        "Tamsin Okoye",
        "low-orbit",
        128.,
        301.,
    ),
    (
        "t-paper",
        "Paper Satellites",
        "Odessa Rain",
        "paper-satellites",
        118.,
        214.,
    ),
    (
        "t-static",
        "Saltwater Static",
        "Halden",
        "saltwater-static",
        126.,
        342.,
    ),
    (
        "t-afterglow",
        "Afterglow Theory",
        "Mira Vance",
        "afterglow-theory",
        124.,
        257.,
    ),
    (
        "t-pilgrim",
        "Neon Pilgrim",
        "The Vantage Hours",
        "neon-pilgrim",
        132.,
        229.,
    ),
];

pub fn copy_assets(dir: &Path) {
    let art = TRACKS.iter().map(|track| track.3).chain(["night-bloom"]);
    let files = art.map(|art| format!("art/{art}.jpg")).chain([
        "night-bloom.mp3".into(),
        format!("{FIXTURE_LIBRARY}/index.json"),
        format!("{FIXTURE_LIBRARY}/fixtures/northlight/arc-beam.json"),
    ]);
    for file in files {
        let to = dir.join(&file);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|error| fail("create a folder", error));
        }
        std::fs::copy(Path::new(ASSETS).join(&file), &to)
            .unwrap_or_else(|error| fail(&format!("copy {file}"), error));
    }
}

/// Everything but the scores, which go through the seam the editor writes by.
pub async fn rows(pool: &SqlitePool, dir: &Path) {
    let db = Db(pool);
    for (key, value) in [
        ("audio_output_enabled", "false"),
        ("dmx_output_enabled", "false"),
        ("stage_frame_rate", "false"),
        // The agent is picked, so nothing asks which one to use.
        ("agent_engine", "api"),
    ] {
        db.run(
            sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
                .bind(key)
                .bind(value),
        )
        .await;
    }

    let haze = json!({
        "enabled": true,
        "density": 0.38,
        "appearance": {
            "cloudiness": 0.55, "cloudSize": 5, "turbulence": 0.25,
            "windSpeed": 0.2, "windDirection": 30,
        },
    });
    for (id, name) in [
        (VENUE, "Halcyon Hall"),
        ("venue-roof", "Roof Garden"),
        ("venue-studio", "Studio B"),
    ] {
        db.run(
            sqlx::query("INSERT INTO venues (id, uid, name) VALUES (?, ?, ?)")
                .bind(id)
                .bind(PRINCIPAL)
                .bind(name),
        )
        .await;
        // Every venue has its root from the moment it exists.
        db.run(
            sqlx::query(
                "INSERT INTO venue_nodes (id, uid, venue_id, kind)
                 VALUES (lower(hex(randomblob(16))), ?, ?, 'venue')",
            )
            .bind(PRINCIPAL)
            .bind(id),
        )
        .await;
    }
    db.run(
        sqlx::query("UPDATE venues SET haze = ? WHERE id = ?")
            .bind(haze.to_string())
            .bind(VENUE),
    )
    .await;

    rig(&db).await;

    let art = |name: &str| dir.join(format!("art/{name}.jpg")).display().to_string();
    db.track(
        TRACK,
        ("Night Bloom", "Halden", "Night Bloom"),
        TRACK_SECONDS,
        &dir.join("night-bloom.mp3").display().to_string(),
        &art("night-bloom"),
    )
    .await;
    db.beats(TRACK, 60. * BEATS_PER_SECOND, TRACK_SECONDS).await;
    for (id, title, artist, cover, bpm, seconds) in TRACKS {
        let file = format!("/sample-library/{id}.mp3");
        db.track(id, (title, artist, title), seconds, &file, &art(cover))
            .await;
        db.beats(id, bpm, seconds).await;
    }

    for (id, name, tracks) in [
        (
            "f-warmup",
            "Warm-up",
            &["t-glass", "t-paper", "t-afterglow"][..],
        ),
        (
            "f-peak",
            "Peak time",
            &[TRACK, "t-orbit", "t-undertow", "t-static", "t-pilgrim"],
        ),
        ("f-closing", "Closing", &["t-afterglow", "t-glass"]),
    ] {
        db.run(
            sqlx::query("INSERT INTO folders (id, uid, venue_id, name) VALUES (?, ?, ?, ?)")
                .bind(id)
                .bind(PRINCIPAL)
                .bind(VENUE)
                .bind(name),
        )
        .await;
        for track in tracks {
            db.run(
                sqlx::query(
                    "INSERT INTO folder_tracks (id, folder_id, track_id, uid, venue_id)
                     VALUES (lower(hex(randomblob(16))), ?, ?, ?, ?)",
                )
                .bind(id)
                .bind(*track)
                .bind(PRINCIPAL)
                .bind(VENUE),
            )
            .await;
        }
    }
}

/// Ten beams at the back, six at the front, four lasers on the floor and a
/// stage of decks, three wide and two deep.
async fn rig(db: &Db<'_>) {
    let mut groups: Vec<(&str, Vec<String>)> = ["back_beams", "front_beams", "lasers"]
        .into_iter()
        .chain(["left_side", "right_side"])
        .map(|name| (name, Vec::new()))
        .collect();
    let mut member = |group: &str, id: &str| {
        if let Some((_, members)) = groups.iter_mut().find(|(name, _)| *name == group) {
            members.push(id.to_owned());
        }
    };
    let mut address = 1;
    for (row, count, width, at) in [("back", 10, 9., [3.4, 0.]), ("front", 6, 7., [-0.5, 4.6])] {
        for i in 0..count {
            let id = format!("beam-{row}-{i}");
            let u = (f64::from(i) / f64::from(count - 1) - 0.5) * width;
            let (surface, label) = match row {
                "back" => ("floor", format!("Back beam {}", i + 1)),
                _ => ("rig", format!("Front beam {}", i + 1)),
            };
            db.patch(&id, BEAM, ("Arc Beam", "8ch", 8), address, &label)
                .await;
            address += 8;
            db.node(
                &id,
                "fixture",
                BEAM,
                &label,
                ("clamp", surface),
                [u, at[0], at[1]],
            )
            .await;
            member(&format!("{row}_beams"), &id);
            member(if u < 0. { "left_side" } else { "right_side" }, &id);
        }
    }
    for i in 0..4 {
        let id = format!("laser-{i}");
        let label = format!("Laser {}", i + 1);
        let u = (f64::from(i) / 3. - 0.5) * 7.5;
        db.patch(&id, LASER, ("Laser Projector", "ILDA", 0), address, &label)
            .await;
        db.node(
            &id,
            "fixture",
            LASER,
            &label,
            ("clamp", "floor"),
            [u, 0.9, 0.],
        )
        .await;
        db.param(&id, "tilt", 0.95).await;
        member("lasers", &id);
    }
    for row in 0..2 {
        for col in 0..3 {
            let at = [f64::from(col - 1) * 2., 1.6 + f64::from(row), 0.];
            db.node(
                &format!("deck-{row}-{col}"),
                "stage",
                DECK,
                "Deck",
                ("bottom", "floor"),
                at,
            )
            .await;
        }
    }
    for (order, (name, members)) in groups.iter().enumerate() {
        let group = format!("group-{name}");
        db.run(
            sqlx::query(
                "INSERT INTO fixture_groups (id, uid, venue_id, name, display_order)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&group)
            .bind(PRINCIPAL)
            .bind(VENUE)
            .bind(*name)
            .bind(order as i64),
        )
        .await;
        for (index, fixture) in members.iter().enumerate() {
            db.run(
                sqlx::query(
                    "INSERT INTO fixture_group_members
                         (id, fixture_id, group_id, head_index, display_order)
                     VALUES (?, ?, ?, -1, ?)",
                )
                .bind(format!("{group}-{fixture}"))
                .bind(fixture)
                .bind(&group)
                .bind(index as i64),
            )
            .await;
        }
    }
}

/// A clip to place: its preset, where it starts and ends in beats, its lane
/// and the groups it selects.
type Placed = (&'static str, f64, f64, i64, &'static [&'static str]);

const BACK: &[&str] = &["group-back_beams"];
const FRONT: &[&str] = &["group-front_beams"];
const LASERS: &[&str] = &["group-lasers"];
const BEAMS: &[&str] = &["group-back_beams", "group-front_beams"];

/// Night Bloom's finished score, three more written part of the way through
/// their tracks and three empty ones, so the track list shows every stage of a
/// score. Answers the id of Night Bloom's.
pub async fn scores(services: &AppServices) -> Value {
    let score =
        |track: &str, name: &str| json!({ "trackId": track, "venueId": VENUE, "name": name });
    let main = call(services, "create_score", score(TRACK, "Headline set")).await;

    // Seconds: intro 0–16, build 16–32, drop 32–64, break 64–80, outro 80–96.
    let headline = [
        ("Breathe", 0., 16., 0, BACK),
        ("Gradient", 16., 32., 0, BEAMS),
        ("Colored pills", 32., 64., 0, BEAMS),
        ("Clouds", 64., 80., 0, BACK),
        ("Color fade", 80., 96., 0, BEAMS),
        ("Fan", 0., 32., 1, BACK),
        ("Circle", 32., 64., 1, BACK),
        ("Sweep", 64., 96., 1, BACK),
        ("Nod wave", 16., 48., 2, FRONT),
        ("Scissor", 48., 80., 2, FRONT),
        ("Chase", 16., 32., 3, FRONT),
        ("Sparkle", 48., 64., 3, FRONT),
        ("Beam fan", 32., 48., 4, LASERS),
        ("Liquid sky", 48., 64., 4, LASERS),
        ("Soft sheet", 64., 80., 4, LASERS),
        ("Strobe steps up", 28., 32., 5, BEAMS),
        ("Strobe", 62., 64., 5, BEAMS),
    ]
    .map(|(preset, start, end, lane, groups)| {
        let beats = |seconds: f64| seconds * BEATS_PER_SECOND;
        (preset, beats(start), beats(end), lane, groups)
    });
    place(services, &main, &headline).await;

    // Beats written, of the 480, 642 and 718 their tracks run to.
    for (track, name, written) in [
        ("t-glass", "Opener", 256.),
        ("t-orbit", "Peak", 128.),
        ("t-orbit", "Peak, lasers only", 0.),
        ("t-static", "Long blend", 608.),
        ("t-afterglow", "Sunrise", 0.),
        ("t-pilgrim", "Encore", 0.),
    ] {
        let created = call(services, "create_score", score(track, name)).await;
        place(services, &created, &draft(written)).await;
    }
    main["id"].clone()
}

/// A score written `until` beats into its track and no further: phrases of
/// thirty-two beats, each a colour under a movement on the back beams, the
/// front beams joining every second one.
fn draft(until: f64) -> Vec<Placed> {
    const PHRASE: f64 = 32.;
    const COLOURS: [&str; 4] = ["Breathe", "Gradient", "Colored pills", "Clouds"];
    const MOVES: [&str; 3] = ["Fan", "Circle", "Sweep"];
    let mut clips = Vec::new();
    for phrase in 0..(until / PHRASE) as usize {
        let (start, end) = (phrase as f64 * PHRASE, (phrase + 1) as f64 * PHRASE);
        clips.push((COLOURS[phrase % COLOURS.len()], start, end, 0, BEAMS));
        clips.push((MOVES[phrase % MOVES.len()], start, end, 1, BACK));
        if phrase % 2 == 1 {
            clips.push(("Chase", start, end, 2, FRONT));
        }
    }
    clips
}

async fn place(services: &AppServices, score: &Value, clips: &[Placed]) {
    if clips.is_empty() {
        return;
    }
    let id = score["id"].as_str().unwrap_or_default();
    let mut document = serde_json::Map::new();
    for (index, (preset, start, end, lane, groups)) in clips.iter().enumerate() {
        let preset = luma_patterns::presets()
            .clip(preset)
            .unwrap_or_else(|| fail("find a clip preset", preset));
        let mut clip = preset.clip(*start, end - start);
        clip.selection = Selection::groups(groups.iter().copied());
        clip.z_index = *lane;
        let clip = serde_json::to_value(clip).unwrap_or_else(|error| fail("write a clip", error));
        document.insert(format!("{id}-clip-{index:02}"), clip);
    }
    call(
        services,
        "edit_score_document",
        json!({ "scoreId": score["id"], "edit": { "clips": document } }),
    )
    .await;
}

/// A finished conversation about the drop in Night Bloom's score (`score`, its
/// id), as a turn writes one: the ask, then an answer in two steps, the first
/// reading the track in Python. Arrange opens on the newest conversation about
/// the score it shows.
pub async fn conversation(services: &AppServices, score: &Value) {
    const ASK: &str = "The drop feels flat. Can you make it hit harder?";
    const OPENING: &str = "Let me look at what's under the drop first.";
    const CLOSING: &str = "The drop at **bar 17** was one colour wash and a slow circle, \
        so nothing marked the downbeat. I changed three things:\n\n\
        - **Lasers** open into a beam fan on the first beat, then melt into *Liquid sky* at bar 25\n\
        - The **front beams** chase on the kick, and sparkle through the second half\n\
        - A two-bar **strobe ramp** leads in, so the drop lands after a build\n\n\
        Play from bar 15 to hear it land. Want the break to go darker too?";
    let thread = call(
        services,
        "agent_thread_create",
        json!({ "input": {
            "requestId": "sample-library-drop",
            "agentKind": "track_copilot",
            "subjectKind": "track",
            "subjectId": TRACK,
            "venueId": VENUE,
            "scoreId": score,
            "title": "Make the drop hit harder",
        }}),
    )
    .await;
    let python = json!({
        "type": "tool-python",
        "toolCallId": "call-drop",
        "state": "output-available",
        "input": {
            "verb": "Reading",
            "verbPast": "Read",
            "purpose": "the drop",
            "code": "track.window(at=32, bars=16)",
        },
        "output": {
            "status": "ok",
            "stdout": "drop: bars 17-32, 128 kicks, energy 0.91\nclips under it: Colored pills, Circle\n",
            "stderr": "",
            "repr": null,
            "traceback": null,
            "notices": [],
            "figures": [],
            "durationMs": 184,
        },
    });
    let text = |text: &str| json!({ "type": "text", "text": text });
    let step_start = json!({ "type": "step-start" });
    // A step's end: why the model stopped, and on the last, how long the turn took.
    let step_end = |data: Value| json!({ "type": "data-pi-message", "data": data });
    let messages = json!([
        { "role": "user", "parts": [text(ASK)] },
        { "role": "assistant", "parts": [
            step_start,
            text(OPENING),
            python,
            step_end(json!({ "stopReason": "tool_use" })),
            step_start,
            text(CLOSING),
            step_end(json!({ "stopReason": "end_turn", "workedMs": 14_000 })),
        ]},
    ]);
    call(
        services,
        "agent_thread_append_messages",
        json!({
            "threadId": thread["id"],
            "input": {
                "operationId": "sample-library-drop",
                "expectedHeadMessageId": null,
                "messages": messages,
            },
        }),
    )
    .await;
}

async fn call(services: &AppServices, name: &str, args: Value) -> Value {
    luma_lib::dispatch::dispatch(services, name, &args)
        .await
        .unwrap_or_else(|error| fail(name, error))
}

struct Db<'a>(&'a SqlitePool);

type Query<'q> = sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>;

impl Db<'_> {
    async fn run(&self, query: Query<'_>) {
        query
            .execute(self.0)
            .await
            .unwrap_or_else(|error| fail("write the library", error));
    }

    async fn track(
        &self,
        id: &str,
        (title, artist, album): (&str, &str, &str),
        seconds: f64,
        file: &str,
        art: &str,
    ) {
        self.run(
            sqlx::query(
                "INSERT INTO tracks (id, uid, track_hash, title, artist, album, duration_seconds,
                                     file_path, album_art_path, album_art_mime)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'image/jpeg')",
            )
            .bind(id)
            .bind(PRINCIPAL)
            .bind(format!("sample-{id}"))
            .bind(title)
            .bind(artist)
            .bind(album)
            .bind(seconds)
            .bind(file)
            .bind(art),
        )
        .await;
    }

    /// A steady grid at `bpm` over the track's `seconds`, a bar every four
    /// beats.
    async fn beats(&self, track: &str, bpm: f64, seconds: f64) {
        let beats: Vec<f64> = (0..(seconds * bpm / 60.) as u32)
            .map(|beat| f64::from(beat) * 60. / bpm)
            .collect();
        let downbeats: Vec<f64> = beats.iter().copied().step_by(4).collect();
        self.run(
            sqlx::query(
                "INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json, bpm,
                                          downbeat_offset, beats_per_bar)
                 VALUES (lower(hex(randomblob(16))), ?, ?, ?, ?, ?, 0.0, 4)",
            )
            .bind(track)
            .bind(PRINCIPAL)
            .bind(json!(beats).to_string())
            .bind(json!(downbeats).to_string())
            .bind(bpm),
        )
        .await;
    }

    async fn patch(
        &self,
        id: &str,
        path: &str,
        (model, mode, channels): (&str, &str, i64),
        address: i64,
        label: &str,
    ) {
        self.run(
            sqlx::query(
                "INSERT INTO fixtures (id, uid, venue_id, universe, address, num_channels,
                                       manufacturer, model, mode_name, fixture_path, label)
                 VALUES (?, ?, ?, 1, ?, ?, 'Northlight', ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(PRINCIPAL)
            .bind(VENUE)
            .bind(address)
            .bind(channels)
            .bind(model)
            .bind(mode)
            .bind(path)
            .bind(label),
        )
        .await;
    }

    /// One node on one of the root's surfaces, at `(u, v, trim)`.
    async fn node(
        &self,
        id: &str,
        kind: &str,
        catalog_ref: &str,
        label: &str,
        (mine, theirs): (&str, &str),
        [u, v, trim]: [f64; 3],
    ) {
        self.run(
            sqlx::query(
                "INSERT INTO venue_nodes
                     (id, uid, venue_id, kind, catalog_ref, label, parent_id, my_socket,
                      their_socket, roll)
                 VALUES (?, ?, ?, ?, ?, ?,
                         (SELECT id FROM venue_nodes WHERE venue_id = ? AND kind = 'venue'),
                         ?, ?, 0.0)",
            )
            .bind(id)
            .bind(PRINCIPAL)
            .bind(VENUE)
            .bind(kind)
            .bind(catalog_ref)
            .bind(label)
            .bind(VENUE)
            .bind(mine)
            .bind(theirs),
        )
        .await;
        for (key, value) in [("u", u), ("v", v), ("trim", trim)] {
            self.param(id, key, value).await;
        }
    }

    async fn param(&self, node: &str, key: &str, value: f64) {
        self.run(
            sqlx::query(
                "INSERT INTO venue_node_params (id, node_id, uid, venue_id, key, value)
                 VALUES (lower(hex(randomblob(16))), ?, ?, ?, ?, ?)",
            )
            .bind(node)
            .bind(PRINCIPAL)
            .bind(VENUE)
            .bind(key)
            .bind(value),
        )
        .await;
    }
}
