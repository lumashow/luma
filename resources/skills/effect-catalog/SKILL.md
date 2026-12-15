---
name: effect-catalog
description: A starting vocabulary of lighting effects, as the Python that builds each clip graph, the node chain, and the shipped clip preset name. Color, movement, aim, strobe and laser effects, and the effects that are not one clip (several clips, a transition, or the agent's own analysis). Read this to find how to build a look, and how looks nobody has named yet are put together.
---

# Effect catalog

Each row is one clip. The name is the shipped clip preset: `preset("Chase")`
gives the same graph with its name and blend mode, and
`preset("Chase").source()` prints the row's Python. The Python builds the
graph with the bare builders. Expose useful controls on every graph, including
aim, before calling `edit.add_clip(graph, name=..., ...)`. Presets already
include controls.
Change the numbers to fit the music. Read `node-cards` for what each node
does.

These rows are where looks start, not all there is. The nodes make far more
than is named here: when a sound wants a look that is not in a table, build
it from the three patterns below and name it yourself.

`D` below is the default aim `(0, 0.766, -0.643)`. Shapes and gradients are
preset names (see `node-cards`). Times are beats: `every`, `duration` and
`delay`. `phase` is degrees: 360 is one event.

Three patterns make most effects:

- **A moving shape** (chase, bounce, sweep, meter): a curve over time (or
  audio) on `space.shift` slides the shape along the heads, with that
  curve's ease. `scale` sets how much of the axis the shape covers; a curve
  over time on `scale` grows the shape (a bloom).
- **A loop** (wave, spin): each head runs the same shape over time, shifted
  by its place. Put a curve over space on `time.phase`.
- **A one-shot** (wipe, dissolve, grow): each head starts later by its place.
  Put a curve over space on `time.delay` (beats), and use a step shape.

A pill of width `w` that enters and leaves: `shift` runs from `-w` to 1
(`curve(time(every=2), "Ramp up", low=-w, high=1)`), `scale=w`, and the pill
uses `mask(place)` to gate the interval [0, 1). Combine patterns with `*`:
`brightness=cut * bloom * fade`. A node you assign to a variable shows that
name on its card: `pill = mask(place)`.

## Color

| Name | Python | Chain |
|---|---|---|
| Wash | `color(color=(1, 1, 1))` | color |
| Pulse | `t = time(every=1); color(brightness=curve(t, "Drop"))` | time(every) → curve → brightness |
| Triplet pulse | `t = time(every=1/3); color(brightness=curve(t, "Drop"))` | Pulse on the triplet grid: three per beat. Write `1/3`, never `0.333` |
| Breathe | `t = time(every=4); color(brightness=curve(t, "Swell"))` | time(every) → curve → brightness |
| Fade | `t = time(); color(alpha=curve(t, "Fade in"))` | time → curve → alpha: the whole clip fades in |
| Color fade | `t = time(); color(color=curve(t, "Ramp up", gradient=[(0, "#b0400a"), (1, "#2449eb")]))` | time → curve(color) → color |
| Rainbow | `t = time(every=4); color(color=curve(t, "Ramp up", gradient="Rainbow"))` | time(every) → curve(color) → color |
| Gradient | `place = space(); color(color=curve(place, "Ramp up", gradient="Sunset"))` | space → curve(color) |
| Stepped palette | `t = time(every=4); color(color=curve(t, "Steps 4", gradient="Rainbow"))` | time(every) → curve(color) |
| Two-color swap | `t = time(every=2); color(color=curve(t, "Square", gradient=[(0, "#ff2a00"), (1, "#0040ff")]))` | time(every) → curve(color) |
| Follows a band | `bass = audio(low_hz=60, high_hz=300); color(brightness=curve(bass, "Ramp up"))` | audio → curve → brightness |
| VU meter | `bars = split(); bass = audio(low_hz=60, high_hz=300); height = space(points=bars, direction=(0, 0, 1), shift=curve(bass, "Ramp up", high=1.1)); color(brightness=mask(height, end=0))` | audio → curve → space.shift up each bar; `mask(..., end=0)` lights points below the level |
| Random heads | `k = time(every=1); order = shuffle(time=k); rank = space(points=order, kind="order"); color(brightness=mask(rank, end=0.5))` | time(every) → shuffle → space(order) → mask |
| Crackle | `tick = time(every=0.25); few = space(points=shuffle(time=tick), kind="order"); color(brightness=mask(few, end=0.2))` | shuffle per 16th → order → mask; a random fifth of the lights on each 16th, cut hard. For beams on a big drop, over a held shape or over beams that are moving. Not a shipped preset. |
| Random bars | `bars = group(); k = time(every=1); order = shuffle(points=bars, time=k); rank = space(points=order, kind="order"); color(brightness=mask(rank, end=0.5))` | time(every) → shuffle(group) → space → mask |
| Sparkle | `k = time(every=0.125, duration=0.5); order = shuffle(time=k); rank = space(points=order, kind="order"); color(brightness=mask(rank, end=0.3) * curve(k, "Spike"))` | one time node: a random 30% × a spike over time |
| Build | `clip = time(); order = shuffle(); rank = space(points=order, shift=curve(clip, "Ramp up"), kind="order"); color(brightness=mask(rank, end=0))` | each point turns on when the clip's progress passes its random slot |
| Dissolve | `clip = time(); order = shuffle(); rank = space(points=order, shift=curve(clip, "Ramp down"), kind="order"); color(brightness=mask(rank, end=0))` | as Build backwards: each point goes off as progress passes its slot |
| Clouds | `t = time(every=8); cloud = random(time=t, glide=1, scale=0.5); color(color=curve(cloud, "Ramp up", gradient="Ocean"), brightness=curve(cloud, "Ramp up", low=0.2, high=1))` | one random → two curves |
| Sparkle rain | `bars = group(); columns = split(); k = time(every=0.25, duration=1); order = shuffle(points=bars, time=k); drop = space(points=columns, direction=(0, 0, -1), shift=curve(k, "Ramp up", low=-0.3, high=1), scale=0.3); rank = space(points=order, kind="order"); color(brightness=curve(drop, "Comet") * mask(rank, start=0, end=0.2))` | needs vertical bars; each event's fall is a shift down each bar; × a random 20% per bar |
| Hit on each press | `k = time(on=button("hit", start="now"), duration=1); color(alpha=curve(k, "Ramp down"))` | a clock of presses: each press a flash that fades over a beat on its own, overlapping the last |
| Scatter on each press | `k = time(on=button("hit", start="now"), duration=1); rank = space(shuffle(time=k), kind="order"); color(alpha=mask(rank, end=0.3) * curve(k, "Ramp down"))` | a new random 30% of the points per press, each fading on its own |

## Movement

| Name | Python | Chain |
|---|---|---|
| Chase | `t = time(every=2); place = space(shift=curve(t, "Ramp up", low=-0.2, high=1), scale=0.2); color(brightness=mask(place))` | time → curve → space.shift, scale 0.2 → unit pill mask `[0, 1)` |
| Wave | `place = space(); t = time(every=2, phase=curve(place, "Ramp down", low=180, high=360)); color(brightness=curve(t, [[0, 0, [0.4, 0, 0.6, 1]], [0.25, 1, [0.4, 0, 0.6, 1]], [0.5, 0], [1, 0]]))` | Chase with a wide soft pulse |
| Bounce | `t = time(every=4); place = space(shift=curve(t, "Triangle", low=0, high=0.8), scale=0.2); color(brightness=curve(place, "Soft"))` | a there-and-back time curve on space.shift; a soft pill over the shifted space |
| Comet | `t = time(every=2); place = space(shift=curve(t, "Ramp up", low=-0.2, high=1), scale=0.2); color(brightness=curve(place, "Comet"))` | Chase with a Comet shape: a sharp head and a tail |
| Wipe | `place = space(); t = time(every=4, delay=curve(place, "Ramp up", low=0, high=3)); color(brightness=mask(t, start=0))` | space → curve → time.delay, 0–3 beats; each point turns on in turn and stays on |
| Stepped chase | `t = time(every=4); place = space(shift=curve(t, "Steps 4", low=0, high=0.75), wrap=True); color(brightness=mask(place, end=0.25))` | Steps 4 on space.shift over a ring: the block jumps a quarter at a time |
| Many pills | `t = time(every=0.5, duration=2); place = space(shift=curve(t, "Ramp up", low=-0.2, high=1), scale=0.2); color(brightness=mask(place))` | Chase with four events alive at once |
| Wrapping chase | `ring = space(wrap=True); t = time(every=2, phase=curve(ring, "Ramp down", high=360)); color(brightness=mask(t, start=0.8))` | a ring: the pill leaves one end and enters the other |
| Colored pills | `t = time(every=0.5, duration=2); place = space(shift=curve(t, "Ramp up", low=-0.25, high=1), scale=0.25); color(color=curve(t, "Ramp up", gradient="Rainbow"), brightness=curve(place, "Soft"))` | each event has its own progress, so its own shift and its own color |
| Speed-up chase | `clip = time(); k = time(every=curve(clip, "Ramp down", low=0.25, high=2), duration=curve(clip, "Ramp down", low=0.5, high=2)); place = space(shift=curve(k, "Ramp up", low=-0.4, high=1), scale=curve(clip, "Ramp down", low=0.1, high=0.4)); color(brightness=curve(place, "Comet"))` | one time() feeds every, duration and the scale; the shift runs on each event |
| Alternating sides | `place = space(); t = time(every=2, phase=mask(place, end=0.5, high=180)); color(brightness=mask(t, end=0.5))` | the two halves are 180° apart |
| Diagonal slash | `t = time(every=2); place = space(direction=(1, 0, 1), shift=curve(t, "Ramp up", low=-0.15, high=1), scale=0.15); color(brightness=mask(place))` | Chase along a diagonal direction |
| Slash | `t = time(every=2); diag = space(direction=(0.82, 0, -0.57), shift=curve(t, [[0, 1], [0.2, 0], [1, 0]])); cut = mask(diag, start=0); d = value((0.57, 0, 0.82)); at = value(0.68); line = mirror(direction=d, at=at); dist = space(points=line, direction=d, shift=at, scale=curve(t, "Ramp up", low=0.04, high=0.74)); bloom = curve(dist, [[0, 1], [0.76, 1], [1, 0]]); fade = curve(t, [[0, 1, "hold"], [0.2, 1, "sine-out"], [1, 0]]); heat = curve(t, gradient=[(0, (1, 1, 1)), (0.2, (1, 1, 1)), (0.5, (1, 0, 0.01)), (1, (1, 0, 0.01))]); color(color=heat, brightness=cut * bloom * fade)` | not a shipped preset. cut × bloom × fade |
| Speed-up blocks | `clip = time(); k = time(every=curve(clip, "Ramp up", low=1, high=0.5), duration=curve(clip, "Ramp up", low=2, high=4)); x = space(direction=(1, 0, 0), shift=curve(k, "Ramp up"), wrap=True); color(brightness=mask(x, start=0, end=0.25))` | not a shipped preset. Events speed up from every 1 beat to 0.5 and live longer |
| Ripple | `t = time(every=2); radius = space(shift=curve(t, "Ramp up", low=-0.4, high=1), scale=0.4, kind="radial"); color(brightness=curve(radius, "Soft"))` | Chase over radius: rings go out from the centre |
| Wrapping ripple | `t = time(every=2); radius = space(shift=curve(t, "Ramp up", low=-0.4, high=1), kind="radial", wrap=True); color(brightness=curve(radius, [[0, 0, [0.4, 0, 0.6, 1]], [0.2, 1, [0.4, 0, 0.6, 1]], [0.4, 0], [1, 0]]))` | Ripple on a wrapped radius |
| Zoom out | `clip = time(); x = space(direction=(1, 0, 0), shift=curve(clip, [[0, 0, "ease-out"], [1, 1]]), scale=curve(clip, "Ramp up", low=0.5, high=0.125), wrap=True); color(brightness=curve(x, [[0, 0, [0.4, 0, 0.6, 1]], [0.25, 1, [0.4, 0, 0.6, 1]], [0.5, 0], [1, 0]]))` | not a shipped preset. Wrapped space zooming from 2 soft pills to 8 |
| Spin | `turn = space(kind="angle"); t = time(every=2, phase=curve(turn, "Ramp down", high=360)); color(brightness=curve(t, [[0, 0], [0.75, 0], [0.7625, 1], [1, 0]]))` | angle wraps by default |
| Grow | `clip = time(); radius = space(shift=curve(clip, "Ramp up", high=1.1), kind="radial"); color(brightness=mask(radius, end=0))` | points turn on from the centre out over the whole clip |
| Turning line | `turn = space(kind="angle"); t = time(every=2, duration=4, phase=curve(turn, "Ramp down", high=360)); color(brightness=mask(t, start=0.9))` | duration = 2 × every: two opposite arms alive |
| Spiral | `radius = space(kind="radial"); turn = space(kind="angle"); t = time(every=4, phase=curve(turn, "Ramp down", low=curve(radius, "Ramp up", high=360), high=curve(radius, "Ramp up", low=360, high=720))); color(brightness=curve(t, [[0, 0], [0.7, 0, [0.4, 0, 0.6, 1]], [0.85, 1, [0.4, 0, 0.6, 1]], [1, 0]]))` | phase by angle, moved by radius, bends the arm |
| Mirror | `halves = mirror(); t = time(every=2); place = space(points=halves, shift=curve(t, "Ramp up", low=0.4, high=1), scale=0.1); color(brightness=mask(place))` | Chase over mirrored points |
| Kaleidoscope | `sides = mirror(direction=(1, 0, 0)); quarters = mirror(points=sides, direction=(0, 0, 1)); turn = space(points=quarters, centre=(0.75, 0.5, 0.75), kind="angle"); t = time(every=4, phase=curve(turn, "Ramp down", high=360)); color(brightness=curve(t, [[0, 0], [0.85, 0], [0.8575, 1], [1, 0]]))` | two mirrors, four-fold |

## Aim

| Name | Python | Chain |
|---|---|---|
| Position | `aim(direction=D)` | aim |
| Fan | `aim(spread=25)` | spread: each beam leans out from the middle of the rig |
| Cross | `aim(spread=-35)` | a negative spread: the beams cross over |
| Converge | `aim(target=(0, 3, 0), base="target")` | target base |
| Follow | `t = time(); aim(target=curve(t, "Ramp up", low=(-3, 3, 0), high=(3, 3, 0)), base="target")` | time → curve(vector) → target |
| Bloom | `t = time(); aim(spread=curve(t, "Ramp up", low=5, high=60))` | time → curve → spread; the rig opens |
| Ring wave | `turn = space(kind="angle"); t = time(every=4, phase=curve(turn, "Ramp up", high=360)); aim(spread=curve(t, "Sine", low=55, high=125))` | angle → phase; each beam of a ring tips to and fro across the ring's plane, one after the next |
| Tunnel | `aim(target=(0, 25, 1.5), base="target")` | a far target downstage |
| Sweep | `t = time(every=8); aim(direction=D, yaw=curve(t, "Sine", low=45, high=-45))` | time(every) → curve → yaw |
| Nod wave | `place = space(); t = time(every=4, phase=curve(place, "Ramp up", high=216)); aim(direction=D, pitch=curve(t, "Sine", low=-25, high=25))` | space → curve → time.phase |
| Circle | `t = time(every=4); low = value(-18); high = value(18); aim(direction=D, yaw=curve(t, "Cosine", low=high, high=low), pitch=curve(t, "Sine", low=low, high=high))` | one time → two curves |
| Figure-8 | `t = time(every=4); aim(direction=D, yaw=curve(t, "Sine", low=25, high=-25), pitch=curve(t, "Double sine", low=-12.5, high=12.5))` | the same, pitch twice as fast |
| Pinwheel | `turn = space(kind="angle"); t = time(every=4, phase=curve(turn, "Ramp up", high=360)); low = value(-20); high = value(20); aim(direction=D, yaw=curve(t, "Cosine", low=high, high=low), pitch=curve(t, "Sine", low=low, high=high))` | Circle with phase by angle |
| Scissor | `halves = mirror(); t = time(every=4); aim(points=halves, direction=D, yaw=curve(t, "Sine", low=30, high=-30))` | mirrored points yaw the other way |
| Up/down flip | `t = time(every=2); aim(direction=D, pitch=curve(t, "Square", low=-30, high=30))` | held pitch |
| Ballyhoo | `period = value(4); scale = value(0); t = time(every=period); drift = random(time=t, glide=1, scale=scale); wander = random(time=t, glide=1, scale=scale); low = value(-40); high = value(40); aim(direction=D, yaw=curve(drift, "Ramp up", low=high, high=low), pitch=curve(wander, "Ramp up", low=low, high=high))` | two independent random streams (`scale=0`) |

Motion presets ship with blend `offset`. Put a Position clip (`replace`)
under them.

Fan, Cross, Bloom and Ring wave leave `direction` empty, so they open round
the way the rig faces: down from a rig hung flat, at the crowd from a wall or
a ring that faces them. The same row works on a row, a grid, a ring and a
dome. Give a `direction` to point the whole shape somewhere else, and
`twist` to swirl it. `split(by="group")` into `points` opens each group
(each truss, ring or pod) from its own middle.

## Strobe

| Name | Python | Chain |
|---|---|---|
| Strobe | `strobe(hz=18)` | strobe (18 Hz) |
| Ramp | `t = time(); strobe(hz=curve(t, "Ramp up", high=20))` | time → curve → hz |
| Strobe steps up | `t = time(); strobe(hz=curve(t, "Steps 4", low=8, high=18))` | time → curve → hz |

## Laser

Select the projectors. One `laser(...)` node emits `count` points (1–64) per
projector with `shape` (`line`/`ring`/`grid`) and `draw` (`beams`/`line`/`loop`).
Stack two `add` clips to combine shapes; use `strobe(hz=...)` to gate projectors.
Beam fan, Beam circle, Beam grid, Sheet, Ring, Liquid sky, Settle, Soft sheet and
Wiggle fan ship as presets.

| Name | Python | Chain |
|---|---|---|
| Beam fan | `laser(count=16)` | 16 beams across the canvas |
| Beam circle | `laser(shape="ring", count=12, size=0.5)` | 12 beams in a ring |
| Beam grid | `laser(shape="grid", count=16, size=0.8)` | 4×4 grid of beams |
| Sheet | `laser(draw="line", count=2)` | flat horizontal sheet |
| Ring | `laser(shape="ring", draw="loop", count=32, size=0.5)` | closed ring |
| Liquid sky | `place = space(split()); t = time(every=4, phase=curve(place, "Ramp up", high=360)); laser(draw="line", count=32, y=curve(t, "Sine", low=-0.3, high=0.3))` | canvas space → phase → sine wave on y |
| Settle | `t = time(); fade = curve(t, [[0, 1, "sine-out"], [0.6, 0], [1, 0]]); slowing = curve(t, [[0, 0, "sine-out"], [1, 1]], low=0, high=2160); swing = time(phase=slowing); wiggle = curve(swing, "Sine", low=-0.15, high=0.15); laser(count=4, size=0.8, x=wiggle * fade)` | four beams wiggle and settle into their fan |
| Soft sheet | `place = space(split()); laser(draw="line", count=32, brightness=mask(place, soft=0.25))` | soft-edged sheet via feathered mask |
| Wiggle fan | `halves = mirror(); t = time(every=1); wiggle = random(points=halves, time=t, glide=1, scale=0); laser(points=halves, count=32, x=curve(wiggle, "Ramp up", low=-0.03, high=0.03))` | independent per-beam wiggle, mirrored left/right |
| Beam fan sweep | `t = time(every=4); laser(count=6, x=curve(t, "Sine", low=-0.6, high=0.6))` | shifts the whole fan without collapsing it |
| Fan opens from the left | `t = time(every=2); laser(count=8, size=curve(t, "Ramp up"), x=curve(t, "Ramp up", low=-1, high=0))` | one curve on size and x: the left edge stays at -1 |
| Beam wave | `t = time(every=2, phase=curve(space(split()), "Ramp up", high=360)); laser(count=8, y=curve(t, "Sine", low=-0.5, high=0.5))` | canvas space → phase → time → curve → y |
| Spinning polygon | `t = time(every=4); s = space(split(), kind="order"); laser(shape="ring", draw="loop", count=5, rotation=curve(t, "Ramp up", low=-180, high=180), color=curve(s, gradient="Rainbow"))` | 5-point ring loop with rainbow stroke gradient |
| Gradient line | `laser(draw="line", count=16, color=curve(space(split(), kind="order"), "Ramp up", gradient="Rainbow"))` | canvas order → gradient → color |
| Dashed ring | `s = space(split(), kind="order", scale=0.25, wrap=True); laser(shape="ring", draw="loop", count=32, brightness=mask(s, end=0.5))` | wrapped stroke order + mask makes clean dashes |
| Gradient beams | `laser(count=8, color=curve(space(split(), kind="order"), "Ramp up", gradient="Rainbow"))` | each beam its place in the gradient |
| Mirrored beams | `laser(points=mirror(direction=(1, 0, 0)), count=8, size=0.5)` | the two sides of the rig draw mirror images |
| White flecks over green | `k = time(every=0.5); rank = space(shuffle(time=k), kind="order"); laser(count=16, color=curve(rank, [[0, 1, "hold"], [0.25, 0], [1, 0]], gradient=[(0, "#00ff00"), (1, "#ffffff")]))` | a quarter of the beams white, reshuffled every half beat |

## Not one clip

| Name | Kind | How |
|---|---|---|
| Alternating diagonals | several clips | Two Diagonal slash clips, directions `(1, 0, 1)` and `(1, 0, -1)`, placed in turn. |
| Fireworks | several clips | A Ripple clip and a Sparkle rain clip at the same time. |
| Colored strobe | several clips | A Wash in the color, with a Strobe clip above it. |
| Endless rise | an aim clip and a color clip | One clock drives both, and the light shows only the way up. Two sets of beams half a turn apart: `sets = space(kind="order", every=2)`, `t = time(every=8, phase=curve(sets, "Ramp up", high=360))`. Aim (`replace`), from a level line at the crowd: `aim(direction=(0, 1, 0), pitch=curve(t, [[0, 0], [0.7, 1, "sine-in-out"], [1, 0]], low=-70, high=10))` climbs for 0.7 of the turn and drops back for the rest. Color above it, built from the same lines: `color(brightness=curve(t, [[0, 0, "sine-in-out"], [0.3, 1], [0.5, 1, "sine-in-out"], [0.7, 0], [1, 0]]))` is dark for the drop. One set fades in at the bottom as the other fades out at the top, so the rise never ends. |
| Lighthouse | an aim clip and a color clip | The same idea round a circle: `aim(direction=(0, 1, 0), pitch=-8, yaw=curve(t, "Ramp up", low=-180, high=180))` turns each beam a full turn just under level, and the brightness curve is up only for the part of the turn that faces the crowd. |
| Freeze frame | an aim clip and a color clip | Each beam strikes a new pose in the dark and holds it while lit. `own = time(every=8, phase=curve(random(scale=0), "Ramp up", high=360))` gives every beam its own clock. Aim: `aim(direction=(0, 1, 0), yaw=curve(random(time=own, scale=0), "Ramp up", low=-60, high=60), pitch=curve(random(time=own, scale=0), "Ramp up", low=-70, high=0))` draws a new pose where the beam's own clock comes round. Color: `color(brightness=curve(own, [[0, 0], [0.4, 0], [0.42, 1], [0.6, 1], [0.62, 0], [1, 0]]))` lights it in the middle of the turn. Build `own` first in both graphs and give both clips the same `seed`, so a beam's clock is one clock in both. |
| Sky lift | transition | Two Position clips overlap. The second fades in with `alpha=curve(time(), "Fade in")`. |
| Blackout | one clip or none | A Wash with `brightness=0` on `replace`, or place nothing. |
| Lean over crowd | one clip | Position with `direction=(0, 0.94, -0.34)`. |
| Strobe burst | one clip | A short Strobe clip. |
| Wobble strobe | agent's job | Measure the wobble rate with `luma.music`. Place Strobe clips, or a Strobe with `hz=curve(time(every=<rate>), "Square", high=20)`. |
| Color per pitch | agent's job | Analyse the pitch. Place one Wash clip per note, each in its color. |
| Level meter | agent's job | A bar that grows with the level is not one clip. Place Wipe clips on the peaks, or drive `brightness` with `curve(audio("low"), "Ramp up")`. |

## Change an effect

- Speed: change `every`. Overlap: set `duration` above `every`.
- Direction of travel: `direction=` on `space`, or swap "Ramp down" and
  "Ramp up" on the curve over space.
- Spread: the `low` and `high` of the curve over space. A small spread moves
  all heads almost together. On `delay` the spread is in beats.
- A separate effect per fixture: put `split()` into `heads`.
- Combine: multiply, `brightness=a * b`. `max(a, b)` keeps the brighter of
  two patterns; `1 - a` turns a pattern over.
- React to the music: replace a fixed number with
  `curve(audio("low"), "Ramp up", low=..., high=...)`, or multiply it in:
  `brightness=pill * curve(audio("low"), "Ramp up", low=0.3, high=1)`.
- Fade the whole clip: `alpha=curve(time(), "Fade in")`. Alpha is the clip's
  opacity over the light below; keep the pattern on `brightness`.
