---
name: lasers
description: How laser projectors work in a clip graph (Graph v4) and when a show should use them. Point streams, shape/draw settings, stage vs canvas coordinates, mirror symmetry, motion verification (`edit.inspect_lasers`), and worked looks. Read before building any laser clip.
---
# Lasers

A laser is the loudest instrument in the room and the least forgiving. A
light that is slightly wrong looks dull; a laser that is slightly wrong
looks broken. Understand the mechanism first, then decide whether the music
wants one at all.

## How a laser clip works

- **A projector draws on a canvas.** The venue has one laser window
  (`luma.venue.laser_window()`), a range of directions in the room, and
  the canvas runs from -1 to 1 across it and from -1 to 1 up it. Every
  `x`, `y` and `size` is in canvas units, not metres and not degrees, and
  the same place on the canvas is the same direction from every projector.
  Until the venue sets its window (`window.set` is false) it uses a default
  fitted ahead into the house. Check `luma.venue.laser_window()` and
  `luma.venue.laser_settings()` before the first clip, and ask the user where
  the beams should go if the window is not set.
- **One `laser` node emits `count` points (1–64, default 16) per projector.**
  - `shape`: `"line"` (row along x), `"ring"` (circle), or `"grid"` (rows & columns).
  - `draw`: `"beams"` (distinct dwell beams), `"line"` (open polyline), or `"loop"` (closed polyline).
  - Every point starts at its unit shape coordinate `u_i` and transforms non-destructively:
    `rotate(rotation) * (size * u_i) + (x, y)` (default `size=1`).
    - Setting `x` or `y` **shifts** the shape rather than collapsing it!
    - Set `size=0` to collapse `u_i` to `(0, 0)` when driving raw `(x, y)` paths directly.
- **Stage coordinates by default, canvas coordinates after `split()`.**
  - By default, every point sits at its projector's 3D stage mount: `mirror()`
    folds left and right projectors across stage center (matching point `i` on
    left to point `i` on right with zero double-mirror), and `space()` reads
    across projectors on the truss.
  - `split()` switches to per-projector 2D canvas coordinates `[ux, 0, uy]`:
    `space(split())` reads across each projector's fan/sheet, and
    `space(split(), kind="order")` follows stroke order around a ring or line.
  - `group()` merges each projector into 1 unit.
- **Independent per-beam motion uses `random(..., scale=0)`.**
  `random(points=mirror(), time=time(every=1), glide=1, scale=0)` gives every
  beam its own independent smooth stream while keeping mirrored left/right
  projectors symmetric.
- **Color, brightness and strobe.** A `color` clip never reaches a projector;
  use `color` and `brightness` on `laser(...)` (black or `brightness=0` blanks
  the laser). A `strobe(hz=...)` clip targeting the projectors gates them in
  sync with the rest of the rig.
- **Replace morphs; Add stacks.** Overlapping `replace` laser clips morph points
  between positions. To combine two shapes (e.g. a sheet plus accent beams),
  stack two `add` clips.

## What makes lasers look broken

- **A snap.** A value that jumps makes beams teleport. Give every move an ease,
  and let a one-shot end where the next begins.
- **A hard handoff.** Two clips meeting at a bar line cut place and color together.
  Carry one look through with a longer clip, or overlap them to morph.
- **Clumping.** Don't randomize full `x` positions directly. Keep `size=0.8..1.0`
  and put a small `random(..., scale=0)` offset on `x` (`low=-0.05, high=0.05`)
  so beams wiggle cleanly around their slots without crossing.
- **Flicker.** Too many active points or long jumps drop scan rate below 25 Hz.
- **Too much at once.** One clean shape with one clear motion reads strongest.

Verify every laser clip with `edit.inspect_lasers(at=...)` (fast, no GPU render):
check `xBounds`, `yBounds`, `crossings`, `motionCorrelation` (`~1.0` = rigid block,
`~0.0` = independent beams), `maxStep`, `mirrorError`, `minScanHz`, and `warnings`.
Then confirm with 2–3 stills via `luma.venue.render(edit=edit, t=...)`.

## When the music wants lasers

Lasers are thin, hard and precise — save them for sharp sounds, drops, screeches,
filtered sweeps, and sustained horizons. Scarcity is most of their power. Flat
horizontal fans and sheets read cleanest over a crowd.

## Worked looks

Mirrored snare beam, bright then fading:

```python
t = time()
snare = laser(points=mirror(direction=(1, 0, 0)), count=1, size=0, x=0.0,
              alpha=curve(t, [[0, 1, "hold"], [0.3, 1, "ease-out"], [1, 0]]))
```

Independent per-beam wiggle fan, mirrored left/right across the rig:

```python
halves = mirror()
t = time(every=1)
wiggle = random(points=halves, time=t, glide=1, scale=0)
offset = curve(wiggle, "Ramp up", low=-0.04, high=0.04)
fan = laser(points=halves, count=24, x=offset)
```

Soft-edged liquid sky sheet that waves smoothly over 4 beats:

```python
place = space(split())
soft = mask(place, soft=0.25)
t = time(every=4, phase=curve(place, "Ramp up", high=360))
sky = laser(draw="line", count=32, y=curve(t, "Sine", low=-0.25, high=0.25),
            color="#00ff99", brightness=soft)
```

Dashed spinning ring using `wrap=True` + `mask`:

```python
s = space(split(), kind="order", scale=0.25, wrap=True)
t = time(every=4)
ring = laser(shape="ring", draw="loop", count=32, size=0.6,
             rotation=curve(t, "Ramp up", low=-180, high=180),
             brightness=mask(s, end=0.5))
```

The `effect-catalog` laser table has more shapes; `node-cards` has every input
of `laser`, `mask`, `random`, and `space`.
