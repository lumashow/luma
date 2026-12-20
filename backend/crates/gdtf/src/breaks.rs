//! Where a mode's channels are patched: an address for each DMX break
//! ("DMX Channel", "Break").
//!
//! This reads addresses only, so a mode has its breaks whether or not Luma can
//! drive it.

use std::collections::BTreeMap;

use roxmltree::Node;

use crate::dmx::{slots, UNIVERSE};
use crate::geometry::Tree;
use crate::{child, children, name, refuse, Refused};

/// Published modes have at most three.
const MAX_BREAKS: usize = 16;

/// One DMX break: a run of slots with an address of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Break {
    /// `DMXBreak`, from 1.
    pub number: u32,
    /// Slots from its address to its last channel, gaps included: 1 to 512.
    pub footprint: usize,
    /// The index of its first slot in the mode's flat channel list.
    pub start: usize,
}

impl Break {
    /// Its number in a patch, which counts from 0 as MVR does.
    #[must_use]
    pub fn patch(&self) -> u32 {
        self.number - 1
    }
}

/// The breaks of a mode, by number.
///
/// Laid end to end they make the flat channel list. That is an index and not
/// an address: each break is patched by itself, and the list may be longer than
/// a universe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breaks(Vec<Break>);

impl Breaks {
    #[must_use]
    pub fn as_slice(&self) -> &[Break] {
        &self.0
    }

    /// Whether the first break is the only one, so that one address has all of
    /// the mode.
    #[must_use]
    pub fn at_one_address(&self) -> bool {
        matches!(self.0[..], [Break { number: 1, .. }])
    }

    /// The flat index of `slot`, an offset from the address of break `number`.
    #[must_use]
    pub fn flat(&self, number: u32, slot: usize) -> Option<usize> {
        let found = self.0.iter().find(|b| b.number == number)?;
        (slot < found.footprint).then(|| found.start + slot)
    }

    /// The break a flat index is in, and its offset from that break's address.
    #[must_use]
    pub fn locate(&self, flat: usize) -> Option<(u32, usize)> {
        let found = self.0.iter().rfind(|b| b.start <= flat)?;
        let slot = flat - found.start;
        (slot < found.footprint).then_some((found.number, slot))
    }
}

/// How the channels of a top level geometry are moved where it is used.
pub enum Use {
    /// The mode's own geometry.
    Own,
    /// Through a reference, with its `Break`s: number and slots to add.
    Reference(Vec<(u32, usize)>),
    /// Through a reference in a referenced geometry. The specification does not
    /// say whether the offsets add up.
    Nested,
}

impl Use {
    /// The use that `reference`, found in this one, makes of its target.
    pub fn through(&self, reference: Node) -> Result<Self, Refused> {
        Ok(match self {
            Self::Own => Self::Reference(offsets(reference)?),
            _ => Self::Nested,
        })
    }

    /// The break a channel lands in and the slots its offsets move by.
    fn place(&self, dmx_break: &str) -> Result<(u32, usize), Refused> {
        let offsets = match self {
            Self::Own => return Ok((number(dmx_break)?, 0)),
            Self::Reference(offsets) => offsets,
            Self::Nested => return refuse("a reference inside a referenced geometry has channels"),
        };
        let Some((&last, others)) = offsets.split_last() else {
            return refuse("a GeometryReference to a geometry with channels has no Break");
        };
        // The last `Break` is the one for "Overwrite", even where it repeats
        // the number of another.
        if dmx_break == "Overwrite" {
            return Ok(last);
        }
        let number = number(dmx_break)?;
        let mut given = others.iter().filter(|(n, _)| *n == number);
        match (given.next(), given.next()) {
            (Some(&one), None) => Ok(one),
            (None, _) if last.0 == number => Ok(last),
            (None, _) => refuse(format!("a GeometryReference has no Break {number}")),
            (Some(_), Some(_)) => refuse(format!("a GeometryReference repeats Break {number}")),
        }
    }
}

fn number(text: &str) -> Result<u32, Refused> {
    if text.len() > crate::MAX_NAME {
        return refuse("DMXBreak is too long");
    }
    match text.trim().parse() {
        Ok(n) if n > 0 => Ok(n),
        _ => refuse(format!("{text:?} is not a DMX break here")),
    }
}

fn offsets(reference: Node) -> Result<Vec<(u32, usize)>, Refused> {
    let mut given = Vec::new();
    for node in children(reference, "Break") {
        if given.len() == MAX_BREAKS {
            return refuse("a GeometryReference has too many Breaks");
        }
        // Past the break's 512 is only an error for a channel that lands there.
        let offset = node.attribute("DMXOffset").unwrap_or("1");
        if offset.len() > crate::MAX_NAME {
            return refuse("DMXOffset is too long");
        }
        let Some(add) = offset
            .trim()
            .parse()
            .ok()
            .and_then(|o: u16| o.checked_sub(1))
        else {
            return refuse("DMXOffset is not a DMX slot");
        };
        given.push((
            number(node.attribute("DMXBreak").unwrap_or("1"))?,
            add.into(),
        ));
    }
    Ok(given)
}

/// One of the places a channel is patched at.
pub struct Place {
    /// The geometry it controls there, in the mode's [`Tree`].
    pub part: usize,
    pub number: u32,
    /// Offsets from the address of break `number`, most significant first.
    pub slots: Vec<usize>,
}

/// Every place of a `DMXChannel`: one for each use of its geometry, and none
/// for a virtual channel.
pub fn places(tree: &Tree, channel: Node) -> Result<Vec<Place>, Refused> {
    let offsets = slots(name(channel, "Offset")?)?;
    if offsets.is_empty() {
        return Ok(Vec::new());
    }
    let geometry = name(channel, "Geometry")?;
    let parts = tree.named(geometry)?;
    let dmx_break = channel.attribute("DMXBreak").unwrap_or("1");
    let place = |&part: &usize| {
        let (number, add) = tree.used(part).place(dmx_break)?;
        Ok(Place {
            part,
            number,
            slots: offsets.iter().map(|slot| slot + add).collect(),
        })
    };
    parts.iter().map(place).collect()
}

/// The breaks of `mode`. Refused when a channel's slots are not certain, are
/// past the 512 of its break, or are another's.
pub fn read(tree: &Tree, mode: Node) -> Result<Breaks, Refused> {
    let Some(channels) = child(mode, "DMXChannels") else {
        return refuse("no DMXChannels");
    };
    let mut claimed: BTreeMap<u32, [bool; UNIVERSE]> = BTreeMap::new();
    for channel in children(channels, "DMXChannel") {
        for Place { number, slots, .. } in places(tree, channel)? {
            if claimed.len() == MAX_BREAKS && !claimed.contains_key(&number) {
                return refuse("too many DMX breaks");
            }
            let claimed = claimed.entry(number).or_insert([false; UNIVERSE]);
            for slot in slots {
                let at = slot + 1;
                match claimed.get_mut(slot) {
                    Some(free @ false) => *free = true,
                    Some(_) => return refuse(format!("DMX break {number} uses slot {at} twice")),
                    None => return refuse(format!("DMX break {number} reaches slot {at}")),
                }
            }
        }
    }
    let mut start = 0;
    let breaks = claimed.into_iter().map(|(number, claimed)| {
        let footprint = claimed.iter().rposition(|&c| c).map_or(0, |last| last + 1);
        start += footprint;
        Break {
            number,
            footprint,
            start: start - footprint,
        }
    });
    Ok(Breaks(breaks.collect()))
}
