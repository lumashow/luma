---
name: node-cards
description: The clip graph node reference. The grammar in ten lines, every one of the 15 nodes (math and value included) with its inputs, units, ranges, empty values and settings, the wire types, the curve presets, and the checker's error format. Read this before you build a clip graph.
---

# Clip graph nodes

Every clip has one small graph. You write it as Python with bare builder
functions. The Rust checker reads the same graph that the inspector shows.

## Grammar in 10 lines

1. A clip has a name, a selection, a time range, a blend mode, a seed and one graph.
2. A graph has nodes. Exactly one node is an output: `color`, `aim`, `strobe` or `laser`.
3. Every node has one output wire. A wire goes into an input of another node.
4. An input holds a value (number, vector, color, points, gradient), a wire, or nothing.
5. A choice (`kind`, `wrap`, `base`, `by`) is a setting on a node. It is never wired.
6. Coordinate nodes give a raw coordinate per head: `time`, `space`, `random`, `audio`, and `along` within a laser element.
7. `curve` is the only node that turns a coordinate into a value: number, vector or color. `math` combines values.
8. Shapers change the head set: `mirror`, `shuffle`, `group`, `split`. They stack.
9. An empty input is the only default: no `every` = once over the clip; no heads = all heads; no direction = best fit; no size = one fixture.
10. Overlap is automatic. The live events of one `time(every=...)` make one layer: color and strobe keep the largest per channel, aim puts the newest on top. Between events the clip is not there (alpha 0).

**Black or transparent.** Brightness 0 is black light: in `replace` it
covers the light below with black. Alpha 0 is no clip: the light below
shows. Gaps between events and outside the clip are alpha 0.

Promotion means: an input changes from a value to a wire. Every number,
vector and color input can take a wire.

A value is a function of the head's place and of time, as in a shader:
`space()` gives the place, `time()` gives the time, and a curve turns them
into a value. There are two ways to move:

- **Shift time per head.** Put a curve over space into `time.delay` or
  `time.phase`: each head runs the same shape on its own clock (a wave, a
  wipe, a spin).
- **Shift the place over time.** Put a curve over time (or audio) into
  `space.shift` or `space.scale`: the shape slides or grows along the heads
  with its own ease (a chase, a bounce, a bloom, a meter).

To make a region, put a curve with a jump over space. To combine two
patterns, multiply them: `brightness=cut * bloom * fade`.

A node's id is the variable you assign it to: `move = curve(t, "Ramp up")`
is node `move`, and its card in the inspector reads "move". A node without
a variable gets `<kind><n>` ("Curve 2"). `graph.source()` writes the ids
back as variables, so a round trip keeps the names. It writes a curve or a
math with a numbered id that one input reads in place:
`space(shift=curve(t, 'Ramp up'))`, `color(brightness=cut * fade)`. An id is
a Python name of at most 32 characters that is not a builder name (`time`,
`space`, `along`, `random`, `audio`, `curve`, `math`, `mirror`, `shuffle`, `group`,
`split`, `figure`, `color`, `aim`, `strobe`, `laser`, `preset`, `max`, `min`) or a keyword.

## Values and units

| Type | Python | Notes |
|---|---|---|
| number | `0.5` | The unit comes from the input. |
| vector | `(u, v, z)` | Stage frame: U right, V downstage, Z up. A direction or metres. |
| color | `(r, g, b)` or `"#RRGGBB"` | Linear Rec. 2020, each 0–1. Hex is sRGB and is converted. |
| points | `"Comet"`, `[[x, v], [x, v, ease], ...]` | A curve preset name or points. |
| gradient | `"Fire"`, `[(t, color), ...]` | A gradient preset name or stops. Blends in OKLab. |
| choice | `kind="order"` | A setting. |

Units: share (0–1), beats, degrees, metres, hz, uvz (a vector), rgb.

Points: `x` goes from 0 to 1 and increases. Two points can have the same `x`:
that is a jump. At the jump's `x` the curve reads the value after the jump,
as a shader's `step`: each piece covers [a, b), at 0 and 1 too. So
`[[0, 0], [0, 1], [1, 1], [1, 0]]` is 1 from 0 up to 1 (1 itself is 0),
and `[[0, 1], [0, 0], [1, 0]]` is 1 below 0 only.
`[[0, 1], [0.5, 1], [0.5, 0], [1, 0]]` is on below 0.5 and off from 0.5.
A front lights a head once it has reached it when x = front − place and
the curve steps up at 0 (`"Step up"`).
`v` is 0–1. A curve has 2–256 points. The ease says how the value moves to the next point: `linear`
(no ease), `hold`, `ease-in`, `ease-out`, `ease-in-out`, `sine-in`,
`sine-out`, `sine-in-out`, or a local cubic Bézier `[x1, y1, x2, y2]`
(x1 and x2 in 0–1; y1 and y2 may go outside 0–1 to overshoot, as in CSS).
Between points a value may leave 0–1; the outputs clamp. The last point has
no ease.

