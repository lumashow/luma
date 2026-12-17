---
name: fixture-specs
description: How to add a fixture the library does not have. The `luma-fixture/0` spec (body, cells, DMX modes, ranges, wheels), how to write one from the fixture's manual, and how to check it before patching. Read before calling `luma.venue.save_fixture`.
---
# Fixture specs

A fixture the library lacks is written as one JSON document, a
`luma-fixture/0` spec, and saved on the venue with
`luma.venue.save_fixture(spec, manual=…)`. It syncs with the venue, so
everyone the venue is shared with draws and drives it. A wrong spec sends
wrong DMX to a real light, so the DMX half is written from the manual and
nothing in it is guessed. A fixture is not saved without its manual.

## Before writing one

1. **Search first.** `v.fixture_library("maker model")`, then the model alone,
   then the maker alone. Makers rename and rebadge; a library fixture has been
   checked and yours has not.
2. **Read the manual.** Use the one the user attached to the chat; failing
   that, find the manufacturer's own PDF with a web search. Open it here:

   ```python
   v.attachments()            # the PDFs and images the user attached
   m = v.manual("attachment:3fa9c1d2b4e6")    # or the Attachment itself
   m = v.manual("https://maker.example/zq02061-manual.pdf")
   m                          # page count, and where "DMX channel" appears
   print(m.text(12))          # the words on page 12
   m.show(12, 13)             # the pages as pictures
   ```

   Web tools cannot read most manuals; `v.manual` can, encrypted ones
   included. It opens no path on the user's computer, not even one they
   typed: ask them to attach the file, with the + button in the message box or
   by dragging it onto the chat. An attached file that is "not on this device"
   was attached on another computer, and has to be attached again here. That
   goes for a picture too: the chat may show a copy of it, but a fixture cites
   the original file. Look at the pictures of the DMX pages: extracted text
   loses which value belongs to which channel. A copy of the maker's manual on a
   dealer's site is the maker's manual. A fixture database or a retailer's
   channel list is not, and is never what a chart is written from: if no
   manual can be opened, tell the user and ask them to attach theirs. If it is unclear
   which mode the light is set to, ask too: the menu on its back says.
3. **Find a photo, every time.** Open the maker's product page, or a
   dealer's, for the address of a picture of the front, and look at it:
   `front = v.photo("https://…jpg")`. A photo the user attached is better
   still, and opens by its `attachment:` address. The manual gives the channels; the
   photo gives the shape: how many LEDs or lenses, how they are arranged,
   which yoke and base. A sibling's body is a guess until you have compared
   them. Save without one only when you looked and found none, and say so.
4. **Start from the nearest fixture.** `v.fixture_spec(head)` returns a
   library fixture's spec as a dict. Take a sibling from the same maker, or
   the same kind of light, keep its body and change what differs. Writing a
   body from nothing is rarely worth it.

## The document

```python
spec = v.fixture_spec(v.fixture_library("slimpar 64")[0])
spec["meta"] = {
    "id": "u-king/zq02061",            # <maker-slug>/<model-slug>
    "manufacturer": "U King", "model": "ZQ02061",
    "category": "par_can",
}
spec["dims"]["size"] = [0.19, 0.21, 0.12]   # metres: width, height, depth at rest
spec["control"] = {...}                      # see below
par = v.save_fixture(
    spec,
    manual=m,
    photos=[front],
)
```

`manual=` is the document you read the modes from; a fixture is not saved
without it. `photos=` are the pictures you checked the body against. Both are kept, and the spec names them by the
hash of their bytes. Write every mode in the manual's chart, not only the one
the user's light is in.

Units are metres and degrees. Top-level keys:

