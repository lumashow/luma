# Deploying sync

## Releases deploy the server

The release workflow's `migrate` job (`.github/workflows/release.yml`) runs
before anything is built, on every nightly from `main` and every `v*` tag:

1. `supabase db push --include-all` against project `smuuycypmsutwrkpctws`
   applies each file in `../supabase/migrations/` that
   `supabase_migrations.schema_migrations` does not list, in filename order,
   one transaction per file. A failure stops the release, so no build ships
   ahead of its schema; rerunning applies only what is still pending. Before
   pushing, the job lists the pending files and checks them against the
   contract rule below.
2. If `powersync/sync-config.yaml` differs from the deployed sync rules, it
   runs `powersync deploy sync-config --directory=deploy/powersync`.

A manual run from another branch only checks: it fails if production lacks a
migration or sync rule that branch has. Secrets are listed at
the top of `.github/workflows/release.yml`.

Nobody pastes migrations into the SQL editor any more: a file run by hand is
not recorded, and the next push runs it again. To apply the pending files
before a release, run what the job runs from the repository root:
`supabase db push --dry-run --include-all --db-url "$SUPABASE_DB_URL"`,
`scripts/release/check_migrations.py` on the files it lists, then the push
without `--dry-run`.

A function the app calls is called through PostgREST before it ships, on
the test stack (`test-stack/run.py`). What the app receives is what
PostgREST makes of the function's return type, and neither a test fixture
nor Postgres on its own shows that: 0.9.0's "About you" page was tested
both ways and still read a function that returns nothing as a failure.

### Expand, then contract

A client keeps running for weeks after a newer release ships, so a migration
may only add to what an older client uses. One that takes something away
(drops a table or column, deletes or truncates rows, renames, changes a type,
adds `NOT NULL`) is a contract, and says which release stopped using the thing:

```sql
-- contract: after 0.6.3
```

It applies only in a release whose version (`backend/Cargo.toml`) is newer
than 0.6.3, so it lands one release after the clients that stop using the
thing. `scripts/release/check_migrations.py` enforces it: CI runs it on the
migrations a pull request adds or changes, and the release on the pending
ones. A destructive file without the marker, or with a version the release
is not past, stops both. The marker is also the go-ahead: nothing that
deletes data runs until someone has written one.

Nightlies migrate the same production database as stable. The check uses
the version reserved for the signed build, which can be ahead of the crate
version. The release also passes the latest published stable version
(`--published`) so a contract runs only once the release it names is out.

Before raising `public.data_format()`, publish compatible readers on stable
and nightly with writes of the new format disabled. Both published updater
manifests must advertise at least the new `sync_format`. Only then merge
the activation migration and enable writes. A build or draft in progress
does not count. Use a literal `select` for the format so the release check
can verify it before pushing.

For the venue changes, leave the minimum at 7 through the additive
migrations. Never backfill new fields while older readers can discard
them. Ship the complete format 10 reader to both channels. Have people
finish syncing and update before the cutover. An older build that gets
HTTP 426 archives that edit as unsaved and does not retry it after upgrade.

Raise the minimum directly from 7 to 10 in its own migration. Leave imports
off for at least one server-format poll (60 seconds) and verify older
clients disconnect before enabling writes in a later build. Once new rows
exist, keep the minimum at 10 even if writes have to be disabled again.

Raise `SYNC_FORMAT` in the reader release. On first open it advances
SQLite's downgrade guard. Leave `MIN_REUSABLE_PROJECTION` alone when old
rows and uploads remain valid. Raising that floor archives pending edits
and clears older projections for a fresh download. An incompatible migration
must convert the server rows and carry a contract marker for what it removes.

The same check refuses a file not named `<14-digit version>_<name>.sql` (the
CLI would skip it) or sharing another's version, and a `pg_temp` function
created without `or replace`: the push runs every pending file over one
connection, so the next file may create the same helper.

Sync rules deploy after the migrations, so a rule may name a table the same
release creates. A rule that stops naming a table ships in the release before
the contract that drops it.

### Migrations

Every file in `../supabase/migrations/`, with what must happen before or
after it. A new migration adds its line here.

