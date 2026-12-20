//! A mode's channels ("DMX Mode Collect") as Luma's [`Control`].
//!
//! A channel is driven when its file says exactly what its values do: pan and
//! tilt in degrees, a level from 0 to 1 across the whole channel, a shutter's
//! open, closed and strobe ranges, and the slots of a colour wheel that alone
//! colours the light. Any other channel is held at its default and noted. A
//! mode whose pan or tilt cannot be driven is refused: a head aimed wrong is
//! worse than one that is not there.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use luma_fixture::control::{
    Attr, CellRef, Channel as Slot, Control, Entry, Mode, Range, Ranges, SlotRef, State, WheelSlot,
};
use luma_scene::spectrum::{apply, XYZ_TO_SRGB};
use roxmltree::Node;

use crate::breaks::{places, Breaks};
use crate::geometry::{Axis, Rig, Tree};
use crate::value::{dmx, float};
use crate::{child, children, name, refuse, text, Budget, Note, Refused};

pub const UNIVERSE: usize = 512;
/// `Control` drives a value of at most three bytes.
const DRIVEN_BYTES: usize = 3;
/// What [`Control`] calls the one wheel a mode drives.
const WHEEL: &str = "colour";
/// A byte selects no more.
const MAX_SLOTS: usize = 256;
/// What the light engine works out for a cell a channel drives, against the
/// [`Budget`].
const CELL: usize = 256;

/// A `DMXChannel` at one of its places.
pub struct Channel<'a, 'i> {
    node: Node<'a, 'i>,
    geometry: &'a str,
    place: Place,
    functions: Rc<[Function<'a, 'i>]>,
}

/// Where a channel is in the [`Tree`] and the mode's channel list.
pub struct Place {
    part: Result<usize, Refused>,
    /// Most significant first. Empty for a virtual channel.
    slots: Vec<usize>,
}

impl Place {
    const VIRTUAL: Self = Self {
        part: Ok(0),
        slots: Vec::new(),
    };

    /// The one place of a channel in a mode with one address, whose channel
    /// list is the offsets from it.
    pub fn single(tree: &Tree, node: Node) -> Result<Vec<Self>, Refused> {
        let geometry = name(node, "Geometry")?;
        let slots = slots(text(node, "Offset"))?;
        if slots.is_empty() {
            return Ok(vec![Self::VIRTUAL]);
        }
        match node.attribute("DMXBreak").unwrap_or("1") {
            "1" => Ok(vec![Self {
                part: tree.find(geometry),
                slots,
            }]),
            other => refuse(format!(
                "a channel of {geometry:?} is patched at DMX break {other}: only a \
                 fixture with one address is supported"
            )),
        }
    }

    /// Every place of a channel, in the flat list of `breaks`.
    pub fn every(tree: &Tree, breaks: &Breaks, node: Node) -> Result<Vec<Self>, Refused> {
        let mut found = Vec::new();
        for place in places(tree, node)? {
            let flat = |&slot: &usize| breaks.flat(place.number, slot);
            found.push(Self {
                part: Ok(place.part),
                slots: (place.slots.iter().map(flat).collect::<Option<_>>())
                    .ok_or_else(|| Refused("a channel is outside its break".into()))?,
            });
        }
        if found.is_empty() {
            found.push(Self::VIRTUAL);
        }
        Ok(found)
    }
}

struct Function<'a, 'i> {
    node: Node<'a, 'i>,
    /// `Channel.Logical.Function`, as a link names it.
    link: String,
    attribute: &'a str,
    /// The values it covers, at the channel's width, both ends in.
    dmx: [u32; 2],
    phys: [f64; 2],
}

impl Function<'_, '_> {
    /// Whether the file gives its physical ends in the attribute's unit. 0 to 1
    /// is the default, and editors write it out for a function nobody measured.
    fn measured(&self) -> bool {
        self.phys != [0.0, 1.0]
    }

