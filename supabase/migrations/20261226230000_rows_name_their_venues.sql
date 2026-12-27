-- Every synced row names whom it is synced with.
--
-- PowerSync makes one bucket for each value a sync rule filters by, and stops
-- syncing an account that needs more than 1000. A clip was filtered by its
-- score and a track by its id, so an account needed one for every score and
-- track in its venues, and importing a big library into a venue cut its
-- members off. With the venue on the row, an account needs one per venue.
--
--   clips.venue_id         the venue of its score
--   clips.private_to       who owns its score, when that is in no venue
--   tracks.venue_ids       every venue with a live score of the track
--   <analysis>.venue_ids   its track's
--
-- A row whose parent is deleted names nobody: a device that is sent a row
-- without its parent cannot apply the download, and hears nothing more.
--
-- Only the server writes them. A trigger works each out from the rows it
-- follows on every write, whatever the write said, so a client can neither
-- set one nor put its rows in a venue it cannot open. No client reads them.

begin;

alter table public.clips add column venue_id text, add column private_to uuid;
alter table public.tracks add column venue_ids text[] not null default '{}';
-- A track finds its analysis by its id. This is the one such table indexed
-- for live rows alone, and each track would read all of it.
create index track_beat_validations_track on public.track_beat_validations (track_id);

-- ---------------------------------------------------------------------------
-- A change to these columns follows another row's change. It is not an edit:
-- it makes no history, and a row that is written once may still take it.
-- ---------------------------------------------------------------------------

create or replace function public.record_history() returns trigger
language plpgsql
security definer
set search_path = public, pg_temp
as $$
declare
    before_row jsonb;
    after_row jsonb;
    headers json := nullif(current_setting('request.headers', true), '')::json;
    claimed text;
    scope text;
    venue text;
    -- What the server copies onto a row from the rows it follows.
    followed constant text[] := case tg_table_name
        when 'clips' then array['venue_id', 'private_to'] else array['venue_ids'] end;
begin
    if tg_op <> 'INSERT' then
        before_row := to_jsonb(old) - followed;
    end if;
    if tg_op <> 'DELETE' then
        after_row := to_jsonb(new) - followed;
    end if;
    -- The touch of `updated_at` alone, or an upsert that re-sends the row
    -- as it is, is not an edit.
    if tg_op = 'UPDATE' and before_row - 'updated_at' = after_row - 'updated_at' then
        return null;
    end if;

    claimed := left(nullif(headers ->> 'x-luma-actor', ''), 200);
    if claimed like 'user:%' then
        claimed := null;
    end if;
    scope := coalesce(after_row, before_row) ->> tg_argv[0];
    perform pg_advisory_xact_lock(hashtextextended('luma.history:' || coalesce(scope, ''), 0));

    -- The venue a score's groups are read in. A feedback entry is in a
    -- score's scope too, and says nothing about the venue.
    if tg_table_name = 'scores' then
        venue := coalesce(after_row, before_row) ->> 'venue_id';
    elsif tg_table_name = 'clips' then
        select score.venue_id into venue from public.scores score where score.id = scope;
    end if;

    insert into public.history (
        uid, table_name, row_id, op, before, after, actor, actor_type,
        thread_id, message_id, change_group_id, scope_id, schema_version,
        client_build, venue_seq)
    values (
        -- Outside a request there is no caller; the row's owner stands in.
        coalesce(auth.uid(), (coalesce(after_row, before_row) ->> 'uid')::uuid),
        tg_table_name,
        coalesce(after_row, before_row) ->> 'id',
        lower(tg_op),
        before_row,
        after_row,
        coalesce(claimed, 'user:' || auth.uid()::text, current_user::text),
        case
            when claimed like 'migration:%' then 'migration'
            when claimed like 'app:%' then 'app'
            when claimed is not null then 'agent'
            when auth.uid() is not null then 'person'
            else 'admin'
        end,
        nullif(headers ->> 'x-luma-thread', ''),
        nullif(headers ->> 'x-luma-message', ''),
        -- Changes made together. A client names the group; without one, the
        -- transaction is the group.
        coalesce(nullif(headers ->> 'x-luma-group', ''), 'tx:' || txid_current()::text),
        scope,
        public.data_format(),
        left(nullif(headers ->> 'x-luma-build', ''), 100),
        (select max(entry.seq) from public.history entry where entry.scope_id = venue)
    );
    return null;
end;
$$;

create or replace function public.keep_written() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if nullif(current_setting('request.headers', true), '') is not null
       and to_jsonb(new) - array['deleted_at', 'deleted_by', 'updated_at', 'venue_ids']
           is distinct from to_jsonb(old) - array['deleted_at', 'deleted_by', 'updated_at', 'venue_ids']
    then
        raise exception '% rows are written once and not edited', tg_table_name
            using errcode = '42501';
    end if;
    return new;