- `20260912000000_row_model.sql`
- `20260916000000_stage_child_venue_id.sql`
- `20260918000000_cued_patterns.sql`
- `20260920000000_track_media_read_row_model.sql`
- `20260921000000_venue_haze.sql`
- `20260923100000_drop_cues_and_pattern_library.sql` — after the clip-forms
  change set is applied and after the sync rules below no longer name
  `patterns`, `implementations` or `cues`
- `20260923200000_drop_score_definitions.sql`
- `20260924000000_server_history.sql` — after the sync rules below no longer
  name `changes`, and before a client that uploads `scores.authored_at`
- `20260924100000_drop_dead_midi_and_thread_columns.sql` — after every client
  runs a build that no longer uploads `agent_threads.implementation_id`,
  `midi_bindings.mode_json`, `midi_bindings.target_override_json` or
  `midi_modifiers.groups_json`
- `20260929000000_clip_graphs.sql`
- `20261001000000_folders.sql` — then redeploy `powersync/sync-config.yaml`, which
  names `folders` and `folder_tracks`
- `20261002000000_placement_in_venue_nodes.sql`
- `20261002100000_agent_figures.sql`
- `20261002100100_bar_classifications_compact.sql`
- `20261024000200_drop_venue_conversion.sql` — **not applied.** Deletes
  twelve venues and everything in them. Repeat the dry run in its header,
  then add its contract marker to let a release apply it
- `20261024120000_lasers.sql` — then redeploy `powersync/sync-config.yaml`, which
  names `laser_zones` and `laser_limits`
- `20261025120000_random_node.sql`
- `20261025130000_laser_elements.sql`
- `20261026120000_laser_figures.sql`
- `20261102120000_drop_midi_mappings.sql` — **not applied.** After
  redeploying `powersync/sync-config.yaml`, which no longer names
  `midi_modifiers` or `midi_bindings`, and after every client runs a build
  without them; its contract marker names that build
- `20261104120000_perform.sql` — then redeploy
  `powersync/sync-config.yaml`, which names `perform_patterns` and
  `perform_layouts`
- `20261105120000_perform_pad_in_graph.sql` — after every client runs a
  build that no longer uploads `perform_patterns.pad_json`
- `20261107120000_perform_controllers.sql` — then redeploy
  `powersync/sync-config.yaml`, which names `perform_controllers` and
  `control_bindings`; before shipping the client that uploads them
- `20261107130000_random_time.sql` — before shipping the client that reads
  `random.time`: it cannot read a random with an `every`, and a client from
  before it cannot read the rewritten graphs
- `20261108120000_track_media_read_bucket_path.sql` — any time; until it
  runs, venue members cannot download a shared track's audio or stems
- `20261108130000_venue_member_edits.sql` — any time, before shipping the
  client that lets members edit a shared venue: until it runs, a member's
  change to the venue row (environment, haze) uploads to no rows and is
  undone by the next download
- `20261108140000_keep_authored_rows.sql` — any time; no client depends on
  it. From then on deleting an auth user who authored anything another
  account can read is refused instead of cascading through shared venues
- `20261110120000_qlc_fixtures_to_library.sql` — with the first nightly that
  reads `lib:` fixtures. A 0.6.2 or older install cannot draw or drive the
  fixtures it moves until it updates
- `20261110130000_group_references.sql` — before shipping the client that
  reads `{"groups": …}` selections: it cannot read an expression, and a
  client from before it cannot read the rewritten selections. Server only;
  there is no local migration
- `20261111030434_track_art_read.sql` — any time; until it runs, venue
  members cannot download a shared track's cover art
- `20261111120000_client_format.sql` — any time; refuses nothing until a
  later migration raises `public.data_format()`. Before any migration that
  does: a server without it takes writes from a build of any format
- `20261111121000_terms_acceptance.sql` — before the release whose sign-in
  shows the terms: that client cannot record an acceptance without it, so
  nobody new gets past the terms page. Server only; there is no local
  migration
- `20261111235859_profiles_private.sql` — any time; until it runs, anyone
  holding the app's public key can list every account id and display name.
  Server only; there is no local migration
