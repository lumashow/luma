//! Tensors are (heads, time, channels); a wire downstream of a clock
//! carries that clock's live events on the channel axis, and a vector or
//! color travels as three component ports.
use super::clock_table::{self, Clock};
use super::heads;
use crate::runtime::{Batch, EvaluatedValue};
use crate::*;
use ndarray::Array3;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kernel {
    ClockTable,
    Clock,
    Events,
    ClipProgress,
    Shift,
    Group,
    Fold,
    Rank,
    Axis,
    Slide,
    Random,
    Curve,
    Mask,
    Combine,
    /// The value of the newest event that has begun, so a curve over
    /// events can set a clock's period.
    Newest,
    Math,
    ColorOut,
    StrobeOut,
    AimOut,
    LaserOut,
}

pub(crate) const AIM_MIRRORS: usize = 4;

impl Kernel {
    pub const ALL: [Kernel; 20] = [
        Kernel::ClockTable,
        Kernel::Clock,
        Kernel::Events,
        Kernel::ClipProgress,
        Kernel::Shift,
        Kernel::Group,
        Kernel::Fold,
        Kernel::Rank,
        Kernel::Axis,
        Kernel::Slide,
        Kernel::Random,
        Kernel::Curve,
        Kernel::Mask,
        Kernel::Combine,
        Kernel::Newest,
        Kernel::Math,
        Kernel::ColorOut,
        Kernel::StrobeOut,
        Kernel::AimOut,
        Kernel::LaserOut,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Kernel::ClockTable => "kernel/clock_table",
            Kernel::Clock => "kernel/clock",
            Kernel::Events => "kernel/events",
            Kernel::ClipProgress => "kernel/clip_progress",
            Kernel::Shift => "kernel/shift",
            Kernel::Group => "kernel/group",
            Kernel::Fold => "kernel/fold",
            Kernel::Rank => "kernel/rank",
            Kernel::Axis => "kernel/axis",
            Kernel::Slide => "kernel/slide",
            Kernel::Random => "kernel/random",
            Kernel::Curve => "kernel/curve",
            Kernel::Mask => "kernel/mask",
            Kernel::Combine => "kernel/combine",
            Kernel::Newest => "kernel/newest",
            Kernel::Math => "kernel/math",
            Kernel::ColorOut => "kernel/color_out",
            Kernel::StrobeOut => "kernel/strobe_out",
            Kernel::AimOut => "kernel/aim_out",
            Kernel::LaserOut => "kernel/laser_out",
        }
    }

    pub(crate) fn reads_time(self) -> bool {
        matches!(
            self,
            Kernel::ClockTable | Kernel::Clock | Kernel::Events | Kernel::ClipProgress
        )
    }

    /// (numeric ports, fixed number ports, outputs).
    fn ports(
        self,
    ) -> (
        Vec<String>,
        &'static [&'static str],
        &'static [&'static str],
    ) {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            Kernel::ClockTable => (names(&["period"]), &[], &["value"]),
            Kernel::Clock => (names(&["table"]), &[], &["value"]),
            Kernel::Events => (
                names(&["every", "duration"]),
                &["on", "single"],
                &["progress", "present", "index"],
            ),
            Kernel::ClipProgress => (vec![], &[], &["value"]),
            Kernel::Shift => (
                names(&["progress", "delay", "duration", "phase"]),
                &["has_phase"],
                &["value"],
            ),
            Kernel::Group => (names(&["positions", "unit"]), &[], &["positions"]),
            Kernel::Fold => (
                names(&[
                    "positions",
                    "base",
                    "span",
                    "normal_x",
                    "normal_y",
                    "normal_z",
                    "at",
                ]),
                &["has_normal"],
                &["positions", "folded", "normal"],
            ),
            Kernel::Rank => (
                names(&[
                    "index",
                    "positions",
                    "base",
                    "unit",
                    "span",
                    "first",
                    "point_index",
                ]),
                &[],
                &["value"],
            ),
            Kernel::Axis => (
                names(&[
                    "positions",
                    "base",
                    "unit",
                    "span",
                    "rank",
                    "point_index",
                    "dir_x",
                    "dir_y",
                    "dir_z",
                    "centre_x",
                    "centre_y",
                    "centre_z",
                ]),
                &[
                    "kind",
                    "has_direction",
                    "wrap",
                    "shuffled",
                    "use_index",
                    "every",
                ],
                &["value"],
            ),
            Kernel::Slide => (names(&["a", "at", "shift", "scale"]), &["wrap"], &["value"]),
            Kernel::Random => (
                names(&[
                    "positions",
                    "span",
                    "point_index",
                    "turns",
                    "glide",
                    "scale",
                    "contrast",
                ]),
                &["uniform", "salt_lo", "salt_hi"],
                &["value"],
            ),
            Kernel::Curve => (
                names(&["x", "low_x", "low_y", "low_z", "high_x", "high_y", "high_z"]),
                &["kind"],
                &["x", "y", "z"],
            ),
            Kernel::Mask => (
                names(&["x", "start", "end", "soft", "low", "high"]),
                &["has_start", "has_end"],
                &["value"],
            ),
            Kernel::Combine => (
                names(&["value", "weight", "present"]),
                &["over"],
                &["value", "alpha"],
            ),
            Kernel::Newest => (names(&["value", "present", "progress"]), &[], &["value"]),
            Kernel::Math => (names(&["a", "b"]), &["op"], &["value"]),
            Kernel::ColorOut => (names(&["r", "g", "b", "alpha"]), &[], &["color"]),
            Kernel::StrobeOut => (names(&["hz", "alpha"]), &[], &["strobe"]),
            Kernel::AimOut => {
                let mut ports = names(&AIM_PORTS);
                ports.extend(names(&["positions", "places", "homes", "span"]));
                for m in 0..AIM_MIRRORS {
                    ports.push(format!("fold{m}"));
                    ports.push(format!("normal{m}"));
                }
                (ports, &["base", "faces_rig", "mirrors"], &["aim", "turn"])
            }
            Kernel::LaserOut => {
                let mut ports = names(&[
                    "alpha", "index", "count", "x", "y", "size", "rotation", "r", "g", "b",
                ]);
                for m in 0..AIM_MIRRORS {
                    ports.push(format!("fold{m}"));
                    ports.push(format!("normal{m}"));
                }
                (ports, &["shape", "mirrors"], &["points"])
            }
        }
    }

    pub(crate) fn definition(self) -> Definition {
        let (numbers, fixed, outputs) = self.ports();
        let mut inputs: BTreeMap<String, Input> = numbers
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    crate::graph::port(name, ValueType::Signal(SignalType::ANY), None),
                )
            })
            .collect();
        for name in fixed {
            inputs.insert(
                name.to_string(),
                Input {
                    rate: Rate::Fixed,
                    ..crate::graph::port(name, ValueType::Number, None)
                },
            );
        }
        if self == Kernel::Curve {
            for (name, kind) in [
                ("shape", ValueType::Points),
                ("gradient", ValueType::Gradient),
            ] {
                inputs.insert(
                    name.into(),
                    Input {
                        rate: Rate::Fixed,
                        ..crate::graph::port(name, kind, None)
                    },
                );
            }
        }
        Definition {
            name: format!("{self:?}"),
            inputs,
            outputs: outputs
                .iter()
                .map(|name| {
                    (
                        name.to_string(),
                        Output {
                            value_type: ValueType::Signal(SignalType::ANY),
                            rate: if self == Kernel::ClockTable {
                                Rate::Fixed
                            } else {
                                Rate::Frame
                            },
                        },
                    )
                })
                .collect(),
            body: Body::Primitive(Primitive::Kernel(self)),
        }
    }
}

