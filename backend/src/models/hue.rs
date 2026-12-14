use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How many lamps a bridge streams to at once. An entertainment area holds
/// no more (a `BSB002` refuses an eleventh) and a bridge streams to one
/// area at a time, so a venue with more of a bridge's lamps says which it
/// plays ([`HueRoute::played`]).
pub const AREA_LAMPS: usize = 10;

/// Which of `routes` a bridge plays, given the fixtures of the venue output
/// plays: the ones among them that are played. The table keeps a bridge to
/// [`AREA_LAMPS`] of them where a lamp is turned on; should it ever hold
/// more, the first by fixture id are the ones, and a lamp two fixtures
/// claim is the first one's, so a bridge is never sent an area it refuses.
/// The one rule, read by the driver's plan and by the page that counts
/// what follows Luma.
#[must_use]
pub fn streamed<'a>(routes: &'a [HueRoute], in_venue: impl Fn(&str) -> bool) -> Vec<&'a HueRoute> {
    let mut routes: Vec<&HueRoute> = routes
        .iter()
        .filter(|route| route.played && in_venue(&route.fixture_id))
        .collect();
    routes.sort_by(|a, b| a.fixture_id.cmp(&b.fixture_id));
    let mut taken = std::collections::HashSet::new();
    let mut held: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    routes.retain(|route| {
        if !taken.insert((route.bridge_id.as_str(), route.light_id.as_str())) {
            return false;
        }
        let held = held.entry(route.bridge_id.as_str()).or_default();
        *held += 1;
        *held <= AREA_LAMPS
    });
    routes
}

/// A Hue bridge: one this machine is paired with, one found on the network,
/// or both.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HueBridge {
    /// The bridge's own id, lowercase: what a route names.
    pub id: String,
    pub name: String,
    /// Where it answers; a paired bridge keeps the last place it did.
    pub address: String,
    /// Its link button was pressed for this machine, which holds its keys.
    pub paired: bool,
    /// It answered on the network just now.
    pub found: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HueLight {
    /// What a route names: the lamp's entertainment service on its bridge.
    pub id: String,
    pub name: String,
    /// How many colours it takes at once: 1 for a bulb, several for a
    /// gradient strip.
    pub cells: usize,
}

/// Which lamp is a fixture: a row of `fixture_routes` whose kind is `hue`.
/// This machine's wiring, never synced.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HueRoute {
    pub fixture_id: String,
    pub bridge_id: String,
    pub light_id: String,
    /// What the lamp was called when it was bound, so it is still shown by
    /// name when its bridge does not answer.
    pub light_name: Option<String>,
    /// Whether the bridge plays it. A lamp that is not played keeps its
    /// fixture and its place and is left to the room.
    pub played: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", tag = "state", content = "detail")]
pub enum HueLink {
    /// Taking the lamps over: writing the area and opening the stream.
    Connecting,
    /// The lamps follow Luma.
    Streaming,
    /// The bridge refuses or cannot be reached; why. It is tried again.
    Fault(String),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HueOutput {
    /// Off at every launch: a bridge's lamps stay the room's until someone
    /// turns it on.
    pub on: bool,
    /// By bridge id; a bridge with no lamp in the venue has none.
    pub links: BTreeMap<String, HueLink>,
}
