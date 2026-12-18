//! The session end to end, fed by rkbx_link packets over real UDP.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use rosc::{OscMessage, OscPacket, OscType};
use serde_json::json;

use crate::dispatch::{dispatch, AppServices};
use crate::models::perform::{DeckMatch, PerformSource, PerformState};

/// A signed-in library with one venue and one track, "Strobe" by deadmau5,
/// reading the bundled fixture definitions.
async fn library() -> (tempfile::TempDir, AppServices, String) {
    let directory = tempfile::tempdir().unwrap();
    let fixtures = crate::resources::source_resources_root().expect("a bundled fixture library");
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
    sqlx::query(
        "INSERT INTO tracks (id, uid, track_hash, file_path, title, artist)
         VALUES ('track', ?, 'h', '/t.wav', 'Strobe', 'deadmau5')",
    )
    .bind(&uid)
    .execute(&services.db.0)
    .await
    .unwrap();
    (directory, services, venue)
}

/// A fake rkbx_link, sending to a session listening on an OS-picked port.
struct Rkbx {
    socket: UdpSocket,
    to: String,
}

impl Rkbx {
    async fn start(services: &AppServices, venue: &str) -> Self {
        Self::on(&services.perform, venue).await
    }

    async fn on(session: &super::PerformSession, venue: &str) -> Self {
        let source = PerformSource::RkbxLink {
            address: Some("127.0.0.1:0".into()),
        };
        session.start(venue.into(), source).await.unwrap();
        let state = session.state();
        let to = state
            .detail
            .strip_prefix("Listening on ")
            .expect("an rkbx_link session says where it listens")
            .to_string();
        Self {
            socket: UdpSocket::bind("127.0.0.1:0").unwrap(),
            to,
        }
    }

    fn send(&self, addr: &str, arg: OscType) {
        let packet = OscPacket::Message(OscMessage {
            addr: addr.into(),
            args: vec![arg],
        });
        let bytes = rosc::encoder::encode(&packet).unwrap();
        self.socket.send_to(&bytes, &self.to).unwrap();
    }

    fn load(&self, deck: u8, title: &str, artist: &str, bpm: f32) {
        self.send(
            &format!("/{deck}/track/title"),
            OscType::String(title.into()),
        );
        self.send(
            &format!("/{deck}/track/artist"),
            OscType::String(artist.into()),
        );
        self.send(&format!("/{deck}/bpm/original"), OscType::Float(bpm));
        self.send(&format!("/{deck}/bpm/current"), OscType::Float(bpm));
    }
}

async fn until(services: &AppServices, ready: impl Fn(&PerformState) -> bool) -> PerformState {
    until_on(&services.perform, ready).await
}

