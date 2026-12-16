-- What an account lets Luma do with what it makes: one row per account, and
-- an account without one has chosen nothing, which is yes to both.
--
--   sync_chats      Whether the account's agent conversations sync. An app
--                   that reads `false` keeps the conversations written on it
--                   out of its uploads (backend/src/sync/chats.rs), so this
--                   is each device's to follow. The server refuses nothing: a
--                   chat row it dropped would be missing under the rows that
--                   hang off it once syncing came back, and a device refuses
--                   a download with a parent missing.
--   train_on_shows  Whether the account's scores and venues may be used to
--                   train models. Whatever reads `scores`, `clips` or a
--                   venue's rows for training leaves out every row whose
--                   `uid` holds `false` here. Uploaded audio is not part of
--                   this choice.
--
-- The row is reached only through the two functions below, so an account
-- reads and writes its own and nobody else's.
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

-- What the caller has chosen.
create function public.data_choices () returns jsonb
language sql
stable
security definer
set search_path = ''
as $$
    select jsonb_build_object(
        'sync_chats', coalesce(bool_and(held.sync_chats), true),
        'train_on_shows', coalesce(bool_and(held.train_on_shows), true))
    from public.data_choices held
    where held.uid = auth.uid();
$$;

-- Record the caller's choices and return what it now holds. A null leaves
-- that choice as it is, so a device changing one cannot undo the other with
-- a value it read before another device changed it.
create function public.set_data_choices (
    sync_chats boolean default null,
    train_on_shows boolean default null
) returns jsonb
language sql
volatile
security definer
set search_path = ''
as $$
    insert into public.data_choices as held (uid, sync_chats, train_on_shows)
    values (auth.uid(), coalesce($1, true), coalesce($2, true))
    on conflict (uid) do update
        set sync_chats = coalesce($1, held.sync_chats),
            train_on_shows = coalesce($2, held.train_on_shows),
            updated_at = now();
    select public.data_choices();
$$;

revoke all on function public.data_choices (), public.set_data_choices (boolean, boolean)
    from public, anon;
grant execute on function public.data_choices (), public.set_data_choices (boolean, boolean)
    to authenticated;

notify pgrst, 'reload schema';

commit;