    /// Whether what it does rests on more than its own value: another channel,
    /// or a curve.
    fn conditional(&self) -> bool {
        ["ModeMaster", "DMXProfile"]
            .iter()
            .any(|a| !text(self.node, a).is_empty())
    }
}

pub struct Patch {
    pub control: Control,
    /// Pan's and tilt's travel, Luma's degrees.
    pub travel: [[f32; 2]; 2],
}

/// The channels of `mode`, each as often as `place` puts it.
pub fn channels<'a, 'i>(
    mode: Node<'a, 'i>,
    budget: &Budget,
    place: impl Fn(Node) -> Result<Vec<Place>, Refused>,
) -> Result<Vec<Channel<'a, 'i>>, Refused> {
    let Some(all) = child(mode, "DMXChannels") else {
        return refuse("no DMXChannels");
    };
    let mut channels = Vec::new();
    for node in children(all, "DMXChannel") {
        let geometry = name(node, "Geometry")?;
        let places = place(node)?;
        let width = places.first().map_or(0, |p| p.slots.len());
        let functions = functions(node, geometry, width, budget)?;
        if places.len() > 1 {
            let links: usize = functions.iter().map(|f| f.link.len()).sum();
            budget.spend((weight(node) + links).saturating_mul(places.len() - 1))?;
        }
        channels.extend(places.into_iter().map(|place| Channel {
            node,
            geometry,
            place,
            functions: functions.clone(),
        }));
    }
    Ok(channels)
}

/// About the bytes a channel takes at each of its places, where every function
/// can leave a note.
fn weight(channel: Node) -> usize {
    let attributes = |node: Node| -> usize { node.attributes().map(|a| 8 + a.value().len()).sum() };
    channel
        .descendants()
        .map(|node| 64 + attributes(node))
        .sum()
}

/// The functions of a channel of `slots` bytes.
fn functions<'a, 'i>(
    node: Node<'a, 'i>,
    geometry: &str,
    slots: usize,
    budget: &Budget,
) -> Result<Rc<[Function<'a, 'i>]>, Refused> {
    // A virtual channel has no width of its own. Its values are never sent.
    let width = if slots == 0 { 4 } else { slots };
    let mut functions = Vec::new();
    let mut first = None;
    for logical in children(node, "LogicalChannel") {
        let feature = name(logical, "Attribute")?;
        let channel = first.get_or_insert_with(|| format!("{geometry}_{feature}"));
        for (i, f) in children(logical, "ChannelFunction").enumerate() {
            let attribute = text(f, "Attribute");
            let own = match f.attribute("Name") {
                Some(name) => name.to_string(),
                None => format!("{attribute} {}", i + 1),
            };
            // The link spells out names the file states once.
            budget.spend(channel.len() + feature.len() + own.len())?;
            functions.push(Function {
                node: f,
                link: format!("{channel}.{feature}.{own}"),
                attribute,
                dmx: [dmx(f.attribute("DMXFrom").unwrap_or("0/1"), width)?, 0],
                phys: [float(f, "PhysicalFrom", 0.0)?, float(f, "PhysicalTo", 1.0)?],
            });
        }
    }
    until_next(functions.iter_mut().map(|f| &mut f.dmx), max(width));
    Ok(functions.into())
}

/// "None" or nothing is a virtual channel.
pub fn slots(offset: &str) -> Result<Vec<usize>, Refused> {
    if matches!(offset.trim(), "" | "None") {
        return Ok(Vec::new());
    }
    let slots: Option<Vec<usize>> = offset
        .split(',')
        .map(|o| {
            let o: usize = o.trim().parse().ok()?;
            (1..=UNIVERSE).contains(&o).then(|| o - 1)
        })
        .collect();
    match slots {
        Some(slots) if slots.len() <= 4 => Ok(slots),
        _ => refuse(format!("Offset {offset:?} is not up to four DMX slots")),
    }
}

fn max(width: usize) -> u32 {
    u32::MAX >> (8 * (4 - width))
}