async fn until_on(
    session: &super::PerformSession,
    ready: impl Fn(&PerformState) -> bool,
) -> PerformState {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = session.state();
        if ready(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "never became ready: {state:#?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn matched(state: &PerformState, deck: u8) -> Option<&DeckMatch> {
    state
        .decks
        .iter()
        .find(|d| d.id == deck)
        .map(|d| &d.track)
        .filter(|track| matches!(track, DeckMatch::Matched { .. }))
}

#[tokio::test]
async fn a_rekordbox_deck_is_matched_without_a_duration_and_followed() {
    let (_dir, services, venue) = library().await;
    let rkbx = Rkbx::start(&services, &venue).await;
    rkbx.load(0, "Strobe", "deadmau5", 128.0);

    let state = until(&services, |state| matched(state, 1).is_some()).await;
    let Some(DeckMatch::Matched {
        track_id, manual, ..
    }) = matched(&state, 1)
    else {
        unreachable!()
    };
    assert_eq!((track_id.as_str(), *manual), ("track", false));
    assert!(state.problem.as_deref().unwrap().contains("osc.msg.n/time"));

    // Two moves close together: the deck is playing, and runs on between them.
    rkbx.send("/0/time", OscType::Float(30.0));
    rkbx.send("/0/time", OscType::Float(30.01));
    let state = until(&services, |state| state.decks[0].playing).await;
    assert!(state.problem.is_none());
    let earlier = state.decks[0].position;
    let later = until(&services, |state| state.decks[0].position > earlier).await;
    assert!(later.decks[0].position > 30.0);

    // rkbx_link goes quiet when the deck stops.
    until(&services, |state| !state.decks[0].playing).await;
}

#[tokio::test]
async fn a_deck_reporting_its_position_nonstop_is_still_matched() {
    let (_dir, services, venue) = library().await;
    let rkbx = Rkbx::start(&services, &venue).await;
    rkbx.load(0, "Strobe", "deadmau5", 128.0);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut position = 30.0;
    while matched(&services.perform.state(), 1).is_none() {
        assert!(Instant::now() < deadline, "the deck was never matched");
        rkbx.send("/0/time", OscType::Float(position));
        position += 0.01;
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn stopping_forgets_the_source_and_its_decks() {
    let (_dir, services, venue) = library().await;
    let rkbx = Rkbx::start(&services, &venue).await;
    rkbx.load(0, "Strobe", "deadmau5", 128.0);
    until(&services, |state| !state.decks.is_empty()).await;

    services.perform.stop().await;
    let state = services.perform.state();
    assert!(state.source.is_none() && state.decks.is_empty());
}

#[tokio::test]
async fn leaving_live_stops_the_source_and_takes_the_set_off_the_engine() {
    let (_dir, services, venue) = library().await;
    let pattern = wash("wash");
    save(&services, &venue, &pattern).await.unwrap();
    dispatch(&services, "perform_open_set", &json!({ "venueId": venue }))
        .await
        .unwrap();
    let rkbx = Rkbx::start(&services, &venue).await;
    rkbx.load(0, "Strobe", "deadmau5", 128.0);
    until(&services, |state| !state.decks.is_empty()).await;
    assert!(services.perform.state().clock.is_some());

    services.perform.leave().await;
    let state = services.perform.state();
    assert!(state.source.is_none() && state.decks.is_empty());
    assert!(state.clock.is_none(), "no set is open");
    assert!(
        services.render_engine.sample(0.0).is_none(),
        "nothing of Live's is left over a score"
    );
}

#[tokio::test]
async fn the_virtual_deck_follows_the_player() {
    use crate::host_audio::HostAudioControl;

    let (_dir, services, venue) = library().await;
    services
        .perform
        .start(venue.clone(), PerformSource::Virtual)
        .await
        .unwrap();
    assert!(services.perform.state().decks.is_empty(), "nothing loaded");

    // Ten seconds of silence, as the library's "Strobe".
    let host = services.host_audio();
    assert!(host.begin_load(1, "track".into()));
    host.finish_load(1, vec![0.0; 48_000 * 2 * 10], 0.0)
        .unwrap();
    host.control(1, HostAudioControl::Play { seconds: 2.0 })
        .unwrap();

    let state = until(&services, |state| matched(state, 1).is_some()).await;
    assert!(matches!(
        matched(&state, 1),
        Some(DeckMatch::Matched { manual: true, .. })
    ));
    let state = until(&services, |state| state.decks[0].playing).await;
    assert_eq!(state.decks[0].title, "Strobe");
    let earlier = state.decks[0].position;
    assert!(earlier >= 2.0, "the player's playhead: {earlier}");
    until(&services, |state| state.decks[0].position > earlier).await;

    host.unload();
    until(&services, |state| state.decks.is_empty()).await;
}

#[tokio::test]
async fn disconnecting_the_virtual_deck_stops_its_song() {
    use crate::host_audio::HostAudioControl;

    let (_dir, services, venue) = library().await;
    let host = services.host_audio();
    assert!(host.begin_load(1, "track".into()));
    host.finish_load(1, vec![0.0; 48_000 * 2 * 10], 0.0)
        .unwrap();
    host.control(1, HostAudioControl::Play { seconds: 0.0 })
        .unwrap();
    services
        .perform
        .start(venue.clone(), PerformSource::Virtual)
        .await
        .unwrap();
    until(&services, |state| {
        state.decks.first().is_some_and(|deck| deck.playing)
    })
    .await;

    // Choosing the virtual deck again keeps the same song going.
    services
        .perform
        .start(venue, PerformSource::Virtual)
        .await
        .unwrap();
    assert!(host.snapshot().is_playing, "the new deck takes the song");

    services.perform.stop().await;
    assert!(!host.snapshot().is_playing, "the song left with its deck");
}

fn wash(id: &str) -> crate::models::perform::PerformPattern {
    let wash = luma_patterns::presets()
        .clip("Wash")
        .expect("the shipped Wash");
    crate::models::perform::PerformPattern {
        id: id.into(),
        venue_id: String::new(),
        name: "Wash".into(),
        selection: luma_patterns::Selection::All,
        z_index: 0,
        blend_mode: wash.blend_mode,
        seed: u64::MAX,
        graph: crate::controls::tests::with_pad_at_once(wash.graph.clone()),
    }
}

#[tokio::test]
async fn the_perform_set_saves_lists_changes_and_deletes() {
    use crate::models::perform::{Cell, CellContent, ControlTarget, PerformLayout, PerformPattern};

    let (_dir, services, venue) = library().await;
    let pattern = wash(&uuid::Uuid::new_v4().to_string());
    let saved: PerformPattern =
        serde_json::from_value(save(&services, &venue, &pattern).await.unwrap()).unwrap();
    assert_eq!(saved.venue_id, venue, "stored in the venue it was saved to");
    assert_eq!(saved.seed, u64::MAX, "a full u64 seed survives");

    let mut changed = PerformPattern {
        name: "Front wash".into(),
        ..saved.clone()
    };
    let pad = changed.graph.pad().expect("a pad").node;
    changed
        .graph
        .nodes
        .get_mut(&pad)
        .unwrap()
        .settings
        .insert("mode".into(), "flash".into());
    save(&services, &venue, &changed).await.unwrap();
    let listed: Vec<PerformPattern> = serde_json::from_value(
        dispatch(
            &services,
            "list_perform_patterns",
            &json!({ "venueId": venue }),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        listed,
        vec![changed.clone()],
        "saving the same id changes it, its graph's pad among it"
    );

    let nameless = PerformPattern {
        name: String::new(),
        ..pattern.clone()
    };
    assert!(
        save(&services, &venue, &nameless).await.is_err(),
        "a pattern the score checker would refuse is refused here too"
    );

    let mut layout = PerformLayout::generated(&listed);
    let page = &mut layout.pages[0];
    let (column, row) = page.free_spot(1, 1).expect("room for a fader");
    page.cells.push(Cell {
        id: "speeds".into(),
        column,
        row,
        width: 1,
        height: 1,
        content: CellContent::Fader {
            label: "Speeds".into(),
            targets: vec![
                ControlTarget::Level {
                    pattern_id: saved.id.clone(),
                },
                ControlTarget::Named {
                    name: "drop".into(),
                },
            ],
        },
    });
    dispatch(
        &services,
        "save_perform_layout",
        &json!({ "venueId": venue, "layout": layout }),
    )
    .await
    .unwrap();
    assert_eq!(read_layout(&services, &venue).await, Some(layout.clone()));
    let layout_rows = || async {
        sqlx::query_scalar::<_, String>("SELECT id FROM perform_layouts WHERE venue_id = ?")
            .bind(&venue)
            .fetch_all(&services.db.0)
            .await
            .unwrap()
    };
    let stored = layout_rows().await;
    assert_eq!(stored.len(), 1);
    assert_ne!(
        stored[0], venue,
        "the layout's id is its own, not its venue's"
    );

    dispatch(
        &services,
        "delete_perform_pattern",
        &json!({ "venueId": venue, "patternId": saved.id }),
    )
    .await
    .unwrap();
    assert_eq!(
        layout_rows().await,
        stored,
        "a venue has one layout row, changed in place"
    );
    let listed = dispatch(
        &services,
        "list_perform_patterns",
        &json!({ "venueId": venue }),
    )
    .await
    .unwrap();
    assert_eq!(listed, json!([]));
    let pruned = read_layout(&services, &venue).await.unwrap();
    assert!(
        pruned.cells_of(&saved.id).next().is_none(),
        "the deleted pattern's cell went with it"
    );
    let left: Vec<&CellContent> = pruned.pages[0]
        .cells
        .iter()
        .map(|cell| &cell.content)
        .collect();
    assert_eq!(
        left,
        vec![
            &CellContent::Tap,
            &CellContent::Master,
            &CellContent::Fader {
                label: "Speeds".into(),
                targets: vec![ControlTarget::Named {
                    name: "drop".into()
                }],
            },
        ],
        "and so did the fader's hold on its level"
    );
}

#[tokio::test]
async fn an_open_set_plays_its_pads_and_faders() {
    use crate::controls::perform;
    use crate::models::perform::PerformLayout;

    let (_dir, services, venue) = library().await;
    let pattern = wash("wash");
    save(&services, &venue, &pattern).await.unwrap();
    let layout = PerformLayout::generated(std::slice::from_ref(&pattern));
    dispatch(
        &services,
        "save_perform_layout",
        &json!({ "venueId": venue, "layout": layout }),
    )
    .await
    .unwrap();
    dispatch(&services, "perform_open_set", &json!({ "venueId": venue }))
        .await
        .unwrap();

    let pad = perform::pad(&pattern).expect("a pad");
    dispatch(
        &services,
        "perform_press",
        &json!({ "name": pad, "down": true }),
    )
    .await
    .unwrap();
    dispatch(
        &services,
        "perform_press",
        &json!({ "name": pad, "down": false }),
    )
    .await
    .unwrap();
    let state = services.perform.state();
    assert!(state.bank.buttons[&pad].on(), "a toggle pad stays on");
    assert_eq!(state.bank.buttons[&pad].value(120.0), 1.0);
    assert_eq!(state.bank.controls[&perform::level("wash")], 1.0);
    assert_eq!(state.bank.controls[perform::MASTER], 1.0);
}

/// A set that does not compile says why, with nothing followed as with a
/// source: tapping along to a silent grid is no way to find out.
#[tokio::test]
async fn a_set_that_does_not_compile_says_why_with_nothing_followed() {
    use crate::models::perform::PerformLayout;

    let (_dir, services, venue) = library().await;
    let pattern = wash("wash");
    save(&services, &venue, &pattern).await.unwrap();
    let layout = PerformLayout::generated(std::slice::from_ref(&pattern));
    dispatch(
        &services,
        "save_perform_layout",
        &json!({ "venueId": venue, "layout": layout }),
    )
    .await
    .unwrap();
    // A graph the engine cannot read.
    sqlx::query("UPDATE perform_patterns SET graph_json = '{}'")
        .execute(&services.db.0)
        .await
        .unwrap();
    dispatch(&services, "perform_open_set", &json!({ "venueId": venue }))
        .await
        .unwrap();

    let state = until(&services, |state| state.problem.is_some()).await;
    assert!(state.source.is_none());
    assert!(
        state
            .problem
            .as_deref()
            .is_some_and(|problem| problem.starts_with("Perform set: ")),
        "{:?}",
        state.problem
    );
}

#[tokio::test]
async fn a_color_list_sets_live_colors_and_a_fader_moves_numbers() {
    use crate::controls::perform;
    use crate::models::perform::{
        Cell, CellContent, ControlTarget, ListValue, PerformLayout, PerformPattern,
    };

    let (_dir, services, venue) = library().await;
    let graph = luma_patterns::ClipGraph::from_json(
        &json!({"version": 5, "nodes": {
            "hue": {"kind": "control", "settings": {"name": "main", "kind": "color"}},
            "drop": {"kind": "control", "settings": {"name": "drop"}},
            "curve1": {"kind": "curve", "inputs": {"x": {"node": "drop"}}},
            "color1": {"kind": "color", "inputs": {
                "color": {"node": "hue"}, "brightness": {"node": "curve1"}}}}})
        .to_string(),
    )
    .unwrap();
    let pattern = PerformPattern {
        graph: crate::controls::tests::with_pad_at_once(graph),
        ..wash("lit")
    };
    save(&services, &venue, &pattern).await.unwrap();
    let node = |node: &str| ControlTarget::Node {
        pattern_id: "lit".into(),
        node: node.into(),
    };
    let with = |content: CellContent| {
        let mut layout = PerformLayout::generated(std::slice::from_ref(&pattern));
        let page = &mut layout.pages[0];
        let (column, row) = page.free_spot(1, 1).unwrap();
        page.cells.push(Cell {
            id: "cell".into(),
            column,
            row,
            width: 1,
            height: 1,
            content,
        });
        layout
    };
    let colors = |target: ControlTarget| {
        with(CellContent::List {
            label: "Colors".into(),
            values: vec![
                ListValue::Color([1., 0., 0.]),
                ListValue::Color([0., 0., 1.]),
            ],
            fade: 0.,
            unit: luma_patterns::press::TimeUnit::Beats,
            targets: vec![target],
            step: None,
        })
    };
    let store = |layout: PerformLayout| {
        let services = &services;
        let args = json!({ "venueId": venue, "layout": layout });
        async move { dispatch(services, "save_perform_layout", &args).await }
    };
    let refused = store(colors(node("drop"))).await.unwrap_err();
    assert_eq!(refused.kind(), "invalid", "a color list sets no fader");
    let fader = with(CellContent::Fader {
        label: "Speeds".into(),
        targets: vec![node("hue")],
    });
    let refused = store(fader).await.unwrap_err();
    assert_eq!(refused.kind(), "invalid", "a fader moves no live color");
    let layout = colors(node("hue"));
    store(layout.clone()).await.unwrap();

    dispatch(&services, "perform_open_set", &json!({ "venueId": venue }))
        .await
        .unwrap();
    let blue = perform::value("cell", 1);
    for down in [true, false] {
        dispatch(
            &services,
            "perform_press",
            &json!({ "name": blue, "down": down }),
        )
        .await
        .unwrap();
    }
    let state = services.perform.state();
    assert_eq!(state.bank.lists["cell"], 1, "the value pressed is on");
    let color = state.bank.colors[&perform::node("lit", "hue")];
    assert_eq!(color.value(120.), [0., 0., 1.], "its target took its color");

    // The live color leaves the graph: the cell lets go of it, and the
    // pattern's change is not refused for it.
    let mut plain = pattern.clone();
    plain.graph.nodes.remove("hue");
    plain
        .graph
        .nodes
        .get_mut("color1")
        .unwrap()
        .inputs
        .remove("color");
    save(&services, &venue, &plain).await.unwrap();
    let tidied = read_layout(&services, &venue).await.unwrap();
    let cell = tidied.pages[0].cells.iter().find(|cell| cell.id == "cell");
    assert_eq!(cell.unwrap().content.targets(), &[] as &[ControlTarget]);
}

#[tokio::test]
async fn a_layout_cell_must_fit_its_page() {
    use crate::models::perform::PerformLayout;

    let (_dir, services, venue) = library().await;
    let mut layout = PerformLayout::generated(&[]);
    layout.pages[0].cells[0].column = layout.pages[0].columns;
    let refused = dispatch(
        &services,
        "save_perform_layout",
        &json!({ "venueId": venue, "layout": layout }),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind(), "invalid");

    let mut layout = PerformLayout::generated(&[]);
    let (first, second) = (
        layout.pages[0].cells[0].clone(),
        &mut layout.pages[0].cells[1],
    );
    (second.column, second.row) = (first.column, first.row);
    let refused = dispatch(
        &services,
        "save_perform_layout",
        &json!({ "venueId": venue, "layout": layout }),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind(), "invalid", "two cells over each other");
}

async fn save(
    services: &AppServices,
    venue: &str,
    pattern: &crate::models::perform::PerformPattern,
) -> Result<serde_json::Value, crate::error::CommandError> {
    let args = json!({ "venueId": venue, "pattern": pattern });
    dispatch(services, "save_perform_pattern", &args).await
}

async fn read_layout(
    services: &AppServices,
    venue: &str,
) -> Option<crate::models::perform::PerformLayout> {
    let args = json!({ "venueId": venue });
    serde_json::from_value(
        dispatch(services, "get_perform_layout", &args)
            .await
            .unwrap(),
    )
    .unwrap()
}

/// Two PARs a metre apart, `left` and `right`, each the one fixture of a
/// group of its name.
async fn two_groups(services: &AppServices, venue: &str) {
    use crate::database::local::groups as groups_db;
    use crate::database::local::venue_access::{VenueAccess, VenueResource, Write};

    let root: String =
        sqlx::query_scalar("SELECT id FROM venue_nodes WHERE venue_id = ? AND kind = 'venue'")
            .bind(venue)
            .fetch_one(&services.db.0)
            .await
            .unwrap();
    for (i, id) in ["left", "right"].iter().enumerate() {
        sqlx::query(
            "INSERT INTO fixtures (id, venue_id, universe, address, num_channels,
                manufacturer, model, mode_name, fixture_path, label)
             VALUES (?, ?, 1, ?, 7, 'Chauvet', 'SlimPAR 64', '7ch',
                'lib:chauvet/slimpar-64', ?)",
        )
        .bind(id)
        .bind(venue)
        .bind(1 + i as i64 * 8)
        .bind(id)
        .execute(&services.db.0)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO venue_nodes
                 (id, venue_id, kind, catalog_ref, label, parent_id, my_socket, their_socket, roll)
             VALUES (?, ?, 'fixture', 'lib:chauvet/slimpar-64', ?, ?, 'clamp', 'rig', 0.0)",
        )
        .bind(id)
        .bind(venue)
        .bind(id)
        .bind(&root)
        .execute(&services.db.0)
        .await
        .unwrap();
        for (key, value) in [("u", i as f64), ("v", 0.0), ("trim", 2.0)] {
            sqlx::query(
                "INSERT INTO venue_node_params (id, node_id, venue_id, key, value)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(id)
            .bind(venue)
            .bind(key)
            .bind(value)
            .execute(&services.db.0)
            .await
            .unwrap();
        }
        let mut access = VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(venue))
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
}

async fn group_id(services: &AppServices, venue: &str, name: &str) -> String {
    sqlx::query_scalar("SELECT id FROM fixture_groups WHERE venue_id = ? AND name = ?")
        .bind(venue)
        .bind(name)
        .fetch_one(&services.db.0)
        .await
        .unwrap()
}

/// Open `venue`'s set of `pattern`, laid out with a group cell on each of
/// `left` and `right` and `extra`.
async fn open_on_groups(
    services: &AppServices,
    venue: &str,
    pattern: &crate::models::perform::PerformPattern,
    extra: Vec<crate::models::perform::CellContent>,
) {
    use crate::models::perform::{Cell, CellContent, PerformLayout};

    save(services, venue, pattern).await.unwrap();
    let mut layout = PerformLayout::generated(std::slice::from_ref(pattern));
    let page = &mut layout.pages[0];
    let mut groups = Vec::new();
    for name in ["left", "right"] {
        groups.push(CellContent::Group {
            label: String::new(),
            group: group_id(services, venue, name).await,
        });
    }
    for (n, content) in groups.into_iter().chain(extra).enumerate() {
        let (column, row) = page.free_spot(1, 1).expect("room");
        page.cells.push(Cell {
            id: format!("cell-{n}"),
            column,
            row,
            width: 1,
            height: 1,
            content,
        });
    }
    dispatch(
        services,
        "save_perform_layout",
        &json!({ "venueId": venue, "layout": layout }),
    )
    .await
    .unwrap();
    dispatch(services, "perform_open_set", &json!({ "venueId": venue }))
        .await
        .unwrap();
}

fn head(services: &AppServices, fixture: &str) -> (f32, [f32; 3]) {
    let frame = services.render_engine.sample(0.0).unwrap_or_default();
    frame
        .primitives
        .iter()
        .filter(|(id, _)| id.starts_with(&format!("{fixture}:")))
        .map(|(_, head)| (head.dimmer, head.color))
        .fold(
            (0.0, [1.0; 3]),
            |best, head| if head.0 >= best.0 { head } else { best },
        )
}

fn tap(services: &AppServices, name: &str) {
    services.perform.press(name, true).unwrap();
    services.perform.press(name, false).unwrap();
}

async fn lit_until(
    services: &AppServices,
    ready: impl Fn((f32, [f32; 3]), (f32, [f32; 3])) -> bool,
) -> ((f32, [f32; 3]), (f32, [f32; 3])) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let heads = (head(services, "left"), head(services, "right"));
        if ready(heads.0, heads.1) {
            return heads;
        }
        assert!(Instant::now() < deadline, "never lit so: {heads:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn an_effect_on_a_group_lights_only_its_heads_and_moves_when_it_does() {
    use crate::controls::perform;

    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let pattern = wash("wash");
    open_on_groups(&services, &venue, &pattern, Vec::new()).await;
    let ((left, _), (right, _)) = lit_until(&services, |_, _| true).await;
    assert_eq!((left, right), (0.0, 0.0), "nothing pressed, nothing lit");

    // Left chosen, the pad tapped: the effect is compiled on left, off
    // the frame path, and lights left alone.
    let (on_left, on_right) = (perform::cell("cell-0"), perform::cell("cell-1"));
    let pad = perform::pad(&pattern).expect("a pad");
    tap(&services, &on_left);
    tap(&services, &pad);
    let ((_, _), (right, _)) = lit_until(&services, |left, _| left.0 > 0.0).await;
    assert_eq!(right, 0.0, "nothing outside left");
    assert_eq!(
        services.perform.state().bank.effects["wash"].groups,
        [group_id(&services, &venue, "left").await]
    );

    // Right chosen instead, the pad tapped again: right too.
    tap(&services, &on_left);
    tap(&services, &on_right);
    tap(&services, &pad);
    lit_until(&services, |left, right| left.0 > 0.0 && right.0 > 0.0).await;

    // Right tapped from it: left alone again.
    tap(&services, &pad);
    lit_until(&services, |left, right| left.0 > 0.0 && right.0 == 0.0).await;
}

#[tokio::test]
async fn an_effect_below_takes_the_base_color_of_each_group() {
    use crate::controls::perform;
    use crate::models::perform::{CellContent, ListValue, PerformPattern};

    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let pattern = PerformPattern {
        blend_mode: luma_patterns::BlendMode::Below,
        ..wash("wash")
    };
    const RED: [f64; 3] = [1., 0., 0.];
    const BLUE: [f64; 3] = [0., 0., 1.];
    let base = CellContent::List {
        label: "Base".into(),
        values: vec![ListValue::Color(RED), ListValue::Color(BLUE)],
        fade: 0.,
        unit: luma_patterns::press::TimeUnit::Beats,
        targets: Vec::new(),
        step: None,
    };
    open_on_groups(&services, &venue, &pattern, vec![base]).await;
    let near = |color: [f32; 3], want: [f64; 3]| {
        color
            .iter()
            .zip(want)
            .all(|(got, want)| (f64::from(*got) - want).abs() < 1e-3)
    };

    // The base alone lights nothing, and colors every head.
    tap(&services, &perform::value("cell-2", 0));
    let ((left, color), (right, _)) = lit_until(&services, |left, right| {
        near(left.1, RED) && near(right.1, RED)
    })
    .await;
    assert_eq!((left, right), (0.0, 0.0), "a color, no light: {color:?}");

    // The effect takes it, then left's own once left is blue.
    tap(&services, &perform::pad(&pattern).expect("a pad"));
    lit_until(&services, |left, right| {
        left.0 > 0.0 && near(left.1, RED) && near(right.1, RED)
    })
    .await;
    tap(&services, &perform::cell("cell-0"));
    tap(&services, &perform::value("cell-2", 1));
    lit_until(&services, |left, right| {
        right.0 > 0.0 && near(left.1, BLUE) && near(right.1, RED)
    })
    .await;
}

#[tokio::test]
async fn a_speed_fader_changes_a_chases_rate_on_the_bar() {
    use crate::controls::perform;
    use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
    use crate::models::perform::{PerformLayout, PerformPattern};

    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    // A chase whose every a fader sets, 1 beat at 0 to 2 at 1; its light is
    // each event's progress, so 0 where one starts. No pad: it plays.
    let graph = luma_patterns::ClipGraph::from_json(
        &json!({"version": 5, "nodes": {
            "fader": {"kind": "control", "settings": {"name": "speed"}},
            "speed": {"kind": "curve", "inputs": {"x": {"node": "fader"}, "low": 1, "high": 2}},
            "time1": {"kind": "time", "inputs": {"every": {"node": "speed"}}},
            "curve1": {"kind": "curve", "inputs": {"x": {"node": "time1"}}},
            "color1": {"kind": "color", "inputs": {"brightness": {"node": "curve1"}}}}})
        .to_string(),
    )
    .unwrap();
    let pattern = PerformPattern {
        graph,
        ..wash("chase")
    };
    let controls = services.controls.venue(&venue);
    let access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue))
        .await
        .unwrap();
    let (wants, _wanted) = tokio::sync::mpsc::unbounded_channel();
    let (_, compiled) = super::live::compile(
        0,
        access,
        &services.resources_root,
        &services.storage,
        controls.clone(),
        std::slice::from_ref(&pattern),
        &PerformLayout::generated(std::slice::from_ref(&pattern)),
        None,
        wants,
    )
    .await
    .unwrap();
    let (mut live, _build) = compiled;

    // Play the set on the tapped tempo's grid, 120 BPM, a sixteenth of a
    // beat a frame, moving the fader mid-bar.
    let now = Instant::now();
    let mut scratch = crate::eval::Arena::default();
    let mut starts = Vec::new();
    for frame in 0..=16 * 16 {
        let beat = f64::from(frame) / 16.;
        if beat == 5.25 {
            controls.set(&perform::node("chase", "fader"), 1.0);
        }
        let time = (beat * 0.5) as f32;
        live.tick(time, now);
        assert!(live.update_levels());
        let lit = live
            .render_onto(Default::default(), time, now, &mut scratch)
            .primitives
            .values()
            .map(|head| head.dimmer)
            .fold(0.0_f32, f32::max);
        if lit < 1e-4 {
            starts.push(beat);
        }
    }
    assert_eq!(
        starts,
        [0., 1., 2., 3., 4., 5., 6., 8., 10., 12., 14., 16.],
        "every beat, then every two from the next they share"
    );
}

// ---------------------------------------------------------------------------
// Light made from a deck's song
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};

