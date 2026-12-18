"""Download the model checkpoints the beat and stem workers run.

`torch.hub`, which `beat_this` and demucs download through, takes a connection
that closes early for the end of the file: the short file then either fails
its hash and is thrown away, or stays in the cache and breaks every later run.
A worker calls `ensure_checkpoint` first, so `torch.hub` finds the whole file
under the name it looks for and downloads nothing.
"""

from __future__ import annotations

import hashlib
import http.client
import pathlib
import ssl
import sys
import tempfile
import time
import urllib.request
from dataclasses import dataclass

ATTEMPTS = 5
CHUNK = 1 << 20
TIMEOUT_SECONDS = 30


@dataclass(frozen=True)
class Checkpoint:
    title: str
    file_name: str
    url: str
    size: int
    sha256: str


# By the name the model's own library gives it.
CHECKPOINTS = {
    "final0": Checkpoint(
        title="beat",
        file_name="beat_this-final0.ckpt",
        url="https://cloud.cp.jku.at/public.php/dav/files/7ik4RrBKTS273gp/final0.ckpt",
        size=81058141,
        sha256="8c328b45f59d8dd3dff219253ff6a8d6482be57d0133a29140e2febbf8eb8331",
    ),
    "htdemucs": Checkpoint(
        title="stem",
        file_name="955717e8-8726e21a.th",
        url="https://dl.fbaipublicfiles.com/demucs/hybrid_transformer/955717e8-8726e21a.th",
        size=84141911,
        sha256="8726e21a993978c7ba086d3872e7608d7d5bfca646ca4aca459ffda844faa8b4",
    ),
}


class ModelDownloadError(Exception):
    pass


def ensure_checkpoint(name: str) -> pathlib.Path:
    """The path of the named checkpoint in torch's cache, whole."""
    import torch

    return fetch(CHECKPOINTS[name], pathlib.Path(torch.hub.get_dir()) / "checkpoints")


def fetch(checkpoint: Checkpoint, folder: pathlib.Path, pause=time.sleep) -> pathlib.Path:
    """Put `checkpoint` in `folder` unless it is there whole already.

    `pause` waits the given seconds between two attempts.
    """
    path = folder / checkpoint.file_name
    if _is_whole(path, checkpoint):
        return path
    folder.mkdir(parents=True, exist_ok=True)
    # Several workers may download at once, each into a directory of its own.
    with tempfile.TemporaryDirectory(prefix="luma-", dir=folder) as scratch:
        partial = pathlib.Path(scratch) / checkpoint.file_name
        for attempt in range(ATTEMPTS):
            if attempt:
                pause(2 ** (attempt - 1))
            cause = "the connection closed early"
            try:
                _receive(checkpoint, partial)
            except (OSError, http.client.HTTPException) as error:
                cause = error
            if _is_whole(partial, checkpoint):
                # Windows refuses to replace a file another worker has open.
                if not _is_whole(path, checkpoint):
                    partial.replace(path)
                return path
            got = partial.stat().st_size if partial.exists() else 0
            if got >= checkpoint.size:
                cause = "the file is damaged"
            print(
                f"[model_download] {checkpoint.url}: {got} of {checkpoint.size} bytes: {cause}",
                file=sys.stderr,
                flush=True,
            )
    # No byte count: the scheduler pauses a step whose error repeats word for
    # word on several tracks.
    raise ModelDownloadError(f"The {checkpoint.title} model did not finish downloading: {cause}")


def _is_whole(path: pathlib.Path, checkpoint: Checkpoint) -> bool:
    if not path.is_file() or path.stat().st_size != checkpoint.size:
        return False
    with open(path, "rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest() == checkpoint.sha256


def _receive(checkpoint: Checkpoint, partial: pathlib.Path) -> None:
    """Add to `partial` what one connection delivers, which may be less than
    the rest of the file."""
    have = partial.stat().st_size if partial.exists() else 0
    headers = {"User-Agent": "luma"}
    # A partial file of full size was not whole, so it starts over.
    if 0 < have < checkpoint.size:
        headers["Range"] = f"bytes={have}-"
    request = urllib.request.Request(checkpoint.url, headers=headers)
    tls = _tls_context() if checkpoint.url.startswith("https:") else None
    with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS, context=tls) as response:
        # A server that cannot resume answers 200 and sends the whole file.
        resumed = response.status == http.HTTPStatus.PARTIAL_CONTENT
        with open(partial, "ab" if resumed else "wb") as out:
            while chunk := response.read(CHUNK):
                out.write(chunk)


def _tls_context() -> ssl.SSLContext:
    """Trusts the system's roots and certifi's.

    Windows fetches a root certificate the first time one of its own programs
    needs it, which Python is not: on a new machine the system's roots lack
    the one the beat model's host uses. A company's own root is only in the
    system's.
    """
    import certifi  # Installed with librosa's `requests`.

    context = ssl.create_default_context()
    context.load_verify_locations(certifi.where())
    return context