fn shape(signals: &[&Signal]) -> Result<(usize, usize, usize)> {
    let mut out = (1, 1, 1);
    for s in signals {
        let d = s.values().dim();
        for (a, b) in [(&mut out.0, d.0), (&mut out.1, d.1), (&mut out.2, d.2)] {
            if *a != 1 && b != 1 && *a != b {
                return Err(Error("clip graph tensor axes do not broadcast".into()));
            }
            if *a == 1 {
                *a = b;
            }
        }
    }
    if out.0.saturating_mul(out.1).saturating_mul(out.2) > 16_777_216 {
        return Err(Error(
            "clip graph tensor exceeds 16,777,216 elements".into(),
        ));
    }
    Ok(out)
}

fn signal(values: Array3<f64>, channels: Channels, batch: &Batch<'_>) -> Result<EvaluatedValue> {
    let fixtures = (values.dim().0 != 1).then(|| batch.fixtures.clone());
    EvaluatedValue::from_signal(
        ValueType::Signal(SignalType::ANY),
        Signal::new(values, Unit::Number, channels, fixtures)?,
    )
}

fn events(values: Array3<f64>, batch: &Batch<'_>) -> Result<EvaluatedValue> {
    let channels = Channels::components(values.dim().2)?;
    signal(values, channels, batch)
}

fn vector_at(s: &Signal, n: usize, t: usize) -> [f64; 3] {
    std::array::from_fn(|ch| s.at(n, t, ch))
}

/// An aim's numeric inputs, in the order its kernel reads them.
const AIM_PORTS: [&str; 14] = [
    "dir_x", "dir_y", "dir_z", "point_x", "point_y", "point_z", "centre_x", "centre_y", "centre_z",
    "spread", "twist", "yaw", "pitch", "alpha",
];

fn vectors(heads: usize, times: usize, at: impl Fn(usize, usize) -> [f64; 3]) -> Array3<f64> {
    let mut values = Array3::zeros((heads, times, 3));
    for n in 0..heads {
        for t in 0..times {
            let v = at(n, t);
            for ch in 0..3 {
                values[[n, t, ch]] = v[ch];
            }
        }
    }
    values
}

fn spans(span: &Signal, heads: usize) -> BTreeMap<i64, Vec<usize>> {
    let mut spans: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for n in 0..heads {
        spans.entry(span.at(n, 0, 0) as i64).or_default().push(n);
    }
    spans
}

fn unit_heads(unit: &Signal, members: &[usize]) -> Vec<usize> {
    let mut seen = std::collections::HashSet::new();
    members
        .iter()
        .copied()
        .filter(|n| seen.insert(unit.at(*n, 0, 0) as i64))
        .collect()
}

fn unpremultiply(value: f64, alpha: f64) -> f64 {
    if alpha > 1e-12 {
        (value / alpha).clamp(0., 1.)
    } else {
        0.
    }
}

