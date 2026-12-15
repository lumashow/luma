<!--
TITLE (set the PR title, not here): conventional-commit format, checked by CI.
  type(scope): imperative summary
  e.g. feat(timeline): add comments for the chat
       fix(render): smooth high-quality fades
  Types: feat · fix · perf · refactor · ci · docs · chore · test
  The scope is optional: the crate, screen or area the change is in.

BODY: keep it short. Say what is wrong, what you did, and how you checked it,
then stop. The diff already says how; don't restate it, and don't narrate the
path that led here or the alternatives you passed over.
-->

## Problem

<!--
Why this change exists, for a reviewer new to it. A few sentences: what a user
or developer runs into, the root cause, and the blast radius only when it
changes how carefully this should be reviewed.
-->

## Change

<!--
What you did. One sentence for the shape of the change, then a short bullet
per decision a reviewer could disagree with. Skip anything the diff shows on
its own. Call out anything deliberately left out of scope.
-->

## Screenshots

<!--
Before and after, from the running app, for any change to the UI or to the
rendering. Required for those; "None" otherwise. Write ![Before](before.png)
here and pass `--attach before.png` to `gh pr create`, which swaps in the
uploaded URL; never commit them.
-->

## Changelog

<!--
Every `Changelog:` line from this PR's commits, one per bullet, so they can be
reviewed before release (AGENTS.md, "Changelog lines"). "None" when there are
none.
-->

## Schema and deploy

<!--
New migrations (`backend/migrations` and `supabase/migrations`), whether they
carry a `-- contract:` marker, and any PowerSync sync-rule change. Merging to
`main` ships a nightly, which applies them to production. "None" when there are
none.
-->

## Not done / known issues

<!-- What was left out, flaky tests seen, smells noticed. -->

<details>
<summary><strong>Scope / verification</strong></summary>

<!--
Required. The commands you ran and what passed, then what the new tests cover
in a line or two, and for a UI change what you looked at in the running app.
Run the tests you changed, not the whole suite:
  App:      cargo check --manifest-path app/Cargo.toml --workspace --all-targets
            cargo test --manifest-path app/Cargo.toml -p <crate>
  UI:       scripts/inspect/luma open, then snap the screens you changed
  Backend:  cargo test --manifest-path backend/Cargo.toml --workspace
  Python:   python3 backend/python/luma_exec/tests/run_tests.py
  Website:  cd www && bun run build
-->

</details>

<!--
Optional section. Add it only when it says something the sections above
don't:

## Behavior notes  (edge cases, before/after)
-->
