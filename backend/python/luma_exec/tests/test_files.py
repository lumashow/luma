"""Run with python3 backend/python/luma_exec/tests/test_files.py."""

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from luma_exec.bindings import build_namespace
from luma_exec.figures import FigureSink


def _pdf(*pages: str) -> bytes:
    """A PDF with one line of text on each page."""
    kids = " ".join(f"{4 + 2 * i} 0 R" for i in range(len(pages)))
    objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        f"<< /Type /Pages /Kids [{kids}] /Count {len(pages)} >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    for i, words in enumerate(pages):
        stream = f"BT /F1 18 Tf 72 720 Td ({words}) Tj ET"
        objects.append(
            f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {5 + 2 * i} 0 R"
            " /Resources << /Font << /F1 3 0 R >> >> >>"
        )
        objects.append(f"<< /Length {len(stream)} >>\nstream\n{stream}\nendstream")
    out, offsets = "%PDF-1.4\n", []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{number} 0 obj\n{body}\nendobj\n"
    table = "".join(f"{offset:010} 00000 n \n" for offset in offsets)
    size = len(objects) + 1
    out += f"xref\n0 {size}\n0000000000 65535 f \n{table}"
    out += f"trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{out.index('xref')}\n%%EOF\n"
    return out.encode("ascii")


class FilesTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.file = self.root / "rider"
        self.rows = [{"name": "rider.pdf", "address": "attachment:abcdef012345", "path": str(self.file)}]
        self.sink = FigureSink()
        self.files = build_namespace(
            {"schema_version": 1}, self.root, host_call=self.host, figures=self.sink
        ).files

    def host(self, method, payload):
        if method == "files.list":
            return self.rows
        raise ValueError(method)

    def test_html_table(self):
        self.file.write_bytes(b"<html><script>var dmx;</script><tr><td>1</td><td>Red &amp; more</td></tr></html>")
        page = self.files.open(self.file)
        self.assertIn("1\tRed & more", page.text(1))
        self.assertNotIn("var", page.text(1))

    def test_unavailable_attachment(self):
        self.rows[0]["path"] = None
        item, = self.files.list()
        self.assertFalse(item.here)
        with self.assertRaisesRegex(FileNotFoundError, "attach rider.pdf again"):
            self.files.open(item.address)
        with self.assertRaisesRegex(FileNotFoundError, "Unknown attachment"):
            self.files.open("attachment:missing")

    def test_web_addresses(self):
        for url in ("http://example.org", "https://localhost", "https://127.0.0.1", "https://[::1]"):
            with self.assertRaises(ValueError):
                self.files.open(url)

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "requires Pillow")
    def test_image_displays_on_open(self):
        from PIL import Image
        Image.new("RGB", (1800, 900)).save(self.file, format="PNG")
        self.files.open(self.file)
        (figure,), _ = self.sink.collect(self.root, None)
        self.assertTrue(figure["local"])
        self.assertEqual(figure["width"], figure["height"] * 2)

    @unittest.skipUnless(importlib.util.find_spec("pypdfium2") and importlib.util.find_spec("PIL"),
                         "requires the app PDF and image readers")
    def test_pdf_by_attachment_and_path(self):
        self.file.write_bytes(_pdf("Safety notes", "7CH DMX Channel 1 Dimmer"))
        item, = self.files.list()
        for source in (self.file, item, item.address):
            doc = self.files.open(source)
            self.assertEqual(doc.pages, 2)
            self.assertEqual(doc.find("dmx", "dimmer"), [2])
            with self.assertRaises(IndexError):
                doc.text(3)
            doc.show(2)
            (page,), _ = self.sink.collect(self.root, None)
            self.assertTrue(page["local"])
            self.assertTrue((self.root / page["artifact_rel"]).is_file())
            self.assertGreater(page["height"], page["width"])


if __name__ == "__main__":
    unittest.main()