/// Ends each `[from, to]` one before the next one starts, and the last at
/// `last`.
fn until_next<'a>(spans: impl Iterator<Item = &'a mut [u32; 2]>, last: u32) {
    let mut spans: Vec<_> = spans.collect();
    spans.sort_unstable_by_key(|s| Reverse(s[0]));
    let mut to = last;
    let mut above = None;
    for span in spans {
        if let Some(start) = above.filter(|&start| start > span[0]) {
            to = start - 1;
        }
        above = Some(span[0]);
        span[1] = to;
    }
}

/// The part of the one patched channel that has an `attribute` function.
pub fn driver(channels: &[Channel], attribute: &str) -> Result<usize, Refused> {
    let mut found = channels.iter().filter(|c| c.drives(attribute));
    match (found.next(), found.next()) {
        (Some(c), None) => c.place.part.clone(),
        (None, _) => refuse(format!("no {attribute} channel")),
        (Some(_), Some(_)) => refuse(format!("more than one {attribute} channel")),
    }
}

/// The geometries with a channel that may turn them if they can turn: any but
/// one that only sets the light, sent or virtual, since what else an attribute
/// does is not known here.
pub fn turning<'a>(channels: &[Channel<'a, '_>]) -> BTreeSet<&'a str> {
    let light = |f: &Function| {
        level(f.attribute).is_some()
            || ["Shutter", "Color"]
                .iter()
                .any(|a| f.attribute.starts_with(a))
    };
    channels
        .iter()
        .filter(|c| c.functions.is_empty() || !c.functions.iter().all(light))
        .map(|c| c.geometry)
        .collect()
}

impl Channel<'_, '_> {
    pub fn drives(&self, attribute: &str) -> bool {
        !self.place.slots.is_empty() && self.functions.iter().any(|f| f.attribute == attribute)
    }

    /// Whether two functions start on one value, so that neither says which
    /// of them a value means.
    fn overlaps(&self) -> bool {
        let starts: BTreeSet<u32> = self.functions.iter().map(|f| f.dmx[0]).collect();
        starts.len() < self.functions.len()
    }

    fn last(&self) -> u32 {
        max(self.place.slots.len())
    }

    /// Whether any of it has a say in the colour of the light.
    fn colours(&self) -> bool {
        ["Color", "CTO", "CTC", "CTB", "CIE_", "HSB_", "Tint"]
            .iter()
            .any(|a| {
                !self.place.slots.is_empty()
                    && self.functions.iter().any(|f| f.attribute.starts_with(a))
            })
    }

    /// `[from, to]` in coarse units, when both ends fall on a coarse step.
    #[allow(clippy::cast_possible_truncation)]
    fn coarse(&self, [from, to]: [u32; 2]) -> Option<[u8; 2]> {
        let shift = 8 * (self.place.slots.len() - 1);
        let fine = (1 << shift) - 1;
        (from & fine == 0 && to & fine == fine)
            .then(|| [(from >> shift) as u8, (to >> shift) as u8])
    }

    fn default(&self) -> Result<u32, Refused> {
        let what = || format!("the {} channel of {:?}", self.attribute(), self.geometry);
        let initial = match (self.node.attribute("InitialFunction"), &self.functions[..]) {
            (_, []) => None,
            (None | Some(""), [first, ..]) | (Some(_), [first]) => Some(first),
            (Some(link), all) => Some(all.iter().find(|f| f.link == link).ok_or_else(|| {
                Refused(format!("{} starts at {link:?}, which it has not", what()))
            })?),
        };
        // `Default` was the channel's own before GDTF 1.1.
        initial
            .and_then(|f| f.node.attribute("Default"))
            .or_else(|| self.node.attribute("Default"))
            .ok_or_else(|| Refused(format!("{} has no default", what())))
            .and_then(|value| dmx(value, self.place.slots.len()))
    }

    fn attribute(&self) -> &str {
        self.functions.first().map_or("", |f| f.attribute)
    }

