//! Physical output: one frame per tick, handed to every transport. DMX
//! here; laser projectors, which a DAC plays, in [`laser`]; Hue lights,
//! which a bridge plays, in [`hue`].
//!
//! The output loop renders the light state into 512-slot universes once and
//! publishes the result as the *latest* frame. Each driver — Art-Net, USB
//! dongles — runs on its own thread and pulls the newest frame at its own
//! pace, so a dongle stuck in a USB write cannot hold up the render tick or
//! the network. [`DmxRoute`]s say which device port each universe goes to; a
//! universe with no route is sent nowhere.

mod artnet;
mod ether_dream;
pub mod hue;
mod laser;
mod usb;

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::fixtures::engine;
use crate::laser::LaserRig;
use crate::models::fixtures::{FixtureDefinition, PatchedFixture};
use crate::models::hue::{HueOutput, HueRoute};
use crate::models::lasers::{LaserDevice, LaserOutput, LaserRoute};
use crate::models::patch::{Arriving, DmxRoute, OutputDevice, OutputHealth, UniverseHealth};
use crate::models::universe::UniverseState;
use crate::settings::AppSettings;

/// One tick's output: every patched universe, 512 slots each, slot 0 being
/// DMX channel 1.
#[derive(Debug, Default)]
pub(crate) struct DmxFrame {
    pub universes: HashMap<i64, [u8; 512]>,
}

/// The newest frame and its sequence number. A slot, not a queue: a driver
/// that falls behind skips to the latest frame rather than replaying old ones.
pub(crate) struct FrameSlot {
    latest: Mutex<(u64, Arc<DmxFrame>)>,
    published: Condvar,
}

impl FrameSlot {
    fn new() -> Self {
        Self {
            latest: Mutex::new((0, Arc::new(DmxFrame::default()))),
            published: Condvar::new(),
        }
    }

    fn publish(&self, frame: DmxFrame) {
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        *latest = (latest.0 + 1, Arc::new(frame));
        self.published.notify_all();
    }

    pub fn latest(&self) -> (u64, Arc<DmxFrame>) {
        let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        (latest.0, latest.1.clone())
    }

    /// A frame newer than `seen`, waiting up to `timeout` for one.
    pub fn newer_than(&self, seen: u64, timeout: Duration) -> Option<(u64, Arc<DmxFrame>)> {
        let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let (latest, _) = self
            .published
            .wait_timeout_while(latest, timeout, |latest| latest.0 <= seen)
            .unwrap_or_else(|e| e.into_inner());
        (latest.0 > seen).then(|| (latest.0, latest.1.clone()))
    }
}

pub(crate) struct Shared {
    pub frames: FrameSlot,
    pub routes: RwLock<Arc<Vec<DmxRoute>>>,
    /// The output setting. No frame leaves while it is off.
    pub enabled: AtomicBool,
    /// The address the Art-Net socket binds; `0.0.0.0` for every interface.
    pub artnet_interface: RwLock<String>,
    /// Asked for a look for devices now, rather than at the next poll. A
    /// driver that polls clears it when it does.
    pub rescan: AtomicBool,
    pub shutdown: AtomicBool,
}

impl Shared {
    pub fn routes(&self) -> Arc<Vec<DmxRoute>> {
        self.routes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn running(&self) -> bool {
        !self.shutdown.load(Ordering::Relaxed)
    }
}

/// One transport. Built with the [`Shared`] state, it starts its own threads
/// and owns its wire: discovery, hotplug, pacing, and blackout when it stops.
/// Dropping it stops and joins them.
pub(crate) trait OutputDriver: Send + Sync {
    fn devices(&self) -> Vec<OutputDevice>;

