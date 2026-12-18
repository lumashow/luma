-- A file a venue owns: a mesh, a texture, an imported GDTF or MVR. The row
-- names it by the SHA-256 of its bytes, and the bytes are one object in the
-- private `venue-files` bucket, at `<venue>/<sha256>`.
--
-- A row's id is `<venue>:<sha256>`, so a venue holds a file once and two
-- people importing the same one offline write the same row. A file never
-- changes: other bytes are another file.
--
-- A row arrives before its bytes do. `storage_path` is null until the device
-- that holds them has uploaded them, so a path names an object that is there.
--
-- Venue content: the owner and every member may read and add files, and a
-- row outlives the account that wrote it. Storage asks the same question of
-- the object: its venue's people, while the row is live. There is no policy
-- to update or delete an object, because an object never changes and a
-- deleted row can be brought back.
--
-- Additive: the data format does not change, and a client that predates the
-- table ignores it.
--
-- Symmetric with backend/migrations/20261218120000_venue_files.sql.
--
-- Order: apply this file, redeploy `deploy/powersync/sync-config.yaml`, which
-- now names the table, then ship the client that syncs it.

begin;

create table public.venue_files (
    id text primary key,
    uid uuid not null default auth.uid() references auth.users (id),
    venue_id text not null references public.venues (id) on delete cascade deferrable initially deferred,
    sha256 text not null check (sha256 ~ '^[0-9a-f]{64}$'),
    -- The bucket's limit below, and the app's `MAX_FILE_BYTES`.
    byte_size bigint not null check (byte_size between 1 and 268435456),
    -- What the file was called where it came from. Shown, never a path.
    name text not null check (char_length(name) between 1 and 255),
    media_type text not null check (char_length(media_type) between 1 and 127),
    storage_path text,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    deleted_at timestamptz,
    deleted_by uuid,
    -- The venue's id is a segment of an object name and of a local path.
    check (venue_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    check (id = venue_id || ':' || sha256),
    check (storage_path = 'venue-files/' || venue_id || '/' || sha256)
);

create index venue_files_venue_idx on public.venue_files (venue_id);

create view public.venue_files_live with (security_invoker = true) as
    select * from public.venue_files where deleted_at is null;
revoke all on public.venue_files_live from public, anon, authenticated;

alter table public.venue_files enable row level security;
revoke all on public.venue_files from anon, public;
grant select, insert, update on public.venue_files to authenticated;
grant select on public.venue_files to powersync_role;

create policy venue_files_select on public.venue_files for select to authenticated
    using (public.can_access_venue(venue_id));
create policy venue_files_insert on public.venue_files for insert to authenticated
    with check (uid = auth.uid() and public.can_access_venue(venue_id));
create policy venue_files_update on public.venue_files for update to authenticated
    using (public.can_access_venue(venue_id))
    with check (public.can_access_venue(venue_id));

-- The first import stands. A second one of the same file, by anyone, writes
-- the same id, and must not take the row over or forget where its bytes are.
-- What may change is whether the bytes are uploaded, and whether the row is
-- deleted.
create function public.keep_venue_file() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if nullif(current_setting('request.headers', true), '') is null then
        return new;
    end if;
    if new.id is distinct from old.id then
        raise exception 'a venue file does not change; import the other one'
            using errcode = '42501';
    end if;
    new.uid := old.uid;
    new.byte_size := old.byte_size;
    new.name := old.name;
    new.media_type := old.media_type;
    new.created_at := old.created_at;
    new.storage_path := coalesce(old.storage_path, new.storage_path);
    return new;
end
$$;

create trigger venue_files_keep_flag before update on public.venue_files
    for each row execute function public.keep_flag();
create trigger venue_files_keep_written before update on public.venue_files
    for each row execute function public.keep_venue_file();
create trigger venue_files_flag_children
    after update of deleted_at on public.venue_files
    for each row execute function public.flag_children();
create trigger venue_files_live_parents
    before insert or update on public.venue_files
    for each row execute function public.live_parents();
create trigger venue_files_client_format
    before insert or update or delete on public.venue_files
    for each statement execute function public.require_current_client();
create trigger venue_files_history
    after insert or update or delete on public.venue_files
    for each row execute function public.record_history('venue_id');

alter publication powersync add table public.venue_files;

-- ---------------------------------------------------------------------------
-- The bytes.
-- ---------------------------------------------------------------------------

insert into storage.buckets (id, name, public, file_size_limit)
values ('venue-files', 'venue-files', false, 268435456)
on conflict (id) do nothing;

-- Whether the caller may put or fetch the object `<venue>/<sha256>`: a live
-- row names it and they can open its venue.
create function public.can_access_venue_file(object_name text)
returns boolean
language sql
stable security definer
set search_path = ''
as $$
    select exists (
        select 1 from public.venue_files_live file
        where file.id = split_part(object_name, '/', 1) || ':' || split_part(object_name, '/', 2)
          and object_name = file.venue_id || '/' || file.sha256
          and public.can_access_venue(file.venue_id)
    );
$$;
revoke all on function public.can_access_venue_file(text) from public, anon;
grant execute on function public.can_access_venue_file(text) to authenticated;

create policy venue_files_object_insert on storage.objects for insert to authenticated
    with check (bucket_id = 'venue-files' and public.can_access_venue_file(name));
create policy venue_files_object_select on storage.objects for select to authenticated
    using (bucket_id = 'venue-files' and public.can_access_venue_file(name));

notify pgrst, 'reload schema';

commit;