| key | what it is |
|---|---|
| `format` | always `"luma-fixture/0"` |
| `meta` | `id`, `manufacturer`, `model`, `category` |
| `template` | `luminaire` (one head), `array` (copies of a head on a bar, ring or grid), `deflector` (scanner, mirror) |
| `dims.size` | `[width, height, depth]` of the whole fixture at rest |
| `optics` | `type` (`spot wash beam hybrid strobe`), `beam_deg`, `field_deg`, `lumens`, `cct_k`; all optional, take them from the manual's data page |
| `rig` | `mount`, `joints`, `body`: the shape |
| `faces` | where the light comes out, and how it divides into cells |
| `control` | the DMX modes |

`category` is one of `moving_head_spot moving_head_wash moving_head_beam
moving_head_hybrid par_can static_led_wash led_bar pixel_bar matrix_panel
strobe_or_blinder scanner fresnel_static profile_static multi_head_array
effect_light laser`.

### Shape: get three things right

The body only has to be roughly the fixture; these three are what a show
depends on.

- **Does it move.** `rig.joints.pan` and `.tilt` are `{"drive": "dmx",
  "range": [lo, hi], "axis": …}` on a moving head, `"drive": "manual"` on a
  light aimed by hand, `null` where there is no joint. A `position/pan`
  channel is refused on a body with no `"drive": "dmx"` pan joint.
- **How big it is.** `dims.size`, and `rig.body` `w`, `len` (along the beam)
  and `d`.
- **How many cells it has.** A cell is what one group of DMX channels
  colours: one for a par, twelve for a 12-pixel bar. `faces[0].root` lays
  them out, and a node with `"cell": true` is one cell:

```json
{"layout": {"kind": "line", "n": 12},
 "child": {"cell": true, "emitter": {"kind": "led", "colour": "rgbw"}}}
```

`layout.kind` is `single`, `line` (`n`, `dir`), `grid` (`rows`, `cols`),
`rings` (`counts`), `hex` (`n`). No `cell` anywhere means the face is one
cell. Cells are numbered from 0 in reading order as seen from the front:
left to right, then top to bottom; rings from the centre outwards.

`emitter.colour` says which LEDs a cell has: `rgb`, `rgbw`, `rgbaw`,
`rgbaw+uv`, `white`, `ww_cw`, or a single colour (`amber`, `uv`). Letters go
in the order `r g b a w l c i m`. A `colour/amber` channel on a cell with no
amber LED lights nothing, so make the emitters match the channels.

## `control`: the DMX modes

```json
"control": {
  "native_cct_k": 6500,
  "modes": [
    {"name": "7ch", "options": {"channels": "7"}, "footprint": 7,
     "channels": [
       {"attr": "dimmer"},
       {"attr": "colour/red"}, {"attr": "colour/green"}, {"attr": "colour/blue"},
       {"attr": "shutter", "ranges": [
          {"dmx": [0, 7], "state": "open"},
          {"dmx": [8, 255], "state": "strobe", "phys": [1, 20], "unit": "Hz"}]},
       {"attr": "colour/macro"},
       {"attr": "fx/speed"}]}
  ]
}
```

**One entry per DMX channel, in order.** Entry 0 is the fixture's first
channel. The list's length is `footprint`. Write every mode the manual lists
that someone would use; name each for its channel count (`7ch`), and when
two modes have the same count add what tells them apart (`16ch extended`).

A channel is named by what it does, from a fixed list:

| group | `attr` |
|---|---|
| intensity | `dimmer` |
| shutter | `shutter` (open, closed, strobe), `shutter/fx` (a second strobe setting) |
| LEDs | `colour/red green blue white amber lime cyan indigo mint orange uv warm_white cool_white` |
| colour flags | `cmy/cyan`, `cmy/magenta`, `cmy/yellow` |
| colour control | `colour/cct`, `colour/tint`, `colour/hue`, `colour/saturation`, `colour/macro` (built-in colours), `colour/wheel` |
| position | `position/pan`, `position/tilt`, `position/pan_spin`, `position/tilt_spin`, `position/speed` |
| beam | `beam/zoom`, `beam/focus`, `beam/iris`, `beam/frost`, `beam/prism`, `beam/prism_rot`, `beam/framing` |
| gobo and effects | `gobo/wheel`, `gobo/rot`, `fx/wheel`, `fx/macro` (programs, sound mode), `fx/speed` |
| the rest | `control` (reset, lamp, fan, dimmer curve), `none` (unused), `other` (does something Luma does not model) |

