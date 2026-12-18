"""Read conversation attachments, local documents and public HTTPS files."""

from __future__ import annotations

import io
import re
import uuid
from dataclasses import dataclass, field
from html.parser import HTMLParser
from pathlib import Path
from typing import Any

PAGE_PIXELS = 1600
MAX_BYTES = 64 * 1024 * 1024


@dataclass(frozen=True)
class Attachment:
    name: str
    address: str
    path: str | None = field(repr=False)

    @property
    def here(self) -> bool:
        return self.path is not None


class Files:
    """Files in this conversation, across all pages and venues."""

    def __init__(self, host_call, workspace: Path, figures):
        self._host_call = host_call
        self._workspace = workspace
        self._figures = figures

    def list(self) -> list[Attachment]:
        """List PDFs and images attached to this conversation or its parents."""
        if self._host_call is None:
            return []
        return [Attachment(**row) for row in self._host_call("files.list", {})]

    def open(self, source: Attachment | str | Path) -> Document:
        """Read a PDF, image or HTML page from an attachment, path or HTTPS URL.

        Use doc.find("DMX"), doc.text(3) and doc.show(3) on a PDF. Images
        display on open. The model sees displayed images and printed text.
        Printed text and chat image previews can sync to other devices.
        """
        if isinstance(source, str) and source.startswith("attachment:"):
            item = next((f for f in self.list() if f.address == source), None)
            if item is None:
                raise FileNotFoundError(f"Unknown attachment {source}. Check luma.files.list().")
            source = item
        if isinstance(source, Attachment):
            if source.path is None:
                raise FileNotFoundError(f"Please attach {source.name} again on this device.")
            source = Path(source.path)

        remote = isinstance(source, str) and source.startswith("https://")
        if isinstance(source, str) and "://" in source and not remote:
            raise ValueError("Use an HTTPS URL or a local file path.")
        with (_web(source) if remote else Path(source).expanduser().open("rb")) as stream:
            data = stream.read(MAX_BYTES + 1)
        if len(data) > MAX_BYTES:
            raise ValueError("This document exceeds 64 MiB.")
        return Document(data, self._workspace, self._figures, local=not remote)


def _web(url):
    from ipaddress import ip_address
    from urllib.parse import urlsplit
    from urllib.request import HTTPRedirectHandler, build_opener

    def check(target):
        parts = urlsplit(target)
        name = (parts.hostname or "").rstrip(".")
        try:
            public = ip_address(name).is_global
        except ValueError:
            public = "." in name and not name.endswith((".localhost", ".local"))
        if parts.scheme != "https" or not public or parts.username is not None:
            raise ValueError("Use a public HTTPS URL.")

    class Redirect(HTTPRedirectHandler):
        def redirect_request(self, req, fp, code, msg, headers, newurl):
            check(newurl)
            return super().redirect_request(req, fp, code, msg, headers, newurl)

    check(url)
    return build_opener(Redirect).open(url, timeout=30)


class Document:
    """Pages count from 1. A web page has text only."""

    def __init__(self, data, workspace, figures, *, local):
        self._workspace = workspace
        self._figures = figures
        self._local = local
        self._pdf = None
        if data.startswith(b"%PDF-"):
            import pypdfium2
            self._pdf = pypdfium2.PdfDocument(data)
            self._texts = [None] * len(self._pdf)
        elif data.lstrip().startswith(b"<"):
            reader = _Text()
            reader.feed(data.decode("utf-8", "replace"))
            self._texts = [reader.text()]
        else:
            from PIL import Image
            with Image.open(io.BytesIO(data)) as image:
                self._show(image)
            self._texts = []

    def _show(self, image):
        image.thumbnail((PAGE_PIXELS, PAGE_PIXELS))
        rel = f"outputs/document-{uuid.uuid4().hex}.png"
        path = self._workspace / rel
        path.parent.mkdir(exist_ok=True)
        image.convert("RGB").save(path)
        if self._figures is not None:
            self._figures.register(rel, image.width, image.height, local=self._local)

    @property
    def pages(self) -> int:
        return len(self._texts)

    def text(self, page: int) -> str:
        """The words on one page, in reading order. Empty on a scanned page:
        `show` it instead."""
        index = self._index(page)
        if self._texts[index] is None:
            words = self._pdf[index].get_textpage().get_text_bounded()
            self._texts[index] = words.replace("\r\n", "\n")
        return self._texts[index] or ""

    def find(self, *words: str) -> list[int]:
        """The pages that have every one of `words`, whatever their case."""
        wanted = [word.lower() for word in words]
        return [
            page
            for page in range(1, self.pages + 1)
            if all(word in self.text(page).lower() for word in wanted)
        ]

    def show(self, *pages: int) -> None:
        """Show pages as pictures. The picture settles what a table's extracted
        text leaves ambiguous: which value belongs to which channel."""
        if self._pdf is None:
            raise ValueError("only a PDF has pages to show")
        for page in pages:
            sheet = self._pdf[self._index(page)]
            scale = PAGE_PIXELS / max(sheet.get_size())
            self._show(sheet.render(scale=scale).to_pil())

    def _index(self, page: int) -> int:
        if not 1 <= int(page) <= self.pages:
            raise IndexError(f"page {page} of a document with {self.pages}; pages count from 1")
        return int(page) - 1

    def __repr__(self) -> str:
        return f"<Document {self.pages} pages>" if self.pages else "<Image>"


class _Text(HTMLParser):
    """The words of a web page, a line to a block and a tab between cells."""

    BLOCKS = {"p", "div", "li", "tr", "br", "h1", "h2", "h3", "h4", "h5", "table", "section"}
    SILENT = {"script", "style", "noscript", "svg"}

    def __init__(self) -> None:
        super().__init__()
        self._out: list[str] = []
        self._silent = 0

    def handle_starttag(self, tag: str, attrs: Any) -> None:
        if tag in self.SILENT:
            self._silent += 1
        elif tag in self.BLOCKS:
            self._out.append("\n")
        elif tag in ("td", "th"):
            self._out.append("\t")

    def handle_endtag(self, tag: str) -> None:
        if tag in self.SILENT and self._silent:
            self._silent -= 1

    def handle_data(self, data: str) -> None:
        if not self._silent:
            self._out.append(re.sub(r"\s+", " ", data))

    def text(self) -> str:
        lines = (line.strip(" ") for line in "".join(self._out).split("\n"))
        return "\n".join(line for line in lines if line.strip())