- `20261112120000_data_layer.sql` — the cutover to data format 2. After
  `20261111120000_client_format.sql`, which is what turns older builds away
  once this raises `public.data_format()`: from then on a 0.7.0 or older
  install neither uploads nor downloads until it updates. Its contract marker
  names 0.7.0, so it runs in the first release after it, and that release is
  the first build that reads format 2: the two ship together and neither
  works without the other. Then redeploy `powersync/sync-config.yaml`, whose
  rules name the `deleted_at` this file adds; until they are deployed a
  deleted row stays on the devices that hold it
- `20261112130000_venue_audio_follows_scores.sql` — any time after the data
  layer; until it runs, a venue member cannot download the audio of a song
  another member owns unless that owner scored it in the venue. Server only;
  there is no local migration
- `20261112140000_scores_are_their_authors.sql` — any time before shipping
  the client that opens other people's scores read-only; until it runs, only
  the app keeps a member from writing a score someone else owns. After it, an
  older client's edit of such a score uploads to no rows and is undone by the
  next download. Server only; there is no local migration
- `20261112150000_laser_projectors.sql` — data format 3. After
  `20261112120000_data_layer.sql`. Its contract marker names 0.8.0, so it
  runs in the first release after it, and that release is the first build
  that reads format 3: from then on a 0.8.0 or older install neither uploads
  nor downloads until it updates, and the new build clears its copy and
  downloads again. Then redeploy `powersync/sync-config.yaml`, which stops
  naming `laser_zones`. The table is left in place, unread; a later
  migration drops it
- `20261113120000_provenance.sql` — before shipping the client that writes
  feedback and a copy's source: until it runs, that client's verdicts and
  duplicated scores are refused and listed as not saved, and its "About you"
  page cannot record an answer (it lets the account through). Additive, so
  older clients are unaffected and the data format does not change. Then
  redeploy `powersync/sync-config.yaml`, which now names `feedback`; until
  it is deployed a verdict does not reach the account's other devices
- `20261113130000_agent_thread_usage.sql` — before shipping the client that
  syncs what a conversation cost: until it runs, that client's usage rows
  are refused and listed as not saved after every agent step. Additive. Then
  redeploy `powersync/sync-config.yaml`, which now names `agent_thread_usage`
- `20261113140000_profile_background_answers.sql` — any time; production
  already has it, run by hand when 0.9.0 shipped. Until it runs, 0.9.0's
  "About you" page records an answer and then says it could not. Server
  only; there is no local migration
- `20261129180000_clip_graph_v4.sql` — data format 4. Renames `heads` → `points` and
  `aim.point` → `aim.target`, converts `strobe.rate` → `strobe.hz`, converts
  jump curves to `mask`/`hold`, and migrates v3 `figure`+`laser` clips to v4
  `laser` point-streams (splitting multi-figure clips into `add` rows). Its
  contract marker names 0.9.0, so it runs in 0.10.0+ alongside
  `PROJECTION_VERSION = 4`: older builds are refused and told to update, and
  new builds clear their projection and download the v4 rows. Server only;
  there is no local migration
- `20261130200000_clip_graph_v5.sql` — data format 5. An aim
  opens round its rig (`spread`, `twist`, `centre`) and `base="away"` is gone:
  an aim with no direction gets the old default written in, and each `away`
  clip becomes a direction and a spread fitted on its own venue. The file
  holds those rows for the 39 `away` clips production had on 2026-11-30
  (fitted by a one-off script, since deleted); the migration stops at a
  saved `away` clip they do not name. Its contract
  marker names 0.10.0, so it runs in 0.11.0+ alongside
  `PROJECTION_VERSION = 5`: older builds are refused and told to update, and
  new builds clear their projection and download the v5 rows. Server only;
  there is no local migration
- `20261210120000_clip_node_places.sql` — data format 6. A graph's node may
  say where its card sits (`at`), which a format-5 build cannot read. It
  changes no row and runs with the release that raises `PROJECTION_VERSION`
  to 6: older builds are refused and told to update. Server only; there is
  no local migration
- `20261213120000_laser_projector_path.sql` — moves the one laser projector
  still patched under a file path to the built-in, which every build that
  reads format 6 knows. Run it before the release that loads fixtures from
  the library only, where that row would be a fixture with no definition.
  Server only; a device gets the row through sync

- `20261214220000_sync_upload_transaction.sql` — deploy before shipping the
  transaction uploader. Adds an authenticated, RLS-enforced RPC so dependent
  writes arrive atomically. Older clients continue using the table routes;
  a new client leaves uploads queued until the RPC is available. Server only;
  the local-only rejection archive has its own SQLite migration

