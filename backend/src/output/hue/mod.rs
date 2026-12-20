//! Philips Hue output: each Hue light's colour, streamed to the bridge that
//! owns the lamp.
//!
//! A bridge streams to one *entertainment area*: a list of channels, each a
//! cell of a lamp. That is a fixture's cell, so nothing sits between the two:
//! a Hue light is a fixture of one cell per channel its lamp has, and its
//! route ([`HueRoute`]) says which lamp. Luma writes the area from the venue
//! ([`clip`]) and streams every channel's colour to it ([`stream`]).
//!
//! The output loop publishes each cell's light once a tick, as the *latest*
//! frame. One thread runs the driver: it keeps a session per bridge that has
//! lamps in the venue, which takes the lamps over, sends the newest frame
//! fifty times a second and gives the lamps back when it stops.
//!
//! Nothing reaches a bridge until Hue output is turned on, and it is off at
//! every launch ([`Shared::on`] is never stored): the lamps are the room's
//! own, and taking them over is something someone asks for.

mod clip;
mod discover;
mod stream;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use luma_patterns::color_space::Gamut;
use luma_scene::strobe;

pub(crate) use clip::{identify, pair, Clip, PairError};
pub(crate) use discover::bridges as discover;

use crate::models::fixtures::PatchedFixture;
use crate::models::hue::{HueLink, HueRoute};
use crate::models::universe::{PrimitiveState, UniverseState};

/// The colours a Hue lamp makes: the red, green and blue of gamut C, which
/// every colour lamp since 2015 reports. A colour outside it is brought in
/// by Luma's own rule ([`Gamut::fit`]) and sent as the chromaticity the
/// lamp then makes, so the bridge has nothing left to clip.
const GAMUT: Gamut = Gamut::from_primaries([[0.6915, 0.3083], [0.17, 0.7], [0.1532, 0.0475]]);
/// A lamp's brightness is a dimming scale made to look even to the eye,
/// not an amount of light: half of it gives roughly a quarter of the lamp's
/// light. Luma's levels are light, so a level is sent as its root of this
/// order, which is also how the light model writes its own levels. Sent as
/// it stood, every level but full came out far too dark. The order is the
/// usual one for a dimming curve and has not been measured on a lamp.
const DIMMING: f64 = 2.0;
/// What a dark cell is sent as its colour: D65. Its brightness is zero.
const WHITE: [f64; 2] = [0.3127, 0.3290];
/// How often a frame is sent: twice in each frame the bridge passes on, so
/// one lost on the way costs nothing.
const SEND: Duration = Duration::from_millis(20);
/// How often the plan is read, and a waiting session looks up.
const POLL: Duration = Duration::from_millis(100);
/// How long a bridge that refused is left alone before it is tried again.
const RETRY: Duration = Duration::from_secs(3);
/// How often a session asks the bridge whose the stream is.
const WATCH: Duration = Duration::from_secs(3);
/// How long a light that is pointed out blinks, and how long each of its
/// flashes and the dark between them lasts: three flashes.
const BLINK: Duration = Duration::from_millis(1500);
const FLASH: Duration = Duration::from_millis(250);

/// A paired bridge and its keys: a row of `hue_bridges`. Never leaves the
/// backend; [`crate::models::hue::HueBridge`] is what a caller is shown.
#[derive(Clone, PartialEq, Eq, Hash, sqlx::FromRow)]
pub struct Bridge {
    /// The bridge's own id, lowercase.
    pub id: String,
    pub name: String,
    pub address: String,
    /// The application key every request carries.
    pub username: String,
    /// The pre-shared key of the stream, hex.
    pub client_key: String,
}

impl std::fmt::Debug for Bridge {
    /// Without its keys, which a log must never hold.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge")
            .field("id", &self.id)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

/// One bridge's part of the venue: the lamps of it that are fixtures of the
/// venue output plays. A session streams exactly this; when any of it
/// changes, the session is another one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Session {
    pub bridge: Bridge,
    pub venue_id: String,
    /// `(fixture id, lamp)`, by fixture.
    pub lights: Vec<(String, String)>,
}