    /// What keeps the driver from working fully, in words for the person, or
    /// `None`. A fault of one device is its [`OutputDevice::problem`].
    fn notice(&self) -> Option<String> {
        None
    }
}

/// What turns light state into DMX: the patch, its fixture definitions, and
/// the previous frame, which `generate_dmx` reads for continuity.
struct Render {
    patched_fixtures: Vec<PatchedFixture>,
    fixture_definitions: HashMap<String, FixtureDefinition>,
    last_universe_buffers: HashMap<i64, [u8; 512]>,
    resources_root: PathBuf,
}

/// Physical output, installed only by the desktop host.
pub struct OutputHub {
    render: Mutex<Render>,
    max_dimmer: AtomicU8,
    shared: Arc<Shared>,
    drivers: Vec<Box<dyn OutputDriver>>,
    lasers: Arc<laser::Shared>,
    laser_solve: Mutex<laser::Solve>,
    laser_drivers: Vec<Box<dyn laser::LaserDriver>>,
    hue: Arc<hue::Shared>,
    /// What the Hue plan is made of beside the patch: the paired bridges
    /// and which lamp is each fixture.
    hue_wiring: Mutex<(Vec<hue::Bridge>, Vec<HueRoute>)>,
    /// Dropped to give the lamps back and stop the driver's thread.
    hue_driver: Option<hue::Driver>,
    /// The frame count at the previous health read, and when, to measure the
    /// rate between reads; and that rate.
    rate: Mutex<(Option<(Instant, u64)>, Option<f32>)>,
}

impl OutputHub {
    pub async fn new(pool: &sqlx::SqlitePool, resources_root: PathBuf) -> Result<Self, String> {
        let settings = crate::settings::load_settings(pool).await?;
        let routes = crate::database::local::outputs::list(pool).await?;
        let shared = Arc::new(Shared {
            frames: FrameSlot::new(),
            routes: RwLock::new(Arc::new(routes)),
            enabled: AtomicBool::new(settings.dmx_output_enabled),
            artnet_interface: RwLock::new(settings.artnet_interface.clone()),
            rescan: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        });
        let drivers: Vec<Box<dyn OutputDriver>> = vec![
            Box::new(artnet::ArtNetDriver::start(shared.clone())),
            Box::new(usb::UsbDriver::start(shared.clone())),
        ];
        let lasers = Arc::new(laser::Shared::new(
            crate::database::local::outputs::laser_routes(pool).await?,
        ));
        let laser_drivers: Vec<Box<dyn laser::LaserDriver>> =
            vec![Box::new(ether_dream::EtherDream::start(lasers.clone()))];
        let hue_wiring = (
            crate::database::local::hue::bridges(pool).await?,
            crate::database::local::outputs::hue_routes(pool).await?,
        );
        let hue = Arc::new(hue::Shared::new(Vec::new()));
        let positions: hue::Positions = {
            let (host, pool, root) = (
                tokio::runtime::Handle::current(),
                pool.clone(),
                resources_root.clone(),
            );
            Arc::new(move |venue: String| {
                let (pool, root) = (pool.clone(), root.clone());
                host.spawn(async move {
                    crate::eval::context::resolve_primitive_ids(&pool, &venue, &root).await
                })
            })
        };
        let hue_driver = Some(hue::Driver::start(hue.clone(), positions));
        Ok(Self {
            render: Mutex::new(Render {
                patched_fixtures: Vec::new(),
                fixture_definitions: HashMap::new(),
                last_universe_buffers: HashMap::new(),
                resources_root,
            }),
            max_dimmer: AtomicU8::new(settings.max_dimmer),
            shared,
            drivers,
            lasers,
            laser_solve: Mutex::default(),
            laser_drivers,
            hue,
            hue_wiring: Mutex::new(hue_wiring),
            hue_driver,
            rate: Mutex::default(),
        })
    }

    /// Take the settings the drivers care about. Turning output off is seen by
    /// every driver on its next loop: USB lets go of its devices, and Art-Net
    /// sends no more frames but goes on looking for nodes.
    fn apply_settings(&self, settings: &AppSettings) {
        self.max_dimmer
            .store(settings.max_dimmer, Ordering::Relaxed);
        *self
            .shared
            .artnet_interface
            .write()
            .unwrap_or_else(|e| e.into_inner()) = settings.artnet_interface.clone();
        self.shared
            .enabled
            .store(settings.dmx_output_enabled, Ordering::Relaxed);
    }

