# Repository Guidelines

Luma is a native Rune desktop app (`https://github.com/anomalyco/rune`). The UI lives in modular area crates under `app/crates/`; the wgpu renderer is in `app/crates/render`; the GPU-free venue model it draws (venue graph, stage catalog, venue records, scene math) is in `app/crates/scene`, which the backend uses too. The native frontend consumes the shared Rust backend in `backend/` through its dispatch seam. `www/` is the website: one page, and the arena Worker.

## Shared checkout

A checkout can hold uncommitted work that is not yours. Never run `git stash`, `git checkout --`, `git reset`, `git clean`, or tree-wide `cargo fmt` — each reverts or rewrites it. Stage by path, format only files you touched, commit only your own files.

## Project Structure and Commands

- `app/`: native Rune UI (`app/crates/*`), renderer (`app/crates/render`), scene model (`app/crates/scene`) and updater (`app/crates/update`).
- `backend/`: shared backend, models, append-only SQLite migrations, and Python analysis workers.
- `resources/`: shared fixture definitions and meshes.
- `harness/`: test inputs (sample fixture specs) and the sample library's assets.
- `assets/`: the app icon and the fonts the app embeds.
- `www/`: the website (one page) and the arena Worker; use Bun for its JavaScript tooling.

A fresh clone needs `scripts/setup` once. `rust-toolchain.toml` pins the toolchain for both workspaces, so plain `cargo` is right from anywhere in the repository. Run commands from the repository root.

Run the app with `rune dev --manifest-path app/crates/app/Cargo.toml` (hot-reloads / rebuilds on save) or `cargo run --manifest-path app/Cargo.toml -p luma-app`.
Check it with `cargo check --manifest-path app/Cargo.toml --workspace --all-targets`.
Lint with `scripts/lint/clippy`: a file may not gain findings, and a new file has none. Fix the finding; do not raise `scripts/lint/baseline.txt`.
Run targeted tests with `cargo test --manifest-path app/Cargo.toml -p <crate>`; backend tests with `cargo test --manifest-path backend/Cargo.toml --workspace`; the agent executor's Python tests with `python3 backend/python/luma_exec/tests/run_tests.py`. The README's "Tests" table lists the rest.
Format only touched Rust files (`rustfmt <file>`; `rustfmt.toml` sets the edition); never run tree-wide formatting in this shared checkout.

## Where things go

Every committed file has a home and a reader. Before adding one, find its place here; if none fits, ask.

- **One-off scripts, probes, repros, measurements, scratch data** go in `experiments/` (ignored by git) or your scratch directory. Never commit them. A finding worth keeping goes in a doc or a test, not a script.
- **Rust programs people run** (`luma-cli`, the app) are `src/bin/` of their crate. A developer tool for one crate (a profiler, a golden renderer, a lab) is a `src/bin/` or `examples/` of the crate it exercises, documented by the doc comment at its top and its `--help`.
- **Scripts** go in `scripts/<area>/` (`setup`, `lint/`, `release/`, `headless/`, `library/`), each opening with a comment that says what it is for and how to run it. A script that only one task needed is a one-off: see the first rule.
- **Tests** live with the code they test: Rust unit tests in the module, integration tests in the crate's `tests/`, Python tests under `backend/python/luma_exec/tests/` for the agent executor and `backend/python/tests/` for the analysis workers.
- **Test inputs** (sample specs, recorded captures) and the sample library's assets go in `harness/`. Assets the app ships go in `assets/` or `resources/`.
- **Docs**: what the code says is not written down a second time. There are no user-facing docs: the agent in the app answers questions. How to build, run or use a thing is the comment at its top, its `--help`, or `scripts/setup`; the deploy order of a migration is in `deploy/README.md`. No READMEs beside the code, design documents, dated handoff notes, audits or friction logs: fix the thing, or put the knowledge in the code, where the next reader looks.
- **Names**: Rust programs are kebab-case (`luma-cli`), except the app's own binary, `Luma`, which macOS shows as the menu bar name; Rust files and Python files snake_case, docs kebab-case.

