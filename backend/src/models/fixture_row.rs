//! [`PatchedFixture`] as the database, sync and JSON spell it.
//!
//! A light whose whole mode is at one address has `universe` and `address`,
//! as every row did before DMX breaks, so an older build still reads it. Any
//! other patch is in `dmx_blocks` as `[[break, universe, address, channels],
//! …]`, and the two are then null. Nothing else knows either spelling.

use luma_scene::patch::{Blocks, Footprint};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use super::fixtures::{Patch, PatchedFixture};

#[derive(Serialize, Deserialize, Clone, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct FixtureRow {
    pub id: String,
    pub uid: Option<String>,
    pub venue_id: String,
    pub universe: Option<i64>,
    pub address: Option<i64>,
    pub num_channels: i64,
    pub manufacturer: String,
    pub model: String,
    pub mode_name: String,
    pub fixture_path: String,
    pub label: Option<String>,
    pub address_pinned: bool,
    pub fixture_number: Option<String>,
    pub multipatch_of: Option<String>,
    #[serde(default)]
    pub invert_pan: bool,
    #[serde(default)]
    pub invert_tilt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dmx_blocks: Option<String>,
}

impl FixtureRow {
    /// A stored row. One whose patch does not read is in no patch, so nothing
    /// is sent to it and the rest of its venue still opens.
    pub fn read(self) -> PatchedFixture {
        let patch = self.patch().unwrap_or_else(|error| {
            log::warn!("[patch] fixture {} is left unpatched: {error}", self.id);
            Patch::Unpatched
        });
        self.with(patch)
    }

    fn patch(&self) -> Result<Patch, String> {
        match (self.universe, self.address, &self.dmx_blocks) {
            (None, None, None) if !self.address_pinned => Ok(Patch::Unpatched),
            (Some(_), Some(_), None) if self.num_channels == 0 => Ok(Patch::NotDmx),
            (Some(universe), Some(address), None) => {
                footprint(universe, address, self.num_channels).map(Patch::from)
            }
            (None, None, Some(text)) => blocks(text, self.num_channels).map(Patch::At),
            _ => Err("its address is half there or there twice".into()),
        }
    }

    fn with(self, patch: Patch) -> PatchedFixture {
        PatchedFixture {
            id: self.id,
            uid: self.uid,
            venue_id: self.venue_id,
            address_pinned: self.address_pinned && patch != Patch::Unpatched,
            patch,
            num_channels: self.num_channels,
            manufacturer: self.manufacturer,
            model: self.model,
            mode_name: self.mode_name,
            fixture_path: self.fixture_path,
            label: self.label,
            fixture_number: self.fixture_number,
            multipatch_of: self.multipatch_of,
            invert_pan: self.invert_pan,
            invert_tilt: self.invert_tilt,
        }
    }
}

fn footprint(universe: i64, address: i64, channels: i64) -> Result<Footprint, String> {
    let at = || {
        Footprint::new(
            universe.try_into().ok()?,
            address.try_into().ok()?,
            channels.try_into().ok()?,
        )
    };
    at().ok_or_else(|| format!("{channels} channels at {universe}/{address} are not in a universe"))
}

fn blocks(text: &str, num_channels: i64) -> Result<Blocks, String> {
    let read: Vec<[u32; 4]> = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let mut blocks = Vec::with_capacity(read.len());
    let mut taken = 0;
    for [number, universe, address, channels] in read {
        blocks.push((
            number,
            footprint(universe.into(), address.into(), channels.into())?,
        ));
        taken += i64::from(channels);
    }
    let scalar = matches!(blocks[..], [(0, _)]) && taken == num_channels;
    Blocks::new(blocks)
        .filter(|_| taken <= num_channels && !scalar)
        .ok_or_else(|| format!("{text} is not a patch of {num_channels} channels"))
}

impl TryFrom<FixtureRow> for PatchedFixture {
    type Error = String;

    fn try_from(row: FixtureRow) -> Result<Self, String> {
        let patch = row.patch()?;
        Ok(row.with(patch))
    }
}

impl From<PatchedFixture> for FixtureRow {
    fn from(fixture: PatchedFixture) -> Self {
        let (at, dmx_blocks) = match (&fixture.patch, fixture.footprint()) {
            (Patch::Unpatched, _) => (None, None),
            // Builds before format 9 need an address in every row.
            (Patch::NotDmx, _) => (Some((1, 1)), None),
            (_, Some(at)) => (Some((at.universe(), at.address())), None),
            (Patch::At(blocks), None) => {
                let blocks = blocks.as_slice().iter();
                let wire: Vec<_> = blocks
                    .map(|(n, at)| (n, at.universe(), at.address(), at.channels()))
                    .collect();
                (None, Some(serde_json::json!(wire).to_string()))
            }
        };
        Self {
            id: fixture.id,
            uid: fixture.uid,
            venue_id: fixture.venue_id,
            universe: at.map(|at| at.0.into()),
            address: at.map(|at| at.1.into()),
            num_channels: fixture.num_channels,
            manufacturer: fixture.manufacturer,
            model: fixture.model,
            mode_name: fixture.mode_name,
            fixture_path: fixture.fixture_path,
            label: fixture.label,
            address_pinned: fixture.address_pinned,
            fixture_number: fixture.fixture_number,
            multipatch_of: fixture.multipatch_of,
            invert_pan: fixture.invert_pan,
            invert_tilt: fixture.invert_tilt,
            dmx_blocks,
        }
    }
}
