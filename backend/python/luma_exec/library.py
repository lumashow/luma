"""The track library, and the user's screen.

    tracks = luma.tracks()
    track = luma.import_track("/Users/me/Music/My Track.wav")
    luma.views.arrange.open(track)    # show its score; edit it from the next cell
    luma.views.arrange.tabs           # Arrange's open tabs
    luma.views.show("live")           # or "rig", "tracks"

Everything is reachable from any page: the venue, its Perform set and the
library. `luma.views` changes only what the user sees, never what a cell can
do, with one exception: the score a turn edits is the one on screen. Opening
a track on Arrange makes its score `luma.track` from the next cell on.

A track is analysed after it is imported (bars, stems, features), which takes
from under a minute to a few. `arrange.open` waits for that, because a score
cannot follow a track that is not analysed.
"""
from __future__ import annotations

from typing import Any

#: The longest one host call waits; `arrange.open` asks again within its budget.
_WAIT_SLICE_S = 20.0


class Track:
    """One track in the library, as `luma.tracks()` and `luma.import_track()` give it."""

    __slots__ = ("id", "title", "artist", "duration_s", "bpm", "score", "analysis")

    def __init__(self, row):
        self.id = row["id"]
        self.title = row.get("title") or ""
        self.artist = row.get("artist") or ""
        self.duration_s = row.get("duration_s")
        self.bpm = row.get("bpm")
        #: Its score on this venue, `{"id", "name", "clips"}`, or None.
        self.score = row.get("score")
        self.analysis = dict(row.get("analysis") or {"state": "missing"})

    @property
    def analysing(self):
        """Whether its first analysis is queued or running, so worth waiting for."""
        return self.analysis["state"] == "analysing"

    def status(self):
        """Its analysis in words."""
        state = self.analysis["state"]
        if state == "ready":
            return "analysed"
        if state == "analysing":
            doing = ", ".join(self.analysis.get("doing") or ())
            return f"analysing: {doing}" if doing else "queued for analysis"
        if state == "incomplete":
            return "analysed, except " + ", ".join(self.analysis.get("failed") or ())
        return "not analysed"

    def __repr__(self):
        parts = [f"{self.title} — {self.artist}" if self.artist else self.title]
        if self.duration_s:
            minutes, seconds = divmod(int(round(self.duration_s)), 60)
            parts.append(f"{minutes}:{seconds:02d}")
        if self.bpm:
            parts.append(f"{self.bpm:.0f} bpm")
        if self.score:
            clips = int(self.score.get("clips") or 0)
            parts.append(f"score here, {clips} clip{'' if clips == 1 else 's'}")
        else:
            parts.append("no score here yet")
        parts.append(self.status())
        return " · ".join(parts)


class Tracks(tuple):
    """What `luma.tracks()` returned. Index it, and pass an item to `luma.views.arrange.open`."""

    def __repr__(self):
        if not self:
            return ("no tracks match: luma.import_track(path) adds an audio file, "
                    "or the user drops one on Arrange's track list")
        lines = [f"{len(self)} track{'' if len(self) == 1 else 's'}"]
        lines += [f"  [{index}] {track!r}" for index, track in enumerate(self)]
        lines.append("open one with luma.views.arrange.open(tracks[0])")
        return "\n".join(lines)


#: The pages `luma.views.show` names.
PAGES = {"tracks": "Arrange's track list", "rig": "Rig", "live": "Live"}


class Tab:
    """One of Arrange's tabs: the track list, or a track's score."""

    __slots__ = ("track", "score_id")

    def __init__(self, row):
        page = row.get("page") or {}
        #: The track whose score the tab shows, or None for the track list.
        self.track = Track(row["track"]) if row.get("track") else None
        self.score_id = page.get("scoreId")

    def __repr__(self):
        if self.score_id is None:
            return "the track list"
        if self.track is None:
            return f"a track no longer in the library (score {self.score_id})"
        return repr(self.track)


class Tabs(tuple):
    """Arrange's tabs, in the order they are shown."""

    def __repr__(self):
        if not self:
            return "no tabs are known for this turn"
        lines = [f"{len(self)} tab{'' if len(self) == 1 else 's'} on Arrange"]
        lines += [f"  [{index}] {tab!r}" for index, tab in enumerate(self)]
        return "\n".join(lines)