    /// Replace the route table. Called after every bind or unbind, so no driver
    /// reads the database on a frame.
    pub fn set_routes(&self, routes: Vec<DmxRoute>) {
        *self
            .shared
            .routes
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Arc::new(routes);
    }

    pub fn update_patch(&self, fixtures: Vec<PatchedFixture>) {
        let mut render = self.render.lock().unwrap_or_else(|e| e.into_inner());
        render
            .fixture_definitions
            .retain(|path, _| fixtures.iter().any(|f| f.fixture_path == *path));
        render.patched_fixtures = fixtures;
        self.plan_hue(&render.patched_fixtures);
        drop(render);
        self.find_missing_definitions();
    }

    /// Read the definitions the patch names that are not held yet. Asked again
    /// when the rig moves, because an imported fixture's file may have arrived.
    ///
    /// The lock is not held for the reading: every frame waits on it.
    pub fn find_missing_definitions(&self) {
        let (root, missing) = {
            let render = self.render.lock().unwrap_or_else(|e| e.into_inner());
            let patched = render.patched_fixtures.iter();
            let missing: BTreeSet<_> = patched
                .filter(|f| !render.fixture_definitions.contains_key(&f.fixture_path))
                .map(|f| f.fixture_path.clone())
                .collect();
            (render.resources_root.clone(), missing)
        };
        for path in missing {
            if let Ok(def) = crate::fixtures::placed(&root, &path) {
                let mut render = self.render.lock().unwrap_or_else(|e| e.into_inner());
                render.fixture_definitions.insert(path, (*def).clone());
            }
        }
    }

    /// Whether any transport is on. With all of them off [`Self::publish`]
    /// drops the frame, so the output loop has nothing to render one for.
    pub fn listening(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
            || self.lasers.on.load(Ordering::Relaxed)
            || self.hue.on.load(Ordering::Relaxed)
    }

    /// Render `state` for every transport and hand it to the drivers. Cheap
    /// to call from any thread: it never touches a socket or a device.
    pub fn publish(&self, state: &UniverseState) {
        let master = f32::from(self.max_dimmer.load(Ordering::Relaxed)) / 100.0;
        self.publish_dmx(state, master);
        let solve = self.laser_solve.lock().unwrap_or_else(|e| e.into_inner());
        laser::publish(&self.lasers, &solve, state, f64::from(master));
        hue::publish(&self.hue, state, f64::from(master));
    }

    fn publish_dmx(&self, state: &UniverseState, master: f32) {
        if !self.shared.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut render = self.render.lock().unwrap_or_else(|e| e.into_inner());
        // The strobe gate runs on the process's strobe clock, the one the
        // live view draws strobes on, so the screen flashes in phase with
        // the rig.
        let universes = engine::generate_dmx(
            state,
            &render.patched_fixtures,
            &render.fixture_definitions,
            Some(&render.last_universe_buffers),
            master,
            luma_scene::strobe::clock(),
        );
        if universes.is_empty() {
            return;
        }
        render.last_universe_buffers = universes.clone();
        drop(render);
        self.shared.frames.publish(DmxFrame { universes });
    }

    pub fn devices(&self) -> Vec<OutputDevice> {
        self.drivers.iter().flat_map(|d| d.devices()).collect()
    }

    pub fn rescan(&self) {
        self.shared.rescan.store(true, Ordering::Relaxed);
    }

    /// Whether each universe the patch uses reaches a device, and the rate
    /// frames leave at.
    pub fn health(&self) -> OutputHealth {
        let sending = self.shared.enabled.load(Ordering::Relaxed);
        let mut counts: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
        for fixture in &self
            .render
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .patched_fixtures
        {
            let blocks = fixture.patch.blocks().iter();
            // Once in a universe, however many of its breaks are there.
            for universe in blocks.map(|(_, at)| at.universe()).collect::<BTreeSet<_>>() {
                *counts.entry(universe.into()).or_default() += 1;
            }
        }
        let routes = self.shared.routes();
        let devices = self.devices();
        let universes = counts
            .into_iter()
            .map(|(universe, fixtures)| UniverseHealth {
                universe,
                fixtures,
                arriving: arriving(sending, universe, &routes, &devices),
            })
            .collect();
        OutputHealth {
            sending,
            rate: sending.then(|| self.measure_rate()).flatten(),
            universes,
            notices: self.drivers.iter().filter_map(|d| d.notice()).collect(),
        }
    }

