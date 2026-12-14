//! Philips Hue: pairing with bridges, which lamp is each Hue light, and
//! turning the stream on.
//!
//! Pairing and routes are database facts, so like DMX routing they work on a
//! host with no `OutputHub`. Only the switch needs the hub.

use std::time::Duration;

use crate::database::local::{hue as bridges_db, outputs};
use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::models::distribute::DistributeLayout;
use crate::models::fixtures::{HUE_LIGHT_MODE, HUE_LIGHT_PATH};
use crate::models::hue::{HueBridge, HueLight, HueOutput, HueRoute};
use crate::output::hue::{self, Bridge, Clip, PairError};

/// How long the network is given to answer when bridges are listed.
const DISCOVER: Duration = Duration::from_millis(1500);

/// Every bridge this machine is paired with and, with `search`, every other
/// one on the network, which takes a moment to answer. A paired bridge
/// found at a new address is moved there.
pub async fn list_hue_bridges(
    services: &AppServices,
    search: bool,
) -> Result<Vec<HueBridge>, CommandError> {
    let found = if search {
        tokio::task::spawn_blocking(|| hue::discover(DISCOVER))
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let pool = &services.db.0;
    let mut moved = false;
    for bridge in &found {
        moved |= bridges_db::moved(pool, &bridge.id, &bridge.address).await?;
    }
    if moved {
        republish(services).await?;
    }
    let mut listed: Vec<HueBridge> = bridges_db::bridges(pool)
        .await?
        .into_iter()
        .map(|paired| HueBridge {
            found: found.iter().any(|f| f.id == paired.id),
            id: paired.id,
            name: paired.name,
            address: paired.address,
            paired: true,
        })
        .collect();
    for bridge in found {
        if listed.iter().all(|paired| paired.id != bridge.id) {
            listed.push(HueBridge {
                id: bridge.id,
                name: bridge.name,
                address: bridge.address,
                paired: false,
                found: true,
            });
        }
    }
    Ok(listed)
}

/// Pair with the bridge at `address`, whose link button was pressed in the
/// last half minute, and keep its keys. Pairing again replaces them.
pub async fn pair_hue_bridge(
    services: &AppServices,
    address: String,
) -> Result<HueBridge, CommandError> {
    let address = address.trim().to_owned();
    let (id, name) = hue::identify(&address)
        .await
        .map_err(CommandError::NotFound)?;
    let (username, client_key) = hue::pair(&address).await.map_err(|error| match error {
        PairError::NotPressed => CommandError::Invalid(
            "Press the round button on the Hue bridge, then pair again within half a minute".into(),
        ),
        PairError::Other(why) => CommandError::Internal(why),
    })?;
    let bridge = Bridge {
        id,
        name,
        address,
        username,
        client_key,
    };
    bridges_db::pair(&services.db.0, &bridge).await?;
    republish(services).await?;
    Ok(HueBridge {
        id: bridge.id,
        name: bridge.name,
        address: bridge.address,
        paired: true,
        found: true,
    })
}

pub async fn forget_hue_bridge(
    services: &AppServices,
    bridge_id: String,
) -> Result<(), CommandError> {
    bridges_db::forget(&services.db.0, &bridge_id).await?;
    republish(services).await
}

pub async fn list_hue_lights(
    services: &AppServices,
    bridge_id: String,
) -> Result<Vec<HueLight>, CommandError> {
    let bridge = paired(services, &bridge_id).await?;
    Ok(Clip::new(&bridge)?.lights().await?)
}

async fn paired(services: &AppServices, bridge_id: &str) -> Result<Bridge, CommandError> {
    bridges_db::bridges(&services.db.0)
        .await?
        .into_iter()
        .find(|bridge| bridge.id == bridge_id)
        .ok_or_else(|| CommandError::NotFound("This machine is not paired with that bridge".into()))
}

/// How far from the middle of the room a lamp at the edge of a Hue area is
/// put, metres, and how high one at its top. A Hue area is a box from −1 to
/// 1 with no size, so this is a room to start from; lamps are moved on the
/// stage like any fixture.
const ROOM_M: f64 = 2.5;
const CEILING_M: f64 = 2.4;

/// Make a Hue light in `venue_id` for every lamp of a paired bridge that no
/// fixture of the venue is yet, named for the lamp and standing where the
/// Hue app has it, or in a row when it has it nowhere. How many were made.
pub async fn add_hue_lights(
    services: &AppServices,
    venue_id: String,
    bridge_id: String,
) -> Result<usize, CommandError> {
    let bridge = paired(services, &bridge_id).await?;
    let clip = Clip::new(&bridge)?;
    let lights = clip.lights().await?;
    let places = clip.places().await?;
    put_lights(services, venue_id, bridge_id, &lights, &places).await
}

async fn put_lights(
    services: &AppServices,
    venue_id: String,
    bridge_id: String,
    lights: &[HueLight],
    places: &[(String, [f64; 3])],
) -> Result<usize, CommandError> {
    let pool = &services.db.0;
    let in_venue: Vec<String> =
        crate::dispatch::handlers::fixtures::get_patched_fixtures(services, venue_id.clone())
            .await?
            .into_iter()
            .map(|fixture| fixture.id)
            .collect();
    let taken: Vec<String> = outputs::hue_routes(pool)
        .await?
        .into_iter()
        .filter(|route| route.bridge_id == bridge_id && in_venue.contains(&route.fixture_id))
        .map(|route| route.light_id)
        .collect();
    let new: Vec<&HueLight> = lights
        .iter()
        .filter(|light| !taken.contains(&light.id))
        .collect();
    let unplaced = new
        .iter()
        .filter(|light| places.iter().all(|(placed, _)| *placed != light.id))
        .count();
    let mut in_row = 0;
    for light in &new {
        let layout = match places.iter().find(|(placed, _)| *placed == light.id) {
            Some((_, [x, y, z])) => DistributeLayout::Point {
                u: x * ROOM_M,
                v: y * ROOM_M,
                trim: (z + 1.) / 2. * CEILING_M,
            },
            None => {
                in_row += 1;
                DistributeLayout::Point {
                    u: f64::from(in_row) - (unplaced as f64 + 1.) / 2.,
                    v: 0.,
                    trim: 0.,
                }
            }
        };
        let report = crate::dispatch::handlers::distribute::distribute(
            services,
            venue_id.clone(),
            None,
            Some("floor".into()),
            HUE_LIGHT_PATH.into(),
            HUE_LIGHT_MODE.into(),
            1,
            layout,
            Some(light.name.clone()),
        )
        .await?;
        let fixture = report.fixtures.first().ok_or_else(|| {
            CommandError::Internal(format!("{} could not be put in the venue", light.name))
        })?;
        outputs::bind_hue(
            pool,
            &HueRoute {
                fixture_id: fixture.id.clone(),
                bridge_id: bridge_id.clone(),
                light_id: light.id.clone(),
                light_name: Some(light.name.clone()),
                played: true,
            },
        )
        .await
        .map_err(CommandError::Internal)?;
    }
    republish(services).await?;
    Ok(new.len())
}

pub async fn list_hue_routes(services: &AppServices) -> Result<Vec<HueRoute>, CommandError> {
    Ok(outputs::hue_routes(&services.db.0).await?)
}

/// Make a Hue light the lamp `light_id` of a paired bridge, in place of
/// whichever it was. Another fixture of the same venue that was that lamp
/// is unbound.
pub async fn bind_hue_route(
    services: &AppServices,
    fixture_id: String,
    bridge_id: String,
    light_id: String,
    light_name: Option<String>,
) -> Result<(), CommandError> {
    paired(services, &bridge_id).await?;
    outputs::bind_hue(
        &services.db.0,
        &HueRoute {
            fixture_id,
            bridge_id,
            light_id,
            light_name,
            played: true,
        },
    )
    .await
    .map_err(CommandError::Invalid)?;
    republish(services).await
}

/// Have a Hue light's bridge play its lamp, or with `played` false leave
/// the lamp to the room: the light keeps its lamp and its place. A bridge
/// plays ten lamps at once, and an eleventh is refused.
pub async fn set_hue_played(
    services: &AppServices,
    fixture_id: String,
    played: bool,
) -> Result<(), CommandError> {
    outputs::set_hue_played(&services.db.0, &fixture_id, played)
        .await
        .map_err(CommandError::Invalid)?;
    republish(services).await
}

pub async fn unbind_hue_route(
    services: &AppServices,
    fixture_id: String,
) -> Result<(), CommandError> {
    outputs::unbind_fixture(&services.db.0, &fixture_id).await?;
    republish(services).await
}

/// Push the bridges and the routes into the hub, so the driver never reads
/// the database.
async fn republish(services: &AppServices) -> Result<(), CommandError> {
    if let Some(output) = services.output.as_deref() {
        let pool = &services.db.0;
        output.set_hue(
            bridges_db::bridges(pool).await?,
            outputs::hue_routes(pool).await?,
        );
    }
    Ok(())
}

fn hub(services: &AppServices) -> Result<&crate::output::OutputHub, CommandError> {
    services
        .output
        .as_deref()
        .ok_or_else(|| CommandError::NotFound("Hue output is not running on this host".into()))
}

/// Point a Hue light out in the room: its lamp blinks white for a moment,
/// as light Luma streams, so it shows only while Hue output is on.
pub async fn blink_hue_light(
    services: &AppServices,
    fixture_id: String,
) -> Result<(), CommandError> {
    hub(services)?.blink_hue(&fixture_id);
    Ok(())
}

pub async fn get_hue_output(services: &AppServices) -> Result<HueOutput, CommandError> {
    Ok(hub(services)?.hue_output())
}

/// Turn Hue output on or off. On, the venue's lamps follow Luma and ignore
/// the Hue app; off, they go back to what they were. It is off at every
/// launch.
pub async fn set_hue_output(services: &AppServices, on: bool) -> Result<HueOutput, CommandError> {
    let hub = hub(services)?;
    hub.set_hue_output(on);
    Ok(hub.hue_output())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::dispatch::dispatch;
    use crate::models::fixtures::LASER_PROJECTOR_PATH;

    async fn run(services: &AppServices, command: &str, args: Value) -> Value {
        dispatch(services, command, &args)
            .await
            .unwrap_or_else(|error| panic!("{command}: {error}"))
    }

    async fn venue(
        services: &AppServices,
        name: &str,
        path: &str,
        mode: &str,
        count: usize,
    ) -> (String, Vec<String>) {
        let venue = run(
            services,
            "create_venue",
            json!({ "name": name, "description": null }),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let deck = run(
            services,
            "place_free",
            json!({
                "venueId": venue, "kind": "stage",
                "catalogRef": "stage_lab/stage_praticavel_2x1x1.glb", "label": null,
                "surfaceNodeId": null, "surfaceSocket": null, "mySocket": "bottom",
                "u": 0.0, "v": 0.0, "yaw": null, "trim": null,
            }),
        )
        .await["nodeId"]
            .as_str()
            .unwrap()
            .to_owned();
        let truss = run(
            services,
            "attach",
            json!({
                "venueId": venue, "kind": "run", "catalogRef": "truss/straight", "label": null,
                "parentId": deck, "mySocket": "end_a", "theirSocket": "corner_fl",
                "yaw": null, "params": { "span": 4.0 },
            }),
        )
        .await["nodeId"]
            .as_str()
            .unwrap()
            .to_owned();
        let report = run(
            services,
            "distribute",
            json!({
                "venueId": venue, "hostNodeId": truss, "hostSocket": "face_-y",
                "fixturePath": path, "modeName": mode, "count": count,
                "layout": { "kind": "even" }, "labelPrefix": null,
            }),
        )
        .await;
        assert_eq!(report["refusal"], json!(null), "{report}");
        let fixtures = report["fixtures"]
            .as_array()
            .unwrap()
            .iter()
            .map(|fixture| {
                // Nothing a bridge or a DAC plays takes a DMX address.
                assert_eq!(fixture["address"], json!(null), "{fixture}");
                fixture["id"].as_str().unwrap().to_owned()
            })
            .collect();
        (venue, fixtures)
    }

    async fn services() -> (tempfile::TempDir, AppServices) {
        let directory = tempfile::tempdir().unwrap();
        let resources_root = crate::resources::source_resources_root().expect("the shipped bundle");
        let services = crate::test_support::signed_in(directory.path(), resources_root).await;
        // As a bridge is kept once its button was pressed.
        bridges_db::pair(
            &services.db.0,
            &Bridge {
                id: "bridge".into(),
                name: "Hue Bridge".into(),
                address: "192.0.2.1".into(),
                username: "user".into(),
                client_key: "00".into(),
            },
        )
        .await
        .unwrap();
        (directory, services)
    }

    async fn bind(services: &AppServices, fixture: &str, light: &str) -> Result<(), CommandError> {
        bind_hue_route(
            services,
            fixture.to_owned(),
            "bridge".into(),
            light.to_owned(),
            Some(format!("Lamp {light}")),
        )
        .await
    }

    async fn lamps(services: &AppServices, fixtures: &[String]) -> Vec<Option<String>> {
        let routes = list_hue_routes(services).await.unwrap();
        fixtures
            .iter()
            .map(|fixture| {
                routes
                    .iter()
                    .find(|route| route.fixture_id == *fixture)
                    .map(|route| route.light_id.clone())
            })
            .collect()
    }

    /// A lamp is one fixture of a venue, and a fixture is one lamp: binding
    /// takes the lamp from its venue's other fixture, and leaves it to a
    /// fixture of another venue drawn of the same room.
    #[tokio::test]
    async fn a_lamp_is_one_fixture_of_a_venue() {
        let (_directory, services) = services().await;
        let (_, room) = venue(&services, "Room", HUE_LIGHT_PATH, HUE_LIGHT_MODE, 2).await;
        let (_, copy) = venue(&services, "Room again", HUE_LIGHT_PATH, HUE_LIGHT_MODE, 1).await;

        bind(&services, &room[0], "sofa").await.unwrap();
        bind(&services, &copy[0], "sofa").await.unwrap();
        assert_eq!(lamps(&services, &room).await, [Some("sofa".into()), None]);
        assert_eq!(lamps(&services, &copy).await, [Some("sofa".into())]);

        bind(&services, &room[1], "sofa").await.unwrap();
        assert_eq!(lamps(&services, &room).await, [None, Some("sofa".into())]);
        assert_eq!(lamps(&services, &copy).await, [Some("sofa".into())]);

        bind(&services, &room[1], "desk").await.unwrap();
        assert_eq!(lamps(&services, &room).await, [None, Some("desk".into())]);

        unbind_hue_route(&services, room[1].clone()).await.unwrap();
        assert_eq!(lamps(&services, &room).await, [None, None]);
    }

    /// Every lamp of a bridge becomes a Hue light of the venue once: named
    /// for it, bound to it, where the Hue app has it, and with no DMX
    /// address. Asking again adds only what is new.
    #[tokio::test]
    async fn a_bridges_lamps_become_the_venues_lights_once() {
        let (_directory, services) = services().await;
        let (room, already) = venue(&services, "Room", HUE_LIGHT_PATH, HUE_LIGHT_MODE, 1).await;
        bind(&services, &already[0], "sofa").await.unwrap();
        let lamp = |id: &str, name: &str| HueLight {
            id: id.into(),
            name: name.into(),
            cells: 1,
        };
        let lights = [
            lamp("sofa", "Sofa"),
            lamp("desk", "Desk"),
            lamp("shelf", "Shelf"),
        ];
        let places = [("desk".to_owned(), [1.0, -1.0, 0.0])];

        let add = || put_lights(&services, room.clone(), "bridge".into(), &lights, &places);
        assert_eq!(add().await.unwrap(), 2, "the sofa is a light already");
        assert_eq!(add().await.unwrap(), 0);

        let patch = run(
            &services,
            "get_patched_fixtures",
            json!({ "venueId": room }),
        )
        .await;
        let patch = patch.as_array().unwrap();
        assert_eq!(patch.len(), 3);
        let routes = list_hue_routes(&services).await.unwrap();
        for (light, name) in [("desk", "Desk"), ("shelf", "Shelf")] {
            let route = routes.iter().find(|r| r.light_id == light).expect(light);
            let fixture = patch
                .iter()
                .find(|f| f["id"] == route.fixture_id.as_str())
                .unwrap();
            let label = fixture["label"].as_str().unwrap();
            assert!(label.starts_with(name), "{label}");
            assert_eq!(fixture["fixturePath"], HUE_LIGHT_PATH);
        }
        // The desk lamp stands where the bridge has it and the shelf lamp
        // does not stand on it.
        let cells = crate::eval::context::resolve_primitive_ids(
            &services.db.0,
            &room,
            &services.resources_root,
        )
        .await;
        let at = |light: &str| {
            let fixture = &routes
                .iter()
                .find(|r| r.light_id == light)
                .unwrap()
                .fixture_id;
            cells
                .iter()
                .find(|(id, _)| *id == format!("{fixture}:0"))
                .unwrap()
                .1
        };
        assert!(
            (at("desk")[0] - ROOM_M as f32).abs() < 0.01,
            "{:?}",
            at("desk")
        );
        assert!((at("desk")[1] - at("shelf")[1]).abs() > 1.0);
    }

    /// A bridge plays ten lamps of a venue: an eleventh light gets its lamp
    /// and is not played, and cannot be turned on until another is turned
    /// off. Turning one off keeps its lamp.
    #[tokio::test]
    async fn a_bridge_plays_ten_lamps_of_a_venue_and_no_more() {
        use crate::models::hue::AREA_LAMPS;
        let (_directory, services) = services().await;
        let (_, lights) = venue(
            &services,
            "Room",
            HUE_LIGHT_PATH,
            HUE_LIGHT_MODE,
            AREA_LAMPS + 1,
        )
        .await;
        for (i, light) in lights.iter().enumerate() {
            bind(&services, light, &format!("lamp-{i}")).await.unwrap();
        }
        let played = || async {
            let routes = list_hue_routes(&services).await.unwrap();
            lights
                .iter()
                .map(|light| {
                    routes
                        .iter()
                        .find(|r| r.fixture_id == *light)
                        .unwrap()
                        .played
                })
                .collect::<Vec<bool>>()
        };
        let last = lights.last().unwrap().clone();
        assert_eq!(played().await.iter().filter(|on| **on).count(), AREA_LAMPS);
        assert!(!played().await[AREA_LAMPS], "the eleventh is not played");

        let refused = set_hue_played(&services, last.clone(), true)
            .await
            .unwrap_err();
        assert!(matches!(refused, CommandError::Invalid(_)), "{refused}");

        set_hue_played(&services, lights[0].clone(), false)
            .await
            .unwrap();
        set_hue_played(&services, last.clone(), true).await.unwrap();
        let now = played().await;
        assert!(!now[0] && now[AREA_LAMPS]);
        assert_eq!(now.iter().filter(|on| **on).count(), AREA_LAMPS);
        // Off, the light is still that lamp; and giving it another keeps it off.
        assert_eq!(
            lamps(&services, &lights[..1]).await,
            [Some("lamp-0".into())]
        );
        bind(&services, &lights[0], "another").await.unwrap();
        assert!(!played().await[0]);
        // A light with no lamp has nothing to play.
        unbind_hue_route(&services, last.clone()).await.unwrap();
        assert!(set_hue_played(&services, last, false).await.is_err());
    }

    /// Only a Hue light is a lamp, and only of a bridge this machine holds
    /// the keys of; forgetting the bridge forgets its lamps.
    #[tokio::test]
    async fn a_lamp_is_bound_to_a_hue_light_of_a_paired_bridge() {
        let (_directory, services) = services().await;
        let (_, lights) = venue(&services, "Room", HUE_LIGHT_PATH, HUE_LIGHT_MODE, 1).await;
        let (_, lasers) = venue(&services, "Club", LASER_PROJECTOR_PATH, "ILDA", 1).await;

        let refused = bind(&services, &lasers[0], "sofa").await.unwrap_err();
        assert!(matches!(refused, CommandError::Invalid(_)), "{refused}");
        let unpaired = bind_hue_route(
            &services,
            lights[0].clone(),
            "another".into(),
            "sofa".into(),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(unpaired, CommandError::NotFound(_)), "{unpaired}");
        assert_eq!(lamps(&services, &lights).await, [None]);

        bind(&services, &lights[0], "sofa").await.unwrap();
        forget_hue_bridge(&services, "bridge".into()).await.unwrap();
        assert_eq!(lamps(&services, &lights).await, [None]);
        assert!(bind(&services, &lights[0], "sofa").await.is_err());
    }
}
