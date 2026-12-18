#!/usr/bin/env python3
"""Focused stdlib tests for `luma.tracks`, `import_track` and `luma.views`:
what each asks the host, and what it tells the agent.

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
    """A library that answers as Luma's host does. A track's analysis takes
    the states in `analysis` in turn, one per `library.track` call, and stays
    on the last; each of those calls waits the whole time it was given."""

    def __init__(self, tracks, analysis=()):
        self.rows = {track["id"]: dict(track) for track in tracks}
        self.analysis = list(analysis)
        self.calls = []
        self.tabs = [{"page": {"kind": "songs"}, "track": None}]

    def __call__(self, method, payload):
        self.calls.append((method, payload))
        if method == "library.tracks":
            return {"tracks": list(self.rows.values())}
        if method == "library.track":
            track = self.rows[payload["id"]]
            if self.analysis:
                track["analysis"] = self.analysis.pop(0)
            return {"track": track, "waited_s": payload["wait_s"]}
        if method == "library.import":
            if not payload["path"].endswith(".wav"):
                raise LumaHostCallError(
                    "refused", f"{payload['path']} was not imported: Not an audio file Luma can read")
            track = row("new", Path(payload["path"]).stem, analysis=QUEUED)
            self.rows["new"] = track
            return {"track": track}
        if method == "library.show":
            to = payload["to"]
            if to["kind"] != "track":
                return {"page": {"kind": to["kind"]}, "track": None, "created": False}
            track = self.rows[to["id"]]
            created = track["score"] is None
            track["score"] = track["score"] or {"id": "made", "name": None, "clips": 0}
            page = {"kind": "score", "trackId": track["id"], "scoreId": track["score"]["id"]}
            self.tabs.append({"page": page, "track": track})
            return {"page": page, "track": track, "created": created}
        if method == "library.tabs":
            return {"tabs": list(self.tabs)}
        raise AssertionError(method)

    def made(self, method):
        return [payload for name, payload in self.calls if name == method]

    def shown(self):
        """What each `library.show` showed: a page's kind, or a track's id."""
        return [payload["to"].get("id", payload["to"]["kind"])
                for payload in self.made("library.show")]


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


class TracksTests(unittest.TestCase):
    def test_the_library_lists_each_track_with_its_score_here_and_its_analysis(self):
        host = Host([row("a", "Night Drive", artist="Mira", score={"id": "s", "name": None, "clips": 42}),
                     row("b", "Low Tide", analysis=STEMS)])
        luma = namespace(host)

        tracks = luma.tracks()

        self.assertEqual([track.title for track in tracks], ["Night Drive", "Low Tide"])
        listing = repr(tracks)
        self.assertIn("Night Drive — Mira", listing)
        self.assertIn("score here, 42 clips", listing)
        self.assertIn("no score here yet", listing)
        self.assertIn("Separating stems", listing)
        self.assertEqual([track.analysing for track in tracks], [False, True])
        self.assertEqual([track.title for track in luma.tracks("tide")], ["Low Tide"])

    def test_an_empty_library_says_how_a_track_gets_in(self):
        self.assertIn("luma.import_track(path)", repr(namespace(Host([])).tracks()))

    def test_every_chat_with_a_venue_has_the_library_and_one_without_does_not(self):
        for kind in ("venue_rig", "perform_set", "track_copilot"):
            host = Host([row("a", "Night Drive")])
            self.assertEqual(len(namespace(host, kind=kind).tracks()), 1, kind)
        with self.assertRaises(LumaUnavailableError):
            namespace(Host([]), venue=None).tracks()

    def test_the_library_outlives_a_binding_refresh(self):
        host = Host([row("a", "Night Drive")])
        first = reconcile_facades(namespace(host), None)
        second = reconcile_facades(namespace(host), first)
        self.assertEqual(len(second.tracks()), 1)


class OpenTrackTests(unittest.TestCase):
    def test_an_analysed_track_is_shown_at_once_and_edited_from_the_next_cell(self):
        host = Host([row("a", "Night Drive")])
        luma = namespace(host)

        track, said = quiet(luma.views.arrange.open, luma.tracks()[0])

        self.assertEqual(track.id, "a")
        self.assertEqual(host.made("library.track"), [])
        self.assertEqual(host.shown(), ["a"])
        self.assertIn("next cell", said)

    def test_a_track_named_by_title_is_found(self):
        host = Host([row("a", "Night Drive"), row("b", "Low Tide")])
        luma = namespace(host)

        quiet(luma.views.arrange.open, "low tide")
        self.assertEqual(host.shown(), ["b"])

        with self.assertRaises(LookupError):
            luma.views.arrange.open("no such track")
        host.rows["c"] = row("c", "Low Tide (live)")
        with self.assertRaises(LookupError) as ambiguous:
            luma.views.arrange.open("tide")
        self.assertIn("Low Tide (live)", str(ambiguous.exception))

    def test_an_imported_track_is_shown_first_then_waited_for(self):
        host = Host([], analysis=[STEMS, STEMS, READY])
        luma = namespace(host)

        track = luma.import_track("/music/My Track.wav")
        self.assertEqual((track.title, track.analysing), ("My Track", True))
        opened, said = quiet(luma.views.arrange.open, track)

        self.assertEqual(host.calls[-4][0], "library.show", "the user looks while it waits")
        self.assertEqual(len(host.made("library.track")), 3)
        self.assertFalse(opened.analysing)
        self.assertIn("made its score on this venue", said)

    def test_a_track_not_analysed_in_time_says_so(self):
        host = Host([row("a", "Night Drive", analysis=STEMS)], analysis=[STEMS])
        luma = namespace(host)

        opened, said = quiet(luma.views.arrange.open, "Night Drive", wait=50)

        self.assertEqual(host.shown(), ["a"])
        self.assertTrue(opened.analysing)
        # The budget is the host's waits added up: 20 + 20 + 10.
        self.assertEqual([call["wait_s"] for call in host.made("library.track")], [20, 20, 10])
        self.assertIn("Separating stems", said)
        self.assertIn("waiting", said)

    def test_a_track_nothing_will_analyse_is_shown_without_waiting(self):
        host = Host([row("a", "Night Drive", analysis={"state": "missing"})])
        luma = namespace(host)

        _, said = quiet(luma.views.arrange.open, "Night Drive")

        self.assertEqual(host.made("library.track"), [])
        self.assertEqual(host.shown(), ["a"])
        self.assertIn("no analysis", said)

    def test_a_file_luma_cannot_read_raises_the_hosts_reason(self):
        luma = namespace(Host([]))
        with self.assertRaises(LumaHostCallError) as refused:
            luma.import_track("/music/notes.txt")
        self.assertIn("Not an audio file", str(refused.exception))


class ViewsTests(unittest.TestCase):
    def test_a_page_named_by_word_is_shown_and_not_looked_up_as_a_track(self):
        host = Host([row("a", "Live")])
        luma = namespace(host)

        for page in ("tracks", "Rig", " live "):
            quiet(luma.views.show, page)
        self.assertEqual(host.shown(), ["tracks", "rig", "live"])
        self.assertEqual(host.made("library.tracks"), [])
        with self.assertRaises(ValueError):
            luma.views.show("Live set")

        # A track that shares a page's name is reached as a track.
        quiet(luma.views.arrange.open, luma.tracks()[0])
        self.assertEqual(host.shown()[-1], "a")

    def test_the_tabs_print_their_tracks_and_open_again(self):
        host = Host([row("a", "Night Drive"), row("b", "Low Tide")])
        luma = namespace(host)
        quiet(luma.views.arrange.open, "Night Drive")

        tabs = luma.views.arrange.tabs

        self.assertEqual([tab.track and tab.track.id for tab in tabs], [None, "a"])
        listing = repr(tabs)
        self.assertIn("the track list", listing)
        self.assertIn("Night Drive", listing)
        quiet(luma.views.arrange.open, tabs[1])
        self.assertEqual(host.shown(), ["a", "a"])

    def test_without_a_venue_there_is_nothing_to_show(self):
        with self.assertRaises(LumaUnavailableError):
            namespace(Host([]), venue=None).views.show("rig")


if __name__ == "__main__":
    unittest.main()