A 3-tuple on `color.color` or a vector input is a color or a vector. A list
of curves is an error: to multiply, write `brightness=cut * fade`.

## Wires

| Wire | From | Into |
|---|---|---|
| time | `time` | `shuffle.time` (and `curve.x`) |
| heads | `mirror`, `shuffle`, `group`, `split` | any `heads` input |
| coordinate | `time`, `space`, `along`, `random`, `audio` | `curve.x` |
| number | `curve` (number), `math` | any number input, a curve's `low`/`high` |
| vector | `curve` (vector), `math` | any vector input, a curve's `low`/`high` |
| color | `curve` (color), `math` | `color.color`, `figure.color` |
| figure | `figure` | `laser.figures` |

A number, vector or color input takes a value or a wire of its own type. A
coordinate never goes straight into a number input:
`brightness=time()` is an error; `brightness=curve(time(), "Ramp up")` is right.

The same Python variable wired twice is one node (a link). Two calls with
the same arguments are two nodes. Ids are `<kind><n>` in creation order per
kind: `time1`, `curve3`, `math1`. The UI and the errors use the same ids.

## Output nodes

Exactly one per graph. The blend mode is on the clip, not in the graph.

**color** `color(color=None, brightness=None, alpha=None)`

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| color | color | rgb | 0–1 | white `(1, 1, 1)` |
| brightness | number | share | 0–1 | 1 |
| alpha | number | share | 0–1 | 1 |

Light per head = color × brightness. `brightness` is the pattern across the
lights: a chase, a pulse, a cut. `alpha` is the clip's opacity: the clip's
light blends with the light below by the blend mode, then the result mixes
with the light below by alpha. Alpha 0 shows the light below, in every
blend mode. Use alpha for a fade of the whole clip (the timeline fade points
edit it). Blend modes: `replace` (the clip's light, as is), `add`,
`multiply`, `screen`, `max`, `min`, `subtract`.

**aim** `aim(points=None, base="direction", direction=None, centre=None, target=None, spread=None, twist=None, yaw=None, pitch=None, alpha=None)`

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| points | points | | | all clip points |
| direction | direction (u, v, z) | uvz | not zero | the way the rig faces |
| centre | selection point (u, v, z) | share | each 0–1 | the middle `(0.5, 0.5, 0.5)` |
| target | vector | metres | any | `(0, 0, 0)` |
| spread | number | degrees | -180–180 | 0 |
| twist | number | degrees | -180–180 | 0 |
| yaw | number | degrees | -180–180 | 0 |
| pitch | number | degrees | -180–180 | 0 |
| alpha | number | share | 0–1 | 1 |

An aim starts along one line and opens into a shape around it.

The line. Setting `base`: `direction` aims along the vector (+u stage right,
+v toward the crowd, +z up). Empty, the direction is the way the rig faces:
straight down from lights hung flat overhead, up from lights on the floor, at
the crowd from a wall or a ring that faces them. A row, a pair or a cluster
with no flat shape aims out over the crowd and down. `target` aims each point
at a real place, in metres in the venue frame.

The shape. `spread` leans each beam out from the rig's `centre`: the farthest
point by the whole angle, a point at the centre not at all. 0 is parallel
beams, positive a fan or a bloom, negative beams that cross, 90 on a ring a
flat sunburst. `twist` leans each beam round the centre: a swirl. Both are
measured on the rig, never the stage, so one graph fans a row, blooms a ring
over the crowd and opens a ring that faces it. After `split()` each fixture or
group opens from its own centre.

The turn. Yaw and pitch then turn the whole shape, in degrees. Positive yaw
turns counter-clockwise seen from above (the right-hand rule about +z, as in
the venue). Positive pitch turns up. A point that a `mirror` folded takes the
mirror image of twist, yaw and pitch. Alpha is the weight.

Blend modes: `replace` sets the aim; `offset` spreads, twists, yaws and
pitches the aim underneath, and reads `direction` only to know which way out
and round are.

**strobe** `strobe(hz=None, alpha=None)`

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| hz | number | hz | 0–20 | 10 |
| alpha | number | share | 0–1 | 1 |

Flashes at `hz` flashes per second (0 = steady/off, up to 20 Hz). Fixture
profiles with Hz metadata map to the closest DMX value; others map linearly
over 0–20 Hz. Strobe clips targeting laser projectors gate them on the shared
strobe clock. `alpha` is the clip's opacity over the strobe below. Blend modes:
the same as color.

Hold `hz` steady: a constant, or steps (`"Steps 4"`) that change at most
once a bar. Never drive `hz` from `audio`.

**laser** `laser(shape="line", draw="beams", count=None, points=None, x=None, y=None, size=None, rotation=None, color=None, brightness=None, alpha=None)`

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| points | points | | | all selected projector points |
| count | number | points | 1–64, whole, fixed | 16 |
| x | number | canvas | -1–1 | 0 |
| y | number | canvas | -1–1 | 0 |
| size | number | share | 0–2 | 1 |
| rotation | number | degrees | -180–180 | 0 |
| color | color | rgb | 0–1 | white `(1, 1, 1)` |
| brightness | number | share | 0–1 | 1 |
| alpha | number | share | 0–1 | 1 |

Settings: `shape` (`"line"`, `"ring"`, `"grid"`), `draw` (`"beams"`, `"line"`, `"loop"`).
Emits `count` points per selected projector on the venue's laser canvas (-1 to 1
across and up `luma.venue.laser_window()`). Each point starts at its unit shape
coordinate `u_i` and transforms non-destructively via
`rotate(rotation) * (size * u_i) + (x, y)` (set `size=0` to collapse `u_i` for
raw `(x, y)` paths). Default point positions are each projector's 3D stage mount
(so `mirror()` mirrors left/right projectors cleanly); `split()` switches to
per-projector 2D canvas coordinates. A **color** clip never reaches projectors;
a **strobe** clip gates them. Blend modes: `replace` (morphs under layers) or
`add` (draws alongside; stack two `add` clips for multi-shape looks).

