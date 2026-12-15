"""Plan a stable release and stamp isolated bundle checkouts. Run with --help."""

import argparse
import datetime
import hashlib
import json
import re
from pathlib import Path

from changelog import lines, previous_tag
from manifest import merge_changes

ARCHIVES = {
    "aarch64-apple-darwin": "Luma-aarch64.app.tar.gz",
    "x86_64-unknown-linux-gnu": "luma-linux-x86_64.tar.gz",
    "x86_64-pc-windows-msvc": "luma-windows-x86_64.zip",
}
FILES = ["Luma-aarch64.dmg", "install.sh", *ARCHIVES.values(),
         *(name + ".sig" for name in ARCHIVES.values())]


def version(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError(f"Invalid release version {value!r}")
    return tuple(map(int, value.split(".")))


def number(parts):
    return ".".join(map(str, parts))


def candidate(crate, tag, published):
    major, minor, patch = max(version(published), version(tag[1:]) if tag else (0, 0, 0))
    return number(max(version(crate), (major, minor, patch + 1)))


def checksums(directory):
    hashes = {}
    for name in FILES:
        digest = hashlib.sha256()
        with (directory / name).open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        hashes[name] = digest.hexdigest()
    return hashes


def build_path(manifest):
    sha = manifest["commit"]
    path = manifest["build_path"]
    if not re.fullmatch("[a-f0-9]{40}", sha) or not re.fullmatch(
        rf"builds/{manifest['build_number']}-{sha}/[0-9]+-[0-9]+", path
    ):
        raise ValueError("The archive path does not match this build.")
    return path


def promote(directory, stable, nightly, changes):
    release, _, suffix = nightly["version"].partition("-nightly.")
    if nightly.get("shared") is not True or not re.fullmatch(
        r"[0-9]{8}\+" + nightly["commit"][:7], suffix
    ):
        raise ValueError("Wait for a shared nightly built from the selected commit.")
    path = build_path(nightly)
    retry = stable.get("build_path") == path
    if not retry and (version(release) <= version(stable["version"])
                      or nightly["build_number"] <= stable["build_number"]):
        raise ValueError("There is no newer nightly to promote.")
    if nightly.get("sync_format", 0) < stable.get("sync_format", 0):
        raise ValueError("The nightly cannot read the current stable sync format.")
    if checksums(directory) != nightly["sha256"]:
        raise ValueError("Downloads differ from the published nightly.")
    platforms = {}
    for key, name in ARCHIVES.items():
        signature = (directory / (name + ".sig")).read_text().strip()
        if not signature or signature != nightly["platforms"][key]["signature"]:
            raise ValueError(f"Signature mismatch for {name}")
        asset = nightly["platforms"][key]
        if asset["url"] != f"https://download.luma.show/{path}/{name}":
            raise ValueError(f"Unexpected archive URL for {name}")
        platforms[key] = asset
    if retry:
        if (stable["version"] != release or stable["platforms"] != platforms
                or any(stable.get(k) != nightly.get(k) for k in
                       ("commit", "build_number", "sha256", "sync_format"))):
            raise ValueError("This build differs from the published stable release.")
        return stable
    entry = dict(version=release, commit=nightly["commit"], lines=changes)
    return dict(
        nightly, version=release, platforms=platforms,
        changes=merge_changes(entry, stable),
        notes="\n".join(f"- {line}" for line in changes),
        pub_date=datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    )


def stamp(root, release):
    """Set the embedded app version without a version-only commit on main."""
    version(release)
    for filename in ("backend/Cargo.toml", "app/Cargo.lock", "backend/Cargo.lock"):
        path = root / filename
        original = path.read_text()
        stamped, count = re.subn(
            r'(?m)^(name = "luma"\nversion = ")[^"]+"$', rf'\g<1>{release}"', original
        )
        if count != 1:
            raise ValueError(f"Expected one luma package in {path}")
        if stamped != original:
            path.write_text(stamped)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("stamp").add_argument("release")
    nightly = commands.add_parser("nightly")
    nightly.add_argument("crate")
    nightly.add_argument("published")
    commands.add_parser("files")
    commands.add_parser("seal").add_argument("path")
    commands.add_parser("path")
    commands.add_parser("promote")
    args = parser.parse_args()
    directory = Path("dist")
    path = directory / "latest.json"
    if args.command == "stamp":
        stamp(Path.cwd(), args.release)
    elif args.command == "nightly":
        print(candidate(args.crate, previous_tag("HEAD"), args.published))
    elif args.command == "files":
        print(*FILES, sep="\n")
    elif args.command == "seal":
        manifest = json.loads(path.read_text())
        manifest.update(shared=True, sha256=checksums(directory), build_path=args.path)
        build_path(manifest)
        path.write_text(json.dumps(manifest, indent=2) + "\n")
    elif args.command == "path":
        print(build_path(json.loads(Path("nightly.json").read_text())))
    else:
        stable = json.loads(Path("stable.json").read_text())
        nightly = json.loads(Path("nightly.json").read_text())
        changes = lines(nightly["commit"], stable["commit"])
        manifest = promote(directory, stable, nightly, changes)
        path.write_text(json.dumps(manifest, indent=2) + "\n")
        (directory / "changelog.md").write_text(manifest["notes"] + "\n")
        print("v" + manifest["version"])


if __name__ == "__main__":
    main()
