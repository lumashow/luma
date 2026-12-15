#!/usr/bin/env python3
"""Focused stdlib tests for `luma.songs`, `import_song`, `open_song` and
`open_perform`: what each asks the host, and when a request is handed over.

Run directly with either the bundled environment or an ordinary Python::

    python3 backend/python/luma_exec/tests/test_library.py
"""

from __future__ import annotations

import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path

PACKAGE_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(PACKAGE_ROOT))

from luma_exec.bindings import (  # noqa: E402
    LumaUnavailableError,
    build_namespace,
    reconcile_facades,
)
from luma_exec.host_errors import LumaHostCallError  # noqa: E402

READY = {"state": "ready"}
QUEUED = {"state": "analysing", "doing": []}
STEMS = {"state": "analysing", "doing": ["Separating stems"]}


def row(id, title, *, artist=None, score=None, analysis=READY):
    return {"id": id, "title": title, "artist": artist, "duration_s": 185.0, "bpm": 128.0,
            "score": score, "analysis": analysis}


class Host:
    """A library that answers as Luma's host does. A song's analysis takes
    the states in `analysis` in turn, one per `library.song` call, and stays
    on the last; each of those calls waits the whole time it was given."""

    def __init__(self, songs, analysis=()):
        self.rows = {song["id"]: dict(song) for song in songs}
        self.analysis = list(analysis)
        self.calls = []

    def __call__(self, method, payload):
        self.calls.append((method, payload))
        if method == "library.songs":
            return {"songs": list(self.rows.values())}
        if method == "library.song":
            song = self.rows[payload["id"]]
            if self.analysis:
                song["analysis"] = self.analysis.pop(0)
            return {"song": song, "waited_s": payload["wait_s"]}
        if method == "library.import":
            if not payload["path"].endswith(".wav"):
                raise LumaHostCallError(
                    "refused", f"{payload['path']} was not imported: Not an audio file Luma can read")
            song = row("new", Path(payload["path"]).stem, analysis=QUEUED)
            self.rows["new"] = song
            return {"song": song}
        if method == "library.open_song":
            song = self.rows[payload["id"]]
            created = song["score"] is None
            song["score"] = song["score"] or {"id": "made", "name": None, "clips": 0}
            return {"song": song, "score_id": song["score"]["id"], "created": created,
                    "handed": bool(payload["brief"])}
        if method == "library.open_perform":
            return {"handed": bool(payload["brief"])}
        raise AssertionError(method)

    def made(self, method):
        return [payload for name, payload in self.calls if name == method]


def namespace(host, *, kind="venue_rig", venue="room"):
    scope = {"venue_id": venue} if venue else {}
    root = {"venue": {"id": venue, "views": ["front"]}} if venue else {}
    return build_namespace(
        {"schema_version": 1, "revision": "r", "agent_kind": kind, "scope": scope, "root": root},
        Path(tempfile.mkdtemp(prefix="luma-library-")), host_call=host)


def quiet(call, *args, **kwargs):
    """The call's answer and what it printed for the agent to read."""
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        answer = call(*args, **kwargs)
    return answer, out.getvalue()


class SongsTests(unittest.TestCase):
    def test_the_library_lists_each_song_with_its_score_here_and_its_analysis(self):
        host = Host([row("a", "Night Drive", artist="Mira", score={"id": "s", "name": None, "clips": 42}),
                     row("b", "Low Tide", analysis=STEMS)])
        luma = namespace(host)

        songs = luma.songs()

        self.assertEqual([song.title for song in songs], ["Night Drive", "Low Tide"])
        listing = repr(songs)
        self.assertIn("Night Drive — Mira", listing)
        self.assertIn("score here, 42 clips", listing)
        self.assertIn("no score here yet", listing)
        self.assertIn("Separating stems", listing)
        self.assertEqual([song.analysing for song in songs], [False, True])
        self.assertEqual([song.title for song in luma.songs("tide")], ["Low Tide"])

    def test_an_empty_library_says_how_a_song_gets_in(self):
        self.assertIn("luma.import_song(path)", repr(namespace(Host([])).songs()))

    def test_every_chat_with_a_venue_has_the_library_and_one_without_does_not(self):
        for kind in ("venue_rig", "perform_set", "track_copilot"):
            host = Host([row("a", "Night Drive")])
            self.assertEqual(len(namespace(host, kind=kind).songs()), 1, kind)
        with self.assertRaises(LumaUnavailableError):
            namespace(Host([]), venue=None).songs()

    def test_the_library_outlives_a_binding_refresh(self):
        host = Host([row("a", "Night Drive")])
        first = reconcile_facades(namespace(host), None)
        second = reconcile_facades(namespace(host), first)
        self.assertEqual(len(second.songs()), 1)