use crate::models::beat_grid::BeatGrid;
use crate::models::perform::{LightStatus, LightStyle};
use crate::services::light_model::{Clips, LightEvent, LightRequest, MakeLight, Offers, Reply};

const RED: [f32; 3] = [1., 0., 0.];
const BLUE: [f32; 3] = [0., 0., 1.];
const WHITE: [f32; 3] = [1., 1., 1.];

fn near(color: [f32; 3], want: [f32; 3]) -> bool {
    color
        .iter()
        .zip(want)
        .all(|(got, want)| (got - want).abs() < 1e-3)
}

/// 400 beats at 120 BPM from 0 s, a bar every four.
fn grid() -> BeatGrid {
    BeatGrid {
        beats: (0..400).map(|i| i as f32 * 0.5).collect(),
        downbeats: (0..100).map(|i| i as f32 * 2.).collect(),
        bpm: 120.,
        downbeat_offset: 0.,
        beats_per_bar: 4,
    }
}

/// One clip of `color` on every head, from beat `start` to the end.
fn wash_clips(name: &str, color: [f32; 3], start: f64) -> Clips {
    let clip = serde_json::from_value(json!({
        "name": name, "start": start, "duration": 400.0 - start, "seed": 0,
        "graph": {"version": 5, "nodes": {
            "color1": {"kind": "color", "inputs": {"color": color}}}}
    }))
    .unwrap();
    [(name.to_string(), clip)].into()
}

