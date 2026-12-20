use std::collections::HashMap;
use std::future::Future;

use luma_lib::dispatch::handlers;
use luma_lib::laser::{LaserRig, Window};
use luma_lib::models::fixtures::{FixtureDefinition, PatchedFixture};
use luma_lib::models::groups::FixtureGroupNode;
use luma_lib::models::hue::{HueBridge, HueLight, HueOutput, HueRoute};
use luma_lib::models::lasers::{LaserDevice, LaserOutput, LaserRoute};
use luma_lib::models::patch::{
    AutoPatchReport, DmxRoute, NetworkInterface, OutputDevice, OutputHealth, OutputPort,
    UniverseCell,
};
use luma_scene::patch::BlockId;

use super::{Library, LibraryError, refused};

impl Library {
    /// One method for the same reason [`Self::venue_rig`] is one: these are
    /// only meaningful together — a patch list with no group tree is a table
    /// with a blank column — and a page that orchestrated six calls would
    /// be a page that knew which of them depend on each other.
    pub fn patch_data(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<Patch, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.task("get_patched_fixtures", |services| async move {
            let fixtures = handlers::fixtures::get_patched_fixtures(&services, venue_id.clone())
                .await
                .map_err(refused("get_patched_fixtures"))?;
            let groups = handlers::groups::list_group_hierarchy(&services, venue_id.clone())
                .await
                .map_err(refused("list_group_hierarchy"))?;
            let usage =
                match handlers::group_references::venue_group_usage(&services, venue_id.clone())
                    .await
                    .map_err(refused("venue_group_usage"))
                {
                    Ok(usage) => Some(usage),
                    Err(error) => {
                        log::warn!("could not check which groups the scores use: {error}");
                        None
                    }
                };
            let universes = handlers::fixtures::universes_in_use(&services, venue_id.clone())
                .await
                .map_err(refused("universes_in_use"))?;
            let mut occupancy = std::collections::BTreeMap::new();
            for universe in &universes {
                let cells = handlers::fixtures::universe_occupancy(
                    &services,
                    venue_id.clone(),
                    i64::from(*universe),
                )
                .await
                .map_err(refused("universe_occupancy"))?;
                occupancy.insert(*universe, cells);
            }
            let routes = handlers::output::list_routes(&services)
                .await
                .map_err(refused("list_routes"))?;
            let mut definitions = HashMap::new();
            for path in fixtures
                .iter()
                .map(|f| f.fixture_path.clone())
                .collect::<std::collections::BTreeSet<_>>()
            {
                // A venue outliving its bundle leaves that fixture without a
                // mode list rather than taking the page down — same contract
                // as `venue_rig`.
                if let Ok(def) =
                    handlers::fixtures::get_fixture_definition(&services, path.clone()).await
                {
                    definitions.insert(path, def);
                }
            }
            let lasers = Lasers {
                rig: handlers::lasers::get_laser_rig(&services, venue_id.clone())
                    .await
                    .map_err(refused("get_laser_rig"))?,
                routes: handlers::output::list_laser_routes(&services)
                    .await
                    .map_err(refused("list_laser_routes"))?,
                // A host with no physical output sees no DAC and has no
                // switch to show.
                devices: handlers::output::list_laser_devices(&services)
                    .await
                    .unwrap_or_default(),
                output: handlers::output::get_laser_output(&services).await.ok(),
            };
            let hue = Hue {
                routes: handlers::hue::list_hue_routes(&services)
                    .await
                    .map_err(refused("list_hue_routes"))?,
                // The paired ones only: asking the network takes a moment,
                // and the Hue view does that when it is shown.
                bridges: handlers::hue::list_hue_bridges(&services, false)
                    .await
                    .map_err(refused("list_hue_bridges"))?,
                output: handlers::hue::get_hue_output(&services).await.ok(),
            };
            Ok(Patch {
                fixtures,
                definitions,
                groups,
                usage,
                universes,
                occupancy,
                routes,
                lasers,
                hue,
            })
        })
    }