class Library:
    """The verbs behind `luma.tracks`, `import_track` and `luma.views`."""

    def __init__(self, host_call):
        self._host_call = host_call

    def _call(self, method, payload=None):
        return self._host_call(method, payload or {})

    def tracks(self, text=None):
        found = [Track(row) for row in self._call("library.tracks")["tracks"]]
        words = str(text or "").lower().split()
        return Tracks(track for track in found
                     if all(word in f"{track.title} {track.artist}".lower() for word in words))

    def import_track(self, path):
        return Track(self._call("library.import", {"path": str(path)})["track"])

    def _track(self, track):
        if isinstance(track, Track):
            return track
        if isinstance(track, Tab) and track.track is not None:
            return track.track
        tracks = self.tracks()
        wanted = str(track)
        named = ([s for s in tracks if s.id == wanted]
                 or [s for s in tracks if s.title.lower() == wanted.lower()]
                 or [s for s in tracks if wanted.lower() in s.title.lower()])
        if len(named) == 1:
            return named[0]
        if not named:
            raise LookupError(f"no track {wanted!r} in the library; luma.tracks() lists them")
        raise LookupError(f"{len(named)} tracks match {wanted!r}: "
                          + "; ".join(s.title for s in named) + ". Pass one from luma.tracks().")

    def show(self, page):
        kind = str(page).strip().lower()
        if kind not in PAGES:
            raise ValueError(f"luma.views.show takes {', '.join(map(repr, PAGES))}; "
                             "a track opens with luma.views.arrange.open(track)")
        self._call("library.show", {"to": {"kind": kind}})
        print(f"The user sees {PAGES[kind]} now.")

    def open(self, track, *, wait=60):
        track = self._track(track)
        answer = self._call("library.show", {"to": {"kind": "track", "id": track.id}})
        made = " (made its score on this venue)" if answer.get("created") else ""
        print(f"The user sees {track.title!r} on Arrange{made}. From your next cell on, "
              "luma.track is its score.")
        budget = float(wait)
        while budget > 0 and track.analysing:
            answer = self._call("library.track",
                                {"id": track.id, "wait_s": min(budget, _WAIT_SLICE_S)})
            track = Track(answer["track"])
            waited = float(answer.get("waited_s") or 0.0)
            if waited <= 0:
                break
            budget -= waited
        if track.analysing:
            print(f"It is still {track.status()}: tell the user you are waiting for it, and "
                  "check again with luma.tracks() before you write to the score.")
        elif track.analysis["state"] == "missing":
            print("It has no analysis and none is queued, so there are no beats to work "
                  "with: tell the user.")
        return track

    def tabs(self):
        return Tabs(Tab(row) for row in self._call("library.tabs")["tabs"])


class Arrange:
    """Arrange, on the user's screen: its tabs, and a track's score opened in one."""

    def __init__(self, library_of):
        self._library = library_of

    def open(self, track, *, wait: float = 60):
        """Show `track`'s score on this venue in its tab on Arrange.

        `track` is one from `luma.tracks()`, `luma.import_track()` or
        `tabs`, or a title or id. Its score is made when the venue has none
        the user may edit. From your next cell on, `luma.track` is that
        score, so open a track before you change it: the user watches you
        work. Waits up to `wait` seconds for an analysis still running, after
        the user is already looking. Returns the track.
        """
        return self._library().open(track, wait=wait)

    @property
    def tabs(self):
        """Arrange's open tabs, in order: those open when the user wrote, then
        the track this reply opened. Each prints its track; pass one to `open`."""
        return self._library().tabs()

    def __repr__(self):
        return "luma.views.arrange: open(track) shows a track's score; tabs lists the open tabs"


class Views:
    """The user's screen. These verbs move what the user sees and nothing else:
    every other part of `luma` works the same from any page. Show the user the
    page you are about to change, so they watch it happen."""

    def __init__(self, library_of):
        self._library = library_of
        self.arrange = Arrange(library_of)

    def show(self, page: str) -> None:
        """Show the user "tracks" (Arrange's track list), "rig" or "live".
        A track's score opens with `luma.views.arrange.open(track)`."""
        self._library().show(page)

    def __repr__(self):
        return ('luma.views: show("tracks" | "rig" | "live"); arrange.open(track); '
                "arrange.tabs. Moves the user's screen only.")