class OpenSongTests(unittest.TestCase):
    def test_an_analysed_song_is_opened_with_the_brief_at_once(self):
        host = Host([row("a", "Night Drive")])
        luma = namespace(host)

        opened, said = quiet(luma.open_song, luma.songs()[0], brief="Make a show for this song.")

        self.assertTrue(opened)
        self.assertEqual(host.made("library.song"), [])
        self.assertEqual(host.made("library.open_song"),
                         [{"id": "a", "brief": "Make a show for this song."}])
        self.assertIn("gave its chat the brief", said)

    def test_a_song_named_by_title_is_found(self):
        host = Host([row("a", "Night Drive"), row("b", "Low Tide")])
        luma = namespace(host)

        quiet(luma.open_song, "low tide", brief="go")
        self.assertEqual(host.made("library.open_song")[0]["id"], "b")

        with self.assertRaises(LookupError):
            luma.open_song("no such song", brief="go")
        host.rows["c"] = row("c", "Low Tide (live)")
        with self.assertRaises(LookupError) as ambiguous:
            luma.open_song("tide", brief="go")
        self.assertIn("Low Tide (live)", str(ambiguous.exception))

    def test_an_imported_song_is_handed_over_only_once_it_is_analysed(self):
        host = Host([], analysis=[STEMS, STEMS, READY])
        luma = namespace(host)

        song = luma.import_song("/music/My Song.wav")
        self.assertEqual((song.title, song.analysing), ("My Song", True))
        opened, said = quiet(luma.open_song, song, brief="Make a show for my song.")

        self.assertTrue(opened)
        self.assertEqual(len(host.made("library.song")), 3)
        self.assertEqual(host.calls[-1], ("library.open_song",
                                          {"id": "new", "brief": "Make a show for my song."}))
        self.assertIn("made its score on this venue", said)

    def test_a_song_not_analysed_in_time_opens_nothing_and_says_it_is_waiting(self):
        host = Host([row("a", "Night Drive", analysis=STEMS)], analysis=[STEMS])
        luma = namespace(host)

        opened, said = quiet(luma.open_song, "Night Drive", brief="Make a show.", wait=50)

        self.assertFalse(opened)
        self.assertEqual(host.made("library.open_song"), [])
        # The budget is the host's waits added up: 20 + 20 + 10.
        self.assertEqual([call["wait_s"] for call in host.made("library.song")], [20, 20, 10])
        self.assertIn("Separating stems", said)
        self.assertIn("waiting", said)

        # Asked again once it is through, the same call hands it over.
        host.analysis = [READY]
        opened, _ = quiet(luma.open_song, "Night Drive", brief="Make a show.")
        self.assertTrue(opened)
        self.assertEqual(len(host.made("library.open_song")), 1)

    def test_a_song_nothing_will_analyse_is_handed_over_without_waiting(self):
        host = Host([row("a", "Night Drive", analysis={"state": "missing"})])
        luma = namespace(host)

        opened, said = quiet(luma.open_song, "Night Drive", brief="Make a show.")

        self.assertTrue(opened)
        self.assertEqual(host.made("library.song"), [])
        self.assertEqual(len(host.made("library.open_song")), 1)
        self.assertIn("no analysis", said)

    def test_a_timeline_opened_with_no_request_does_not_wait_for_analysis(self):
        host = Host([row("a", "Night Drive", analysis=STEMS)])
        luma = namespace(host)

        opened, said = quiet(luma.open_song, "Night Drive")

        self.assertTrue(opened)
        self.assertEqual(host.made("library.song"), [])
        self.assertEqual(host.made("library.open_song"), [{"id": "a", "brief": None}])
        self.assertNotIn("brief", said)

    def test_a_file_luma_cannot_read_raises_the_hosts_reason(self):
        luma = namespace(Host([]))
        with self.assertRaises(LumaHostCallError) as refused:
            luma.import_song("/music/notes.txt")
        self.assertIn("Not an audio file", str(refused.exception))


class OpenPerformTests(unittest.TestCase):
    def test_a_request_with_no_song_goes_to_the_perform_tab(self):
        host = Host([])
        luma = namespace(host)

        opened, said = quiet(luma.open_perform, brief="Store four static looks as pads.")

        self.assertTrue(opened)
        self.assertEqual(host.made("library.open_perform"),
                         [{"brief": "Store four static looks as pads."}])
        self.assertIn("Perform tab", said)


if __name__ == "__main__":
    unittest.main()