    pub fn universe_occupancy(
        &self,
        venue_id: &str,
        universe: u16,
    ) -> impl Future<Output = Result<Vec<UniverseCell>, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("universe_occupancy", move |services| async move {
            handlers::fixtures::universe_occupancy(&services, venue_id, i64::from(universe)).await
        })
    }

    /// `block` is one the fixture has: an ordinary one's only address is at
    /// DMX break 0.
    pub fn set_fixture_address(
        &self,
        venue_id: &str,
        block: &BlockId,
        universe: i64,
        address: i64,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, block) = (venue_id.to_owned(), block.clone());
        self.call("set_fixture_address", move |services| async move {
            handlers::fixtures::set_fixture_address(
                &services,
                venue_id,
                block.fixture,
                universe,
                address,
                Some(block.dmx_break),
            )
            .await
        })
    }

    /// `allow_move` off asks whether the new width fits where it stands; the
    /// refusal is the question the page puts to the human, and calling again
    /// with it on is the answer.
    pub fn set_fixture_mode(
        &self,
        venue_id: &str,
        id: &str,
        mode_name: &str,
        allow_move: bool,
    ) -> impl Future<Output = Result<PatchedFixture, LibraryError>> + use<> {
        let (venue_id, id, mode_name) = (venue_id.to_owned(), id.to_owned(), mode_name.to_owned());
        self.call("set_fixture_mode", move |services| async move {
            handlers::fixtures::set_fixture_mode(&services, venue_id, id, mode_name, allow_move)
                .await
        })
    }

    pub fn set_address_pinned(
        &self,
        venue_id: &str,
        id: &str,
        pinned: bool,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, id) = (venue_id.to_owned(), id.to_owned());
        self.call("set_address_pinned", move |services| async move {
            handlers::fixtures::set_address_pinned(&services, venue_id, id, pinned).await
        })
    }

    pub fn rename_patched_fixture(
        &self,
        venue_id: &str,
        id: &str,
        label: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (venue_id, id, label) = (venue_id.to_owned(), id.to_owned(), label.to_owned());
        self.call("rename_patched_fixture", |services| async move {
            handlers::fixtures::rename_patched_fixture(&services, venue_id, id, label).await
        })
    }

    pub fn remove_patched_fixtures(
        &self,
        venue_id: &str,
        ids: Vec<String>,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("remove_patched_fixtures", |services| async move {
            handlers::fixtures::remove_patched_fixtures(&services, venue_id, ids).await
        })
    }

    pub fn auto_patch(
        &self,
        venue_id: &str,
    ) -> impl Future<Output = Result<AutoPatchReport, LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("auto_patch", |services| async move {
            handlers::fixtures::auto_patch(&services, venue_id).await
        })
    }

    /// Fails on a host with no output at all, which is a state the outputs panel says out loud rather
    /// than drawing as an empty room.
    pub fn output_devices(
        &self,
    ) -> impl Future<Output = Result<Vec<OutputDevice>, LibraryError>> + use<> {
        self.call("list_output_devices", |services| async move {
            handlers::output::list_output_devices(&services).await
        })
    }

    pub fn output_health(
        &self,
    ) -> impl Future<Output = Result<OutputHealth, LibraryError>> + use<> {
        self.call("get_output_health", |services| async move {
            handlers::output::get_output_health(&services).await
        })
    }

    pub fn dmx_routes(&self) -> impl Future<Output = Result<Vec<DmxRoute>, LibraryError>> + use<> {
        self.call("list_routes", |services| async move {
            handlers::output::list_routes(&services).await
        })
    }

    pub fn network_interfaces(
        &self,
    ) -> impl Future<Output = Result<Vec<NetworkInterface>, LibraryError>> + use<> {
        self.call("list_network_interfaces", |services| async move {
            handlers::output::list_network_interfaces(&services).await
        })
    }

    pub fn rescan_outputs(&self) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        self.call("rescan_outputs", |services| async move {
            handlers::output::rescan_outputs(&services).await
        })
    }

    pub fn bind_route(
        &self,
        universe: i64,
        device: &OutputDevice,
        port: &OutputPort,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (device_kind, device_id, port) = (device.kind, device.id.clone(), port.port);
        let (device_name, address) = (Some(device.name.clone()), Some(device.address.clone()));
        self.call("bind_route", move |services| async move {
            handlers::output::bind_route(
                &services,
                universe,
                device_kind,
                device_id,
                port,
                device_name,
                address,
            )
            .await
        })
    }

    /// Takes a moment: the network is given
    /// time to answer.
    pub fn hue_bridges(
        &self,
    ) -> impl Future<Output = Result<(Vec<HueBridge>, HashMap<String, Vec<HueLight>>), LibraryError>>
    + use<> {
        self.call("list_hue_bridges", |services| async move {
            let bridges = handlers::hue::list_hue_bridges(&services, true).await?;
            let mut lights = HashMap::new();
            for bridge in bridges.iter().filter(|bridge| bridge.paired) {
                // A paired bridge that does not answer is listed with no
                // lamps to choose; its row says it was not found.
                if let Ok(found) =
                    handlers::hue::list_hue_lights(&services, bridge.id.clone()).await
                {
                    lights.insert(bridge.id.clone(), found);
                }
            }
            Ok((bridges, lights))
        })
    }

    /// Pair with the bridge at `address`, whose link button was just
    /// pressed.
    pub fn pair_hue_bridge(
        &self,
        address: &str,
    ) -> impl Future<Output = Result<HueBridge, LibraryError>> + use<> {
        let address = address.to_owned();
        self.call("pair_hue_bridge", move |services| async move {
            handlers::hue::pair_hue_bridge(&services, address).await
        })
    }

    pub fn forget_hue_bridge(
        &self,
        bridge: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let bridge = bridge.to_owned();
        self.call("forget_hue_bridge", move |services| async move {
            handlers::hue::forget_hue_bridge(&services, bridge).await
        })
    }

    pub fn add_hue_lights(
        &self,
        venue_id: &str,
        bridge: &str,
    ) -> impl Future<Output = Result<usize, LibraryError>> + use<> {
        let (venue_id, bridge) = (venue_id.to_owned(), bridge.to_owned());
        self.call("add_hue_lights", move |services| async move {
            handlers::hue::add_hue_lights(&services, venue_id, bridge).await
        })
    }

    pub fn bind_hue(
        &self,
        fixture: &str,
        bridge: &str,
        light: &HueLight,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (fixture, bridge, light) = (fixture.to_owned(), bridge.to_owned(), light.clone());
        self.call("bind_hue_route", move |services| async move {
            handlers::hue::bind_hue_route(&services, fixture, bridge, light.id, Some(light.name))
                .await
        })
    }

    pub fn unbind_hue(
        &self,
        fixture: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let fixture = fixture.to_owned();
        self.call("unbind_hue_route", move |services| async move {
            handlers::hue::unbind_hue_route(&services, fixture).await
        })
    }

    pub fn set_hue_played(
        &self,
        fixture: &str,
        played: bool,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let fixture = fixture.to_owned();
        self.call("set_hue_played", move |services| async move {
            handlers::hue::set_hue_played(&services, fixture, played).await
        })
    }

    /// Shows only while Hue output is on.
    pub fn blink_hue_light(
        &self,
        fixture: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let fixture = fixture.to_owned();
        self.call("blink_hue_light", move |services| async move {
            handlers::hue::blink_hue_light(&services, fixture).await
        })
    }

    /// `None` on a host with no physical output.
    pub fn hue_output(&self) -> impl Future<Output = Option<HueOutput>> + use<> {
        let pending = self.call("get_hue_output", |services| async move {
            handlers::hue::get_hue_output(&services).await
        });
        async move { pending.await.ok() }
    }

    pub fn set_hue_output(
        &self,
        on: bool,
    ) -> impl Future<Output = Result<HueOutput, LibraryError>> + use<> {
        self.call("set_hue_output", move |services| async move {
            handlers::hue::set_hue_output(&services, on).await
        })
    }

    /// `None` on a host with no physical output.
    pub fn laser_output(
        &self,
    ) -> impl Future<Output = Option<(LaserOutput, Vec<LaserDevice>)>> + use<> {
        let pending = self.call("get_laser_output", |services| async move {
            let output = handlers::output::get_laser_output(&services).await?;
            let devices = handlers::output::list_laser_devices(&services).await?;
            Ok((output, devices))
        });
        async move { pending.await.ok() }
    }

    pub fn set_laser_output(
        &self,
        on: bool,
    ) -> impl Future<Output = Result<LaserOutput, LibraryError>> + use<> {
        self.call("set_laser_output", move |services| async move {
            handlers::output::set_laser_output(&services, on).await
        })
    }

    pub fn set_laser_test(
        &self,
        projector: Option<String>,
    ) -> impl Future<Output = Result<LaserOutput, LibraryError>> + use<> {
        self.call("set_laser_test", move |services| async move {
            handlers::output::set_laser_test(&services, projector).await
        })
    }

    pub fn bind_laser(
        &self,
        projector: &str,
        device: &LaserDevice,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (projector, device) = (projector.to_owned(), device.clone());
        self.call("bind_laser_route", move |services| async move {
            handlers::output::bind_laser_route(
                &services,
                projector,
                device.kind,
                device.id,
                Some(device.name),
                Some(device.address),
            )
            .await
        })
    }

    pub fn unbind_laser(
        &self,
        projector: &str,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let projector = projector.to_owned();
        self.call("unbind_laser_route", move |services| async move {
            handlers::output::unbind_laser_route(&services, projector).await
        })
    }

    pub fn write_lasers(
        &self,
        venue_id: &str,
        edits: LaserEdits,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let venue_id = venue_id.to_owned();
        self.call("set_laser_settings", move |services| async move {
            // A projector's own kind starts from the venue's, so before the
            // settings that then change it.
            for (projector, own) in edits.own {
                handlers::lasers::set_laser_own(&services, venue_id.clone(), projector, own)
                    .await?;
            }
            for (projector, settings) in edits.settings {
                handlers::lasers::set_laser_settings(
                    &services,
                    venue_id.clone(),
                    projector,
                    settings,
                )
                .await?;
            }
            for (projector, points) in edits.limits {
                handlers::lasers::set_laser_limit(&services, venue_id.clone(), projector, points)
                    .await?;
            }
            if let Some(window) = edits.window {
                handlers::lasers::set_laser_window(&services, venue_id.clone(), window).await?;
            }
            Ok(())
        })
    }

    pub fn unbind_route(
        &self,
        route: &DmxRoute,
    ) -> impl Future<Output = Result<(), LibraryError>> + use<> {
        let (universe, device_kind, port) = (route.universe, route.device_kind, route.port);
        let device_id = route.device_id.clone();
        self.call("unbind_route", move |services| async move {
            handlers::output::unbind_route(&services, universe, device_kind, device_id, port).await
        })
    }
}