## Coordinate nodes

**time** `time(every=None, duration=None, delay=None, phase=None, on=None)` → coordinate

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| every | number | beats | above 0 | once over the clip, no events |
| duration | number | beats | above 0 | every (the clip with no every) |
| delay | number | beats | any | 0 |
| phase | number | degrees | any | 0 |
| on | button wire | | | no presses: events by every |

With `every`, events start at the clip start, one each `every` beats. Each
event lives `duration` beats. A duration above every makes events overlap on
purpose: tails, many pills, a color per pill, a turning line with two arms.
The clip end cuts an event. With no every and a duration, there is one event
of that length from the clip start. Two time nodes whose every and duration
are equal (the same numbers or the same wires) share one set of events.

With `on` (a wire from a `button`, never with every) the clock counts
presses: event k is born at the k-th press, on the beat its start lands it
on, and lives `duration` beats, so presses closer than that overlap; with no
duration it lives until the next press. Before the first press, and in a
score, it is dark. A hit is `k = time(on=button("pad", "flash",
start="now"), duration=1)` with `alpha=curve(k, "Ramp down")`: each press a
flash that fades on its own, however long the pad is held.

A number in every, duration or delay must be on the beat grid: a multiple
of 1/32 or of 1/24. The smallest every and duration is 1/32. A wire (a curve
or math) into these inputs is free. Write triplets as fractions:
`every=1/3`, `duration=1/6`, `delay=2/3`. Never write `0.333` or `0.3333`:
it is not a third, and the checker refuses it.

`p` is the progress: the age of the event (or of the clip) over its
duration, 0–1. Each head then gets its own clock: τ = p − delay / duration.
If phase is given (0 too, any number), τ = fract(τ + phase / 360).

- **delay** is in beats and does not wrap. Before a head's start τ is below
  0; a curve holds its first value there (a waiting head of a dissolve stays
  on). After the end a curve holds its last value. Use delay for one-shots: a
  wipe, a cut, a dissolve, a build.
- **phase** is in degrees and wraps: 360 is one whole event, 90 a quarter,
  -90 the same as 270. The clock loops. Use phase for loops: a chase, a
  wave, a spin.