fn red_clips() -> Clips {
    wash_clips("red", RED, 0.)
}

/// A light model that makes every head red, or blue from where it is given
/// another style, and remembers what it was asked. `streaming` sends the clip
/// and never finishes, as a model still making the rest of the song.
#[derive(Default)]
struct FakeLight {
    asked: Mutex<Vec<(u8, LightRequest)>>,
    forgot: Mutex<Vec<u8>>,
    models: Vec<String>,
    streaming: bool,
    /// Who hears of each deck's light.
    replies: Mutex<std::collections::HashMap<u8, Arc<Mutex<Reply>>>>,
}

impl MakeLight for FakeLight {
    fn make(&self, deck: u8, _urgent: bool, request: LightRequest, reply: Reply) {
        self.asked.lock().unwrap().push((deck, request));
        let streaming = self.streaming;
        let reply = Arc::new(Mutex::new(reply));
        self.replies.lock().unwrap().insert(deck, reply.clone());
        // From a thread of its own, as the model answers.
        std::thread::spawn(move || {
            let mut reply = reply.lock().unwrap();
            reply(LightEvent::Progress("Listening".into()));
            reply(LightEvent::Clips {
                clips: red_clips(),
                from: 0.,
                through: 4.,
            });
            if !streaming {
                reply(LightEvent::Done(Ok(())));
            }
        });
    }

