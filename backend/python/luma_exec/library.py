"""The track library, and the way to another page of the app.

    tracks = luma.tracks()
    track = luma.import_track("/Users/me/Music/My Track.wav")
    luma.go(track, brief="Make a light show for this track.")
    luma.go("live", brief="Store four static looks as pads.")
    luma.go("rig")
    luma.go("tracks")

A turn works on the page its message was sent from: the rig, the Perform set
on Live, or one track's score on Arrange. `go` takes the user to another page:
"tracks" (Arrange's track list), "rig", "live", or a track, whose score on this
venue it opens in a tab, making one if there is none. With a brief, the brief
is sent from that page as the user's next message once this reply ends, so the
work starts there without the user asking twice.

A track is analysed after it is imported (bars, stems, features), which takes
from under a minute to a few. `go` waits for that before it sends a brief to
a track, because a turn cannot hear a track that is not analysed.
"""
from __future__ import annotations

from typing import Any

#: The longest one host call waits; `go` asks again within its budget.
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
    """What `luma.tracks()` returned. Index it, and pass an item to `go`."""

    def __repr__(self):
        if not self:
            return ("no tracks match: luma.import_track(path) adds an audio file, "
                    "or the user drops one on Arrange's track list")
        lines = [f"{len(self)} track{'' if len(self) == 1 else 's'}"]
        lines += [f"  [{index}] {track!r}" for index, track in enumerate(self)]
        lines.append('open one with luma.go(tracks[0], brief="what the user asked for")')
        return "\n".join(lines)


#: The pages `go` names by word; anything else is a track.
PAGES = {"tracks": "the track list", "rig": "Rig", "live": "Live"}


class Library:
    """The verbs behind `luma.tracks`, `import_track` and `go`."""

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
        tracks = self.tracks()
        wanted = str(track)
        named = ([s for s in tracks if s.id == wanted]
                 or [s for s in tracks if s.title.lower() == wanted.lower()]
                 or [s for s in tracks if wanted.lower() in s.title.lower()])
        if len(named) == 1:
            return named[0]
        if not named:
            raise LookupError(f"no track {wanted!r} in the library; luma.tracks() lists them, "
                              f"and the pages are {', '.join(map(repr, PAGES))}")
        raise LookupError(f"{len(named)} tracks match {wanted!r}: "
                          + "; ".join(s.title for s in named) + ". Pass one from luma.tracks().")

    def go(self, page, brief=None, *, wait=60):
        if isinstance(page, str) and page.strip().lower() in PAGES:
            kind = page.strip().lower()
            answer = self._call("library.go", {"to": {"kind": kind}, "brief": brief})
            return self._went(PAGES[kind], answer)
        track = self._track(page)
        budget = float(wait) if brief else 0.0
        while budget > 0 and track.analysing:
            answer = self._call("library.track",
                                {"id": track.id, "wait_s": min(budget, _WAIT_SLICE_S)})
            track = Track(answer["track"])
            waited = float(answer.get("waited_s") or 0.0)
            if waited <= 0:
                break
            budget -= waited
        if brief and wait > 0 and track.analysing:
            print(f"{track.title!r} is not ready: {track.status()}. The user was not moved and "
                  "nothing was sent. Tell the user you are waiting for its analysis, then "
                  "call luma.go again with the same brief.")
            return False
        answer = self._call("library.go", {"to": {"kind": "track", "id": track.id}, "brief": brief})
        made = " (made its score on this venue)" if answer.get("created") else ""
        self._went(f"{track.title!r} on Arrange{made}", answer)
        if track.analysis["state"] == "missing":
            print("It has no analysis and none is queued, so there are no beats to work "
                  "with: tell the user.")
        return True

    @staticmethod
    def _went(where, answer):
        if answer.get("handed"):
            print(f"The user is on {where} now. The brief is sent from there as their next "
                  "message when this reply ends, and the work happens in that turn: say so "
                  "in one line and stop.")
        else:
            print(f"The user is on {where} now.")
        return True
