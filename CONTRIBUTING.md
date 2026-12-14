# Contributing to Luma

Pull requests are welcome. How quickly one merges depends on what it changes.

## What to send

- **Bug fixes** merge fastest. Say what was wrong and how you checked the fix.
  No issue is needed first.
- **Bigger changes** get a slower, more careful review: a new node, a
  structural change (the pattern engine, sync, the data model, how the
  renderer is built) or anything that changes what Luma is for. Open an issue
  before you write the code, so the design is agreed before the work is done.
- **Anything that changes the UI or the rendering** needs before and after
  screenshots in the pull request description, taken from the running app.
  A pull request without them waits until it has them.

Keep a pull request to one change. Fixtures belong in the
[fixture library](https://github.com/lumashow/fixtures), not here. Report a
security problem privately: see [SECURITY.md](SECURITY.md).

## Before you open one

- **A person has tested it.** Run the app, use what you changed, and say in
  the pull request what you did and saw. Passing tests are not enough, and
  neither is an agent's word that it works.
- **No agent credit.** Use whatever tools you like to write the code. The
  pull request is yours: no `Co-Authored-By`, `Generated with` or any other
  line crediting an AI tool, in commits, descriptions or comments.

## Opening a pull request

1. Fork the repository and branch from `main`.
2. Run `scripts/setup` once, then make your change. [AGENTS.md](AGENTS.md)
   has the conventions: where files go, what gets a test, how commits are
   written.
3. Run `cargo check --manifest-path app/Cargo.toml --workspace --all-targets`
   and the tests you changed.
4. Open the pull request against `main` with the template filled in.

## Commits and titles

Commit subjects and pull request titles are conventional commits:
`type(scope): imperative summary`, such as `fix(arrange): keep the playhead in
view`. The types are `feat`, `fix`, `perf`, `refactor`, `ci`, `docs`, `chore`
and `test`; the scope is optional. CI checks the title.

A commit a user would notice ends with a `Changelog:` line of at most 8 words
saying what they can do now. It becomes the "what's new" list in the app.
Most commits have none. [AGENTS.md](AGENTS.md#changelog-lines) has the rules.

## Code style

- **Rust**: format the files you touched with `rustfmt <file>` (`rustfmt.toml`
  sets the edition), never tree-wide `cargo fmt`. Linted by `cargo clippy`.
- Git LFS hooks live in `.githooks/`; `scripts/setup` enables them.

## Contributor License Agreement

By submitting a pull request or otherwise contributing to this project, you agree that:

1. Your contribution is submitted under the terms of the [GNU Affero General Public License v3.0](LICENSE).
2. You grant Julian Allchin, and any successor to his rights in Luma, a perpetual, worldwide, non-exclusive, royalty-free, irrevocable license to use, reproduce, modify, distribute, sublicense, and relicense your contribution, including under different license terms.
3. You represent that you have the right to grant this license (i.e., the contribution is your original work, or you have permission from the copyright holder).

This CLA ensures the project can evolve its licensing in the future if needed, while your contributions remain credited and available under the current license.