/// What to stream: a session for each paired bridge with a lamp among
/// `patch`'s fixtures, holding the lamps the bridge plays
/// ([`crate::models::hue::streamed`]).
pub(crate) fn plan(
    bridges: &[Bridge],
    routes: &[HueRoute],
    patch: &[PatchedFixture],
) -> Vec<Session> {
    let fixture = |id: &str| patch.iter().find(|fixture| fixture.id == id);
    let streamed = crate::models::hue::streamed(routes, |id| fixture(id).is_some());
    bridges
        .iter()
        .filter_map(|bridge| {
            let lights: Vec<(String, String)> = streamed
                .iter()
                .filter(|route| route.bridge_id == bridge.id)
                .map(|route| (route.fixture_id.clone(), route.light_id.clone()))
                .collect();
            let venue = fixture(&lights.first()?.0)?.venue_id.clone();
            Some(Session {
                bridge: bridge.clone(),
                venue_id: venue,
                lights,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Light {
    /// CIE 1931 xy.
    pub xy: [f64; 2],
    /// 0 to 1 of the light the lamp gives at that colour.
    pub brightness: f64,
    /// The strobe value it flashes at, 0 when steady. The session gates it,
    /// in the bridge's own frames, when it sends.
    pub strobe: f32,
}

impl Light {
    /// `state` at `master` of its brightness. The colour is the cell's
    /// chromaticity and the brightness its dimmer times its peak, as a DMX
    /// fixture's emitters and dimmer get them. A black cell is dark.
    pub fn of(state: &PrimitiveState, master: f64) -> Self {
        let color = state.color.map(f64::from);
        let (xy, brightness) = match GAMUT.chromaticity(color) {
            Some(xy) => (xy, GAMUT.split(color, f64::from(state.dimmer)).1),
            None => (WHITE, 0.),
        };
        Self {
            xy,
            brightness: brightness * master.clamp(0., 1.),
            strobe: state.strobe,
        }
    }

    /// What is sent at `clock`: the light gated by the strobe, on the
    /// bridge's frames, as the lamp's brightness ([`DIMMING`]).
    fn sent(self, clock: f64) -> stream::Xyb {
        let slice = strobe::Slice {
            open: clock,
            length: 0.,
        };
        let gate = f64::from(strobe::gain_stepped(
            self.strobe,
            slice,
            strobe::HUE_FRAME_S,
        ));
        let light = (self.brightness * gate).clamp(0., 1.);
        [self.xy[0], self.xy[1], light.powf(1. / DIMMING)]
    }
}

/// The newest light of every cell of a Hue light, keyed as the engine keys
/// cells: `fixture:cell`.
type Frame = HashMap<String, Light>;

/// What the driver reads: the plan, the frame and whether to play; and what
/// it writes: how each bridge's stream is doing.
pub(crate) struct Shared {
    plan: RwLock<Arc<Vec<Session>>>,
    frame: Mutex<Arc<Frame>>,
    /// Hue output. Off until someone turns it on, every launch.
    pub on: AtomicBool,
    pub shutdown: AtomicBool,
    links: Mutex<BTreeMap<String, HueLink>>,
    /// The fixture being pointed out, and since when: it blinks white in
    /// place of its own light for [`BLINK`].
    blinking: Mutex<Option<(String, Instant)>>,
}

impl Shared {
    pub fn new(plan: Vec<Session>) -> Self {
        Self {
            plan: RwLock::new(Arc::new(plan)),
            frame: Mutex::default(),
            on: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            links: Mutex::default(),
            blinking: Mutex::default(),
        }
    }

    pub fn plan(&self) -> Arc<Vec<Session>> {
        self.plan.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_plan(&self, plan: Vec<Session>) {
        *self.plan.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(plan);
    }

    fn frame(&self) -> Arc<Frame> {
        self.frame.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Turn Hue output on or off. Off forgets the frame: turned on again,
    /// the lamps are dark until the next one.
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
        if !on {
            *self.frame.lock().unwrap_or_else(|e| e.into_inner()) = Arc::default();
        }
    }

    /// Point `fixture` out: its lamp blinks white for a moment, in place of
    /// whatever it was showing. Nothing while Hue output is off, since the
    /// lamps are not Luma's then.
    pub fn blink(&self, fixture: &str) {
        *self.blinking.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((fixture.to_owned(), Instant::now()));
    }

    fn blinking(&self) -> Option<(String, bool)> {
        let mut blinking = self.blinking.lock().unwrap_or_else(|e| e.into_inner());
        let (fixture, since) = blinking.as_ref()?;
        let elapsed = since.elapsed();
        if elapsed >= BLINK {
            *blinking = None;
            return None;
        }
        let flash = elapsed.as_millis() / FLASH.as_millis();
        Some((fixture.clone(), flash % 2 == 0))
    }

    /// Whether a lamp is being pointed out, which needs frames though
    /// nothing plays.
    pub fn is_blinking(&self) -> bool {
        self.on.load(Ordering::Relaxed) && self.blinking().is_some()
    }

    fn report(&self, bridge: &str, link: Option<HueLink>) {
        let mut links = self.links.lock().unwrap_or_else(|e| e.into_inner());
        match link {
            Some(link) => links.insert(bridge.to_owned(), link),
            None => links.remove(bridge),
        };
    }

    pub fn links(&self) -> BTreeMap<String, HueLink> {
        self.links.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub(crate) fn publish(shared: &Shared, state: &UniverseState, master: f64) {
    if !shared.on.load(Ordering::Relaxed) {
        return;
    }
    let plan = shared.plan();
    let fixtures: HashSet<&str> = plan
        .iter()
        .flat_map(|session| session.lights.iter().map(|(fixture, _)| fixture.as_str()))
        .collect();
    let mut frame = Frame::new();
    for (id, state) in &state.primitives {
        let (fixture, cell) = id.split_once(':').unwrap_or((id, ""));
        if !fixtures.contains(fixture) {
            continue;
        }
        let light = Light::of(state, master);
        if cell.is_empty() {
            // The fixture's own state stands for cell 0 unless that cell
            // has one of its own.
            frame.entry(format!("{fixture}:0")).or_insert(light);
        } else {
            frame.insert(id.clone(), light);
        }
    }
    // A fixture being pointed out blinks white on every cell it has, and on
    // its first when it is showing nothing.
    if let Some((fixture, lit)) = shared
        .blinking()
        .filter(|(f, _)| fixtures.contains(f.as_str()))
    {
        let flash = Light {
            xy: WHITE,
            brightness: if lit { master.clamp(0., 1.) } else { 0. },
            strobe: 0.,
        };
        let cells = format!("{fixture}:");
        frame.insert(format!("{fixture}:0"), flash);
        for (_, light) in frame.iter_mut().filter(|(id, _)| id.starts_with(&cells)) {
            *light = flash;
        }
    }
    *shared.frame.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(frame);
}

/// Where each of `lights` is, in a bridge's terms: across, into and up the
/// room, each −1 to 1, about the middle of the lamps. `world` is every cell
/// of the venue and its place in metres, keyed `fixture:cell`. A lamp the
/// venue does not place sits in the middle.
///
/// The stream addresses channels, so nothing Luma shows depends on these:
/// they are what another app that reads the area sees.
fn places(lights: &[(String, String)], world: &[(String, [f32; 3])]) -> Vec<(String, [f64; 3])> {
    let at = |fixture: &str| {
        let cell = format!("{fixture}:0");
        world
            .iter()
            .find(|(id, _)| *id == cell)
            .map(|(_, position)| position.map(f64::from))
    };
    let placed: Vec<[f64; 3]> = lights
        .iter()
        .filter_map(|(fixture, _)| at(fixture))
        .collect();
    let axis = |pick: fn(f64, f64) -> f64, start: f64| -> [f64; 3] {
        std::array::from_fn(|i| placed.iter().fold(start, |edge, p| pick(edge, p[i])))
    };
    let (low, high) = (
        axis(f64::min, f64::INFINITY),
        axis(f64::max, f64::NEG_INFINITY),
    );
    let reach = (0..3).map(|i| (high[i] - low[i]) / 2.).fold(0., f64::max);
    lights
        .iter()
        .map(|(fixture, light)| {
            let place = match at(fixture) {
                Some(position) if reach > 0. => {
                    std::array::from_fn(|i| (position[i] - (low[i] + high[i]) / 2.) / reach)
                }
                _ => [0.; 3],
            };
            (light.clone(), place)
        })
        .collect()
}

/// Reads every cell of a venue and its place in metres, keyed
/// `fixture:cell`, on the host's runtime: the driver's own has no database.
pub(crate) type Positions =
    Arc<dyn Fn(String) -> tokio::task::JoinHandle<Vec<(String, [f32; 3])>> + Send + Sync>;

/// The Hue driver: one thread that keeps a session per planned bridge while
/// Hue output is on. Dropping it stops them, which gives the lamps back,
/// and joins the thread.
pub(crate) struct Driver {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Driver {
    pub fn start(shared: Arc<Shared>, positions: Positions) -> Self {
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("hue".into())
                .spawn(move || {
                    // Its own runtime, so stopping does not depend on the
                    // host's still running.
                    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    runtime.block_on(supervise(shared, positions));
                })
                .ok()
        };
        Self { shared, thread }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn supervise(shared: Arc<Shared>, positions: Positions) {
    let mut playing: HashMap<Session, (Arc<AtomicBool>, tokio::task::JoinHandle<()>)> =
        HashMap::new();
    loop {
        let stopping = shared.shutdown.load(Ordering::Relaxed);
        let wanted = if !stopping && shared.on.load(Ordering::Relaxed) {
            shared.plan()
        } else {
            Arc::default()
        };
        // Stop first: a bridge whose lamps changed must give the old ones
        // back before the new session takes its area.
        let gone: Vec<Session> = playing
            .keys()
            .filter(|session| !wanted.contains(session))
            .cloned()
            .collect();
        for session in gone {
            if let Some((halt, task)) = playing.remove(&session) {
                halt.store(true, Ordering::Relaxed);
                let _ = task.await;
                shared.report(&session.bridge.id, None);
            }
        }
        for session in wanted.iter() {
            if !playing.contains_key(session) {
                let halt = Arc::new(AtomicBool::new(false));
                let task = tokio::spawn(play(
                    shared.clone(),
                    session.clone(),
                    positions.clone(),
                    halt.clone(),
                ));
                playing.insert(session.clone(), (halt, task));
            }
        }
        if stopping {
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

enum Ended {
    /// The bridge refused or went quiet; worth another try.
    Failed(String),
    /// Another app took the lamps. Taking them back would start a fight
    /// over the room, so Hue output turns off.
    Taken,
}

async fn play(shared: Arc<Shared>, session: Session, positions: Positions, halt: Arc<AtomicBool>) {
    let bridge = &session.bridge.id;
    while !halt.load(Ordering::Relaxed) {
        shared.report(bridge, Some(HueLink::Connecting));
        match stream(&shared, &session, &positions, &halt).await {
            Ok(()) => return,
            Err(Ended::Taken) => {
                shared.set_on(false);
                return;
            }
            Err(Ended::Failed(why)) => shared.report(bridge, Some(HueLink::Fault(why))),
        }
        let mut waited = Duration::ZERO;
        while waited < RETRY && !halt.load(Ordering::Relaxed) {
            tokio::time::sleep(POLL).await;
            waited += POLL;
        }
    }
}

async fn stream(
    shared: &Arc<Shared>,
    session: &Session,
    positions: &Positions,
    halt: &Arc<AtomicBool>,
) -> Result<(), Ended> {
    let clip = Arc::new(Clip::new(&session.bridge).map_err(Ended::Failed)?);
    let application = clip.application_id().await.map_err(Ended::Failed)?;
    let world = positions(session.venue_id.clone())
        .await
        .unwrap_or_default();
    let area = clip
        .write_area(&places(&session.lights, &world))
        .await
        .map_err(Ended::Failed)?;
    // Each channel's cell, as the frame keys it, and its fixture's first:
    // a lamp with more cells than its fixture (a gradient strip, while a
    // Hue light is one cell) shows the first on all of them.
    let channels: Vec<(u8, [String; 2])> = area
        .channels
        .iter()
        .filter_map(|channel| {
            let (fixture, _) = session.lights.iter().find(|(_, l)| *l == channel.light)?;
            let cell = |cell: usize| format!("{fixture}:{cell}");
            Some((channel.id, [cell(channel.cell), cell(0)]))
        })
        .collect();
    clip.stream(&area.id, true).await.map_err(Ended::Failed)?;
    let sent = send(
        shared,
        session,
        &clip,
        &area.id,
        &application,
        &channels,
        halt,
    )
    .await;
    // Whatever ended it, the lamps go back to what they were.
    if !matches!(sent, Err(Ended::Taken)) {
        let _ = clip.stream(&area.id, false).await;
    }
    sent
}

async fn send(
    shared: &Arc<Shared>,
    session: &Session,
    clip: &Arc<Clip>,
    area: &str,
    application: &str,
    channels: &[(u8, [String; 2])],
    halt: &Arc<AtomicBool>,
) -> Result<(), Ended> {
    let conn = stream::connect(
        &session.bridge.address,
        application,
        &session.bridge.client_key,
    )
    .await
    .map_err(Ended::Failed)?;
    shared.report(&session.bridge.id, Some(HueLink::Streaming));

    // A stream sent to a bridge that stopped listening fails nowhere, so
    // the bridge is asked whose it is.
    let ended: Arc<Mutex<Option<clip::Streamer>>> = Arc::default();
    let watch = {
        let (clip, ended) = (clip.clone(), ended.clone());
        let (area, application) = (area.to_owned(), application.to_owned());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WATCH).await;
                match clip.streamer(&area, &application).await {
                    Ok(clip::Streamer::Ours) | Err(_) => {}
                    Ok(other) => {
                        *ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(other);
                        return;
                    }
                }
            }
        })
    };

    let mut ticks = tokio::time::interval(SEND);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sequence = 0u8;
    let result = loop {
        ticks.tick().await;
        if halt.load(Ordering::Relaxed) {
            break Ok(());
        }
        match *ended.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(clip::Streamer::Another) => break Err(Ended::Taken),
            Some(_) => break Err(Ended::Failed("The Hue bridge closed the stream".into())),
            None => {}
        }
        let frame = shared.frame();
        let clock = strobe::clock();
        let lit: Vec<(u8, stream::Xyb)> = channels
            .iter()
            .map(|(channel, [cell, first])| {
                let sent = frame
                    .get(cell)
                    .or_else(|| frame.get(first))
                    .map_or([WHITE[0], WHITE[1], 0.], |light| light.sent(clock));
                (*channel, sent)
            })
            .collect();
        let packet = stream::packet(area, sequence, &lit);
        sequence = sequence.wrapping_add(1);
        match tokio::time::timeout(
            Duration::from_secs(1),
            webrtc_util::Conn::send(&conn, &packet),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => break Err(Ended::Failed(format!("The Hue stream broke: {error}"))),
            Err(_) => break Err(Ended::Failed("The Hue stream stalled".into())),
        }
    };
    watch.abort();
    let _ = conn.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge(id: &str) -> Bridge {
        Bridge {
            id: id.into(),
            name: "Bridge".into(),
            address: "10.0.0.2".into(),
            username: "user".into(),
            client_key: "00".into(),
        }
    }

    fn route(fixture: &str, bridge: &str, light: &str) -> HueRoute {
        HueRoute {
            fixture_id: fixture.into(),
            bridge_id: bridge.into(),
            light_id: light.into(),
            light_name: None,
            played: true,
        }
    }

    fn fixture(id: &str, venue: &str) -> PatchedFixture {
        PatchedFixture {
            id: id.into(),
            uid: None,
            venue_id: venue.into(),
            universe: Some(1),
            address: Some(1),
            num_channels: 0,
            manufacturer: "Philips".into(),
            model: "Hue Light".into(),
            mode_name: "Bulb".into(),
            fixture_path: crate::models::fixtures::HUE_LIGHT_PATH.into(),
            label: None,
            fixture_number: None,
            multipatch_of: None,
            address_pinned: false,
            invert_pan: false,
            invert_tilt: false,
        }
    }

    fn state(color: [f32; 3], dimmer: f32) -> PrimitiveState {
        PrimitiveState {
            dimmer,
            color,
            strobe: 0.,
            position: [0.; 2],
            speed: 0.,
            aim: None,
        }
    }

    /// Only the venue output plays is streamed: a lamp bound in another
    /// venue, or on a bridge that is not paired, is nobody's session.
    #[test]
    fn a_session_is_a_paired_bridges_lamps_in_the_venue() {
        let routes = [
            route("a", "one", "lamp-1"),
            route("b", "one", "lamp-2"),
            route("elsewhere", "one", "lamp-1"),
            route("c", "unpaired", "lamp-9"),
        ];
        let patch = [
            fixture("b", "venue"),
            fixture("a", "venue"),
            fixture("c", "venue"),
        ];
        let sessions = plan(&[bridge("one"), bridge("idle")], &routes, &patch);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].bridge.id, "one");
        assert_eq!(sessions[0].venue_id, "venue");
        assert_eq!(
            sessions[0].lights,
            [("a".into(), "lamp-1".into()), ("b".into(), "lamp-2".into())]
        );
        // A plan that says the same is the same session: it keeps playing.
        assert_eq!(sessions, plan(&[bridge("one")], &routes, &patch));
    }

    /// A bridge streams to so many lamps and no more: a venue with more of
    /// its lamps is still played, the first of them, and a second bridge
    /// has its own count.
    #[test]
    fn a_bridge_plays_no_more_lamps_than_its_area_holds() {
        use crate::models::hue::AREA_LAMPS;
        let ids: Vec<String> = (0..AREA_LAMPS + 3).map(|i| format!("f{i:02}")).collect();
        let mut routes: Vec<HueRoute> = ids
            .iter()
            .map(|id| route(id, "one", &format!("lamp-{id}")))
            .collect();
        routes.push(route("other", "two", "lamp-1"));
        // Whatever order the rows come in.
        routes.reverse();
        let mut patch: Vec<PatchedFixture> = ids.iter().map(|id| fixture(id, "venue")).collect();
        patch.push(fixture("other", "venue"));
        let sessions = plan(&[bridge("one"), bridge("two")], &routes, &patch);
        let played: Vec<&str> = sessions[0].lights.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(
            played,
            ids[..AREA_LAMPS]
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
        assert_eq!(sessions[1].lights, [("other".into(), "lamp-1".into())]);
    }

    /// A cell's colour is its chromaticity whatever its brightness, and its
    /// brightness follows its dimmer, its peak and the master.
    #[test]
    fn a_cells_light_is_a_colour_and_a_brightness() {
        let full = Light::of(&state([1., 0.2, 0.], 1.), 1.);
        let dim = Light::of(&state([0.5, 0.1, 0.], 0.5), 1.);
        assert!((full.xy[0] - dim.xy[0]).abs() < 1e-6 && (full.xy[1] - dim.xy[1]).abs() < 1e-6);
        assert!(dim.brightness < full.brightness && dim.brightness > 0.);
        let mastered = Light::of(&state([1., 0.2, 0.], 1.), 0.5);
        assert!((mastered.brightness - full.brightness / 2.).abs() < 1e-9);
        // Red and blue are different colours; black is dark.
        let blue = Light::of(&state([0., 0., 1.], 1.), 1.);
        assert!(full.xy[0] > blue.xy[0]);
        assert_eq!(Light::of(&state([0.; 3], 1.), 1.).brightness, 0.);
        assert_eq!(Light::of(&state([1.; 3], 0.), 1.).brightness, 0.);
    }

    /// A lamp's brightness is not light: a level between dark and full is
    /// sent above itself, more light is always more brightness, and dark
    /// and full are sent as they are.
    #[test]
    fn a_level_is_sent_as_the_lamps_brightness() {
        let at = |dimmer: f32| Light::of(&state([1.; 3], dimmer), 1.).sent(0.)[2];
        assert_eq!(at(0.), 0.);
        assert!((at(1.) - 1.).abs() < 1e-9);
        let levels = [0.05, 0.25, 0.5, 0.75];
        for level in levels {
            assert!(
                at(level) > f64::from(level),
                "{level} is sent as {}",
                at(level)
            );
        }
        assert!(levels.windows(2).all(|pair| at(pair[0]) < at(pair[1])));
    }

    /// A lamp that is not played is in no session: its bridge leaves it to
    /// the room, and a bridge with none played has no session at all.
    #[test]
    fn a_lamp_that_is_not_played_is_left_to_the_room() {
        let mut routes = [route("a", "one", "lamp-1"), route("b", "one", "lamp-2")];
        let patch = [fixture("a", "venue"), fixture("b", "venue")];
        routes[0].played = false;
        let sessions = plan(&[bridge("one")], &routes, &patch);
        assert_eq!(sessions[0].lights, [("b".into(), "lamp-2".into())]);
        routes[1].played = false;
        assert!(plan(&[bridge("one")], &routes, &patch).is_empty());
    }

    /// A strobing cell is sent wholly on or wholly off, and is both in turn.
    #[test]
    fn a_strobing_cell_is_gated_when_it_is_sent() {
        let mut light = Light::of(&state([1.; 3], 1.), 1.);
        assert_eq!(light.sent(0.3)[2], light.brightness);
        light.strobe = 1.;
        let sent: Vec<f64> = (0..50)
            .map(|frame| light.sent((f64::from(frame) + 0.5) * strobe::HUE_FRAME_S)[2])
            .collect();
        assert!(sent.iter().all(|b| *b == 0. || *b == light.brightness));
        assert!(sent.contains(&0.) && sent.contains(&light.brightness));
    }

    #[test]
    fn a_frame_is_the_planned_fixtures_cells() {
        let shared = Shared::new(plan(
            &[bridge("one")],
            &[route("a", "one", "lamp-1"), route("b", "one", "lamp-2")],
            &[fixture("a", "venue"), fixture("b", "venue")],
        ));
        let mut universe = UniverseState::default();
        for id in ["a:0", "b", "other:0"] {
            universe.primitives.insert(id.into(), state([1.; 3], 1.));
        }
        publish(&shared, &universe, 1.);
        assert!(shared.frame().is_empty(), "nothing is published while off");
        shared.set_on(true);
        publish(&shared, &universe, 1.);
        let mut cells: Vec<String> = shared.frame().keys().cloned().collect();
        cells.sort();
        assert_eq!(cells, ["a:0", "b:0"]);
        shared.set_on(false);
        assert!(shared.frame().is_empty(), "off forgets the frame");
    }

    /// The bench check: take real lamps over, fade them through the colours
    /// for a few seconds, and give them back; twice, so the area is made
    /// once and rewritten once. `LUMA_HUE_BENCH` is
    /// `address,application key,client key,lamp;lamp;…`, each lamp an
    /// entertainment service id of that bridge.
    #[tokio::test]
    #[ignore = "needs a paired Hue bridge: set LUMA_HUE_BENCH"]
    async fn a_real_bridge_streams_and_gives_its_lamps_back() {
        let bench = std::env::var("LUMA_HUE_BENCH").expect("LUMA_HUE_BENCH");
        let parts: Vec<&str> = bench.split(',').collect();
        let [address, username, client_key, lamps] = parts[..] else {
            panic!("LUMA_HUE_BENCH is address,application key,client key,lamp;lamp");
        };
        let session = Session {
            bridge: Bridge {
                id: "bench".into(),
                name: "Bench".into(),
                address: address.into(),
                username: username.into(),
                client_key: client_key.into(),
            },
            venue_id: "bench".into(),
            lights: lamps
                .split(';')
                .enumerate()
                .map(|(i, lamp)| (format!("fixture-{i}"), lamp.to_owned()))
                .collect(),
        };
        let shared = Arc::new(Shared::new(vec![session.clone()]));
        let host = tokio::runtime::Handle::current();
        let positions: Positions = Arc::new(move |_| host.spawn(async { Vec::new() }));
        let driver = Driver::start(shared.clone(), positions);
        let link = |shared: &Shared| shared.links().get("bench").cloned();
        for round in 0..2 {
            shared.set_on(true);
            let mut streamed = 0;
            for step in 0..200_u32 {
                let mut universe = UniverseState::default();
                for (i, (fixture, _)) in session.lights.iter().enumerate() {
                    let turn = f64::from(step) / 60. + i as f64 / 3.;
                    let wave = |shift: f64| {
                        ((turn + shift) * std::f64::consts::TAU)
                            .sin()
                            .mul_add(0.5, 0.5) as f32
                    };
                    let color = [wave(0.), wave(1. / 3.), wave(2. / 3.)];
                    universe
                        .primitives
                        .insert(format!("{fixture}:0"), state(color, 0.6));
                }
                publish(&shared, &universe, 1.);
                tokio::time::sleep(Duration::from_millis(23)).await;
                match link(&shared) {
                    Some(HueLink::Fault(why)) => panic!("round {round}: {why}"),
                    Some(HueLink::Streaming) => streamed += 1,
                    _ => {}
                }
            }
            assert!(
                streamed > 100,
                "round {round}: streamed for {streamed} of 200 ticks"
            );
            shared.set_on(false);
            // The session ends, which stops the area, before its link goes.
            let waited = std::time::Instant::now();
            while link(&shared).is_some() {
                assert!(
                    waited.elapsed() < Duration::from_secs(10),
                    "the stream did not stop"
                );
                tokio::time::sleep(POLL).await;
            }
        }
        drop(driver);
    }

    /// A fixture that is pointed out blinks white in place of its own
    /// light, on and off, and then shows its own again. Another fixture is
    /// left alone, and so is everything while output is off.
    #[test]
    fn a_fixture_pointed_out_blinks_in_place_of_its_light() {
        let shared = Shared::new(plan(
            &[bridge("one")],
            &[route("a", "one", "lamp-1"), route("b", "one", "lamp-2")],
            &[fixture("a", "venue"), fixture("b", "venue")],
        ));
        let mut universe = UniverseState::default();
        universe
            .primitives
            .insert("b:0".into(), state([1., 0., 0.], 1.));
        let red = Light::of(&state([1., 0., 0.], 1.), 1.);

        shared.blink("a");
        assert!(!shared.is_blinking(), "the lamps are not Luma's while off");
        shared.set_on(true);
        shared.blink("a");
        assert!(shared.is_blinking());

        // Over the blink the lamp is seen both lit and dark, always white.
        let mut seen = HashSet::new();
        let began = Instant::now();
        while began.elapsed() < BLINK + FLASH {
            publish(&shared, &universe, 1.);
            let frame = shared.frame();
            assert_eq!(frame["b:0"], red, "another lamp keeps its light");
            if let Some(light) = frame.get("a:0") {
                assert_eq!(light.xy, WHITE);
                seen.insert(light.brightness > 0.);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(seen.len(), 2, "lit and dark in turn");
        // Then it is its own again: dark here, since nothing lights it.
        publish(&shared, &universe, 1.);
        assert!(!shared.is_blinking());
        assert!(!shared.frame().contains_key("a:0"));
    }

    /// Lamps keep their arrangement and fill the bridge's −1 to 1; one the
    /// venue does not place sits in the middle.
    #[test]
    fn lamps_are_placed_as_the_venue_has_them() {
        let lights = [
            ("left".to_owned(), "lamp-l".to_owned()),
            ("right".to_owned(), "lamp-r".to_owned()),
            ("lost".to_owned(), "lamp-x".to_owned()),
        ];
        let world = [
            ("left:0".to_owned(), [-2., 1., 2.]),
            ("right:0".to_owned(), [4., 1., 3.]),
        ];
        let placed = places(&lights, &world);
        let of = |light: &str| placed.iter().find(|(l, _)| l == light).unwrap().1;
        assert_eq!(of("lamp-l")[0], -1.);
        assert_eq!(of("lamp-r")[0], 1.);
        assert!(of("lamp-l")[2] < of("lamp-r")[2]);
        assert_eq!(of("lamp-x"), [0.; 3]);
        assert!(placed.iter().flat_map(|(_, p)| p).all(|c| c.abs() <= 1.));
    }
}
