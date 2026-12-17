-- What an account lets Luma do with what it makes: one row per account, and
-- an account without one has chosen nothing, which is yes to both.
--
--   sync_chats      Whether the agent conversations the account starts
--                   sync. An app that reads `false` keeps the conversations
--                   started on it out of its uploads, for good
--                   (backend/src/sync/chats.rs), so this is each device's to
--                   follow. The server refuses nothing: a conversation it
--                   already has goes on syncing.
--   train_on_shows  Whether the account's scores and venues may be used to
--                   train models. Whatever reads `scores`, `clips` or a
--                   venue's rows for training leaves out every row whose
--                   `uid` holds `false` here. Uploaded audio is not part of
--                   this choice.
--
-- The row is reached only through the function below, so an account reads
-- and writes its own and nobody else's.
--
-- Server only: nothing here syncs, so there is no sync rule and no table of
-- this name on a device.

begin;

create table public.data_choices (
    uid uuid primary key references auth.users (id) on delete cascade,
    sync_chats boolean not null default true,
    train_on_shows boolean not null default true,
    updated_at timestamptz not null default now()
);

alter table public.data_choices enable row level security;
revoke all on public.data_choices from anon, public, authenticated;

-- Record what the caller changes and return what its account now holds. A
-- null leaves that choice as it is, so a call with neither only reads, and
-- a device changing one cannot undo the other with a value it read earlier.
create function public.data_choices (
    sync_chats boolean default null,
    train_on_shows boolean default null
) returns jsonb
language sql
volatile
security definer
set search_path = ''
as $$
    insert into public.data_choices as held (uid, sync_chats, train_on_shows)
    select auth.uid(), coalesce($1, true), coalesce($2, true)
    where $1 is not null or $2 is not null
    on conflict (uid) do update
        set sync_chats = coalesce($1, held.sync_chats),
            train_on_shows = coalesce($2, held.train_on_shows),
            updated_at = now();
    select jsonb_build_object(
        'sync_chats', coalesce(bool_and(held.sync_chats), true),
        'train_on_shows', coalesce(bool_and(held.train_on_shows), true))
    from public.data_choices held
    where held.uid = auth.uid();
$$;

revoke all on function public.data_choices (boolean, boolean) from public, anon;
grant execute on function public.data_choices (boolean, boolean) to authenticated;

notify pgrst, 'reload schema';

commit;