end
$$;

-- ---------------------------------------------------------------------------
-- Whom a row is for.
--
-- A parent that changes finds the children that are there and waits for any
-- being written, so those need no more. One that is new to it holds it first,
-- or each would miss the other's change.
-- ---------------------------------------------------------------------------

create function public.clip_follows_score() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
begin
    if tg_op = 'INSERT' or new.score_id <> old.score_id then
        perform 1 from public.scores score where score.id = new.score_id for no key update;
    end if;
    select score.venue_id, case when score.venue_id is null then score.uid end
    into new.venue_id, new.private_to
    from public.scores score
    where score.id = new.score_id and score.deleted_at is null;
    return new;
end
$$;

create function public.track_follows_scores() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
begin
    new.venue_ids := array(
        select distinct score.venue_id from public.scores score
        where score.track_id = new.id
          and new.deleted_at is null
          and score.venue_id is not null
          and score.deleted_at is null
        order by score.venue_id);
    return new;
end
$$;

create function public.analysis_follows_track() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
begin
    if tg_op = 'INSERT' or new.track_id <> old.track_id then
        perform 1 from public.tracks track where track.id = new.track_id for no key update;
    end if;
    new.venue_ids := coalesce(
        (select track.venue_ids from public.tracks track where track.id = new.track_id), '{}');
    return new;
end
$$;

-- ---------------------------------------------------------------------------
-- A row that is followed passes its change on. A transaction may write a
-- child before its parent, so a parent's insert passes one on too.
-- ---------------------------------------------------------------------------

create function public.score_leads() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
declare
    followed text;
begin
    if tg_op <> 'DELETE' then
        -- Each clip's own trigger reads what it now is.
        update public.clips set venue_id = venue_id
        where score_id = new.id
          and (venue_id, private_to) is distinct from (
              case when new.deleted_at is null then new.venue_id end,
              case when new.deleted_at is null and new.venue_id is null then new.uid end);
    end if;
    for followed in
        select distinct id from unnest(array[
            case when tg_op <> 'INSERT' then old.track_id end,
            case when tg_op <> 'DELETE' then new.track_id end]) as id
        where id is not null order by id
    loop
        -- The track's own trigger reads its scores once this holds the row,
        -- so of two scores added at once the later sees both.
        update public.tracks set venue_ids = venue_ids where id = followed;
    end loop;
    return null;
end
$$;

create function public.track_leads() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
declare
    analysis text;
begin
    foreach analysis in array array[
        'track_beats', 'track_roots', 'track_stems', 'track_drum_onsets',
        'track_bar_classifications', 'track_genres', 'track_beat_validations']
    loop
        execute format(
            'update public.%I set venue_ids = $1 where track_id = $2 and venue_ids <> $1', analysis)
        using new.venue_ids, new.id;
    end loop;
    return null;
end
$$;

revoke all on function
    public.clip_follows_score(), public.track_follows_scores(), public.analysis_follows_track(),
    public.score_leads(), public.track_leads()
from public, anon, authenticated;

create trigger clips_venue before insert or update on public.clips
    for each row execute function public.clip_follows_score();
create trigger tracks_venues before insert or update on public.tracks
    for each row execute function public.track_follows_scores();

do $$
declare
    analysis text;
begin
    foreach analysis in array array[
        'track_beats', 'track_roots', 'track_stems', 'track_drum_onsets',
        'track_bar_classifications', 'track_genres', 'track_beat_validations']
    loop
        execute format(
            'alter table public.%I add column venue_ids text[] not null default ''{}''', analysis);
        execute format(
            'create trigger %I before insert or update on public.%I
                 for each row execute function public.analysis_follows_track()',
            analysis || '_venues', analysis);
    end loop;
end
$$;

create trigger scores_lead_new after insert or delete on public.scores
    for each row execute function public.score_leads();
create trigger scores_lead after update on public.scores
    for each row
    when ((old.uid, old.track_id, old.venue_id, old.deleted_at)
          is distinct from (new.uid, new.track_id, new.venue_id, new.deleted_at))
    execute function public.score_leads();
create trigger tracks_lead_new after insert on public.tracks
    for each row when (new.venue_ids <> '{}') execute function public.track_leads();
create trigger tracks_lead after update on public.tracks
    for each row when (old.venue_ids <> new.venue_ids) execute function public.track_leads();

-- ---------------------------------------------------------------------------
-- The rows already here.
-- ---------------------------------------------------------------------------

update public.tracks set venue_ids = venue_ids;
update public.clips set venue_id = venue_id;

notify pgrst, 'reload schema';

commit;
