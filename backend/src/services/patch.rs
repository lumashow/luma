//! [`luma_scene::patch`] owns the rule and knows nothing about rows; this
//! module is the one place the rule meets `fixtures`. Three jobs, and nothing
//! else:
//!
//! - **derive** — [`plan`] solves the venue and asks the allocator where every
//!   fixture goes; [`auto_patch`] writes that answer down;
//! - **refuse** — [`set_address`] and [`Patched::admit`] are the only doors a typed
//!   address comes through, and both go through [`Occupancy`], so "is this
//!   address free" has exactly one implementation;
//! - **report** — [`universe_occupancy`] is the single source for any footprint
//!   strip, collisions included.
//!
//! # The invariant this buys
//!
//! An address in the database is always addressable: the writes here refuse a
//! footprint that leaves its universe, and the
//! `fixtures_address_fits_universe_*` triggers refuse it again, so a second
//! writer (a sync pull, a repair script) cannot get one
//! past. That is what lets `fixtures::engine` drop its truncation branch: the
//! condition it guarded is now unrepresentable rather than merely unlikely.

use std::borrow::Cow;
use std::path::Path;

use luma_scene::patch::{allocate, Address, Allocation, Block, BlockId, Footprint, Occupancy};
use thiserror::Error;

use crate::database::local::fixtures as fixtures_db;
use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};
use crate::models::fixtures::PatchedFixture;
use crate::models::patch::{AutoPatchReport, PatchNote, UniverseCell};

/// Both variants are *statements about the patch*, not about the call: they
/// name the universe, the address and — for a collision — the fixture already
/// there, so the page can put the cursor on the row that is in the way.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatchError {
    /// The footprint runs off the end of a universe, or starts before channel 1.
    #[error("address {address} with {channels} channels does not fit in universe {universe}: DMX addresses run 1 to 512")]
    OutOfRange {
        universe: u16,
        address: u16,
        channels: u16,
    },

    /// Both halves of the conflict are carried: the id is what a page selects
    /// by, the label is what it reads out. Only the label reaches the sentence
    /// — a uuid on screen names nothing a person can look for.
    #[error("universe {universe} address {address} collides with {conflict_label}")]
    Collision {
        universe: u16,
        address: u16,
        conflict_id: String,
        conflict_label: String,
    },

    #[error("{0} has no DMX channels, so it takes no address")]
    NoFootprint(String),

    #[error("{0} has no DMX address to pin")]
    Unpatched(String),

    #[error("{0}")]
    Database(String),
}

/// A refused address is a precondition violation, not a failure: the caller
/// asked for something the patch cannot hold, and the message already names
/// the conflict.
impl From<PatchError> for crate::error::CommandError {
    fn from(error: PatchError) -> Self {
        let message = error.to_string();
        match error {
            PatchError::OutOfRange { .. }
            | PatchError::Collision { .. }
            | PatchError::NoFootprint(_)
            | PatchError::Unpatched(_) => Self::Invalid(message),
            PatchError::Database(_) => Self::Internal(message),
        }
    }
}

impl From<String> for PatchError {
    fn from(message: String) -> Self {
        PatchError::Database(message)
    }
}

/// The patch as the allocator takes it: the rows that are in it. A light with
/// no address is not among them, so nothing that re-derives addresses gives it
/// one. Only [`set_address`] does.
///
/// The row's *stored* footprint is carried across whether or not it is pinned:
/// it is what a new address has to avoid colliding with, and dropping it here
/// is what made `next_addresses` and [`admit`] disagree about which channels
/// are free.
pub(crate) fn inputs(rows: &[PatchedFixture]) -> Vec<Block> {
    rows.iter()
        .filter_map(|row| {
            let footprint = row.footprint()?;
            Some(Block {
                id: BlockId::new(&row.id, 0),
                channels: footprint.channels(),
                address: if row.address_pinned {
                    Address::Pinned(footprint)
                } else {
                    Address::Derived(footprint)
                },
            })
        })
        .collect()
}

async fn plan(
    access: &mut impl AuthorizedVenue,
    resources_root: &Path,
) -> Result<(Vec<Block>, Allocation), String> {
    let blocks = inputs(&fixtures_db::get_patched_fixtures(access).await?);
    let venue = crate::venue_graph::resolved(access, resources_root).await?;
    let allocation = allocate(&venue, &blocks);
    Ok((blocks, allocation))
}

/// **Keeps hand-set addresses.** A pinned fixture stays where a person put
/// it and the rest of the rig is packed around it, exactly as [`allocate`]
/// does for every other path — a new fixture, a distribution,
/// [`next_addresses`]. A pin that Auto Patch threw away would be a pin that
/// meant nothing; unpinning is the gesture that hands an address back.
pub async fn auto_patch(
    access: &mut VenueAccess<'_, Write>,
    resources_root: &Path,
) -> Result<AutoPatchReport, String> {
    let (before, allocation) = plan(access, resources_root).await?;
    let moved = apply(access, before, &allocation).await?;
    Ok(AutoPatchReport {
        moved,
        notes: allocation.notes.iter().map(PatchNote::from).collect(),
    })
}

