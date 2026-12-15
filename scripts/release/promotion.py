"""Plan a stable release and stamp isolated bundle checkouts. Run with --help."""

import argparse
import json
import re
from pathlib import Path

from changelog import previous_tag


def version(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError(f"Invalid release version {value!r}")
    return tuple(map(int, value.split(".")))


def number(parts):
    return ".".join(map(str, parts))


def plan(stable, nightly, commit, build, bump, crate):
    if nightly["commit"] != commit or nightly["build_number"] != build:
        raise ValueError("Wait for this main commit to finish publishing to nightly.")
    if "-nightly." not in nightly["version"] or build <= stable["build_number"]:
        raise ValueError("There is no newer nightly to promote.")
    if nightly.get("sync_format", 0) < stable.get("sync_format", 0):
        raise ValueError("The nightly cannot read the current stable sync format.")
    major, minor, patch = version(stable["version"])
    target = {
        "major": (major + 1, 0, 0),
        "minor": (major, minor + 1, 0),
        "patch": (major, minor, patch + 1),
    }[bump]
    # A version already prepared on main is a lower bound.
    return number(max(target, version(crate)))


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
    commands.add_parser("nightly").add_argument("crate")
    promote = commands.add_parser("plan")
    promote.add_argument("crate")
    promote.add_argument("commit")
    promote.add_argument("build", type=int)
    promote.add_argument("bump", choices=("patch", "minor", "major"))
    promote.add_argument("stable", type=Path)
    promote.add_argument("nightly", type=Path)
    args = parser.parse_args()
    if args.command == "stamp":
        stamp(Path.cwd(), args.release)
    elif args.command == "nightly":
        # The updater rejects a channel switch to a lower base version.
        tag = previous_tag("HEAD")
        print(number(max(version(args.crate), version(tag[1:]) if tag else (0, 0, 0))))
    else:
        print(plan(json.loads(args.stable.read_text()), json.loads(args.nightly.read_text()),
                   args.commit, args.build, args.bump, args.crate))


if __name__ == "__main__":
    main()