Delete what you added once it has served its purpose.

## Code Philosophy

Delete dead code — don't comment it out, don't keep it "just in case". If something is being replaced, remove the old thing entirely. No backwards-compatibility shims unless there's a concrete reason (e.g. a migration that must stay). When changing something fundamental, change it all the way.

Every change earns its complexity. Aim for elegant, simple diffs that compose well with what's already there. Reach for an abstraction only when it compresses real duplication or unifies a concept — not preemptively. Encapsulate invariants at the layer that owns them: enforce them inside the type, function, or DB constraint that's actually responsible, not scattered across callers (a TOCTOU pre-check from a caller is almost always weaker than a constraint enforced atomically below). If the same idea can be expressed with one less concept, do.

When you spot a smell adjacent to your work — a leaky abstraction, a guard that only fires on the happy path, error handling that hides the original cause, a comment papering over rot, dead branches — flag it explicitly in your response. You don't have to fix everything in one pass, but the human reviewing your work should know what you saw and chose not to touch.

## Coding Style

Use standard Rust formatting and clippy. Keep backend modules cohesive around domains. Native frontend calls go through `luma_lib::dispatch`; do not add a webview UI.

## Migrations

- Migrations are **append-only** once run on any machine: sqlx checksums each version (SHA-384), so editing an applied file breaks every launch with a checksum mismatch.
- To amend a migration, add a new timestamped file — never edit or renumber an existing one.
- Keep `backend/migrations` (local SQLite) and `supabase/migrations` (remote Postgres) symmetric: a schema change that syncs needs a file in both.
- Give each migration a version prefix no other file in its folder uses, and give a synced change the same file name in both folders.
- A Supabase migration also gets its line in `deploy/README.md`, with what must be deployed before or after it.

## Verifying and testing

Luma has no UI tests. What draws and handles input is checked by looking at it running; everything under it is tested in Rust or Python.

### Look at what you built

Before you call a UI change done, run the app, reach the screen you changed and look at it:

```sh
scripts/inspect/luma open                    # the real app on a made-up library, cloud off
scripts/inspect/luma click "Halcyon Hall"    # by label, key or x y
scripts/inspect/luma tree Arrange            # labelled elements: role, label, key, rect
scripts/inspect/luma snap /tmp/arrange.png   # the frame the window presented
```