- `20261215051000_graph_write_format.sql` — deploy before publishing the
  format 7 reader. Applies the active reader minimum to incoming clip,
  Perform and draft graphs. Server only. No row changes or format bump.
- `20261215062500_effect_controls.sql` — activate format 7 only after both
  stable and nightly publish format 7 readers. Deploy before shipping the
  Effect Controls editor. Server only. No row changes.

- `20261215120000_score_venue_check.sql` — any time after
  `20261112140000_scores_are_their_authors.sql`; no client depends on it and
  the sync rules do not change. Until it runs, an account can insert or move
  a score of its own into a venue it cannot open, and that venue's members
  receive it. After it, someone removed from a venue still reads and deletes
  the scores they left there; an edit to one that was still queued on their
  device is refused and listed as not saved. It also drops the sixteen
  `backup.*` snapshots older migrations took, which nothing reads; its
  contract marker names 0.10.0, long published, so the first release after
  the merge runs the drops. Server only; there is no local migration
- `20261216120000_data_choices.sql` — before the client that calls
  `data_choices`; an older client never asks and keeps uploading its chats. Whatever trains on scores or venues reads
  `data_choices.train_on_shows` first. Server only; nothing syncs it
- `20261217120000_problem_reports.sql` — before the client that has "Report a
  problem": until it runs, that client says a report was not sent. Server
  only; there is no local migration
- `20261218120000_venue_files.sql` — then redeploy
  `powersync/sync-config.yaml`, which names `venue_files`, before a client
  that imports files into a venue: until the migration runs, those rows are
  refused and listed as not saved. Additive. It makes the private
  `venue-files` bucket, whose limit is 256 MB a file. The project's own
  upload limit (Storage settings) also applies, so raise it to that first
- `20261218130000_free_placement.sql` — before the client with
  `SYNC_FORMAT = 8`, which uploads every `venue_nodes` row with the new
  `transform` column and is refused without it. The sync rules do not change:
  they select whole rows. No row changes and no format bump. The server
  refuses a placement by transform while `data_format()` is under 8, because
  a format 7 build's own table requires the sockets and cannot hold one. Enable
  these placements only after the reader cutover described above. An earlier format 8 nightly can
  read a light carrying other lights but leaves their fixture rows behind
  when it deletes the carrier.
- `20261219121000_optional_patch.sql` — any time before `data_format()` reaches
  9. The sync rules do not change and no row does. It lets a fixture have no
  universe and address, and refuses such a row while `data_format()` is under
  9, because builds of format 8 were published that cannot hold one. Format 9
  covers this change alone. Keep the minimum at 7 during the remaining venue
  migrations. Do not enable imports at 9 if they write newer fields.
- `20261219160000_venue_layers.sql` — before deploying the format 9 client,
  which uploads `sibling_order` with placement. The existing sync rules select
  whole rows. Layers, groups and ordered placements stay gated until the same
  reader cutover. Existing venues retain their node id order.
- `20261220040000_fixture_number.sql` — apply before the client includes
  `fixture_number` in fixture uploads. The nullable text column needs no
  backfill or sync rule change. Older readers ignore it. Only the dormant
  MVR importer assigns numbers. Keep imports disabled until both channels
  can read the complete venue and the separate server cutover has run.
  Test nightlies on a copy of the library. Older apps refuse a database
  with a newer SQLite migration even at the same sync format.
- `20261220041000_fixture_inversion.sql` — before the client that has
  `invert_pan` and `invert_tilt`, which uploads both with every new fixture
  and is refused without them. Additive: no row changes, no sync rule changes
  and no format bump. The server refuses a light with either set while
  `data_format()` is under 10, because published builds of format 7 to 9
  ignore them and would drive it the wrong way. Raise it to 10 only once
  both channels publish a client with `SYNC_FORMAT = 10`.
- `20261220042000_multipatch.sql` — after `20261220040000_fixture_number.sql`
  and before the client includes `multipatch_of` in fixture uploads: until it
  runs, every fixture upload from that client is refused. Additive, with no
  backfill, sync rule change or format bump. The server refuses a link while
  `data_format()` is under 10. Before raising it, publish a build with
  `SYNC_FORMAT = 10` to both stable and nightly. Enable MVR imports only
  after that, not at 9: one multipatch fixture would have its venue refused.