/// Whole-venue and single-run allocations have the same write rules. A
/// partial plan could reuse a slot whose owner has nowhere to move.
pub(crate) async fn apply(
    access: &mut VenueAccess<'_, Write>,
    before: Vec<Block>,
    allocation: &Allocation,
) -> Result<usize, String> {
    for note in &allocation.notes {
        if matches!(note, luma_scene::patch::Note::NoRoom { .. }) {
            return Err(PatchNote::from(note).message);
        }
    }
    if allocation
        .assignments
        .iter()
        .any(|a| a.block.dmx_break != 0)
    {
        return Err("Only the first DMX break can be stored".into());
    }
    let held: std::collections::HashMap<_, _> = before
        .into_iter()
        .filter_map(|b| Some((b.id, b.address.footprint()?)))
        .collect();
    let mut moved = 0;
    for assignment in &allocation.assignments {
        let id = &assignment.block;
        let at = assignment.footprint;
        if assignment.pinned || held.get(id) == Some(&at) {
            continue;
        }
        fixtures_db::update_fixture_address(
            access,
            &id.fixture,
            i64::from(at.universe()),
            i64::from(at.address()),
            false,
        )
        .await?;
        moved += 1;
    }
    Ok(moved)
}

/// `run` of `None` asks for run-less addresses.
pub async fn next_addresses(
    access: &mut impl AuthorizedVenue,
    resources_root: &Path,
    run: Option<&str>,
    channels: u16,
    count: usize,
) -> Result<Vec<Footprint>, String> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    let venue = crate::venue_graph::resolved(access, resources_root).await?;
    Ok(luma_scene::patch::next_addresses(
        &venue,
        &inputs(&rows),
        run,
        channels,
        count,
    ))
}

/// Built from the database rather than from an allocation on purpose: a
/// collision is a property of what is *stored*, and asking the allocator would
/// only ever describe a patch nobody has written yet.
///
/// The names ride with the footprints rather than being looked up beside them,
/// so a refusal cannot name a fixture from a different read of the table than
/// the one that found the conflict.
#[derive(Debug, Clone)]
pub struct Patched {
    occupancy: Occupancy,
    names: std::collections::HashMap<String, String>,
}

impl Patched {
    pub(crate) fn of(rows: &[PatchedFixture]) -> Self {
        Self {
            occupancy: Occupancy::of(
                rows.iter()
                    .filter_map(|row| row.footprint().map(|f| (f, BlockId::new(&row.id, 0)))),
            ),
            names: rows
                .iter()
                .map(|row| (row.id.clone(), display_name(row)))
                .collect(),
        }
    }

    /// `mover` is the fixture being addressed, so re-addressing a fixture to
    /// where it already is does not collide with itself. `None` for a fixture
    /// that does not exist yet.
    pub fn admit(
        &self,
        mover: Option<&BlockId>,
        universe: u16,
        address: u16,
        channels: u16,
    ) -> Result<Footprint, PatchError> {
        let footprint =
            Footprint::new(universe, address, channels).ok_or(PatchError::OutOfRange {
                universe,
                address,
                channels,
            })?;
        let mut free = Cow::Borrowed(&self.occupancy);
        if let Some(mover) = mover {
            free.to_mut().release(mover);
        }
        match free.conflict(&footprint) {
            Some(conflict) => Err(PatchError::Collision {
                universe,
                address,
                conflict_label: self.name(conflict),
                conflict_id: conflict.to_string(),
            }),
            None => Ok(footprint),
        }
    }

    /// Admit a returning fixture where `row` has it, and hold its channels
    /// against the next one. A row with no channels or no address holds none.
    pub(crate) fn readmit(&mut self, row: &PatchedFixture) -> Result<(), PatchError> {
        let (Some(universe), Some(address), 1..) = (row.universe, row.address, row.num_channels)
        else {
            return Ok(());
        };
        let narrow = |value: i64| u16::try_from(value).unwrap_or(u16::MAX);
        let footprint = self.admit(
            None,
            narrow(universe),
            narrow(address),
            narrow(row.num_channels),
        )?;
        self.occupancy.claim(footprint, BlockId::new(&row.id, 0));
        self.names.insert(row.id.clone(), display_name(row));
        Ok(())
    }