Luma drives the dimmer, shutter, LEDs, colour wheel, pan and tilt. Everything
else is held at a safe home value, so a macro or program channel filed as
`fx/macro` stays off. When unsure what a channel does, `other` is the honest
answer; never file a program or strobe channel as `dimmer` or a colour.

**16-bit channels** are two entries with the same `attr`; the fine byte
carries `"rank": 1`: `{"attr": "position/pan"}, {"attr": "position/pan",
"rank": 1}`.

**Per-cell channels** repeat over cells:

```json
{"repeat": {"cells": {"from": 0, "to": 11},
            "channels": [{"attr": "colour/red"}, {"attr": "colour/green"}, {"attr": "colour/blue"}]}}
```

`{"from": 11, "to": 0}` when DMX pixel 1 is on the right;
`{"from": 0, "to": 11, "size": 3}` for a 4-section mode on 12 cells. A
channel outside a repeat with no `cell` is for the whole fixture.

### Ranges

A channel with no `ranges` is a plain 0 to 100 % fader. Give ranges when the
manual splits the channel:

`{"dmx": [lo, hi], "state": …, "phys": [a, b], "unit": …}`

- `dmx` is inclusive, sorted, not overlapping. Copy the manual's numbers.
- `state`: `open closed strobe pulse random` on a shutter; `off macro sound`
  on macros; `slot` on a wheel; `cw ccw stop index` on rotation; `reset
  lamp_on lamp_off` on `control`.
- `phys` with `unit` (`% deg Hz rpm K s`) maps the range linearly: strobe
  `[1, 20]` `Hz`, pan `[-270, 270]` `deg`. Leave it out where the manual
  gives no figure; do not keep a sibling's.

The two that matter most:

- **Shutter.** Luma holds the shutter in its `open` range. If the chart has
  the shutter closed at 0 and open at 255 and you leave the ranges out, the
  light stays dark. Always write the shutter's ranges.
- **Pan and tilt.** Give the travel: `{"dmx": [0, 255], "phys": [-270, 270],
  "unit": "deg"}`, and the same `range` on the joint.

### Colour wheels: `control.wheels`

```json
"wheels": {"colour1": [
  {"kind": "open"},
  {"kind": "colour", "rgb": "#ff0000"},
  {"kind": "colour", "rgb": "#0000ff"}]},
…
{"attr": "colour/wheel", "wheel": "colour1", "ranges": [
  {"dmx": [0, 9], "state": "slot", "slot": 0},
  {"dmx": [10, 19], "state": "slot", "slot": 1},
  {"dmx": [20, 29], "state": "slot", "slot": 2}]}
```

`rgb` is your reading of the colour the manual names. A slot the manual does
not name is not guessed: a wheel with unknown colours gives the wrong colour
on stage, which is worse than a light Luma leaves white. Gobo wheels are the
same shape with `{"kind": "gobo", "gobo": "unclassified"}`.

## Check it

`save_fixture` refuses a spec that does not build, or whose modes would send
wrong DMX (a cell the face does not have, a wheel slot past the wheel's end,
overlapping ranges, a footprint that is not the channel count), and names
the channel; fix that and save again. Then look at what came back:

```python
par = v.save_fixture(spec, manual=m)
for mode in par.modes:
    print(mode.name, mode.channels, mode.role, mode.cells, mode.colours, mode.supported)
```

- Every mode's channel count is the manual's.
- `colours` lists the LEDs you expect, `cells` the pixels, `moves` is right.
- `supported` is false when Luma cannot light the mode, usually a colour
  wheel with no `rgb` or no dimmer and no LEDs.

Place one, render it, and tell the user which manual and pages you wrote it
from and anything the manual left open, so they can check it against the real light before a
show. To correct it later: `v.save_fixture(spec, replace=par)`.
