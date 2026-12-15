"""The song library, and the way from one chat to another.

    songs = luma.songs()
    song = luma.import_song("/Users/me/Music/My Song.wav")
    luma.open_song(song, brief="Make a light show for this song.")
    luma.open_perform(brief="Store four static looks as pads.")

A chat works on one thing: a venue's rig, its Perform set, or one song's
score. A request for another of them is neither done here nor refused: the
song is found or imported, then `open_song` opens its score on this venue,
shows the user its timeline and gives that song's chat the request as its
next message. `open_perform` does the same for the Perform tab. The work
starts there without the user asking twice.

A song is analysed after it is imported (bars, stems, features), which takes
from under a minute to a few. `open_song` waits for that before it hands a
request over, because the song's chat cannot hear a song that is not
analysed.
"""
from __future__ import annotations

from typing import Any

#: The longest one host call waits; `open_song` asks again within its budget.
_WAIT_SLICE_S = 20.0


class Song:
    """One song in the library, as `luma.songs()` and `luma.import_song()` give it."""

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


class Songs(tuple):
    """What `luma.songs()` returned. Index it, and pass an item to `open_song`."""

    def __repr__(self):
        if not self:
            return ("no songs match: luma.import_song(path) adds an audio file, "
                    "or the user drops one on Arrange's song list")
        lines = [f"{len(self)} song{'' if len(self) == 1 else 's'}"]
        lines += [f"  [{index}] {song!r}" for index, song in enumerate(self)]
        lines.append('open one with luma.open_song(songs[0], brief="what the user asked for")')
        return "\n".join(lines)


class Library:
    """The verbs behind `luma.songs`, `import_song`, `open_song` and `open_perform`."""

    def __init__(self, host_call):
        self._host_call = host_call

    def _call(self, method, payload=None):
        return self._host_call(method, payload or {})

    def songs(self, text=None):
        found = [Song(row) for row in self._call("library.songs")["songs"]]
        words = str(text or "").lower().split()
        return Songs(song for song in found
                     if all(word in f"{song.title} {song.artist}".lower() for word in words))

    def import_song(self, path):
        return Song(self._call("library.import", {"path": str(path)})["song"])

    def _song(self, song):
        if isinstance(song, Song):
            return song
        songs = self.songs()
        wanted = str(song)
        named = ([s for s in songs if s.id == wanted]
                 or [s for s in songs if s.title.lower() == wanted.lower()]
                 or [s for s in songs if wanted.lower() in s.title.lower()])
        if len(named) == 1:
            return named[0]
        if not named:
            raise LookupError(f"no song {wanted!r} in the library; luma.songs() lists them")
        raise LookupError(f"{len(named)} songs match {wanted!r}: "
                          + "; ".join(s.title for s in named) + ". Pass one from luma.songs().")

    def open_song(self, song, brief=None, *, wait=60):
        song = self._song(song)
        budget = float(wait) if brief else 0.0
        while budget > 0 and song.analysing:
            answer = self._call("library.song",
                                {"id": song.id, "wait_s": min(budget, _WAIT_SLICE_S)})
            song = Song(answer["song"])
            waited = float(answer.get("waited_s") or 0.0)
            if waited <= 0:
                break
            budget -= waited
        if brief and wait > 0 and song.analysing:
            print(f"{song.title!r} is not ready: {song.status()}. Nothing was opened and "
                  "nothing was handed over. Tell the user you are waiting for its analysis, "
                  "then call luma.open_song again with the same brief.")
            return False
        answer = self._call("library.open_song", {"id": song.id, "brief": brief})
        made = "made its score on this venue, " if answer.get("created") else ""
        if answer.get("handed"):
            print(f"{song.title!r}: {made}opened its timeline for the user and gave its chat "
                  "the brief. The work happens there, not in this chat: say so in one line "
                  "and stop.")
        else:
            print(f"{song.title!r}: {made}opened its timeline for the user.")
        if song.analysis["state"] == "missing":
            print("It has no analysis and none is queued, so its chat has no beats to work "
                  "with: tell the user.")
        return True

    def open_perform(self, brief=None):
        answer = self._call("library.open_perform", {"brief": brief})
        if answer.get("handed"):
            print("Opened the Perform tab for the user and gave its chat the brief. The work "
                  "happens there, not in this chat: say so in one line and stop.")
        else:
            print("Opened the Perform tab for the user.")
        return True