    /// The degrees of each `attribute` function, in Luma's sense.
    fn position(&self, attribute: &str, axis: Axis) -> Result<Vec<Range>, Refused> {
        let mut ranges = Vec::new();
        let default = self.default()?;
        let mut at_rest = None;
        for f in &*self.functions {
            if f.conditional() {
                return refuse(format!(
                    "{} depends on another channel or a DMX profile",
                    f.link
                ));
            }
            if f.attribute != attribute {
                continue;
            }
            if !f.measured() {
                return refuse(format!("{} states no degrees", f.link));
            }
            let Some(dmx) = self.coarse(f.dmx) else {
                return refuse(format!("{} does not start on a coarse step", f.link));
            };
            let phys = f.phys.map(|deg| deg * axis.sense);
            let [a, b] = phys;
            if a == b || f.dmx[0] == f.dmx[1] || a.abs().max(b.abs()) > 3600.0 {
                return refuse(format!("{} turns from {a} to {b} degrees", f.link));
            }
            if (f.dmx[0]..=f.dmx[1]).contains(&default) {
                let along = f64::from(default - f.dmx[0]) / f64::from(f.dmx[1] - f.dmx[0]);
                at_rest = Some((a + (b - a) * along, (b - a).abs() / 255.0));
            }
            ranges.push(Range {
                unit: Some("deg".into()),
                phys: Some(phys),
                ..range(dmx)
            });
        }
        if self.overlaps() {
            return refuse(format!("two {attribute} functions cover the same values"));
        }
        // The geometry is drawn at the channel's default, so an angle is only
        // the geometry's own when the default is 0. Files write the middle of
        // the channel, which is 0 to within a coarse step.
        match at_rest {
            Some((degrees, step)) if degrees.abs() <= step => {}
            Some((degrees, _)) => {
                return refuse(format!("{attribute} rests at {degrees:.1} degrees, not 0"))
            }
            None => return refuse(format!("{attribute} does not rest in its own range")),
        }
        Ok(ranges)
    }

    /// The level this channel is, when it is nothing else: one function from
    /// none to full across every value.
    fn level(&self) -> Option<Attr> {
        let [f] = &self.functions[..] else {
            return None;
        };
        (f.dmx == [0, self.last()]
            && f.phys == [0.0, 1.0]
            && !f.conditional()
            && self.place.slots.len() <= DRIVEN_BYTES)
            .then(|| level(f.attribute))?
    }

    /// A shutter's ranges, when some of them are stated to be open. A range
    /// between open and closed, or an effect, is left out: nothing selects it.
    /// A channel that also dims is none: holding it open would hold it at full.
    fn shutter(&self) -> Option<Vec<Range>> {
        if self.place.slots.len() > DRIVEN_BYTES
            || self.drives("Dimmer")
            || self.overlaps()
            || self.functions.iter().any(Function::conditional)
        {
            return None;
        }
        let mut ranges = Vec::new();
        for f in &*self.functions {
            match f.attribute {
                "Shutter1" => {
                    for (dmx, phys) in self.sets(f)? {
                        let state = if phys == [1.0; 2] {
                            State::Open
                        } else if phys == [0.0; 2] {
                            State::Closed
                        } else {
                            continue;
                        };
                        ranges.extend(self.coarse(dmx).map(|dmx| Range {
                            state: Some(state),
                            ..range(dmx)
                        }));
                    }
                }
                "Shutter1Strobe" => {
                    ranges.extend(self.coarse(f.dmx).map(|dmx| Range {
                        state: Some(State::Strobe),
                        unit: f.measured().then(|| "Hz".into()),
                        phys: f.measured().then_some(f.phys),
                        ..range(dmx)
                    }));
                }
                _ => {}
            }
        }
        // The first strobe range is the one asked: one with a rate goes first.
        ranges.sort_by_key(|r| r.state == Some(State::Strobe) && r.phys.is_none());
        ranges
            .iter()
            .any(|r| r.state == Some(State::Open))
            .then_some(ranges)
    }