    /// What a fixture is called, or its id when the patch no longer holds it —
    /// which is not a state a refusal can be in, and not one worth a `Result`.
    fn name(&self, id: &str) -> String {
        self.names
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    pub fn conflict(&self, footprint: &Footprint) -> Option<&str> {
        self.occupancy.conflict(footprint)
    }
}

fn display_name(row: &PatchedFixture) -> String {
    row.label.clone().unwrap_or_else(|| row.model.clone())
}

pub async fn occupancy(access: &mut impl AuthorizedVenue) -> Result<Patched, String> {
    Ok(Patched::of(
        &fixtures_db::get_patched_fixtures(access).await?,
    ))
}

/// Refuses rather than truncates, and the refusal happens before any write, so
/// a rejected edit leaves the database exactly as it was.
pub async fn set_address(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    universe: u16,
    address: u16,
) -> Result<(), PatchError> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    let row = rows
        .iter()
        .find(|row| row.id == id)
        .ok_or_else(|| PatchError::Database(format!("no fixture {id} in this venue")))?;
    if row.num_channels == 0 {
        return Err(PatchError::NoFootprint(display_name(row)));
    }
    let channels = u16::try_from(row.num_channels).unwrap_or(u16::MAX);

    let footprint =
        Patched::of(&rows).admit(Some(&BlockId::new(id, 0)), universe, address, channels)?;

    fixtures_db::update_fixture_address(
        access,
        id,
        i64::from(footprint.universe()),
        i64::from(footprint.address()),
        true,
    )
    .await?;
    Ok(())
}

pub async fn set_pinned(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    pinned: bool,
) -> Result<(), PatchError> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    let unpatched = |row: &&PatchedFixture| row.id == id && row.address.is_none();
    if let Some(row) = rows.iter().find(unpatched) {
        return Err(PatchError::Unpatched(display_name(row)));
    }
    match fixtures_db::update_fixture_pin(access, id, pinned).await? {
        1 => Ok(()),
        _ => Err(PatchError::Database(format!(
            "no fixture {id} in this venue"
        ))),
    }
}

/// A mode is a **width**, so changing it is an addressing decision: the fixture
/// keeps its address when the new footprint is admitted there, and otherwise
/// the allocator is asked for the next free slot. `allow_move` is what makes
/// that second case a question rather than a surprise — the page calls with it
/// off, shows the refusal, and calls again with it on if the human says yes.
/// There is no separate dry run, because a refusal *is* the dry run's answer
/// and a second entry point would be a second chance to disagree with this one.
/// A light with no address has nothing to decide, and still has none after.
pub async fn set_mode(
    access: &mut VenueAccess<'_, Write>,
    resources_root: &Path,
    id: &str,
    mode_name: &str,
    allow_move: bool,
) -> Result<PatchedFixture, PatchError> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    let row = rows
        .iter()
        .find(|row| row.id == id)
        .ok_or_else(|| PatchError::Database(format!("no fixture {id} in this venue")))?;

    let definition = crate::fixtures::definition(resources_root, &row.fixture_path)
        .map_err(PatchError::Database)?;
    let mode = definition
        .modes
        .iter()
        .find(|mode| mode.name == mode_name)
        .ok_or_else(|| {
            PatchError::Database(format!(
                "{} {} has no mode {mode_name}",
                row.manufacturer, row.model
            ))
        })?;
    let channels = u16::try_from(mode.channels.len()).unwrap_or(u16::MAX);

    let footprint = if let (Some(universe), Some(address)) = (row.universe, row.address) {
        let universe = u16::try_from(universe).unwrap_or(u16::MAX);
        let address = u16::try_from(address).unwrap_or(u16::MAX);
        Some(
            match Patched::of(&rows).admit(Some(&BlockId::new(id, 0)), universe, address, channels)
            {
                Ok(footprint) => footprint,
                Err(refusal) if !allow_move => return Err(refusal),
                // The allocator, not a local scan: `next_addresses` is the one
                // place that answers "where is there room".
                Err(_) => *next_addresses(access, resources_root, None, channels, 1)
                    .await?
                    .first()
                    .ok_or(PatchError::OutOfRange {
                        universe,
                        address,
                        channels,
                    })?,
            },
        )
    } else {
        None
    };

    fixtures_db::update_fixture_mode(
        access,
        id,
        mode_name,
        i64::from(channels),
        footprint.map(|f| f.universe().into()),
        footprint.map(|f| f.address().into()),
    )
    .await?;
    fixtures_db::get_patched_fixtures(access)
        .await?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or_else(|| PatchError::Database(format!("no fixture {id} in this venue")))
}

pub async fn universe_occupancy(
    access: &mut impl AuthorizedVenue,
    universe: u16,
) -> Result<Vec<UniverseCell>, String> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    Ok(Patched::of(&rows)
        .occupancy
        .cells(universe)
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            #[allow(clippy::cast_possible_truncation)]
            UniverseCell::new(index as u16 + 1, cell, |id| {
                rows.iter()
                    .find(|row| row.id == id)
                    .map_or((None, false), |row| (row.label.clone(), row.address_pinned))
            })
        })
        .collect())
}

pub async fn universes_in_use(access: &mut impl AuthorizedVenue) -> Result<Vec<u16>, String> {
    Ok(occupancy(access).await?.occupancy.universes().collect())
}

#[cfg(test)]
mod tests;
