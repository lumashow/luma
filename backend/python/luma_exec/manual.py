"""A fixture's manual, or a photo of it, opened for reading.

`luma.venue.manual(...)` and `luma.venue.photo(...)` return these. The host
fetched the document, or found it among the files the user attached to the
chat, and put a read-only copy in the workspace; this module turns it into
what a model reads: the text of a page, and a picture of it. DMX charts are
tables, so a page is worth seeing as well as reading.
"""

from __future__ import annotations

import re
import uuid
from dataclasses import dataclass
from html.parser import HTMLParser
from pathlib import Path
from typing import Any

#: The long side of a page's picture, in pixels: 9 pt table text stays legible.
PAGE_PIXELS = 1600


@dataclass(frozen=True)
class Attachment:
    """A file the user attached to the chat. `manual()` and `photo()` take it,
    or its `address`."""

    name: str
    #: What opens it. Not a path: where the user keeps the file is not known here.
    address: str
    #: `"manual"` for a PDF, `"photo"` for an image.
    kind: str
    #: Whether the file is on this device. Only the device a PDF or a picture
    #: file was attached on has it; a picture may still show in the chat, from
    #: a copy that syncs. The user has to attach the file again here.
    here: bool


class Source:
    """A document the host opened, and the copy of it a fixture is saved with."""

    def __init__(self, response: dict[str, Any], address: str, workspace: Path, figures: Any):
        #: Where it came from, as it was asked for.
        self.address = address
        self.sha = str(response["sha"])
        self.kind = str(response["kind"])
        self.path = Path(workspace) / str(response["artifactRel"])
        self._workspace = Path(workspace)
        self._figures = figures

    def named(self) -> dict[str, Any]:
        """What the host is told: where it is, and which copy was read."""
        return {"from": self.address, "sha": self.sha}

    def _show(self, image: Any, limit: int) -> None:
        image = image.convert("RGB")
        image.thumbnail((limit, limit))
        rel = f"outputs/source-{uuid.uuid4().hex}.png"
        image.save(self._workspace / rel)
        if self._figures is not None:
            local = not self.address.startswith("https://")
            self._figures.register(rel, image.width, image.height, local=local)


class Photo(Source):
    """A picture of a fixture. Opening it shows it."""

    def __init__(self, *args: Any):
        super().__init__(*args)
        from PIL import Image

        with Image.open(self.path) as image:
            self.width, self.height = image.size
            self._show(image, PAGE_PIXELS)

    def __repr__(self) -> str:
        return f"<Photo {self.width}x{self.height} {self.address}>"


class Manual(Source):
    """A PDF manual, or a maker's web page. Pages count from 1."""

    def __init__(self, *args: Any):
        super().__init__(*args)
        if self.kind == "webpage":
            self._pdf = None
            reader = _Text()
            reader.feed(self.path.read_text("utf-8", "replace"))
            self._texts: list[str | None] = [reader.text()]
        else:
            import pypdfium2

            self._pdf = pypdfium2.PdfDocument(self.path)
            self._texts = [None] * len(self._pdf)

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
            raise ValueError("a web page has text but no pages to show; read text(1)")
        for page in pages:
            sheet = self._pdf[self._index(page)]
            scale = PAGE_PIXELS / max(sheet.get_size())
            self._show(sheet.render(scale=scale).to_pil(), PAGE_PIXELS)

    def _index(self, page: int) -> int:
        if not 1 <= int(page) <= self.pages:
            raise IndexError(f"page {page} of a document with {self.pages}; pages count from 1")
        return int(page) - 1

    def __repr__(self) -> str:
        scanned = not any(self.text(page).strip() for page in range(1, self.pages + 1))
        charts = self.find("dmx", "channel")
        hint = "scanned, no text: show() its pages" if scanned else f"DMX channels on {charts}"
        return f"<Manual {self.pages} pages, {hint}; {self.address}>"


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
