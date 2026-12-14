# Luma

Lights that know the song.

There is a gap between feeling a song and filling a room with it. It used to
be crossed with money and years: a console, a visualizer, a career spent
learning where everything lives.

Luma closes it. It listens to the music, learns the room, and writes the light
with you. The boring parts are its job. What the night looks like is still
yours.

<img src="www/public/screenshots/hero.webp" alt="Luma in Arrange: the agent's notes on the score it wrote at the left, the stage lit in red under two white beams, and the score's clips in lanes under the song's waveform." />

Free. The source is here.

## Download

- **Apple silicon Mac**: [Luma-aarch64.dmg](https://download.luma.show/stable/Luma-aarch64.dmg)
- **Linux x86_64**: `curl -fsSL https://download.luma.show/install.sh | sh`
- **Windows x86_64**: [luma-windows-x86_64.zip](https://download.luma.show/stable/luma-windows-x86_64.zip); unzip it anywhere and run `Luma.exe`

An installed Mac or Linux app updates itself; on Windows, download the
newest zip. Every build is on
[GitHub Releases](https://github.com/lumashow/luma/releases); installs download
from `download.luma.show`.

## Build from source

You need [rustup](https://rust-lang.org/tools/install/),
[Git LFS](https://git-lfs.com), Python 3, and Xcode on macOS.

```sh
git clone https://github.com/lumashow/luma.git
cd luma
scripts/setup                                            # toolchain, submodule, LFS files, model weights, git hooks
cargo run --manifest-path app/Cargo.toml -p luma-app     # build and launch
```

`scripts/setup` says what else your machine is missing, the Linux system
libraries included.

## Docs

There are no user docs: ask the agent in the app, and read the code for the
rest.

- [CONTRIBUTING.md](CONTRIBUTING.md): what to send and how
- [AGENTS.md](AGENTS.md): the conventions for working in this repository

## Tests

Run from the repository root:

| What | Command |
|---|---|
| Native app, compile everything | `cargo check --manifest-path app/Cargo.toml --workspace --all-targets` |
| Backend (library, bins, crates) | `cargo test --manifest-path backend/Cargo.toml --workspace` |
| Native app, every crate | `cargo test --manifest-path app/Cargo.toml --workspace` |
| One native crate | `cargo test --manifest-path app/Cargo.toml -p luma-scene` |
| Renderer (needs a GPU; CI skips it) | `cargo test --manifest-path app/Cargo.toml -p luma-render --tests -- --test-threads=2` |
| Look at the running app | `scripts/inspect/luma open` (see [AGENTS.md](AGENTS.md#look-at-what-you-built)) |
| Agent Python executor | `python3 backend/python/luma_exec/tests/run_tests.py` |
| Analysis workers (Python) | `python3 -m unittest discover -s backend/python/tests` |
| Release scripts (Python) | `python3 -m unittest discover -s scripts/release` |
| Sync against a live stack (Docker) | `python3 deploy/test-stack/run.py --test sync::two_device_tests` |

## License

Luma is free software under the [GNU Affero General Public License
v3.0](LICENSE). Copyright © Julian Allchin and the Luma contributors.

The model weights Luma downloads and the third-party material in this
repository have their own terms: see [NOTICE.md](NOTICE.md).