    /// The slots of the wheel this channel turns and the byte that selects
    /// each, when it is all that colours the light and its file says enough:
    /// every slot a stated colour, one of them not white, and a default of 0,
    /// which is what a head that has not been lit yet is sent.
    fn wheel(&self, fixture: Node) -> Option<(Vec<WheelSlot>, Vec<Range>)> {
        let main = self.functions.iter().find(|f| selects(f.attribute))?;
        if self.place.slots.len() > DRIVEN_BYTES
            || self.default().ok()? != 0
            || self.overlaps()
            || self.functions.iter().any(|f| {
                f.conditional()
                    || !(f.attribute == "NoFeature" || f.attribute.starts_with(main.attribute))
            })
        {
            return None;
        }
        let link = text(main.node, "Wheel");
        let wheel =
            children(child(fixture, "Wheels")?, "Wheel").find(|w| text(*w, "Name") == link)?;
        let slots: Vec<WheelSlot> = children(wheel, "Slot")
            .take(MAX_SLOTS)
            .map(colour_slot)
            .collect::<Option<_>>()?;
        let shift = 8 * (self.place.slots.len() - 1);
        let (mut ranges, mut starts, mut coloured) = (Vec::new(), BTreeSet::new(), false);
        for f in self
            .functions
            .iter()
            .filter(|f| f.attribute == main.attribute)
        {
            if text(f.node, "Wheel") != link {
                return None;
            }
            for (set, ([from, to], [a, b])) in children(f.node, "ChannelSet").zip(self.sets(f)?) {
                let index = text(set, "WheelSlotIndex");
                if matches!(index, "" | "0") {
                    continue;
                }
                let index = index.parse::<u32>().ok()?.checked_sub(1)?;
                let slot = slots.get(index as usize)?;
                if !starts.insert(from) {
                    return None;
                }
                // The wheel is on the slot where the physical value is 0.
                // Where it is never 0, it is between two.
                if a.min(b) > 0.0 || a.max(b) < 0.0 {
                    continue;
                }
                let along = if a == b { 0.0 } else { a / (a - b) };
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let at = from + (f64::from(to - from) * along).round() as u32;
                // Only the coarse byte is driven: the finer ones are sent 0.
                let coarse = (at >> shift).max(from.div_ceil(1 << shift));
                if coarse << shift > to {
                    continue;
                }
                let byte = u8::try_from(coarse).ok()?;
                coloured |= slot.rgb.as_deref() != Some("#ffffff");
                ranges.push(Range {
                    state: Some(State::Slot),
                    slot: Some(SlotRef::One(index)),
                    ..range([byte, byte])
                });
            }
        }
        // Never replace an unlabelled open position with a coloured slot.
        (coloured && ranges.iter().any(|r| r.dmx[0] == 0)).then_some((slots, ranges))
    }

    /// The channel sets of `f`, each with its values and physical ends, or `f`
    /// whole when it has none.
    fn sets(&self, f: &Function) -> Option<Vec<([u32; 2], [f64; 2])>> {
        let mut sets = Vec::new();
        for set in children(f.node, "ChannelSet") {
            let from = dmx(
                set.attribute("DMXFrom").unwrap_or("0/1"),
                self.place.slots.len(),
            )
            .ok()?;
            let phys = [
                float(set, "PhysicalFrom", f.phys[0]).ok()?,
                float(set, "PhysicalTo", f.phys[1]).ok()?,
            ];
            sets.push(([from, 0], phys));
        }
        if sets.is_empty() {
            return Some(vec![(f.dmx, f.phys)]);
        }
        until_next(sets.iter_mut().map(|(dmx, _)| dmx), f.dmx[1]);
        sets.iter()
            .all(|([from, _], _)| (f.dmx[0]..=f.dmx[1]).contains(from))
            .then_some(sets)
    }
}

fn range(dmx: [u8; 2]) -> Range {
    Range {
        dmx,
        state: None,
        phys: None,
        unit: None,
        slot: None,
        rgb: None,
        n: None,
    }
}