    /// Frames published per second since the previous call. Calls closer
    /// together than a quarter second keep the last measure, which a burst
    /// of reads would otherwise make noisy.
    fn measure_rate(&self) -> Option<f32> {
        let (count, _) = self.shared.frames.latest();
        let now = Instant::now();
        let mut rate = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        match rate.0 {
            Some((at, _)) if now.duration_since(at) < Duration::from_millis(250) => {}
            Some((at, before)) => {
                #[allow(clippy::cast_precision_loss)]
                let measured =
                    count.saturating_sub(before) as f32 / now.duration_since(at).as_secs_f32();
                *rate = (Some((now, count)), Some(measured));
            }
            None => *rate = (Some((now, count)), None),
        }
        rate.1
    }

    pub fn update_lasers(&self, rig: LaserRig) {
        self.laser_solve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rig = rig;
    }

    pub fn set_laser_routes(&self, routes: Vec<LaserRoute>) {
        self.lasers.set_routes(routes);
    }

    /// Turn laser output on or off. It is off at every launch and is never
    /// stored: nothing reaches a DAC until someone here turns it on.
    pub fn set_laser_output(&self, on: bool) {
        self.lasers.set_on(on);
    }

    /// Show `projector`'s test pattern in place of what it would play, or
    /// with `None` show none.
    pub fn set_laser_test(&self, projector: Option<String>) {
        self.laser_solve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .testing = projector;
    }

    /// Whether a test pattern is showing, which needs frames though nothing
    /// plays.
    pub fn testing_lasers(&self) -> bool {
        self.lasers.on.load(Ordering::Relaxed)
            && self
                .laser_solve
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .testing
                .is_some()
    }

    pub fn laser_output(&self) -> LaserOutput {
        LaserOutput {
            on: self.lasers.on.load(Ordering::Relaxed),
            testing: self
                .laser_solve
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .testing
                .clone(),
            links: self.lasers.links(),
        }
    }

    pub fn laser_devices(&self) -> Vec<LaserDevice> {
        self.laser_drivers
            .iter()
            .flat_map(|d| d.devices())
            .collect()
    }

    /// Replace the paired bridges and the table of which lamp is each
    /// fixture. Called after every change to either, so the driver never
    /// reads the database.
    pub fn set_hue(&self, bridges: Vec<hue::Bridge>, routes: Vec<HueRoute>) {
        *self.hue_wiring.lock().unwrap_or_else(|e| e.into_inner()) = (bridges, routes);
        let render = self.render.lock().unwrap_or_else(|e| e.into_inner());
        self.plan_hue(&render.patched_fixtures);
    }

    fn plan_hue(&self, patch: &[PatchedFixture]) {
        let wiring = self.hue_wiring.lock().unwrap_or_else(|e| e.into_inner());
        self.hue.set_plan(hue::plan(&wiring.0, &wiring.1, patch));
    }

    /// Turn Hue output on or off. It is off at every launch and is never
    /// stored: a bridge's lamps stay the room's until someone here takes
    /// them.
    pub fn set_hue_output(&self, on: bool) {
        self.hue.set_on(on);
    }

    /// Point a Hue light out: its lamp blinks white for a moment. Nothing
    /// while Hue output is off.
    pub fn blink_hue(&self, fixture: &str) {
        self.hue.blink(fixture);
    }

    /// Whether a lamp is being pointed out, which needs frames though
    /// nothing plays.
    pub fn blinking_hue(&self) -> bool {
        self.hue.is_blinking()
    }