    fn restyle(&self, deck: u8, _style: Option<LightStyle>, from: f64) {
        let reply = self.replies.lock().unwrap()[&deck].clone();
        std::thread::spawn(move || {
            let mut reply = reply.lock().unwrap();
            let from = (from / 4.).ceil() * 4.;
            reply(LightEvent::Clips {
                clips: wash_clips("restyled", BLUE, from),
                from,
                through: from + 4.,
            });
            reply(LightEvent::Done(Ok(())));
        });
    }

    fn forget(&self, deck: u8) {
        self.forgot.lock().unwrap().push(deck);
    }

    fn offers(&self) -> Offers {
        Offers {
            models: self.models.clone(),
            sliders: Vec::new(),
        }
    }
}

fn lit_session(services: &AppServices, light: Arc<FakeLight>) -> super::PerformSession {
    super::PerformSession::new(
        services.render_engine.clone(),
        services.controls.clone(),
        services.db.0.clone(),
        services.storage.clone(),
        services.resources_root.clone(),
        services.host_audio.clone(),
        Some(light),
    )
}

fn give_song(session: &super::PerformSession, deck: u8) {
    let (run, load) = {
        let state = session.shared.lock();
        (state.run, state.decks[&deck].load)
    };
    let job = super::deck_media::Job {
        run,
        deck,
        load,
        url: String::new(),
        urgent: false,
        files: Default::default(),
    };
    let media = super::deck_media::DeckMedia {
        audio: "/songs/song.mp3".into(),
        hash: "song".into(),
        beats: Some(grid()),
    };
    session.shared.media_ready(&job, Arc::new(media), None);
}

