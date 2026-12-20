//! [`luma_scene::patch`] owns the rule and knows nothing about rows; this
//! module is the one place the rule meets `fixtures`. Three jobs, and nothing
//! else:
//!
//! - **derive** — [`plan`] solves the venue and asks the allocator where every
//!   fixture goes; [`auto_patch`] writes that answer down;
//! - **refuse** — [`edit_address`] and [`Patched::admit`] are the only doors a typed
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
use std::collections::HashMap;
use std::path::Path;

use luma_scene::patch::{
    allocate, Address, Allocation, Block, BlockId, Blocks, Footprint, Occupancy,
};
use thiserror::Error;

use crate::database::local::fixtures as fixtures_db;
use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};
use crate::fixtures::imported;
use crate::models::fixtures::{Patch, PatchedFixture};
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

    #[error("{0} has no DMX address yet, so name both a universe and an address")]
    Unpatched(String),

    /// The edit is of the fixture's one address, and its mode or its patch is
    /// not of that kind.
    #[error("{0} takes an address for each DMX break, which this cannot change")]
    Breaks(String),

    #[error("{fixture} has no address at DMX break {dmx_break}")]
    NoBreak { fixture: String, dmx_break: u32 },

    /// How many channels an address would take is not known.
    #[error("{fixture} cannot be given an address: {why}")]
    Layout { fixture: String, why: String },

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
            | PatchError::Unpatched(_)
            | PatchError::Breaks(_)
            | PatchError::NoBreak { .. }
            | PatchError::Layout { .. } => Self::Invalid(message),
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
/// The *stored* footprint of each DMX break is carried across whether or not it
/// is pinned: it is what a new address has to avoid colliding with, and
/// dropping it here is what made `next_addresses` and [`admit`] disagree about which channels
/// are free.
pub(crate) fn inputs(rows: &[PatchedFixture]) -> Vec<Block> {
    rows.iter()
        .flat_map(|row| row.patch.blocks().iter().map(move |at| (row, *at)))
        .map(|(row, (dmx_break, footprint))| Block {
            id: BlockId::new(&row.id, dmx_break),
            channels: footprint.channels(),
            address: if row.address_pinned {
                Address::Pinned(footprint)
            } else {
                Address::Derived(footprint)
            },
        })
        .collect()
}

async fn plan(
    access: &mut impl AuthorizedVenue,
    resources_root: &Path,
) -> Result<(Vec<PatchedFixture>, Allocation), String> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    let venue = crate::venue_graph::resolved(access, resources_root).await?;
    let allocation = allocate(&venue, &inputs(&rows));
    Ok((rows, allocation))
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
    let (rows, allocation) = plan(access, resources_root).await?;
    let moved = apply(access, rows, &allocation).await?;
    Ok(AutoPatchReport {
        moved,
        notes: allocation.notes.iter().map(PatchNote::from).collect(),
    })
}