    pub fn hue_output(&self) -> HueOutput {
        HueOutput {
            on: self.hue.on.load(Ordering::Relaxed),
            links: self.hue.links(),
        }
    }
}

impl Drop for OutputHub {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
        // Wake anything waiting on a frame so it sees the flag now.
        self.shared.frames.published.notify_all();
        // Dropping the drivers joins their threads, each blacking out first.
        self.drivers.clear();
        self.lasers.shutdown.store(true, Ordering::Relaxed);
        self.laser_drivers.clear();
        // Joins once every bridge has its lamps back.
        self.hue_driver.take();
    }
}

/// Whether `universe` reaches a device: a route whose device is not among
/// those seen does not. A device seen with a problem cannot be driven, so it
/// counts as not seen.
fn arriving(
    sending: bool,
    universe: i64,
    routes: &[DmxRoute],
    devices: &[OutputDevice],
) -> Arriving {
    if !sending {
        return Arriving::Off;
    }
    let mine: Vec<&DmxRoute> = routes.iter().filter(|r| r.universe == universe).collect();
    if mine.is_empty() {
        return Arriving::Unrouted;
    }
    let missing: Vec<String> = mine
        .iter()
        .filter(|route| {
            !devices.iter().any(|d| {
                d.kind == route.device_kind && d.id == route.device_id && d.problem.is_none()
            })
        })
        .map(|route| {
            route
                .device_name
                .clone()
                .unwrap_or_else(|| route.device_id.clone())
        })
        .collect();
    if missing.is_empty() {
        Arriving::Yes
    } else {
        Arriving::Missing {
            dark: missing.len() == mine.len(),
            devices: missing,
        }
    }
}