async fn playing_until(
    services: &AppServices,
    rkbx: &Rkbx,
    ready: impl Fn((f32, [f32; 3]), (f32, [f32; 3])) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut position = 30.0;
    loop {
        rkbx.send("/0/time", OscType::Float(position));
        position += 0.01;
        let heads = (head(services, "left"), head(services, "right"));
        if ready(heads.0, heads.1) {
            return;
        }
        assert!(Instant::now() < deadline, "never lit so: {heads:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn lit_deck(
    services: &AppServices,
    venue: &str,
    light: Arc<FakeLight>,
) -> (super::PerformSession, Rkbx) {
    let session = lit_session(services, light.clone());
    let rkbx = Rkbx::on(&session, venue).await;
    rkbx.load(0, "Nobody", "Nothing", 120.0);
    let state = until_on(&session, |state| {
        state
            .decks
            .first()
            .is_some_and(|deck| deck.track == DeckMatch::Unmatched)
    })
    .await;
    assert!(
        matches!(state.decks[0].light, LightStatus::Failed { .. }),
        "no song yet, and the deck says so: {:?}",
        state.decks[0].light
    );
    give_song(&session, 1);
    if !light.streaming {
        until_on(&session, |state| state.decks[0].light == LightStatus::Ready).await;
    }
    playing_until(services, &rkbx, |left, right| {
        left.0 > 0. && near(left.1, RED) && right.0 > 0. && near(right.1, RED)
    })
    .await;
    (session, rkbx)
}

#[tokio::test]
async fn a_deck_with_no_score_plays_light_made_from_its_song() {
    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let light = Arc::new(FakeLight::default());
    let (_session, _rkbx) = lit_deck(&services, &venue, light.clone()).await;

    let asked = light.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    let ((deck, request), grid) = (&asked[0], grid());
    assert_eq!(*deck, 1);
    assert_eq!(request.model, None, "a worker with no models names none");
    assert_eq!(
        (request.hash.as_str(), &request.grid.beats),
        ("song", &grid.beats)
    );
    let fixtures: std::collections::BTreeSet<&str> = request
        .cells
        .iter()
        .map(|(id, _)| id.split(':').next().unwrap())
        .collect();
    assert_eq!(
        fixtures,
        ["left", "right"].into(),
        "every head, keyed by fixture"
    );
}

#[tokio::test]
async fn a_deck_lights_from_its_first_clips_while_the_rest_are_made() {
    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let light = Arc::new(FakeLight {
        streaming: true,
        ..Default::default()
    });
    let (session, _rkbx) = lit_deck(&services, &venue, light).await;
    assert!(
        matches!(session.state().decks[0].light, LightStatus::Making { .. }),
        "lit red while the light is still being made"
    );
}

/// Give the library's "Strobe" a grid and a score in `venue` that lights
/// every head blue.
async fn blue_score(services: &AppServices, venue: &str) {
    let uid: Option<String> = sqlx::query_scalar("SELECT uid FROM venues WHERE id = ?")
        .bind(venue)
        .fetch_one(&services.db.0)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO track_beats (id, track_id, uid, beats_json, downbeats_json, bpm, beats_per_bar)
         VALUES ('beats', 'track', ?, ?, '[0.0]', 120.0, 4)",
    )
    .bind(&uid)
    .bind(json!(grid().beats).to_string())
    .execute(&services.db.0)
    .await
    .unwrap();
    let score = dispatch(
        services,
        "create_score",
        &json!({ "trackId": "track", "venueId": venue, "name": "Blue" }),
    )
    .await
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let graph = json!({"version": 5, "nodes": {
        "color1": {"kind": "color", "inputs": {"color": [0.0, 0.0, 1.0]}}}});
    sqlx::query(
        "INSERT INTO clips (id, uid, score_id, name, graph, graph_json, start, duration, seed,
                            selection_json, blend_mode)
         VALUES ('clip', ?, ?, 'Blue', '', ?, 0, 400, '1', '{\"all\":true}', 'replace')",
    )
    .bind(&uid)
    .bind(&score)
    .bind(graph.to_string())
    .execute(&services.db.0)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_score_wins_over_light() {
    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    blue_score(&services, &venue).await;
    let light = Arc::new(FakeLight::default());
    let (session, rkbx) = lit_deck(&services, &venue, light.clone()).await;

    // Someone picks the library's track, which has a score here.
    let run = session.shared.lock().run;
    super::Shared::pin(&session.shared, run, 1, Some("track".into())).unwrap();
    until_on(&session, |state| {
        matches!(
            state.decks[0].track,
            DeckMatch::Matched {
                has_score: true,
                ..
            }
        )
    })
    .await;
    playing_until(&services, &rkbx, |left, right| {
        left.0 > 0. && near(left.1, BLUE) && right.0 > 0. && near(right.1, BLUE)
    })
    .await;
    assert_eq!(light.asked.lock().unwrap().len(), 1, "and no more light");
}

#[tokio::test]
async fn loading_another_song_clears_the_light() {
    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let light = Arc::new(FakeLight::default());
    let (session, rkbx) = lit_deck(&services, &venue, light.clone()).await;

    rkbx.load(0, "Another", "Someone", 120.0);
    until_on(&session, |state| {
        state.decks[0].title == "Another" && state.decks[0].light == LightStatus::Off
    })
    .await;
    playing_until(&services, &rkbx, |left, right| {
        left.0 == 0. && right.0 == 0.
    })
    .await;
    assert!(
        light.forgot.lock().unwrap().contains(&1),
        "what it asked for the last song is dropped"
    );
}

#[tokio::test]
async fn another_model_lights_the_lit_deck_again_and_leaves_a_scored_one() {
    use crate::models::perform::LightModels;

    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    blue_score(&services, &venue).await;
    let light = Arc::new(FakeLight {
        models: vec!["10000".into(), "40000".into()],
        ..Default::default()
    });
    let (session, rkbx) = lit_deck(&services, &venue, light.clone()).await;
    // Deck 2 plays the library's "Strobe", which has a score here, and has
    // its song too.
    rkbx.load(1, "Strobe", "deadmau5", 120.0);
    let scored = |state: &PerformState| {
        state.decks.iter().any(|deck| {
            deck.id == 2
                && matches!(
                    deck.track,
                    DeckMatch::Matched {
                        has_score: true,
                        ..
                    }
                )
        })
    };
    until_on(&session, scored).await;
    give_song(&session, 2);
    let asked = |light: &FakeLight| -> Vec<(u8, Option<String>)> {
        let asked = light.asked.lock().unwrap();
        asked
            .iter()
            .map(|(deck, r)| (*deck, r.model.clone()))
            .collect()
    };
    assert_eq!(asked(&light), [(1, Some("40000".into()))], "the newest");
    assert_eq!(
        session.state().light_models,
        Some(LightModels {
            models: vec!["10000".into(), "40000".into()],
            chosen: Some("40000".into()),
            ..Default::default()
        })
    );

    session.choose_light_model("10000").unwrap();
    let state = session.state();
    assert!(
        matches!(state.decks[0].light, LightStatus::Making { .. }),
        "{:?}",
        state.decks[0].light
    );
    assert_eq!(state.light_models.unwrap().chosen.as_deref(), Some("10000"));
    let state = until_on(&session, |state| state.decks[0].light == LightStatus::Ready).await;
    assert_eq!(
        asked(&light),
        [(1, Some("40000".into())), (1, Some("10000".into()))],
        "deck 2 asked nothing"
    );
    assert!(scored(&state) && state.decks[1].light == LightStatus::Off);
    assert!(session.choose_light_model("99").is_err(), "no such model");
}

#[tokio::test]
async fn a_style_changes_a_playing_deck_from_its_next_bar() {
    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let light = Arc::new(FakeLight::default());
    // Playing about beat 60: 30 s in, at two beats a second.
    let (session, rkbx) = lit_deck(&services, &venue, light.clone()).await;
    let style = LightStyle {
        sliders: Some(vec![0.5]),
        radius: 1.,
        ..Default::default()
    };
    session.style_light(Some(style.clone()));
    until_on(&session, |state| state.decks[0].light == LightStatus::Ready).await;
    assert_eq!(
        session.state().light_models.unwrap().style,
        Some(style.clone())
    );
    let starts = || -> Vec<(String, f64)> {
        let state = session.shared.lock();
        let clips = state.decks[&1].made.score().clips;
        clips
            .into_values()
            .map(|clip| (clip.name, clip.start))
            .collect()
    };
    let made = starts();
    assert_eq!(made[0], ("red".into(), 0.), "what has played stays");
    let (name, next_bar) = &made[1];
    assert!(
        name == "restyled" && (60. ..=72.).contains(next_bar),
        "{made:?}"
    );
    playing_until(&services, &rkbx, |left, right| {
        left.0 > 0. && near(left.1, BLUE) && right.0 > 0. && near(right.1, BLUE)
    })
    .await;

    // The next song is lit in it from the start.
    rkbx.load(1, "Another", "Someone", 120.0);
    until_on(&session, |state| {
        state.decks.len() == 2 && state.decks[1].track == DeckMatch::Unmatched
    })
    .await;
    give_song(&session, 2);
    until_on(&session, |state| state.decks[1].light == LightStatus::Ready).await;
    let asked = light.asked.lock().unwrap();
    let styles: Vec<_> = asked
        .iter()
        .map(|(deck, r)| (*deck, r.style.clone()))
        .collect();
    assert_eq!(styles, [(1, None), (2, Some(style))]);
}

/// Light made again takes the place of what it is made for, and what was
/// there plays on until the new light gets to it.
#[test]
fn new_light_replaces_the_old_bar_by_bar() {
    let bars = |name: &str, from: u32, to: u32| -> Clips {
        (from..to)
            .flat_map(|bar| wash_clips(&format!("{name}{bar}"), RED, f64::from(bar * 4)))
            .collect()
    };
    let mut made = super::Made::default();
    for bar in 0..4 {
        let from = f64::from(bar * 4);
        made.take(bars("a", bar, bar + 1), from, from + 4.);
    }
    let names = |made: &super::Made| -> Vec<String> {
        let mut clips: Vec<_> = made.score().clips.into_values().collect();
        clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        clips.into_iter().map(|clip| clip.name).collect()
    };
    assert_eq!(names(&made), ["a0", "a1", "a2", "a3"]);
    made.take(bars("b", 1, 2), 4., 8.);
    assert_eq!(names(&made), ["a0", "b1", "a2", "a3"]);
    made.take(bars("b", 2, 3), 8., 12.);
    made.take(bars("c", 1, 2), 4., 8.);
    assert_eq!(names(&made), ["a0", "c1", "b2", "a3"], "and once more");
}

#[tokio::test]
async fn a_perform_pattern_draws_over_a_light_deck() {
    use crate::render_engine::{Built, PerformDeckInput, SceneTarget};

    let (_dir, services, venue) = library().await;
    two_groups(&services, &venue).await;
    let mut access = crate::database::local::venue_access::VenueAccess::<
        crate::database::local::venue_access::Read,
    >::read(
        &services.db.0,
        crate::database::local::venue_access::VenueResource::Venue(&venue),
    )
    .await
    .unwrap();
    let made = crate::services::graph_scores::prepare_deck_scene(
        &mut access,
        &services.resources_root,
        &services.storage,
        &services.controls,
        &grid(),
        std::path::Path::new("/songs/song.mp3"),
        "song",
        &luma_patterns::Score { clips: red_clips() },
    )
    .await
    .unwrap();
    drop(access);
    let engine = &services.render_engine;
    let update = engine.begin_scene_update(SceneTarget::Deck(1));
    engine.finish_update(update, Built::Made(made));
    engine.set_perform_deck_states(vec![PerformDeckInput {
        deck_id: 1,
        clock: super::clock::DeckClock::running(30.0, Instant::now(), 1.0),
        volume: 1.0,
    }]);

    let pattern = wash("wash");
    open_on_groups(&services, &venue, &pattern, Vec::new()).await;
    lit_until(&services, |left, right| {
        left.0 > 0. && near(left.1, RED) && right.0 > 0. && near(right.1, RED)
    })
    .await;

    // The wash on left: white over the deck's red there, red elsewhere.
    tap(&services, &crate::controls::perform::cell("cell-0"));
    tap(
        &services,
        &crate::controls::perform::pad(&pattern).expect("a pad"),
    );
    lit_until(&services, |left, right| {
        near(left.1, WHITE) && right.0 > 0. && near(right.1, RED)
    })
    .await;
}

#[tokio::test]
async fn with_no_light_model_an_unscored_deck_says_so_and_offers_none() {
    let (_dir, services, venue) = library().await;
    let session = super::PerformSession::new(
        services.render_engine.clone(),
        services.controls.clone(),
        services.db.0.clone(),
        services.storage.clone(),
        services.resources_root.clone(),
        services.host_audio.clone(),
        None,
    );
    let rkbx = Rkbx::on(&session, &venue).await;
    rkbx.load(0, "Nobody", "Nothing", 120.0);
    let state = until_on(&session, |state| {
        state
            .decks
            .first()
            .is_some_and(|deck| deck.track == DeckMatch::Unmatched)
    })
    .await;
    assert_eq!(state.decks[0].light, LightStatus::Unavailable);
    assert_eq!(state.light_models, None, "no worker, nothing to pick");
}
