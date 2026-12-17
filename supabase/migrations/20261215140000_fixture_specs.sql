-- A fixture a venue wrote for itself: one `luma-fixture/0` spec, the same
-- document the fixture library ships one of per fixture. A patch row names it
-- as `custom:<id>` in `fixture_path`, so everyone the venue syncs to can draw
-- and drive it without it being in their library.
--
-- Venue content: the owner and every member may read and write, the policy
-- `fixtures` has, and a row outlives the account that wrote it.
--
-- A client that predates the table ignores it, and reads a fixture patched
-- from one of its rows as it reads a fixture newer than its library: one it
-- cannot draw.
--
-- Additive: the data format does not change.
--
-- Symmetric with backend/migrations/20261215140000_fixture_specs.sql.
--
-- Order: apply this file, redeploy `deploy/powersync/sync-config.yaml`, which
-- now names the table, then ship the client that syncs it.

begin;

create table public.fixture_specs (
    id text primary key,
    uid uuid not null default auth.uid() references auth.users (id),
    venue_id text not null references public.venues (id) on delete cascade deferrable initially deferred,
    -- What the app saves; its biggest shipped spec is 66 KB.
    spec text not null check (octet_length(spec) <= 524288),
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    deleted_at timestamptz,
    deleted_by uuid
);

create index fixture_specs_venue_idx on public.fixture_specs (venue_id);

create view public.fixture_specs_live with (security_invoker = true) as
    select * from public.fixture_specs where deleted_at is null;
revoke all on public.fixture_specs_live from public, anon, authenticated;

alter table public.fixture_specs enable row level security;
revoke all on public.fixture_specs from anon, public;
grant select, insert, update on public.fixture_specs to authenticated;
grant select on public.fixture_specs to powersync_role;

create policy fixture_specs_select on public.fixture_specs for select to authenticated
    using (public.can_access_venue(venue_id));
create policy fixture_specs_insert on public.fixture_specs for insert to authenticated
    with check (public.can_access_venue(venue_id));
create policy fixture_specs_update on public.fixture_specs for update to authenticated
    using (public.can_access_venue(venue_id))
    with check (public.can_access_venue(venue_id));

create trigger fixture_specs_keep_flag before update on public.fixture_specs
    for each row execute function public.keep_flag();
create trigger fixture_specs_flag_children
    after update of deleted_at on public.fixture_specs
    for each row execute function public.flag_children();
create trigger fixture_specs_live_parents
    before insert or update on public.fixture_specs
    for each row execute function public.live_parents();
create trigger fixture_specs_client_format
    before insert or update or delete on public.fixture_specs
    for each statement execute function public.require_current_client();
create trigger fixture_specs_history
    after insert or update or delete on public.fixture_specs
    for each row execute function public.record_history('venue_id');

alter publication powersync add table public.fixture_specs;

notify pgrst, 'reload schema';

commit;