pub async fn reload_settings(hub: &OutputHub, pool: &sqlx::SqlitePool) -> Result<(), String> {
    let settings = crate::settings::load_settings(pool).await?;
    hub.apply_settings(&settings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use luma_scene::patch::{Blocks, Footprint};

    use super::*;
    use crate::models::fixtures::Patch;
    use crate::models::patch::DeviceKind;

    fn route(universe: i64, device: &str) -> DmxRoute {
        DmxRoute {
            universe,
            device_kind: DeviceKind::ArtNet,
            device_id: device.into(),
            port: 0,
            device_name: Some(format!("Node {device}")),
            address: None,
        }
    }

    fn seen(device: &str) -> OutputDevice {
        OutputDevice {
            kind: DeviceKind::ArtNet,
            id: device.into(),
            name: format!("Node {device}"),
            address: "10.0.0.1".into(),
            ports: Vec::new(),
            any_port: false,
            problem: None,
        }
    }

    #[test]
    fn a_universe_arrives_only_where_its_devices_are_seen() {
        let routes = [route(1, "a"), route(2, "b"), route(3, "a"), route(3, "b")];
        let devices = [seen("a")];
        assert_eq!(arriving(true, 1, &routes, &devices), Arriving::Yes);
        assert_eq!(
            arriving(true, 2, &routes, &devices),
            Arriving::Missing {
                devices: vec!["Node b".into()],
                dark: true
            }
        );
        assert_eq!(
            arriving(true, 3, &routes, &devices),
            Arriving::Missing {
                devices: vec!["Node b".into()],
                dark: false
            }
        );
        assert_eq!(arriving(true, 4, &routes, &devices), Arriving::Unrouted);
        assert_eq!(arriving(false, 1, &routes, &devices), Arriving::Off);
    }

    #[test]
    fn a_device_with_a_problem_does_not_count_as_seen() {
        let mut broken = seen("a");
        broken.problem = Some("permission denied".into());
        assert!(matches!(
            arriving(true, 1, &[route(1, "a")], &[broken]),
            Arriving::Missing { dark: true, .. }
        ));
    }

    /// A hub with no transport.
    fn hub(resources_root: PathBuf) -> OutputHub {
        OutputHub {
            render: Mutex::new(Render {
                patched_fixtures: Vec::new(),
                fixture_definitions: HashMap::new(),
                last_universe_buffers: HashMap::new(),
                resources_root,
            }),
            max_dimmer: AtomicU8::new(100),
            shared: Arc::new(Shared {
                frames: FrameSlot::new(),
                routes: RwLock::default(),
                enabled: AtomicBool::new(true),
                artnet_interface: RwLock::default(),
                rescan: AtomicBool::new(false),
                shutdown: AtomicBool::new(false),
            }),
            drivers: Vec::new(),
            lasers: Arc::new(laser::Shared::new(Vec::new())),
            laser_solve: Mutex::default(),
            laser_drivers: Vec::new(),
            hue: Arc::new(hue::Shared::new(Vec::new())),
            hue_wiring: Mutex::default(),
            hue_driver: None,
            rate: Mutex::default(),
        }
    }

    fn row(id: &str, path: &str, mode: &str, patch: Patch, channels: i64) -> PatchedFixture {
        PatchedFixture {
            id: id.into(),
            uid: None,
            venue_id: "venue".into(),
            patch,
            num_channels: channels,
            manufacturer: "Synthetic".into(),
            model: "Par".into(),
            mode_name: mode.into(),
            fixture_path: path.into(),
            label: None,
            fixture_number: None,
            multipatch_of: None,
            address_pinned: false,
            invert_pan: false,
            invert_tilt: false,
        }
    }

    /// Breaks from 0 at `(universe, address, channels)`.
    fn breaks(at: &[(u16, u16, u16)]) -> Patch {
        let blocks = (0..)
            .zip(at)
            .map(|(number, &(universe, address, channels))| {
                let at = Footprint::new(universe, address, channels).unwrap();
                (number, at)
            });
        Patch::At(Blocks::new(blocks.collect()).unwrap())
    }

    #[test]
    fn a_light_counts_once_in_each_universe_it_is_patched_in() {
        let light = |id, patch, channels| row(id, "lib:synthetic/par", "Only", patch, channels);
        let hub = hub(PathBuf::new());
        hub.render.lock().unwrap().patched_fixtures = vec![
            light("one address", breaks(&[(3, 1, 4)]), 4),
            light("two universes", breaks(&[(3, 5, 4), (4, 1, 4)]), 8),
            light("one universe", breaks(&[(4, 9, 4), (4, 5, 4)]), 8),
            light("part of it", breaks(&[(5, 1, 4)]), 8),
            light("not patched", Patch::Unpatched, 4),
            light("not a DMX light", Patch::NotDmx, 0),
        ];
        let universes = hub.health().universes;
        let counted: Vec<_> = universes.iter().map(|u| (u.universe, u.fixtures)).collect();
        assert_eq!(counted, [(3, 2), (4, 2), (5, 1)]);
    }

    /// Which modes Luma drives at one address does not depend on what else is
    /// patched.
    #[test]
    fn a_mode_of_several_breaks_is_sent_to_a_light_with_an_address_for_each() {
        use crate::fixtures::{gdtf::tests::breaks::wide_file, imported};
        use crate::models::universe::PrimitiveState;
        use crate::sync::venue_files::FileHash;

        let (file, folder) = (wide_file(), tempfile::tempdir().unwrap());
        let hash = FileHash::of(&file);
        let venue = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir(folder.path().join(&venue)).unwrap();
        std::fs::write(folder.path().join(&venue).join(hash.as_str()), file).unwrap();
        imported::read_from(folder.path().to_owned());

        let light = |id, mode, patch, channels| {
            let path = imported::fixture_path(&venue, &hash, mode);
            row(id, &path, mode, patch, channels)
        };
        let split = light("split", "Wide", breaks(&[(1, 1, 400), (2, 1, 301)]), 701);
        // The file places `Plain` by references, which only the reader of
        // breaks follows.
        let plain = light("plain", "Plain", breaks(&[(3, 1, 1)]), 1);
        let odd = light("odd", "Plain", breaks(&[(4, 1, 1), (4, 2, 1)]), 2);
        // One address, with the path of the light of two.
        let single = light("single", "Wide", breaks(&[(5, 1, 400)]), 400);

        let lit = PrimitiveState {
            dimmer: 1.0,
            color: [1.0; 3],
            strobe: 0.0,
            position: [0.0; 2],
            speed: 1.0,
            aim: None,
        };
        let ids = ["split", "plain", "odd", "single"];
        let state = UniverseState {
            primitives: ids.map(|id| (id.into(), lit.clone())).into(),
            lasers: Vec::new(),
        };
        let hub = hub(PathBuf::new());
        let sent = |patch: Vec<PatchedFixture>| {
            hub.update_patch(patch);
            hub.publish(&state);
            let universes = &hub.shared.frames.latest().1.universes;
            let lit = universes
                .iter()
                .filter(|(_, slots)| slots.iter().any(|&b| b > 0));
            lit.map(|(&universe, _)| universe).collect::<BTreeSet<_>>()
        };
        assert_eq!(
            sent(vec![split.clone(), plain, odd, single.clone()]),
            BTreeSet::from([1, 2])
        );
        // The definition the other light brought is not enough.
        assert_eq!(sent(vec![split, single]), BTreeSet::from([1, 2]));
    }

    /// The patch is read once, before the file is here, and by nobody after.
    #[tokio::test]
    async fn a_fixture_is_sent_once_its_file_arrives_with_no_page_open() {
        use crate::dispatch::dispatch;
        use crate::fixtures::imported;
        use crate::models::universe::PrimitiveState;
        use crate::sync::venue_files::FileHash;
        use serde_json::json;

        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().expect("the shipped bundle");
        let mut services =
            crate::test_support::signed_in(directory.path(), resources.clone()).await;
        let output = Arc::new(hub(resources));
        services.output = Some(output.clone());
        let services = services.into_shared();
        let args = json!({ "name": "Room", "description": null });
        let venue = dispatch(&services, "create_venue", &args).await.unwrap();
        let venue = venue["id"].as_str().unwrap();

        let file = imported::test_file("Late", &[("Only", 1)]);
        sqlx::query(
            "INSERT INTO fixtures (id, uid, venue_id, universe, address, num_channels,
                 manufacturer, model, mode_name, fixture_path)
             VALUES ('late', ?, ?, 1, 1, 1, 'Synthetic', 'Late', 'Only', ?)",
        )
        .bind(crate::test_support::TEST_OWNER)
        .bind(venue)
        .bind(imported::fixture_path(venue, &FileHash::of(&file), "Only"))
        .execute(&services.db.0)
        .await
        .unwrap();
        let args = json!({ "venueId": venue });
        dispatch(&services, "get_patched_fixtures", &args)
            .await
            .unwrap();

        let lit = PrimitiveState {
            dimmer: 1.0,
            color: [1.0; 3],
            strobe: 0.0,
            position: [0.0; 2],
            speed: 1.0,
            aim: None,
        };
        let state = UniverseState {
            primitives: HashMap::from([("late:0".into(), lit)]),
            lasers: Vec::new(),
        };
        let sent = || {
            output.publish(&state);
            let universes = &output.shared.frames.latest().1.universes;
            universes.get(&1).is_some_and(|slots| slots[0] > 0)
        };
        assert!(!sent());

        let (_shutdown, stop) = tokio::sync::watch::channel(false);
        let looping = services.clone();
        tokio::spawn(async move { looping.run_output(stop).await });
        tokio::task::yield_now().await;
        let source = std::io::Cursor::new(file);
        services
            .venue_files()
            .import(
                venue,
                "late.gdtf",
                imported::MEDIA_TYPE,
                source,
                crate::sync::triggers::Attribution::PERSON,
            )
            .await
            .unwrap();
        // From here nothing but the loop runs, on its own ticks.
        tokio::time::pause();
        let frame = Duration::from_secs_f64(luma_scene::strobe::FRAME_S);
        tokio::time::timeout(frame * 100, async {
            while !sent() {
                tokio::time::sleep(frame).await;
            }
        })
        .await
        .expect("the fixture stayed dark");
    }
}
