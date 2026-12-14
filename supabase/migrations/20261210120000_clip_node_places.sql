-- A clip graph's node may now say where the graph editor placed its card:
-- `at`, an `[x, y]` in canvas points, kept in `clips.graph_json`,
-- `perform_patterns.graph_json` and each clip inside `drafts.base_json` and
-- `drafts.state_json`. A node without one is placed as before, so no stored
-- graph changes.
--
-- A build before this reads a node with a field it does not know as no graph
-- at all, so this is format 6: a build that reads format 5 is refused and
-- told to update, and the build that ships with this clears its copy and
-- downloads again (`PROJECTION_VERSION = 6`).

create or replace function public.data_format() returns integer
language sql
stable
set search_path = ''
as $$ select 6 $$;