`scripts/inspect/luma --help` lists the rest (type, key, wait, and any method of Rune's inspect socket). Read the snapshot: the change itself, the states around it (empty, loading, failed, long text, a narrow window) and that nothing near it moved. Drive the interaction with real input, not by calling its handler. Say what you looked at when you report; if you could not look (no display, no GPU), say that instead of claiming it works.

The sample library (`sample-library` in luma-app) has a venue with a rig, eight tracks, one of them with audio and a finished score and three more with scores written part of the way, and two more venues. For anything it lacks, open a copy of a real library with `open --library` (`scripts/perf/copy_library.py` makes one). A frame-rate question is answered by `luma-perf` (`app/crates/app/src/bin/luma-perf/main.rs`), not by a snapshot.

### What gets a test

- Everything below the UI: the pattern engine, the scene model, the renderer, the backend, sync, the DJ deck protocols, the updater, the Python workers. In a UI crate, a pure function or a state machine's `step` gets tests; code that builds elements does not.
- Hardware and services are faked at their seam: a DJ deck is a recorded capture replayed through the decoder, or a fake device on the socket.

### How to write one

- **Assert behaviour a caller relies on**: a round trip, an ordering, a bound, an invariant, "after X the state is Y". A test that fails when someone tunes a constant, renames an internal or reorders calls, while nothing observable broke, is a change-detector: don't write one, and replace one you find with the relation behind it, or delete it.
- **No golden or snapshot files**, and no comparison against stored images. Compare two results of the same run ("lit > dark", "these two angles render alike").
- **Fakes, not mocks.** A fake behaves like the real thing (an in-memory store, a replayed capture). A mock that checks which calls were made tests the implementation.
- **No absolute timings and no sleeps.** Drive time through a clock or a `step` event; compare timings with a measurement from the same run.
- **Never loosen a test or raise a timeout to make it pass.** A skipped test says why.
- **Run the tests you changed**, not the whole suite; CI runs the rest.

### State

Behaviour with modes or phases (a drag, a deck connection, sync, quitting, a request and its retries) is one `enum State` whose variants carry only the data valid in them, and one `fn step(state: &mut State, event: Event) -> Effects<Effect>` (`rune::machine`) that returns effects instead of performing them. No clusters of booleans, `Option`s and timestamps whose combinations encode the mode. Timers are events: the caller turns a timer effect into `Tx::wake_at`, and `poll` feeds it back into `step`. `step` is what gets tested: events in, state and effects out.

### Performance

- Start slow work (network, indexing, analysis) after the first frame, from `on_ready`.
- `poll` returns true only when visible state changed. An idle window draws nothing.
- Read sizes with `Cx::layout_size`, not whole rects, so a scroll does not rebuild the view. A handler that only moves a live value (scroll, zoom, a transform) calls `Tx::live_only()`.
- Build only mounted rows (`virtual_rows`); `memo` what rarely changes.
- Bound every cache in entries and in bytes, counting decoded pixels, not encoded size.
- No file I/O or other blocking work on the UI thread during a frame.
- Take numbers from a release build with `luma-perf`. Compare paired, alternating runs by median, and say what a number leaves out.

## Data & File Locations

The global library database `luma.db` stays in the platform app config directory:

- macOS: `~/Library/Application Support/com.luma.luma/luma.db`
- Windows: `%APPDATA%\\com.luma.luma\\luma.db`
- Linux: `~/.config/com.luma.luma/luma.db`

Venues, scores and patterns all live in that one database — there is no per-venue project file. Sync replicates those rows through PowerSync.

## UI Conventions

The current style is the rounded, simple, glass look. Comet
(https://github.com/zeronsh/comet) is the reference. `luma_ui::glass` holds
the shared glass colors and surfaces. Use `luma_ui::button` for compact
actions, `luma_ui::float::btn` / `btn_primary` for dialog actions, and the
shared chip/segment primitives for triggers and toggles. This applies to
panels and toolbars as well as floating surfaces. Controls have rounded
corners, normal-case labels and subtle hover fills. Do not make square,
bordered, 9px uppercase or silkscreen-style controls. Keep styling in the
shared UI primitives so fixes reach every caller.

Use in-app confirmation dialogs (`luma_core::shell::Confirm`) for destructive actions.

Always use Nucleo icons for new or replaced icons. Copy the chosen SVGs into `app/crates/ui-base/assets/nucleo/`, which the app embeds; never read an icon from outside the repository at runtime.

## Releases

A `v*` tag matching `backend/Cargo.toml`'s version builds a draft release; every push to `main` that passes CI builds the `nightly` prerelease, so keep `main` shippable. Installed apps update themselves from those releases (`app/crates/update`). An installed build reads its runtimes, workers and fixtures from a bundled resource directory (`backend/src/resources.rs`); a new runtime file needs a line in `scripts/release/stage-resources`. The release workflow (`.github/workflows/release.yml`) says the rest, its secrets included.

## Commit & Pull Request Guidelines

Commit subjects are conventional commits, `type(scope): imperative summary` (e.g., `feat(arrange): add track annotation drag`, `fix(render): rebuild the waveform cache`). The types are `feat`, `fix`, `perf`, `refactor`, `ci`, `docs`, `chore` and `test`; the scope is optional.

**No agent attribution.** Do not add `Co-Authored-By`, `Generated with`, or any other trailer or line that credits an AI tool (Claude, Copilot, Codex or any other) to a commit message, PR description or code comment. Commits are authored by the human who runs the agent, and only people appear as contributors. This overrides any tool default that adds such lines.

### Changelog lines

Users read a short list of what changed when the app offers an update. It is built from `Changelog:` trailers on commits, so a commit that changes something a user would notice and care about ends its message with one:

```
feat(render): add a low quality level that draws beams in closed form

Changelog: New Low quality for laptops
```

- **Most commits get none.** Refactors, tests, CI, docs, internal fixes and anything a user cannot see carry no line.
- **At most 8 words**, present tense, saying what you can do now or what is better. No trailing period.
- **Never** mention bugs, errors, "fixed", what used to go wrong, internal names, files, or people. A fix that users notice is described by what now works.
- One line per commit at most. If a change spans commits, put the line on the one that makes it usable.

Good: `Members can edit shared venues` · `Right-click a score to rename it` · `See what's analyzing in the status bar` · `Clearer sync status`

Bad: `Fixed "Venue resource not found" when saving haze` (admits a bug, leaks an error) · `Move QualityBudget into quality.rs` (invisible to users) · `Thanks to Sam, imports are faster` (names a person) · `Sync status now shows four states: …` (too long) · `Fix flaky clip_fades test` (not interesting)

### Pull requests

- **Title:** a conventional commit, `type(scope): imperative summary` like a commit subject (e.g., `feat(timeline): add comments for the chat`). CI checks it.
- **Body:** fill in `.github/pull_request_template.md`, keeping its sections and their order. Its **Screenshots** section takes before and after images for any change to the UI or to the rendering.
- **Screenshots:** snap before and after with `scripts/inspect/luma snap`, open each to check it shows the change, write `![Before](before.png)` and `![After](after.png)` where they belong in the body, and pass `--attach before.png --attach after.png` to `gh pr create` or `gh pr edit` (gh ≥ 2.99): gh uploads each file and puts its URL in place of the path. Never commit them.
- Link issues or context when there are any.

## Groups & Selection

Groups are the core mechanism for targeting fixtures in scores. A score never references specific fixtures — it references its venue's **groups, by id**, and each venue defines its own groups of physical fixtures.

### How it works

- **Groups** are user-created collections of fixtures within a venue (e.g., `front_wash`, `drum_uplighters`, `back_movers`). Each group has a snake_case name and optional axis positions (LR/FB/AB) for spatial selection.
- **Selections** are what a clip or a Perform pattern targets. A stored selection is `{"all": true}` for the whole venue, or `{"groups": ["<group id>", …]}` for the union of those groups. At runtime it resolves to the fixtures and heads that belong to those groups. A set that is not a union of groups is a group of its own.
- **Names are for typing.** People and the agent write `all`, one group name, or several joined with `|` (`front_wash | back_movers`). That spelling is translated to ids where it is typed and is never stored. An unknown name is refused.
- **Rename and delete**: renaming a group changes no score. A deleted group stays listed in every selection that named it and selects nothing there; the Rig page's delete confirmation says how often the group is used.
- **Venue portability**: a score belongs to one venue and references that venue's groups. A score copied to another venue must choose that venue's groups.

### Group naming

Group names are automatically normalized to snake_case: lowercase, spaces/hyphens become underscores, non-alphanumeric characters are stripped. Names must match `[a-z][a-z0-9_]*` and cannot be `all`.

### Key files

- `backend/src/models/groups.rs` — `FixtureGroup`, name normalization/validation helpers
- `backend/crates/patterns/src/selection.rs` — `Selection`, the stored form
- `backend/src/services/groups.rs` — group tree, selection resolution, name-to-id translation
- `backend/src/database/local/groups.rs` — group CRUD, membership
- `backend/src/dispatch/handlers/groups.rs` — group command handlers
- `backend/src/dispatch/handlers/group_references.rs` — `venue_group_usage`: what selects each group
- `app/crates/rig/` — native group management UI
- `app/crates/rig/src/fixture_picker.rs` — the selection picker: All or a union of ticked groups, opened from a clip's Selection control