/// Whether `attribute` is `Color(n)`, which puts a wheel on a slot.
fn selects(attribute: &str) -> bool {
    attribute
        .strip_prefix("Color")
        .is_some_and(|n| n.parse::<u32>().is_ok())
}

/// A wheel slot that is a colour and nothing else, as the sRGB of its CIE xyY
/// at full brightness, as a library wheel states it.
fn colour_slot(slot: Node) -> Option<WheelSlot> {
    if !text(slot, "MediaFileName").is_empty() || slot.children().any(|c| c.is_element()) {
        return None;
    }
    let cie: Vec<f64> = text(slot, "Color")
        .split(',')
        .map(|v| v.trim().parse().ok())
        .collect::<Option<_>>()?;
    let [x, y, luminance] = cie[..] else {
        return None;
    };
    if !(x >= 0.0 && y > 0.0 && x + y <= 1.0 && luminance.is_finite() && luminance > 0.0) {
        return None;
    }
    let linear = apply(XYZ_TO_SRGB, [x / y, 1.0, (1.0 - x - y) / y]).map(|v| v.max(0.0));
    let peak = linear.into_iter().fold(0.0, f64::max);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let [red, green, blue] = linear.map(|v| {
        let v = v / peak;
        let encoded = if v <= 0.003_130_8 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (encoded * 255.0).round() as u8
    });
    Some(WheelSlot {
        kind: "colour".into(),
        rgb: Some(format!("#{red:02x}{green:02x}{blue:02x}")),
        k: None,
        gobo: None,
        facets: None,
    })
}

/// The attributes ("Annex A") whose physical value is a level, 0 none to 1 full.
fn level(attribute: &str) -> Option<Attr> {
    Some(match attribute {
        "Dimmer" => Attr::Dimmer,
        "ColorAdd_R" => Attr::Red,
        "ColorAdd_G" => Attr::Green,
        "ColorAdd_B" => Attr::Blue,
        "ColorAdd_C" => Attr::Cyan,
        "ColorAdd_W" => Attr::White,
        "ColorAdd_WW" => Attr::WarmWhite,
        "ColorAdd_CW" => Attr::CoolWhite,
        "ColorAdd_RY" => Attr::Amber,
        "ColorAdd_GY" => Attr::Lime,
        "ColorAdd_UV" => Attr::Uv,
        "ColorSub_C" => Attr::CmyCyan,
        "ColorSub_M" => Attr::CmyMagenta,
        "ColorSub_Y" => Attr::CmyYellow,
        _ => return None,
    })
}

/// What Luma drives `c` as, with its ranges, or `None` for a channel to hold.
fn drive(
    c: &Channel,
    wheel_source: Option<Node>,
    rig: &Rig,
    wheels: &mut BTreeMap<String, Vec<WheelSlot>>,
) -> Result<Option<(Attr, Vec<Range>)>, Refused> {
    Ok(match (c.drives("Pan"), c.drives("Tilt")) {
        (true, true) => return refuse("one channel is both Pan and Tilt"),
        (true, false) => Some((Attr::Pan, c.position("Pan", rig.axis(0)?)?)),
        (false, true) => Some((Attr::Tilt, c.position("Tilt", rig.axis(1)?)?)),
        (false, false) => c
            .level()
            .map(|attr| (attr, Vec::new()))
            .or_else(|| Some((Attr::Shutter, c.shutter()?)))
            .or_else(|| {
                let (slots, ranges) = c.wheel(wheel_source?)?;
                wheels.insert(WHEEL.into(), slots);
                Some((Attr::ColourWheel, ranges))
            }),
    })
}