/// The patch is what *exists*; where a fixture hangs is the stage page's
/// business and never reaches here, because a pose would invite this page to
/// edit one.
pub struct Patch {
    /// Every patched fixture, in patch order.
    pub fixtures: Vec<PatchedFixture>,
    /// Keyed by `fixture_path`; a path whose bundle no longer resolves is
    /// absent rather than an error.
    pub definitions: HashMap<String, FixtureDefinition>,
    pub groups: Vec<FixtureGroupNode>,
    pub usage: Option<Vec<luma_lib::models::groups::GroupUsage>>,
    /// Every universe the venue patches into, ascending.
    pub universes: Vec<u16>,
    pub occupancy: std::collections::BTreeMap<u16, Vec<UniverseCell>>,
    /// Not per-venue: an output is a fact about
    /// this machine's wiring.
    pub routes: Vec<DmxRoute>,
    pub lasers: Lasers,
    pub hue: Hue,
}

pub struct Hue {
    /// Which lamp is each Hue light: this machine's wiring.
    pub routes: Vec<HueRoute>,
    pub bridges: Vec<HueBridge>,
    /// `None` on a host with no physical output.
    pub output: Option<HueOutput>,
}

pub struct Lasers {
    pub rig: LaserRig,
    /// Which DAC plays each projector: this machine's wiring.
    pub routes: Vec<LaserRoute>,
    pub devices: Vec<LaserDevice>,
    /// `None` on a host with no physical output.
    pub output: Option<LaserOutput>,
}

#[derive(Default)]
pub struct LaserEdits {
    /// By projector, or `None` for what the venue's projectors share, by
    /// the parameter each setting is stored under.
    pub settings:
        std::collections::BTreeMap<Option<String>, std::collections::BTreeMap<String, f64>>,
    /// By projector: whether it has a kind of its own.
    pub own: std::collections::BTreeMap<String, bool>,
    /// By projector: its limit, or `None` to lift it.
    pub limits: std::collections::BTreeMap<String, Option<Vec<[f64; 2]>>>,
    /// The venue's window, or `None` to fit it to the projectors again.
    pub window: Option<Option<Window>>,
}

impl LaserEdits {
    pub fn is_empty(&self) -> bool {
        !self.changes_graph() && self.limits.is_empty()
    }

    /// Whether any of it is stored in the venue's graph, and so is a step
    /// the stage's undo takes back. A limit is not.
    pub fn changes_graph(&self) -> bool {
        !self.settings.is_empty() || !self.own.is_empty() || self.window.is_some()
    }
}