- `20261220043000_object_roles.sql` — before the client that uploads
  `venue_nodes` with `role` and `focus_id`, which is refused without them. The
  sync rules select whole rows and no row changes. A build of format 9 or
  older does not hold either column, so the server refuses a value in them
  while `data_format()` is under 10. To turn them on, publish a build with
  `SYNC_FORMAT = 10`, then raise `data_format()` in a separate migration. Until
  then an MVR with a truss, video screen or focus point imports on the device
  and does not upload.
- `20261220043100_focus_release_in_cascade.sql` — after
  `20261220043000_object_roles.sql` and before `data_format()` reaches 10.
  Without it, deleting what carries both a focus point and a light aimed at it
  is refused. Server only; there is no local migration.
- `20261220044000_geometry_links.sql` — before the client that has
  `venue_nodes.parent_geometry`, which it uploads with every placement and is
  refused without. The sync rules do not change and no row does. It lets a
  node hang from a named part of a fixture, and refuses such a row while
  `data_format()` is under 10, because builds of format 9 were published that
  do not know the column. To turn it on, publish a build with
  `SYNC_FORMAT = 10` to both stable and nightly, then raise `data_format()` to
  10 in a separate migration. Until then the server refuses the whole import
  of an MVR that hangs anything from a fixture's geometry (`ChildPosition`).
- `20261220045000_placed_models.sql` — before any shared model placements.
  This server-only trigger refuses the new `glb:<sha256>@…` spelling below
  format 10. No row or sync rule changes. Publish compatible readers on
  both channels before raising the minimum. Keep `RESIZE_MODELS` and MVR
  import off until a later release after older clients have disconnected.
  The agent's `venue.import_glb` uses a plain `glb:<sha256>` and the floor
  socket with `u`, `v`, `trim` and `roll`, which format 7 already accepts.
  Upright snaps use the same floor. Keep `MOUNT_MODELS` off until the
  post-cutover release that enables free placements. A persistent snap
  hangs the fixture from the model by a local transform.
- `20261220050100_dmx_blocks.sql` — after
  `20261220042000_multipatch.sql` and before deploying the client that uploads
  `dmx_blocks` with every patch, which is refused without it. The sync rules
  select whole rows. No row changes and no format bump. The server refuses a
  fixture patched by DMX break while `data_format()` is under 10: a format 9
  build may lack the column or leave the fixture dark. To turn it on, publish
  a build that drives one, with `SYNC_FORMAT = 10`, to both stable and
  nightly, then raise `data_format()` in a separate migration. Until then no
  migration may fill the column in. Before activating, test replay of queued
  fixture edits from older builds. A mode change without `dmx_blocks`
  can join a new mode to a previous mode's addresses. The format check
  sees the build replaying the edit. Refuse incompatible edits as a unit
  and verify the output skips any blocks whose widths disagree with the mode.
- `20261226230000_rows_name_their_venues.sql` — then redeploy
  `powersync/sync-config.yaml`, which filters by the `venue_id`,
  `private_to` and `venue_ids` it adds. The deploy replaces every bucket, so each device
  downloads its library again once. Older clients are unaffected: the columns
  are the server's, and no client reads or writes them. Server only; there is
  no local migration

`row_model.sql` drops the old sync schema first and builds the row model, so
the folder starts there and runs on a project that has been reset. On an
empty project run the first push by hand: the release would refuse the
unmarked drops in the oldest files, which predate the contract rule.

It creates `powersync_role` with a placeholder password. Set a real one and
keep it for the next step:

```sql
alter role powersync_role with password '<generated>';
```

## PowerSync Cloud

1. Create an instance in the same region as the Supabase project.
2. Connect it to the Supabase Postgres with `powersync_role`, its password and
   the `powersync` publication.
3. Client Auth: enable **Use Supabase Auth**.
4. Run `powersync deploy sync-config --directory=deploy/powersync` once;
   from then on every release deploys it.
5. Put the instance URL in `backend/src/config.rs` as `POWERSYNC_URL`.

`deploy/test-stack/run.py` checks a change to either file against
disposable containers.