pub(crate) fn run(
    kernel: Kernel,
    inputs: &BTreeMap<String, EvaluatedValue>,
    batch: Batch<'_>,
) -> Result<BTreeMap<String, EvaluatedValue>> {
    let s = |k: &str| inputs[k].numeric();
    let f = |k: &str| inputs[k].fixed_scalar();
    let clock = |table, head, time| Clock { table, head, time };
    let single = |key: &str, value: EvaluatedValue| Ok(BTreeMap::from([(key.to_string(), value)]));
    let heads = batch.fixtures.len();
    match kernel {
        Kernel::ClockTable => single(
            "value",
            EvaluatedValue::from_signal(
                ValueType::Signal(SignalType::ANY),
                clock_table::integrate(s("period"), batch.frame)?,
            )?,
        ),
        Kernel::Clock => {
            let table = s("table");
            let values = Array3::from_shape_fn(
                (table.values().dim().0, batch.times.len(), 1),
                |(n, t, _)| clock(table, n, t).turns(batch.times[t]),
            );
            single("value", signal(values, Channels::Value, &batch)?)
        }
        Kernel::ClipProgress => single(
            "value",
            signal(
                Array3::from_shape_fn((1, batch.times.len(), 1), |(_, t, _)| {
                    ((batch.times[t] - batch.frame.clip_start) / batch.frame.clip_duration)
                        .clamp(0., 1.)
                }),
                Channels::Value,
                &batch,
            )?,
        ),
        Kernel::Events => {
            let every = s("every");
            let duration = s("duration");
            let single = f("single")? != 0.;
            let presses = match f("on")? {
                on if on >= 0. => Some(
                    batch
                        .live
                        .presses
                        .get(on as usize)
                        .cloned()
                        .unwrap_or_default(),
                ),
                _ => None,
            };
            let rows_n = every.values().dim().0.max(duration.values().dim().0);
            let times = batch.times.len();
            let mut rows: Vec<Vec<(f64, f64)>> = Vec::with_capacity(rows_n * times);
            for n in 0..rows_n {
                for (t, beat) in batch.times.iter().enumerate() {
                    let schedule = clock(every, n, t);
                    let life = clock(duration, n, t);
                    let born = |presses: &'_ crate::press::Presses| {
                        presses
                            .each()
                            .filter(|(_, at)| at <= beat)
                            .collect::<Vec<_>>()
                    };
                    let events = match &presses {
                        Some(presses) if single => born(presses)
                            .last()
                            .map(|(k, _)| (*k as f64, 0.))
                            .into_iter()
                            .collect(),
                        Some(presses) => {
                            let now = life.turns(*beat);
                            born(presses)
                                .into_iter()
                                .map(|(k, at)| (k as f64, now - life.turns(at)))
                                .filter(|(_, age)| *age < 1.)
                                .collect()
                        }
                        None => {
                            let now = life.turns(*beat);
                            let last = (schedule.turns(*beat).floor() as i64 + 1).max(0);
                            let first = if single {
                                (last - 1).max(0)
                            } else {
                                (schedule.turns(life.beat_at(now - 1.)).floor() as i64).max(0)
                            };
                            if last - first > 65535 {
                                return Err(Error(
                                    "events are too dense; raise every or shorten duration".into(),
                                ));
                            }
                            (first..last)
                                .map(|k| {
                                    let born = life.turns(schedule.beat_at(k as f64));
                                    (k as f64, now - born)
                                })
                                .collect()
                        }
                    };
                    rows.push(events);
                }
            }
            let width = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
            if rows_n.saturating_mul(times).saturating_mul(width) > 16_777_216 {
                return Err(Error("event tensor exceeds 16,777,216 elements".into()));
            }
            let dims = (rows_n, times, width);
            let mut progress = Array3::zeros(dims);
            let mut present = Array3::zeros(dims);
            let mut index = Array3::zeros(dims);
            for n in 0..rows_n {
                for t in 0..times {
                    for (e, (k, age)) in rows[n * times + t].iter().enumerate() {
                        progress[[n, t, e]] = age.clamp(0., 1.);
                        present[[n, t, e]] = if (0. ..1.).contains(age) { 1. } else { 0. };
                        index[[n, t, e]] = *k;
                    }
                }
            }
            Ok(BTreeMap::from([
                ("progress".into(), events(progress, &batch)?),
                ("present".into(), events(present, &batch)?),
                ("index".into(), events(index, &batch)?),
            ]))
        }
        Kernel::Shift => {
            let progress = s("progress");
            let delay = s("delay");
            let duration = s("duration");
            let phase = s("phase");
            let has_phase = f("has_phase")?;
            let dims = shape(&[progress, delay, duration, phase])?;
            let values = Array3::from_shape_fn(dims, |(n, t, e)| {
                // The clock is below 0 before the head starts, so a curve
                // holds its first value there; never clamped. Unwrapped (2), the
                // phase only moves the clock: what a random counts its
                // head's own turns on.
                let duration = duration.at(n, t, e).max(1e-9);
                let local = progress.at(n, t, e) - delay.at(n, t, e) / duration;
                if has_phase == 1. {
                    (local + phase.at(n, t, e) / 360.).rem_euclid(1.)
                } else if has_phase == 2. {
                    local + phase.at(n, t, e) / 360.
                } else {
                    local
                }
            });
            single("value", events(values, &batch)?)
        }
        Kernel::Group => {
            let positions = s("positions");
            let unit = s("unit");
            let times = positions.values().dim().1;
            let mut sums: HashMap<(i64, usize), ([f64; 3], f64)> = HashMap::new();
            for n in 0..heads {
                for t in 0..times {
                    let entry = sums
                        .entry((unit.at(n, 0, 0) as i64, t))
                        .or_insert(([0.; 3], 0.));
                    let p = vector_at(positions, n, t);
                    for a in 0..3 {
                        entry.0[a] += p[a];
                    }
                    entry.1 += 1.;
                }
            }
            let values = vectors(heads, times, |n, t| {
                let (sum, count) = sums[&(unit.at(n, 0, 0) as i64, t)];
                sum.map(|v| v / count)
            });
            single("positions", signal(values, crate::tensor::VECTOR, &batch)?)
        }
        Kernel::Fold => {
            let positions = s("positions");
            let base = s("base");
            let span = s("span");
            let normal = [s("normal_x"), s("normal_y"), s("normal_z")];
            let at = s("at");
            let given = f("has_normal")? != 0.;
            let times = shape(&[positions, base, normal[0], normal[1], normal[2], at])?.1;
            let mut moved = Array3::zeros((heads, times, 3));
            let mut folded = Array3::zeros((heads, times, 1));
            let mut normals = Array3::zeros((heads, times, 3));
            for t in 0..times {
                for members in spans(span, heads).values() {
                    let points: Vec<[f64; 3]> = members
                        .iter()
                        .map(|n| vector_at(positions, *n, t))
                        .collect();
                    // The plane sits within the span's positions before
                    // any fold, so 0.5 is its centre for every mirror.
                    let originals: Vec<[f64; 3]> =
                        members.iter().map(|n| vector_at(base, *n, t)).collect();
                    let unit = if given {
                        heads::unit_direction(std::array::from_fn(|a| normal[a].at(0, t, 0)))
                    } else {
                        heads::best_fit_axis(&points)
                    };
                    let place =
                        unit.map_or(0., |unit| heads::plane(&originals, unit, at.at(0, t, 0)));
                    let result = match unit {
                        Some(unit) => heads::fold(&points, unit, place),
                        None => points.iter().map(|p| (*p, false)).collect(),
                    };
                    for (n, (p, low)) in members.iter().zip(result) {
                        for a in 0..3 {
                            moved[[*n, t, a]] = p[a];
                            normals[[*n, t, a]] = unit.map_or(0., |unit| unit[a]);
                        }
                        folded[[*n, t, 0]] = if low { 1. } else { 0. };
                    }
                }
            }
            Ok(BTreeMap::from([
                (
                    "positions".into(),
                    signal(moved, crate::tensor::VECTOR, &batch)?,
                ),
                ("folded".into(), signal(folded, Channels::Value, &batch)?),
                (
                    "normal".into(),
                    signal(normals, crate::tensor::VECTOR, &batch)?,
                ),
            ]))
        }
        Kernel::Rank => {
            let index = s("index");
            let positions = s("positions");
            let base = s("base");
            let unit = s("unit");
            let span = s("span");
            let first = s("first");
            let point_index = s("point_index");
            let groups = spans(span, heads);
            // Only the units no mirror moved draw a key; a folded unit takes
            // the rank of the keeper nearest the place it folded onto (matching
            // point_index on ties, then the first), so mirrored pairs stay paired.
            let images = |t: usize| -> Vec<(Vec<usize>, Vec<usize>)> {
                groups
                    .values()
                    .map(|members| {
                        let firsts = unit_heads(unit, members);
                        let moved = |n: usize| {
                            let (p, b) = (vector_at(positions, n, t), vector_at(base, n, t));
                            (0..3).any(|a| (p[a] - b[a]).abs() > 1e-9)
                        };
                        let mut keepers: Vec<usize> =
                            firsts.iter().copied().filter(|n| !moved(*n)).collect();
                        if keepers.is_empty() {
                            keepers = firsts.clone();
                        }
                        let spots: Vec<[f64; 3]> = keepers
                            .iter()
                            .map(|k| vector_at(positions, *k, t))
                            .collect();
                        let keeper_idx: Vec<i64> = keepers
                            .iter()
                            .map(|k| point_index.at(*k, 0, 0).round() as i64)
                            .collect();
                        let bits = |p: [f64; 3]| p.map(|v| (v + 0.).to_bits());
                        let mut on_spot = HashMap::new();
                        for (k, p) in spots.iter().enumerate().rev() {
                            on_spot.insert((bits(*p), keeper_idx[k]), k);
                        }
                        let image: HashMap<i64, usize> = firsts
                            .iter()
                            .map(|n| {
                                let p = vector_at(positions, *n, t);
                                let pi = point_index.at(*n, 0, 0).round() as i64;
                                let distance = |k: &usize| {
                                    (0..3).map(|a| (p[a] - spots[*k][a]).powi(2)).sum::<f64>()
                                };
                                let nearest =
                                    on_spot.get(&(bits(p), pi)).copied().unwrap_or_else(|| {
                                        (0..spots.len())
                                            .min_by(|a, b| {
                                                let da = distance(a);
                                                let db = distance(b);
                                                if (da - db).abs() <= 1e-9 {
                                                    let ma = (keeper_idx[*a] != pi) as u8;
                                                    let mb = (keeper_idx[*b] != pi) as u8;
                                                    ma.cmp(&mb).then(a.cmp(b))
                                                } else {
                                                    da.total_cmp(&db)
                                                }
                                            })
                                            .expect("a span has a unit")
                                    });
                                (unit.at(*n, 0, 0) as i64, nearest)
                            })
                            .collect();
                        let image = members
                            .iter()
                            .map(|n| image[&(unit.at(*n, 0, 0) as i64)])
                            .collect();
                        (keepers, image)
                    })
                    .collect()
            };
            // A random key per keeper and event; ties (never in practice)
            // fall back to cell order.
            let ranking = |event: i64, images: &[(Vec<usize>, Vec<usize>)]| {
                let mut rank = vec![0.; heads];
                let seed = crate::spatial::epoch_seed(batch.frame.seed, event);
                for (members, (keepers, image)) in groups.values().zip(images) {
                    let keys: Vec<f64> = keepers
                        .iter()
                        .map(|n| {
                            let id = &batch.fixtures[first.at(*n, 0, 0) as usize];
                            crate::spatial::threshold(id, seed)
                        })
                        .collect();
                    let mut order: Vec<usize> = (0..keepers.len()).collect();
                    order.sort_by(|a, b| keys[*a].total_cmp(&keys[*b]).then(a.cmp(b)));
                    let mut kept = vec![0.; keepers.len()];
                    for (r, k) in order.into_iter().enumerate() {
                        kept[k] = r as f64;
                    }
                    for (n, k) in members.iter().zip(image) {
                        rank[*n] = kept[*k];
                    }
                }
                rank
            };
            let (_, index_times, width) = index.values().dim();
            let place_times = positions.values().dim().1.max(base.values().dim().1);
            let times = index_times.max(place_times);
            let images: Vec<_> = (0..place_times).map(images).collect();
            let mut cache: HashMap<(i64, usize), Vec<f64>> = HashMap::new();
            let mut values = Array3::zeros((heads, times, width));
            for t in 0..times {
                let at = if place_times == 1 { 0 } else { t };
                for e in 0..width {
                    let k = index.at(0, t, e) as i64;
                    let rank = cache
                        .entry((k, at))
                        .or_insert_with(|| ranking(k, &images[at]));
                    for n in 0..heads {
                        values[[n, t, e]] = rank[n];
                    }
                }
            }
            single("value", events(values, &batch)?)
        }
        Kernel::Axis => {
            let positions = s("positions");
            let base = s("base");
            let unit = s("unit");
            let span = s("span");
            let rank = s("rank");
            let point_index = s("point_index");
            let direction = [s("dir_x"), s("dir_y"), s("dir_z")];
            let centre = [s("centre_x"), s("centre_y"), s("centre_z")];
            let kind = f("kind")? as u8;
            let given = f("has_direction")? != 0.;
            let wrap = f("wrap")? != 0.;
            let shuffled = f("shuffled")? != 0.;
            let use_index = f("use_index")? != 0.;
            let every = f("every")?;
            let cell = move |slot: f64, slots: f64| {
                if every >= 1. {
                    (slot.rem_euclid(every) + 0.5) / every
                } else {
                    (slot + 0.5) / slots
                }
            };
            let groups = spans(span, heads);
            if kind == 1 && shuffled {
                let (_, times, width) = rank.values().dim();
                let mut values = Array3::zeros((heads, times, width));
                for members in groups.values() {
                    for t in 0..times {
                        for e in 0..width {
                            let count =
                                members.iter().map(|n| rank.at(*n, t, e)).fold(0., f64::max) + 1.;
                            for n in members {
                                values[[*n, t, e]] = cell(rank.at(*n, t, e), count);
                            }
                        }
                    }
                }
                return single("value", events(values, &batch)?);
            }
            let moving = [
                positions,
                base,
                direction[0],
                direction[1],
                direction[2],
                centre[0],
                centre[1],
                centre[2],
            ];
            let times = shape(&moving)?.1;
            let mut values = Array3::from_elem((heads, times, 1), 0.5);
            for t in 0..times {
                let dir = given
                    .then(|| {
                        heads::unit_direction(std::array::from_fn(|a| direction[a].at(0, t, 0)))
                    })
                    .flatten();
                for members in groups.values() {
                    let firsts = unit_heads(unit, members);
                    // The ruler is measured on the selection before any
                    // fold (`base`): its ends, centre, plane and largest
                    // distance. A mirror moves the heads (`positions`)
                    // along it, never the ruler.
                    let points: Vec<[f64; 3]> =
                        firsts.iter().map(|n| vector_at(positions, *n, t)).collect();
                    let ruler: Vec<[f64; 3]> =
                        firsts.iter().map(|n| vector_at(base, *n, t)).collect();
                    let count = points.len() as f64;
                    // Wrapped, the ruler is a ring of `count` places: the
                    // ends sit one mean spacing apart, as `order` cells
                    // do, and never on one place.
                    let ring = |a: f64| {
                        if wrap {
                            (a * (count - 1.) + 0.5) / count
                        } else {
                            a
                        }
                    };
                    let coordinate: Vec<f64> = if kind == 1 && use_index {
                        let n = firsts.len().max(1) as f64;
                        firsts
                            .iter()
                            .map(|h| cell(point_index.at(*h, 0, 0), n))
                            .collect()
                    } else if kind == 1 {
                        let Some(axis) = dir.or_else(|| heads::best_fit_axis(&ruler)) else {
                            continue;
                        };
                        let slots = heads::order_slots(
                            &ruler
                                .iter()
                                .map(|p| heads::dot(*p, axis))
                                .collect::<Vec<_>>(),
                        );
                        let count = slots.len().max(1) as f64;
                        points
                            .iter()
                            .map(|p| {
                                let slot = heads::order_slot(&slots, heads::dot(*p, axis));
                                cell(slot as f64, count)
                            })
                            .collect()
                    } else if kind == 0 {
                        let Some(axis) = dir.or_else(|| heads::best_fit_axis(&ruler)) else {
                            continue;
                        };
                        let (min, max) = ruler
                            .iter()
                            .map(|p| heads::dot(*p, axis))
                            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                                (lo.min(v), hi.max(v))
                            });
                        points
                            .iter()
                            .map(|p| {
                                if max - min <= 1e-12 {
                                    0.5
                                } else {
                                    ring((heads::dot(*p, axis) - min) / (max - min))
                                }
                            })
                            .collect()
                    } else {
                        let center = heads::at_in_box(
                            &ruler,
                            std::array::from_fn(|a| centre[a].at(0, t, 0)),
                        );
                        let [first, second] =
                            heads::plane_basis(dir, &ruler, heads::centroid(&ruler));
                        let flat = |p: &[f64; 3]| {
                            let d: [f64; 3] = std::array::from_fn(|a| p[a] - center[a]);
                            (heads::dot(d, first), heads::dot(d, second))
                        };
                        if kind == 2 {
                            let max = ruler
                                .iter()
                                .map(|p| {
                                    let (x, y) = flat(p);
                                    x.hypot(y)
                                })
                                .fold(0., f64::max);
                            points
                                .iter()
                                .map(|p| {
                                    let (x, y) = flat(p);
                                    if max <= 1e-12 {
                                        0.
                                    } else {
                                        ring(x.hypot(y) / max)
                                    }
                                })
                                .collect()
                        } else {
                            points
                                .iter()
                                .map(|p| {
                                    let (x, y) = flat(p);
                                    (y.atan2(x) / std::f64::consts::TAU).rem_euclid(1.)
                                })
                                .collect()
                        }
                    };
                    let place: HashMap<i64, f64> = firsts
                        .iter()
                        .zip(coordinate)
                        .map(|(n, a)| (unit.at(*n, 0, 0) as i64, a))
                        .collect();
                    for n in members {
                        values[[*n, t, 0]] = place[&(unit.at(*n, 0, 0) as i64)];
                    }
                }
            }
            single("value", signal(values, Channels::Value, &batch)?)
        }
        Kernel::Slide => {
            let (a, at, shift, scale) = (s("a"), s("at"), s("shift"), s("scale"));
            let wrap = f("wrap")? != 0.;
            let dims = shape(&[a, at, shift, scale])?;
            let values = Array3::from_shape_fn(dims, |(n, t, e)| {
                let at = at.at(n, t, e);
                let d = a.at(n, t, e) - at - shift.at(n, t, e);
                let scale = scale.at(n, t, e);
                if scale <= 1e-9 {
                    at + (if wrap { d.rem_euclid(1.) } else { d }) / 1e-9
                } else if wrap {
                    (at + d / scale).rem_euclid(1.)
                } else {
                    at + d / scale
                }
            });
            single("value", events(values, &batch)?)
        }
        Kernel::Random => {
            let positions = s("positions");
            let span = s("span");
            let point_index = s("point_index");
            let turns = s("turns");
            let glide = s("glide");
            let scale = s("scale");
            let contrast = s("contrast");
            let uniform = f("uniform")? != 0.;
            let salt = (f("salt_lo")? as u64) | ((f("salt_hi")? as u64) << 32);
            let seed = batch.frame.seed ^ salt;
            let mut dims = shape(&[turns, glide, scale, contrast])?;
            let place_times = positions.values().dim().1;
            if !uniform {
                if dims.1 != 1 && place_times != 1 && dims.1 != place_times {
                    return Err(Error("clip graph tensor axes do not broadcast".into()));
                }
                dims.0 = heads;
                if dims.1 == 1 {
                    dims.1 = place_times;
                }
            }
            let mut unit_positions = vec![[0.; 3]; heads * place_times];
            if !uniform {
                for t in 0..place_times {
                    for members in spans(span, heads).values() {
                        let points: Vec<[f64; 3]> = members
                            .iter()
                            .map(|n| vector_at(positions, *n, t))
                            .collect();
                        let min: [f64; 3] = std::array::from_fn(|a| {
                            points.iter().map(|p| p[a]).fold(f64::INFINITY, f64::min)
                        });
                        let extent = (0..3)
                            .map(|a| points.iter().map(|p| p[a] - min[a]).fold(0., f64::max))
                            .fold(0., f64::max);
                        for (n, p) in members.iter().zip(points) {
                            unit_positions[n * place_times + t] = if extent > 1e-12 {
                                std::array::from_fn(|a| (p[a] - min[a]) / extent)
                            } else {
                                [0.; 3]
                            };
                        }
                    }
                }
            }
            let mut values = Array3::zeros(dims);
            for n in 0..dims.0 {
                for t in 0..dims.1 {
                    for e in 0..dims.2 {
                        let time = super::random::glided(turns.at(n, t, e), glide.at(n, t, e));
                        let c = contrast.at(n, t, e);
                        let sc = scale.at(n, t, e);
                        values[[n, t, e]] = if uniform {
                            super::random::field([0.; 3], 1., time, c, seed)?
                        } else if sc <= 1e-9 {
                            let pi = point_index.at(n, 0, 0).round() as i64;
                            let p = unit_positions
                                [n * place_times + if place_times == 1 { 0 } else { t }];
                            let key = [
                                (p[0] * 1e5).round() as i64,
                                (p[1] * 1e5).round() as i64,
                                (p[2] * 1e5).round() as i64,
                                pi,
                            ];
                            super::random::independent(key, time, c, seed)?
                        } else {
                            let p = unit_positions
                                [n * place_times + if place_times == 1 { 0 } else { t }];
                            super::random::field(p, sc, time, c, seed)?
                        };
                    }
                }
            }
            single("value", events(values, &batch)?)
        }
        Kernel::Curve => {
            let Value::Points(shape_points) = inputs["shape"].control(0) else {
                unreachable!("a curve shape")
            };
            let Value::Gradient(gradient) = inputs["gradient"].control(0) else {
                unreachable!("a curve gradient")
            };
            let kind = f("kind")? as u8;
            let names = ["x", "low_x", "low_y", "low_z", "high_x", "high_y", "high_z"];
            let all: Vec<&Signal> = names.iter().map(|k| s(k)).collect();
            let dims = shape(&all)?;
            let x = all[0];
            let mut out: [Array3<f64>; 3] = std::array::from_fn(|_| Array3::zeros(dims));
            for n in 0..dims.0 {
                for t in 0..dims.1 {
                    for e in 0..dims.2 {
                        let v = shape_points.sample(x.at(n, t, e));
                        let value: [f64; 3] = if kind == 2 {
                            gradient.sample(v)
                        } else {
                            std::array::from_fn(|c| {
                                let low = all[1 + c].at(n, t, e);
                                let high = all[4 + c].at(n, t, e);
                                low + v * (high - low)
                            })
                        };
                        for c in 0..3 {
                            out[c][[n, t, e]] = value[c];
                        }
                    }
                }
            }
            let [a, b, c] = out;
            Ok(BTreeMap::from([
                ("x".into(), events(a, &batch)?),
                ("y".into(), events(b, &batch)?),
                ("z".into(), events(c, &batch)?),
            ]))
        }
        Kernel::Mask => {
            let (x, start, end, soft, low, high) =
                (s("x"), s("start"), s("end"), s("soft"), s("low"), s("high"));
            let has_start = f("has_start")? != 0.;
            let has_end = f("has_end")? != 0.;
            let dims = shape(&[x, start, end, soft, low, high])?;
            let smoothstep = |a: f64, b: f64, v: f64| {
                let t = ((v - a) / (b - a)).clamp(0., 1.);
                t * t * (3. - 2. * t)
            };
            let values = Array3::from_shape_fn(dims, |(n, t, e)| {
                let xv = x.at(n, t, e);
                let sv = soft.at(n, t, e).clamp(0., 0.5);
                let s_edge = start.at(n, t, e);
                let e_edge = end.at(n, t, e);
                let lower = if !has_start {
                    1.
                } else if sv <= 1e-12 {
                    if xv >= s_edge {
                        1.
                    } else {
                        0.
                    }
                } else {
                    smoothstep(s_edge, s_edge + sv, xv)
                };
                let upper = if !has_end {
                    1.
                } else if sv <= 1e-12 {
                    if xv < e_edge {
                        1.
                    } else {
                        0.
                    }
                } else {
                    1. - smoothstep(e_edge - sv, e_edge, xv)
                };
                let m = if has_start && has_end && e_edge <= s_edge {
                    0.
                } else {
                    lower * upper
                };
                let lo = low.at(n, t, e);
                let hi = high.at(n, t, e);
                lo + m * (hi - lo)
            });
            single("value", events(values, &batch)?)
        }
        Kernel::Combine => {
            let (value, weight, present) = (s("value"), s("weight"), s("present"));
            let over = f("over")? != 0.;
            let dims = shape(&[value, weight, present])?;
            let mut values = Array3::zeros((dims.0, dims.1, 1));
            let mut alphas = Array3::zeros((dims.0, dims.1, 1));
            for n in 0..dims.0 {
                for t in 0..dims.1 {
                    // Events lie in birth order on the channel axis.
                    let live = (0..dims.2).filter(|e| present.at(n, t, *e) > 0.);
                    let (v, a) = if over {
                        let (lit, alpha) = live.fold((0., 0.), |(lit, alpha), e| {
                            let w = weight.at(n, t, e).clamp(0., 1.);
                            (value.at(n, t, e) * w + lit * (1. - w), w + alpha * (1. - w))
                        });
                        (if alpha > 1e-12 { lit / alpha } else { 0. }, alpha)
                    } else {
                        live.fold((0., 0.), |(lit, alpha): (f64, f64), e| {
                            (
                                lit.max(value.at(n, t, e)),
                                alpha.max(weight.at(n, t, e).clamp(0., 1.)),
                            )
                        })
                    };
                    values[[n, t, 0]] = v;
                    alphas[[n, t, 0]] = a;
                }
            }
            Ok(BTreeMap::from([
                ("value".into(), signal(values, Channels::Value, &batch)?),
                ("alpha".into(), signal(alphas, Channels::Value, &batch)?),
            ]))
        }
        Kernel::Newest => {
            let (value, present, progress) = (s("value"), s("present"), s("progress"));
            let dims = shape(&[value, present, progress])?;
            let values = Array3::from_shape_fn((dims.0, dims.1, 1), |(n, t, _)| {
                // Events lie in birth order; one that has begun is live or
                // has run its course, and an unused channel is neither.
                let newest = (0..dims.2)
                    .rev()
                    .find(|e| present.at(n, t, *e) > 0. || progress.at(n, t, *e) > 0.)
                    .unwrap_or(0);
                value.at(n, t, newest)
            });
            single("value", signal(values, Channels::Value, &batch)?)
        }
        Kernel::Math => {
            let (a, b) = (s("a"), s("b"));
            let op = f("op")? as u8;
            let dims = shape(&[a, b])?;
            let values = Array3::from_shape_fn(dims, |(n, t, e)| {
                let (a, b) = (a.at(n, t, e), b.at(n, t, e));
                match op {
                    0 => a * b,
                    1 => a + b,
                    2 => a - b,
                    3 => a.max(b),
                    _ => a.min(b),
                }
            });
            single("value", events(values, &batch)?)
        }
        // The light arrives premultiplied by alpha (so the events of a
        // clock combine as one layer); the output divides it back. Values
        // clamp here and only here.
        Kernel::ColorOut => {
            let parts = [s("r"), s("g"), s("b"), s("alpha")];
            let (n, t, _) = shape(&parts)?;
            let values = Array3::from_shape_fn((n, t, 3), |(n, t, ch)| {
                unpremultiply(parts[ch].at(n, t, 0), parts[3].at(n, t, 0))
            });
            single("color", signal(values, Channels::Rgb, &batch)?)
        }
        Kernel::StrobeOut => {
            let (hz, alpha) = (s("hz"), s("alpha"));
            let (n, t, _) = shape(&[hz, alpha])?;
            let values = Array3::from_shape_fn((n, t, 1), |(n, t, _)| {
                unpremultiply(hz.at(n, t, 0) / super::MAX_STROBE_HZ, alpha.at(n, t, 0))
            });
            single("strobe", signal(values, Channels::Value, &batch)?)
        }
        Kernel::AimOut => {
            let on_target = f("base")? == 1.;
            let faces_rig = f("faces_rig")? != 0.;
            let mirrors = f("mirrors")? as usize;
            let all: Vec<&Signal> = AIM_PORTS.iter().map(|k| s(k)).collect();
            let (positions, places, homes) = (s("positions"), s("places"), s("homes"));
            let folds: Vec<(&Signal, &Signal)> = (0..mirrors)
                .map(|m| (s(&format!("fold{m}")), s(&format!("normal{m}"))))
                .collect();
            let mut every = all.clone();
            every.extend([positions, places]);
            for (fold, normal) in &folds {
                every.push(fold);
                every.push(normal);
            }
            let times = shape(&every)?.1;
            let rigs = spans(s("span"), heads);
            let mut aim = Array3::zeros((heads, times, 3));
            let mut turns = Array3::zeros((heads, times, crate::aim::TURN_CHANNELS));
            for t in 0..times {
                for members in rigs.values() {
                    // The rig is the span where it stands before any fold:
                    // its centre, the way it faces, and how far out its
                    // farthest light is.
                    let rig: Vec<[f64; 3]> =
                        members.iter().map(|n| vector_at(places, *n, t)).collect();
                    let rests: Vec<[f64; 3]> =
                        members.iter().map(|n| vector_at(homes, *n, 0)).collect();
                    let faces = heads::rig_normal(&rig, &rests);
                    let v = |n: usize, i: usize| all[i].at(n, t, 0);
                    let outs: Vec<([f64; 3], [f64; 3])> = members
                        .iter()
                        .zip(&rig)
                        .map(|(&n, place)| {
                            let head = vector_at(positions, n, t);
                            let ahead = crate::aim::unit(if on_target {
                                std::array::from_fn(|a| v(n, 3 + a) - head[a])
                            } else if faces_rig {
                                faces
                            } else {
                                [v(n, 0), v(n, 1), v(n, 2)]
                            });
                            let centre = heads::at_in_box(&rig, [v(n, 6), v(n, 7), v(n, 8)]);
                            let from: [f64; 3] = std::array::from_fn(|a| place[a] - centre[a]);
                            let along = heads::dot(from, ahead);
                            (ahead, std::array::from_fn(|a| from[a] - along * ahead[a]))
                        })
                        .collect();
                    let farthest = outs
                        .iter()
                        .map(|(_, out)| heads::dot(*out, *out).sqrt())
                        .fold(0., f64::max);
                    for (&n, (ahead, out)) in members.iter().zip(outs) {
                        let reach = heads::dot(out, out).sqrt();
                        let (out, share) = if reach > 1e-9 && farthest > 1e-9 {
                            (out.map(|x| x / reach), reach / farthest)
                        } else {
                            ([0.; 3], 0.)
                        };
                        let round = heads::cross(ahead, out);
                        let normals: Vec<[f64; 3]> = folds
                            .iter()
                            .filter(|(fold, _)| fold.at(n, t, 0) > 0.5)
                            .map(|(_, normal)| vector_at(normal, n, t))
                            .collect();
                        // A mirror's image twists the other way round.
                        let handed = if normals.len() % 2 == 1 { -1. } else { 1. };
                        let spread = v(n, 9) * share;
                        let twist = v(n, 10) * share * handed;
                        let (yaw, pitch, alpha) = (v(n, 11), v(n, 12), v(n, 13).clamp(0., 1.));
                        let shaped =
                            crate::aim::lean(crate::aim::lean(ahead, out, spread), round, twist);
                        let reflect = |d: [f64; 3]| {
                            normals
                                .iter()
                                .fold(d, |d, normal| crate::aim::reflect(d, *normal))
                        };
                        let turned =
                            crate::aim::turned(reflect(ahead), reflect(shaped), yaw, pitch);
                        let moved = normals
                            .iter()
                            .rev()
                            .fold(turned, |d, normal| crate::aim::reflect(d, *normal));
                        for ch in 0..3 {
                            aim[[n, t, ch]] = moved[ch] * alpha;
                        }
                        let turn = crate::aim::Turn {
                            spread: out.map(|x| x * spread),
                            twist: round.map(|x| x * twist),
                            yaw,
                            pitch,
                            mirror: (normals.len() % 2 == 1).then(|| normals[normals.len() - 1]),
                            alpha,
                        };
                        for (ch, value) in turn.channels().into_iter().enumerate() {
                            turns[[n, t, ch]] = value;
                        }
                    }
                }
            }
            Ok(BTreeMap::from([
                ("aim".into(), signal(aim, crate::tensor::VECTOR, &batch)?),
                (
                    "turn".into(),
                    signal(
                        turns,
                        Channels::components(crate::aim::TURN_CHANNELS)?,
                        &batch,
                    )?,
                ),
            ]))
        }

        Kernel::LaserOut => {
            let shape_kind = crate::laser::Shape::from_code(f("shape")?);
            let mirrors = f("mirrors")? as usize;
            let (alpha, index, count) = (s("alpha"), s("index"), s("count"));
            let parts = [
                s("x"),
                s("y"),
                s("size"),
                s("rotation"),
                s("r"),
                s("g"),
                s("b"),
            ];
            let folds: Vec<(&Signal, &Signal)> = (0..mirrors)
                .map(|m| (s(&format!("fold{m}")), s(&format!("normal{m}"))))
                .collect();
            let mut every = vec![alpha, index, count];
            every.extend(parts);
            for (fold, normal) in &folds {
                every.push(fold);
                every.push(normal);
            }
            let times = shape(&every)?.1;
            let mut out = Array3::zeros((heads, times, crate::laser::POINT_CHANNELS));
            for n in 0..heads {
                for t in 0..times {
                    let (i, of) = (index.at(n, t, 0) as usize, count.at(n, t, 0) as usize);
                    let reflect = |p: [f64; 2]| {
                        folds
                            .iter()
                            .filter(|(fold, _)| fold.at(n, t, 0) > 0.5)
                            .fold(p, |p, (_, normal)| {
                                let r =
                                    crate::aim::reflect([p[0], 0., p[1]], vector_at(normal, n, t));
                                [r[0], r[2]]
                            })
                    };
                    let v = |p: usize| parts[p].at(n, t, 0);
                    let u = shape_kind.unit(i, of);
                    let rotated = crate::laser::apply(crate::laser::frame(v(2).max(0.), v(3)), u);
                    let at = reflect([rotated[0] + v(0), rotated[1] + v(1)]);
                    out[[n, t, 0]] = alpha.at(n, t, 0).clamp(0., 1.);
                    out[[n, t, 1]] = at[0];
                    out[[n, t, 2]] = at[1];
                    out[[n, t, 3]] = v(4).clamp(0., 1.);
                    out[[n, t, 4]] = v(5).clamp(0., 1.);
                    out[[n, t, 5]] = v(6).clamp(0., 1.);
                }
            }
            single(
                "points",
                signal(
                    out,
                    Channels::components(crate::laser::POINT_CHANNELS)?,
                    &batch,
                )?,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_up_chase_event_count_grows() {
        let frame = Frame {
            cells: &[],
            features: None,
            beat: 0.,
            clip_start: 0.,
            clip_duration: 16.,
            seed: 0,
        };
        let table = |from: f64, to: f64| {
            let samples: Vec<f64> = (0..clock_table::SAMPLES)
                .map(|i| from + (to - from) * i as f64 / (clock_table::SAMPLES - 1) as f64)
                .collect();
            let period = Signal::series(&samples, Unit::Number).unwrap();
            EvaluatedValue::from_signal(
                ValueType::Signal(SignalType::ANY),
                clock_table::integrate(&period, frame).unwrap(),
            )
            .unwrap()
        };
        let fixed = |value: f64| EvaluatedValue::literal(&Value::Number(value)).unwrap();
        let inputs = BTreeMap::from([
            ("every".to_string(), table(2., 0.25)),
            ("duration".to_string(), table(2., 0.5)),
            ("on".to_string(), fixed(-1.)),
            ("single".to_string(), fixed(0.)),
        ]);
        let times = [1.5, 7.5, 15.5];
        let out = run(
            Kernel::Events,
            &inputs,
            Batch {
                frame,
                times: &times,
                fixtures: &Default::default(),
                live: &Default::default(),
            },
        )
        .unwrap();
        let present = out["present"].numeric();
        let count = |t: usize| {
            (0..present.values().dim().2)
                .filter(|e| present.at(0, t, *e) > 0.)
                .count()
        };
        assert!(count(0) < count(2), "{} then {}", count(0), count(2));
        assert!(count(0) <= count(1) && count(1) <= count(2));
    }

    #[test]
    fn uniform_random_evaluates_with_zero_cells() {
        let graph: crate::clip_graph::ClipGraph = serde_json::from_value(serde_json::json!({
            "version": 5,
            "nodes": {
                "t": {"kind": "time", "inputs": {"every": 1.0}},
                "r": {"kind": "random", "inputs": {"time": {"node": "t"}}},
                "c": {"kind": "curve", "settings": {"kind": "number"}, "inputs": {"x": {"node": "r"}, "shape": {"points": [[0.0, 0.0], [1.0, 1.0]]}}},
                "out": {"kind": "color", "inputs": {"color": [1.0, 1.0, 1.0], "brightness": {"node": "c"}}}
            }
        }))
        .unwrap();
        let prepared = crate::PreparedGraph::new(
            &crate::standard_library(),
            &graph,
            Frame {
                features: None,
                cells: &[],
                beat: 0.0,
                clip_start: 0.0,
                clip_duration: 4.0,
                seed: 7,
            },
        )
        .unwrap();
        let out = prepared.evaluate_batch(&[0.5, 1.5]).unwrap();
        assert!(out.contains_key(crate::clip_graph::OUTPUT));
    }

    #[test]
    fn spatial_random_evaluates_with_overlapping_time_events() {
        let graph: crate::clip_graph::ClipGraph = serde_json::from_value(serde_json::json!({
            "version": 5,
            "nodes": {
                "t": {"kind": "time", "inputs": {"every": 0.25, "duration": 0.5}},
                "r": {"kind": "random", "inputs": {"scale": 0.35, "time": {"node": "t"}}},
                "m": {"kind": "mask", "inputs": {"x": {"node": "r"}, "start": 0.5, "soft": 0.05}},
                "out": {"kind": "color", "inputs": {"color": [1.0, 1.0, 1.0], "brightness": {"node": "m"}}}
            }
        }))
        .unwrap();
        let cells = [
            crate::Cell {
                id: "f1:0".into(),
                group: "g".into(),
                world: [-1.0, 0.0, 3.0],
                uvz: [-1.0, 0.0, 3.0],
                home: crate::aim::DOWN,
            },
            crate::Cell {
                id: "f2:0".into(),
                group: "g".into(),
                world: [1.0, 0.0, 3.0],
                uvz: [1.0, 0.0, 3.0],
                home: crate::aim::DOWN,
            },
        ];
        let prepared = crate::PreparedGraph::new(
            &crate::standard_library(),
            &graph,
            Frame {
                features: None,
                cells: &cells,
                beat: 0.0,
                clip_start: 0.0,
                clip_duration: 4.0,
                seed: 7,
            },
        )
        .unwrap();
        let out = prepared.evaluate_batch(&[0.1, 0.35, 0.6]).unwrap();
        assert!(out.contains_key(crate::clip_graph::OUTPUT));
    }
}