Put a curve over space into delay or phase to make heads differ.
`time(every=4, delay=curve(space(), "Ramp up", high=2))` starts each head
later along the axis, up to 2 beats. The `low` and `high` of that curve set
the spread: beats for delay, degrees for phase (`high=360` spreads the
heads over one whole event).

**space** `space(points=None, direction=None, centre=None, at=None, shift=None, scale=None, every=None, kind="line", wrap=None)` → coordinate

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| points | points | | | all clip points |
| direction | direction (u, v, z) | uvz | not zero | best fit |
| centre | selection point (u, v, z) | share | each 0–1 | the middle `(0.5, 0.5, 0.5)` |
| at | selection number | share | 0–1 | 0 |
| shift | number | share | any | 0 |
| scale | number | share | 0 or more (0 is a jump) | 1 |
| every | whole number | points | 1 or more, fixed for the clip | count once over them all |

The place of each point `a` on a 0–1 ruler over the selection (within each
span after a `split`), then `x = at + (a − at − shift) / scale`. On a laser
clip, `split()` switches to per-projector 2D canvas coordinates and
`space(split(), kind="order")` follows stroke order around the shape.
With `wrap`, x tiles as `fract(x)` — pair with `mask(...)` for repeating dashes.
There is no band: past 0 and 1 a curve holds its end values, so use `mask(place)`
for a moving pill `[0, 1)`.

Setting `kind`:
- `line`: position along `direction` (empty = best fit).
- `order`: sorted along `direction`, or shuffled order after `shuffle`, or stroke order after `split()` on lasers. Points at one place along the direction share a slot, so across a grid a whole column is one slot. `every` counts the slots round: `mask(space(kind="order", every=2), end=0.5)` is every other one, `every=3` makes three sets a third apart, and after `shuffle` `every=2` is a random half.
- `radial`: distance from `centre` over the largest distance.
- `angle`: turns 0–1 around `centre` (wraps by default).

**random** `random(points=None, time=None, glide=None, scale=None, contrast=None)` → coordinate

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| points | points | | | all clip points |
| time | time wire | | | one value, never drawn again |
| glide | number | share | 0–1 | 0 |
| scale | number | share | 0 or more | one value for all points |
| contrast | number | share | 0–1 | 0 |

Random gives a value, Shuffle gives an order. `scale=0` gives strictly
independent per-point random streams (mirrored pairs still match, grouped units
share one stream). Larger `scale` correlates neighbouring points; empty gives
one value for all points. A point whose `time` is delayed or phased draws on
its own clock: over `time(every=4, phase=curve(space(), high=360))` each point
draws anew where its own turn comes round, not all of them on the bar.

**audio** `audio(low_hz=None, high_hz=None)` → coordinate

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| low_hz | number | hz | 20–20000 | the low band |
| high_hz | number | hz | above low_hz | the low band |

The energy of the band in the full mix, scaled 0–1 by its lowest and highest
value over the whole track. `audio("low")` takes a band: sub, low, mid or high.

## curve

`curve(x, shape=None, low=None, high=None, gradient=None)` → number, vector or color

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| x | coordinate | | | error: give it |
| shape | shape | | strictly increasing x, v 0–1 | Ramp up |
| low | number or vector | the destination's | the destination's | 0 |
| high | number or vector | the destination's | the destination's | 1 |
| gradient | gradient | rgb | | needed for a color curve |

Output: `low + shape(x) × (high − low)`, or `gradient(shape(x))`. Curve vertices
must have strictly increasing `x` (no repeated-`x` jumps); use `"hold"` ease for
stairs and `mask(...)` for gates/windows.

## mask

`mask(x, start=None, end=None, soft=None, low=None, high=None)` → number

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| x | coordinate | | | error: give it |
| start | number | share | any | open (−∞), or 0 when `end` is also empty |
| end | number | share | any | open (+∞), or 1 when `start` is also empty |
| soft | number | share | 0 or more | 0 (hard edge) |
| low | number | the destination's | the destination's | 0 |
| high | number | the destination's | the destination's | 1 |

Hard or soft window gate on `x`: returns `high` inside `[start, end)` and `low`
outside. Both empty = unit pill `[0, 1)`; `start` alone = `[start, +∞)`; `end`
alone = `(−∞, end)`. `soft > 0` feathers both edges with smoothstep over width
`soft`. Pair with `space(..., wrap=True)` for repeating dashes.

## math

Python operators on values (curve, mask and math results) make math nodes:

| Python | op | Items |
|---|---|---|
| `a * b * c` | `*` | 2 or more |
| `a + b` | `+` | 2 or more |
| `a - b` | `-` | exactly 2 |
| `max(a, b)` | `max` | 2 or more |
| `min(a, b, 0.2)` | `min` | 2 or more |

An item is a number or a value wire: `0.5 * fade`, `1 - fade`.

## value

`value(x)` is a named constant: a number, a `(u, v, z)` vector or an
`(r, g, b)` color. Wire it into every input that means the same quantity:

```python
d = value((0.57, 0, 0.82))
at = value(0.68)
line = mirror(direction=d, at=at)
dist = space(points=line, direction=d, shift=at)
```

## Shapers

**mirror** `mirror(points=None, direction=None, at=None)` → points

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| points | points | | | all clip points |
| direction | direction (u, v, z) | uvz | not zero | best fit |
| at | selection number | share | 0–1 | 0.5 |

Folds points across a plane across `direction`. Aim yaw/pitch and laser `x`
mirror for folded points.

**shuffle** `shuffle(points=None, time=None)` → points

A random order of the points, from the clip seed. Read with `space(kind="order")`.
`mask(space(shuffle(time=time(every=1)), kind="order"), end=0.3)` lights a random
30% of points each beat.

**group** `group(points=None, size=None)` → points

| Input | Type | Unit | Range | Empty |
|---|---|---|---|---|
| points | points | | | all clip points |
| size | number | points | 1 or more | one fixture |

Merges points into units of `size` within a fixture (empty = one fixture).

**split** `split(points=None, by="fixture")` → points

Setting `by`: `"fixture"` or `"group"`. Makes each fixture or venue group its
own span; on a laser clip, switches to per-projector 2D canvas coordinates.

## Two clocks

A clock is one set of events: a time node with `every` or `on`, or time
nodes with equal every (or on) and duration. A clock whose events overlap
(a duration above its every, or a press clock with a duration) carries its
events side by side. The inputs of one node carry at most one such clock,
except the output node; a clock of one live event at a time (no duration,
or a duration equal to its every) meets any other freely.
`curve(time(every=1), "Drop") * curve(time(every=4), "Ramp up")` is right.
So is `color(color=<clock A>, brightness=<clock B>)` with A and B
overlapping, but a curve whose `x` follows A and whose `low` follows B is an
error, and so is `a * b` with a and b on two overlapping clocks.

## Presets

Curves (`v` 0–1): On, Ramp up, Ramp down, Step up, Step down, Triangle, Soft, Comet, Spike,
Drop, Swell, Fade in, Fade out, Square, Sine, Cosine, Double sine, Steps 2,
Steps 3, Steps 4, Steps 8. "Step up" is `[[0, 0], [0, 1], [1, 1]]`: 0 below
x = 0, then 1. "Step down" is its reverse. Gradients: Rainbow, Warm, Cool, Fire, Ocean,
Sunset, B/W. Bands: sub, low, mid, high, the same bands as `luma.music`. Read the exact values from `luma.presets.curves`,
`luma.presets.gradients` and `luma.presets.bands`. Clip presets are in
`luma.presets.clips`; `preset("Chase")` gives a copy with its name.

`luma.track.definition("space")` gives one node's definition record: inputs
with type, unit, range and default (`None` is empty), and settings with
their options. `luma.track.nodes()` lists the 15 kinds.

## Errors

The checker runs when you add or update a clip. It raises `ClipError`:

```
<node id>.<input>: expected <shape and unit>; got <what was given>. Example: <one Python call>
```

Examples:

- `color1.brightness: expected a number 0–1 (share) or a number curve; got a coordinate wire from time1. Example: brightness=curve(time1, "Ramp up")`
- `curve2.low: expected degrees between -180 and 180 for aim1.yaw; got 400. Example: low=-30`
- `curve3: expected one unit; it feeds aim1.yaw (degrees) and time1.delay (beats). Example: make two curves`
- `math1.values: expected exactly two items for -; got 3. Example: values=[curve1, curve2]`
- `curve1.gradient: expected a gradient because kind is color; got nothing. Example: gradient="Rainbow"`
- `time1.every: expected beats above 0; got 0. Example: every=1, or leave every out for once over the clip`
- `time1.every: expected a beat on the grid (a multiple of 1/32 or 1/24); got 0.3333. Example: every=1/3`
- `graph: expected one output node; got color1 and strobe1. Example: one clip per output`
- `clip: expected a name; got none. Example: name="Kick chase"`

Do the example, then add the clip again.
