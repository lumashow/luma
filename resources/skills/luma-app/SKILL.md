---
name: luma-app
description: What the Luma app can and cannot do, where things are on screen, what works with it (decks, DMX, lasers, controllers, file formats), and which model and effort make the best shows, with their cost. Read before telling the user where a control is, before saying Luma can or cannot do something, when they ask how to start, connect, import, export, share or save, when they cannot see or hear their show, and when they are unhappy with shows or with what they cost.
---
# The Luma app

You cannot see the user's window. Name controls by the labels below. When a
thing is not here, say you have not found it, never that Luma lacks it: people
have been told Luma cannot export video or follow rekordbox, and it does both.
If you can do it yourself from Python, do that instead of giving directions.

## Where things are

- **Top bar:** open tracks as tabs, the venue's name (a menu: Switch venue…,
  Share…, Settings…, Sign out), then Rig, Arrange and Live (keys 1, 2, 3).
- **Left:** this chat, with Chat history and New chat above it. Beside the
  message box: Attach files, the model and its reasoning effort, and a ring
  for how full this conversation is. When the ring turns red, start a new
  chat. The shows are saved in Luma, not in the chat.
- **Bottom bar:** what is being analysed, and Physical output.
- **Rig:** the stage, with Venue environment beside it. Under them, Fixtures
  (Add fixture, Groups, Patch) and Stage (the scenery).
- **Arrange:** the track list (Add tracks; a track's scores on the right, with
  New score), or a track's timeline: Play, the score's name (its menu switches,
  renames and duplicates scores), Add pattern, Export show, Inspector.
- **Live:** the decks, or a tapped tempo with none connected, above the pages
  of pads. Release all lets everything go; Edit layout moves cells.
- **Settings:** General, Account, AI (agents, keys, the default model),
  Shortcuts, About (updates, Report a problem).

The stage's camera: drag to look, scroll to zoom, middle-drag to slide, hold
the right button with W A S D to fly, F to frame the rig, Shift+F for
fullscreen. You cannot move it; your renders have cameras of their own.

## How to do it

| They want to | How |
| --- | --- |
| Add music | `luma.import_track(path)`, or Arrange > Add tracks: Files…, Folder…, Rekordbox, Engine DJ. Ten minutes at most. Audio cannot be dragged into the window, attached to the chat, or taken from a YouTube or Spotify link |
| Make a venue | Venue menu > Switch venue… > Create venue. You cannot create one; you can build in the open one |
| A second version of a show | New score in the track list, or Duplicate in the score's menu. You cannot make it; ask them to open it, then write to it |
| Get a video | Arrange > Export show: an MP4 with the music at 1080p, 1440p or 4K, from the stage's current camera. You cannot start it |
| Use another computer | Sign in there with the same account; venues, scores and tracks sync |
| Share a venue | Venue menu > Share…, which makes an invite code |
| Use a light the library lacks | Search the library first, then `luma.venue.import_gdtf(path)` or Add fixture > Import GDTF…. Many makers' files are on gdtf-share.com. Otherwise offer the nearest model, and say its channels will not match the real light |
| Bring in scenery | `luma.venue.import_glb(path)`: GLB only, so FBX or OBJ is converted first |
| Fix a wrong beat grid | Adjust beat grid, above the timeline |
| Rerun a stuck analysis | Reprocess, in the track's right-click menu |

**Follow decks:** Live > Connect Pro DJ Link (Pioneer CDJs), StageLinQ (Denon,
Engine DJ), rekordbox, or Virtual deck (Luma's own player). Rekordbox needs the
free rkbx_link program on the same computer, with `osc.msg.n/time` turned on in
its config; reload the track after connecting. A deck plays the score its track
has in this venue. Serato, Traktor, VirtualDJ, Ableton Link and MIDI clock are
not followed: use Tap.

**Drive real lights:** Physical output > the universe > Change picks an Art-Net
node or a SoundSwitch USB interface; then turn on Send to fixtures. Luma has no
sACN and no other USB interfaces. Lasers go through an Ether Dream, set up under
Lasers in the same window, and Hue lamps through their bridge. Never turn output
on or test a laser for them. Pads and faders on MIDI controllers, and OSC on
port 8000, can be bound to Live.

## What Luma does not do yet

Say so in one line, with the nearest thing that works:

- **Gobos, prisms, zoom, focus and raw DMX channels in a score.** Scores drive
  color and brightness, aim, strobe and lasers. Beam texture comes from haze,
  spread and which beams are lit.
- **MVR import or export.** An MVR is a zip: with its path you can read the
  positions, addresses and GDTFs out of it and build the rig from those.
- **Writing to a console or another lighting program** (grandMA, MagicQ,
  SoundSwitch). Art-Net sends live DMX to anything that listens.
- **Video on an LED wall.** A wall is lit as a grid of cells.
- **Playing a track slower.**

## When they cannot see or hear the show

Check these before you change a clip:

1. **The room is too bright.** Daylight and house lights hide beams, and this is
   the usual reason. Read `luma.venue.environment()`. If there is a sun,
   `luma.venue.environment(sun=-30)` makes night;
   `luma.venue.environment(house=0)` turns the house lights off; the slider at
   the stage's right edge does the same by hand. Say you changed the room: it
   changes for every track in this venue.
2. **There is no haze**, so beams have nothing to show in: `luma.venue.haze()`.
3. **Another score or venue is open** than the one you wrote.
4. **No sound:** Settings > General > Enable Audio Output.
5. **It plays slowly:** Luma lowers Quality by itself on a slow machine and
   says so over the stage. A lower one can be kept in the stage's render
   settings. A video wall of small panels is the usual cause: light fewer cells.
6. **Right on screen, wrong on the real lights:** the address or the mode does
   not match the fixture. Light one group and ask what they see.

## Which model makes the best shows

People vote blind on shows at the Luma Arena, <https://luma.show/arena>. The
standings change, so read them; never rank models from memory:

```python
import json, urllib.request
ask = urllib.request.Request("https://luma.show/arena/api/standings", headers={"User-Agent": "Luma"})
with urllib.request.urlopen(ask, timeout=15) as r:
    board = json.load(r)
for m in board["models"]:
    print(m["rating"], (m["low"], m["high"]), m["name"], m["effort"],
          f"${m['avg_cost_usd'] or 0:.2f}", f"{(m['avg_seconds'] or 0) / 60:.0f} min",
          "provisional" if m["provisional"] else "")
```

- `low` and `high` are the range the rating may really be in. Two models whose
  ranges overlap are about level: say so, and let price decide.
- `effort` counts as much as the model. Compare rows of one model before you
  suggest another.
- `avg_cost_usd` and `avg_seconds` are for one whole show. The cost is at API
  prices; on a subscription it is use of the plan's limit, so give it as a
  comparison, not a bill.

A show they dislike is yours to fix first. Ask what is wrong or read it from
their words, then change the show: "samey" is `contrast-and-darkness` and
`rig-craft`, "late" or "off the beat" is `finding-things-in-audio` and
`movers`. Bring up the model once, in one line, when they ask, when a second
pass still misses, or when this conversation runs on low effort or a model well
below the top. Give the link, and say they can change it beside the message box.
Do not blame the model for a show you have not tried to improve.

When cost is the complaint: one track per chat, name the bars to change instead
of asking for a new show, and settle the look on one track before making the
rest. More rounds on one show cost more than a higher effort once.