/// Whole-venue and single-run allocations have the same write rules. A
/// partial plan could reuse a slot whose owner has nowhere to move. A fixture's
/// breaks are one value and are written together.
pub(crate) async fn apply(
    access: &mut VenueAccess<'_, Write>,
    rows: Vec<PatchedFixture>,
    allocation: &Allocation,
) -> Result<usize, String> {
    for note in &allocation.notes {
        if matches!(note, luma_scene::patch::Note::NoRoom { .. }) {
            return Err(PatchNote::from(note).message);
        }
    }
    let mut places: HashMap<&str, Vec<(u32, Footprint)>> = HashMap::new();
    for assignment in allocation.assignments.iter().filter(|a| !a.pinned) {
        let id = &assignment.block;
        let places = places.entry(&id.fixture).or_default();
        places.push((id.dmx_break, assignment.footprint));
    }
    let mut moved = 0;
    for mut row in rows {
        let Some(mut at) = places.remove(row.id.as_str()) else {
            continue;
        };
        at.sort_unstable();
        if at == row.patch.blocks() {
            continue;
        }
        let at = Blocks::new(at).ok_or("a fixture was given one channel twice")?;
        row.patch = Patch::At(at);
        fixtures_db::update_fixture_patch(access, &row).await?;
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
    names: HashMap<String, String>,
}

impl Patched {
    pub(crate) fn of(rows: &[PatchedFixture]) -> Self {
        Self {
            occupancy: Occupancy::of(
                inputs(rows)
                    .into_iter()
                    .filter_map(|block| Some((block.address.footprint()?, block.id))),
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
    /// against the next one. A row with no address holds none.
    pub(crate) fn readmit(&mut self, row: &PatchedFixture) -> Result<(), PatchError> {
        for (dmx_break, at) in row.patch.blocks() {
            let at = self.admit(None, at.universe(), at.address(), at.channels())?;
            self.occupancy.claim(at, BlockId::new(&row.id, *dmx_break));
        }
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

async fn held(
    access: &mut impl AuthorizedVenue,
    id: &str,
) -> Result<(Patched, PatchedFixture), PatchError> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    let patched = Patched::of(&rows);
    match rows.into_iter().find(|row| row.id == id) {
        Some(row) => Ok((patched, row)),
        None => Err(PatchError::Database(format!(
            "no fixture {id} in this venue"
        ))),
    }
}

/// The fixture's one address, for an edit that knows no other kind. Refused
/// for a fixture patched by DMX break, which is not the same as unpatched.
pub(crate) fn one_address(row: &PatchedFixture) -> Result<Option<Footprint>, PatchError> {
    match (&row.patch, row.footprint()) {
        (Patch::At(_), None) => Err(PatchError::Breaks(display_name(row))),
        (_, at) => Ok(at),
    }
}

/// What has an address of its own in the mode of an imported fixture. `None`
/// for any other, whose modes are each at one address. Refused when the file
/// does not tell, or does not agree with what the row holds.
fn layout(row: &PatchedFixture) -> Result<Option<Vec<(u32, usize)>>, PatchError> {
    let path = &row.fixture_path;
    // A row that names a file of another venue is read with no path.
    if !path.is_empty() && !imported::is_path(path) {
        return Ok(None);
    }
    let unknown = |why| PatchError::Layout {
        fixture: display_name(row),
        why,
    };
    let layout = imported::layout(path).map_err(unknown)?;
    let channels: usize = layout.iter().map(|(_, channels)| channels).sum();
    let mut blocks = row.patch.blocks().iter();
    if i64::try_from(channels) != Ok(row.num_channels)
        || !blocks.all(|(n, at)| layout.contains(&(*n, at.channels().into())))
    {
        return Err(unknown("its patch is not of the mode in its file".into()));
    }
    Ok(Some(layout))
}

fn at_one_address(layout: &[(u32, usize)]) -> bool {
    matches!(layout, [(0, _)])
}

/// Refuses rather than truncates, and the refusal happens before any write, so
/// a rejected edit leaves the database exactly as it was.
pub async fn set_address(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    universe: u16,
    address: u16,
) -> Result<(), PatchError> {
    edit_address(access, id, None, Some(universe), Some(address)).await?;
    Ok(())
}

/// An omitted coordinate stays where it is. A split patch needs an explicit
/// break number, even if only one break currently has an address. A break with
/// none is given one, at the width its file has for it, but only beside another
/// of the fixture's: a first one would make a patch that servers before data
/// format 10 refuse. Moving one pins the entire fixture.
pub async fn edit_address(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    dmx_break: Option<u32>,
    universe: Option<u16>,
    address: Option<u16>,
) -> Result<Footprint, PatchError> {
    let (patched, mut row) = held(access, id).await?;
    if row.num_channels == 0 {
        return Err(PatchError::NoFootprint(display_name(&row)));
    }
    if dmx_break.is_none() {
        one_address(&row)?;
    }
    let block = BlockId::new(id, dmx_break.unwrap_or(0));
    let mut blocks = row.patch.blocks().to_vec();
    let held = blocks.iter_mut().find(|(n, _)| *n == block.dmx_break);
    let at = if let Some((_, old)) = held {
        *old = patched.admit(
            Some(&block),
            universe.unwrap_or(old.universe()),
            address.unwrap_or(old.address()),
            old.channels(),
        )?;
        *old
    } else {
        let no_break = || PatchError::NoBreak {
            fixture: display_name(&row),
            dmx_break: block.dmx_break,
        };
        if dmx_break.is_some() && blocks.is_empty() {
            return Err(no_break());
        }
        let layout = layout(&row)?;
        let channels = match (dmx_break, &layout) {
            (None, Some(layout)) if !at_one_address(layout) => {
                return Err(PatchError::Breaks(display_name(&row)));
            }
            (None, _) => u16::try_from(row.num_channels).ok(),
            (Some(number), layout) => {
                let mut breaks = layout.iter().flatten();
                let (_, channels) = breaks.find(|(n, _)| *n == number).ok_or_else(no_break)?;
                u16::try_from(*channels).ok()
            }
        };
        let (Some(universe), Some(address)) = (universe, address) else {
            return Err(PatchError::Unpatched(display_name(&row)));
        };
        let at = patched.admit(None, universe, address, channels.unwrap_or(u16::MAX))?;
        blocks.push((block.dmx_break, at));
        blocks.sort_unstable_by_key(|(n, _)| *n);
        at
    };
    row.patch = Patch::At(Blocks::new(blocks).ok_or_else(|| "the DMX breaks overlap".to_string())?);
    row.address_pinned = true;
    fixtures_db::update_fixture_patch(access, &row).await?;
    Ok(at)
}

pub async fn set_pinned(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    pinned: bool,
) -> Result<(), PatchError> {
    let (_, mut row) = held(access, id).await?;
    if row.patch.blocks().is_empty() {
        return Err(PatchError::Unpatched(display_name(&row)));
    }
    row.address_pinned = pinned;
    Ok(fixtures_db::update_fixture_patch(access, &row).await?)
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
    let (patched, mut row) = held(access, id).await?;
    let stands = match row.patch {
        Patch::Unpatched => None,
        // A mode without channels may become one with some.
        Patch::NotDmx => Some((1, 1)),
        Patch::At(_) => one_address(&row)?.map(|at| (at.universe(), at.address())),
    };

    if matches!(row.patch, Patch::Unpatched)
        && row.num_channels > 0
        && imported::layout(&row.fixture_path).is_ok_and(|layout| !at_one_address(&layout))
    {
        return Err(PatchError::Breaks(display_name(&row)));
    }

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

    if let Some((universe, address)) = stands {
        let admitted = patched.admit(Some(&BlockId::new(id, 0)), universe, address, channels);
        let at = match admitted {
            Ok(at) => at,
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
        };
        row.patch = at.into();
    }
    row.mode_name = mode_name.to_owned();
    row.num_channels = channels.into();
    fixtures_db::update_fixture_patch(access, &row).await?;
    Ok(row)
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
