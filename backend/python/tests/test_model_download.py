#!/usr/bin/env python3
"""A model download that gets cut short is finished, or leaves nothing behind.

The files come from a server on this machine that can close a connection part
way through the file, as a bad network does.

    python3 backend/python/tests/test_model_download.py
"""

import concurrent.futures
import hashlib
import http.server
import pathlib
import random
import sys
import tempfile
import threading
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

from model_download import Checkpoint, ModelDownloadError, fetch  # noqa: E402

MODEL = random.Random(1).randbytes(300_000)


class ModelServer:
    """Serves MODEL. Each connection delivers at most the next of `cuts` in
    bytes; once those are used up, it delivers everything."""

    def __init__(self, cuts=(), always_cut=None, resumes=True, body=MODEL):
        self.cuts = list(cuts)
        self.always_cut = always_cut
        self.resumes = resumes
        self.body = body
        self.sent = []
        model = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                model.answer(self)

            def log_message(self, *args):
                pass

        self.http = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.http.server_port}/model.ckpt"
        threading.Thread(target=self.http.serve_forever, args=(0.01,), daemon=True).start()

    def answer(self, request):
        asked = request.headers.get("Range")
        start = int(asked.removeprefix("bytes=").rstrip("-")) if asked and self.resumes else 0
        rest = self.body[start:]
        request.send_response(206 if start else 200)
        # The length promised is the whole rest, however much is delivered.
        request.send_header("Content-Length", str(len(rest)))
        request.end_headers()
        delivered = rest[: self.cuts.pop(0) if self.cuts else self.always_cut]
        self.sent.append(len(delivered))
        request.wfile.write(delivered)

    def close(self):
        self.http.shutdown()
        self.http.server_close()


class ModelDownloads(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.folder = pathlib.Path(scratch.name) / "hub" / "checkpoints"
        self.path = self.folder / "model.ckpt"

    def serve(self, **behaviour):
        server = ModelServer(**behaviour)
        self.addCleanup(server.close)
        return server

    def fetch(self, server):
        checkpoint = Checkpoint(
            title="beat",
            file_name=self.path.name,
            url=server.url,
            size=len(MODEL),
            sha256=hashlib.sha256(MODEL).hexdigest(),
        )
        return fetch(checkpoint, self.folder, pause=lambda seconds: None)

    def cache(self, content):
        self.folder.mkdir(parents=True, exist_ok=True)
        self.path.write_bytes(content)

    def assert_model_in_place(self):
        self.assertEqual(self.path.read_bytes(), MODEL)
        self.assertEqual(self.files(), [self.path.name])

    def files(self):
        return sorted(p.name for p in self.folder.iterdir())

    def test_a_cut_download_goes_on_from_where_it_stopped(self):
        server = self.serve(cuts=[200_000, 50_000])
        self.assertEqual(self.fetch(server), self.path)
        self.assert_model_in_place()
        self.assertEqual(sum(server.sent), len(MODEL), "bytes were downloaded twice")

    def test_a_cut_download_starts_over_when_the_server_cannot_resume(self):
        self.fetch(self.serve(cuts=[270_000], resumes=False))
        self.assert_model_in_place()

    def test_a_server_that_always_cuts_leaves_no_file(self):
        server = self.serve(always_cut=270_000, resumes=False)
        with self.assertRaisesRegex(ModelDownloadError, "beat model did not finish downloading"):
            self.fetch(server)
        self.assertEqual(self.files(), [])
        self.assertGreater(len(server.sent), 1, "it was not tried again")

    def test_a_server_that_cannot_be_reached_is_an_unfinished_download(self):
        server = ModelServer()
        server.close()
        with self.assertRaisesRegex(ModelDownloadError, "beat model did not finish downloading"):
            self.fetch(server)
        self.assertEqual(self.files(), [])

    def test_a_file_that_is_not_the_model_is_refused(self):
        with self.assertRaisesRegex(ModelDownloadError, "damaged"):
            self.fetch(self.serve(body=bytes(len(MODEL))))
        self.assertEqual(self.files(), [])

    def test_the_error_reads_the_same_wherever_the_download_stopped(self):
        errors = set()
        for cut in (100_000, 270_000):
            with self.assertRaises(ModelDownloadError) as failed:
                self.fetch(self.serve(always_cut=cut, resumes=False))
            errors.add(str(failed.exception))
        self.assertEqual(len(errors), 1, errors)

    def test_a_broken_cached_file_is_replaced(self):
        for broken in (MODEL[:270_000], bytes(len(MODEL)), MODEL + b"more"):
            with self.subTest(size=len(broken)):
                self.cache(broken)
                self.fetch(self.serve())
                self.assert_model_in_place()

    def test_a_whole_cached_file_is_used_without_a_connection(self):
        self.cache(MODEL)
        server = self.serve()
        self.folder.chmod(0o500)
        self.addCleanup(self.folder.chmod, 0o700)
        self.assertEqual(self.fetch(server), self.path)
        self.assert_model_in_place()
        self.assertEqual(server.sent, [])

    def test_workers_that_start_together_all_get_the_model(self):
        server = self.serve()
        with concurrent.futures.ThreadPoolExecutor(4) as workers:
            for path in workers.map(lambda _: self.fetch(server), range(4)):
                self.assertEqual(path, self.path)
        self.assert_model_in_place()


if __name__ == "__main__":
    unittest.main()