/// Whether the mode has what driving `attr` on `part` rests on.
fn lit(attr: Attr, channels: &[Channel], rig: &Rig, part: usize) -> bool {
    match attr {
        // Files also name the flags of a CMY lamp `ColorAdd_C`, `_M` and `_Y`,
        // so a cyan is an emitter only beside a red: driven alone, it would be
        // all the light Luma takes the lamp to have.
        Attr::Cyan => reaches(channels, rig, part, "ColorAdd_R"),
        // A wheel cannot darken its light.
        Attr::ColourWheel => reaches(channels, rig, part, "Dimmer"),
        _ => true,
    }
}

/// Whether a driven `attribute` level reaches every cell of `part`.
fn reaches(channels: &[Channel], rig: &Rig, part: usize, attribute: &str) -> bool {
    channels
        .iter()
        .filter(|c| c.drives(attribute) && c.level().is_some())
        .filter_map(|c| rig.cell(c.place.part.clone().ok()?).ok())
        .any(|level| {
            let Some([first, last]) = level.map(CellRef::span) else {
                return true;
            };
            let cell = rig.cell(part).ok().flatten().map(CellRef::span);
            cell.is_some_and(|[a, b]| first <= a && b <= last)
        })
}

/// From the least to the most of the physical ends of `ranges`.
#[allow(clippy::cast_possible_truncation)]
fn whole(ranges: &[Range]) -> [f32; 2] {
    let ends = ranges.iter().filter_map(|r| r.phys).flatten();
    ends.fold([f32::INFINITY, f32::NEG_INFINITY], |[lo, hi], end| {
        [lo.min(end as f32), hi.max(end as f32)]
    })
}

/// Physical span including gaps, even when a head cannot be built.
pub fn footprint(channels: &[Channel]) -> Option<usize> {
    channels
        .iter()
        .flat_map(|c| &c.place.slots)
        .max()
        .map(|last| last + 1)
}

pub fn control(
    fixture: Node,
    mode: Node,
    channels: &[Channel],
    rig: &Rig,
    budget: &Budget,
    notes: &mut Vec<Note>,
) -> Result<Patch, Refused> {
    let mode_name = name(mode, "Name")?;
    let footprint = footprint(channels).unwrap_or_default();
    let mut slots: Vec<Option<Slot>> = vec![None; footprint];
    let mut travel = [[0.0; 2]; 2];
    let mut seen: BTreeMap<(Option<[u32; 2]>, Attr), u32> = BTreeMap::new();
    let mut driven: Vec<(&Channel, Attr)> = Vec::new();
    let mut wheels = BTreeMap::new();
    // A wheel can choose the colour only if no other channel contributes to it.
    let wheel_source =
        (channels.iter().filter(|c| c.colours()).take(2).count() == 1).then_some(fixture);
    for c in channels {
        let bytes = &c.place.slots;
        if bytes.is_empty() {
            notes.push(Note::Virtual {
                attribute: c.attribute().into(),
                geometry: c.geometry.into(),
            });
            continue;
        }
        let part = c.place.part.clone()?;
        if c.functions.is_empty() {
            // A reserved channel: its slots are claimed, and nothing is said
            // about what they do.
            for &slot in bytes {
                claim(&mut slots, slot, plain(Attr::None))?;
                notes.push(Note::Unassigned { slot });
            }
            continue;
        }
        let Some((attr, ranges)) = drive(c, wheel_source, rig, &mut wheels)?
            .filter(|(attr, _)| lit(*attr, channels, rig, part))
        else {
            hold(c, &mut slots, notes)?;
            continue;
        };
        match attr {
            Attr::Pan => travel[0] = whole(&ranges),
            Attr::Tilt => travel[1] = whole(&ranges),
            _ => {}
        }
        if bytes.len() > DRIVEN_BYTES {
            return refuse(format!("{} is {} bytes wide", c.attribute(), bytes.len()));
        }
        notes.extend(c.functions.iter().filter_map(|f| {
            let used = match attr {
                Attr::Pan => f.attribute == "Pan",
                Attr::Tilt => f.attribute == "Tilt",
                Attr::Shutter => matches!(f.attribute, "Shutter1" | "Shutter1Strobe"),
                Attr::ColourWheel => selects(f.attribute),
                _ => true,
            };
            (!used).then(|| Note::Unused {
                function: f.link.clone(),
            })
        }));
        let cell = rig.cell(part)?;
        budget.spend(CELL * rig.lit_by(cell))?;
        let count = seen.entry((cell.map(CellRef::span), attr)).or_default();
        *count += 1;
        for (rank, &slot) in (0..).zip(bytes) {
            let channel = Slot {
                rank,
                cell,
                n: (*count > 1).then_some(*count),
                ranges: (rank == 0 && !ranges.is_empty()).then(|| Ranges::Inline(ranges.clone())),
                ..plain(attr)
            };
            claim(&mut slots, slot, channel)?;
        }
        driven.push((c, attr));
    }
    let control = Control {
        native_cct_k: None,
        wheels,
        tables: BTreeMap::new(),
        modes: vec![Mode {
            name: mode_name.into(),
            options: BTreeMap::new(),
            footprint,
            channels: slots
                .into_iter()
                .enumerate()
                .map(|(slot, channel)| {
                    Entry::Channel(channel.unwrap_or_else(|| {
                        notes.push(Note::Unassigned { slot });
                        plain(Attr::None)
                    }))
                })
                .collect(),
        }],
    };
    // `Control` pairs a value's bytes by their order in the mode. Ask it, so
    // that a layout it would pair differently is refused and not sent.
    let resolved = control.resolve(mode_name).map_err(|e| Refused(e.0))?;
    for (c, attr) in &driven {
        if !resolved
            .params
            .iter()
            .any(|p| p.attr == *attr && p.bytes == c.place.slots)
        {
            return refuse(format!("the bytes of {} are out of order", c.attribute()));
        }
    }
    relations(mode, &driven, notes);
    Ok(Patch { control, travel })
}

/// Every byte of `c` as a slot of its own at its default, which holds any
/// width and any order exactly.
fn hold(c: &Channel, slots: &mut [Option<Slot>], notes: &mut Vec<Note>) -> Result<(), Refused> {
    let value = c.default()?;
    let bytes = &value.to_be_bytes()[4 - c.place.slots.len()..];
    for (&slot, &byte) in c.place.slots.iter().zip(bytes) {
        let channel = Slot {
            home: Some(f64::from(byte)),
            ..plain(Attr::Other)
        };
        claim(slots, slot, channel)?;
    }
    notes.push(Note::Held {
        attribute: c.attribute().into(),
        geometry: c.geometry.into(),
        slots: c.place.slots.clone(),
        value,
    });
    Ok(())
}

fn claim(slots: &mut [Option<Slot>], at: usize, channel: Slot) -> Result<(), Refused> {
    match slots[at].replace(channel) {
        None => Ok(()),
        Some(_) => refuse(format!("two channels share DMX slot {}", at + 1)),
    }
}

fn plain(attr: Attr) -> Slot {
    Slot {
        attr,
        rank: 0,
        cell: None,
        wheel: (attr == Attr::ColourWheel).then(|| WHEEL.into()),
        n: None,
        ranges: None,
        // A wheel Luma drives rests at its file's default.
        home: (attr == Attr::ColourWheel).then_some(0.0),
        fade: None,
        emulated: false,
    }
}

/// Notes every relation that reaches a driven channel.
fn relations(mode: Node, driven: &[(&Channel, Attr)], notes: &mut Vec<Note>) {
    let Some(all) = child(mode, "Relations") else {
        return;
    };
    let reached: BTreeSet<&str> = driven
        .iter()
        .flat_map(|(c, _)| &*c.functions)
        .map(|f| f.link.as_str())
        .collect();
    for relation in children(all, "Relation") {
        let follower = text(relation, "Follower");
        if reached.contains(follower) {
            notes.push(Note::Relation {
                kind: text(relation, "Type").into(),
                master: text(relation, "Master").into(),
                follower: follower.into(),
            });
        }
    }
}
