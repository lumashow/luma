-- A score is put only into a venue its author can open.
--
-- `scores_insert` and `scores_update` asked whose the row is and never where
-- it goes. Any account could insert a score of its own under a venue's id, or
-- move one there, and the sync rules sent it to every member of that venue.
-- Both now ask for the venue too. A score with no venue is private authoring
-- and stays as it was.
--
-- Someone who has left a venue, or was removed from it, keeps what they wrote
-- there: the select policy still reads their own scores, and they may delete
-- one (a delete is an update that sets `deleted_at`, so the update policy has
-- to let that through) or take it out of the venue. They cannot edit one in
-- place, bring a deleted one back, or add another: each of those is a write
-- the venue's members would receive. The exception is held to a score that is
-- already in that venue, read from the stored row, so flagging a score is not
-- a way to move it somewhere else.
--
-- Clips are not touched: `owns_score` still asks only whose the score is.
--
-- The `backup.*` tables are the snapshots older migrations took of the rows
-- they rewrote. No client ever read them, and the newest holds format 4 rows,
-- which no build after 0.10.0 reads. The schema stays for the next one.
--
-- Policies, one helper and the drops; the local schema does not change.
--
-- Idempotent.
--
-- contract: after 0.10.0

begin;

create or replace function public.score_is_in_venue(score_id text, venue_id text)
returns boolean
language sql
stable security definer
set search_path = public, pg_temp
as $$
    select exists (
        select 1 from public.scores s
        where s.id = score_id and s.uid = auth.uid()
          and s.venue_id = score_is_in_venue.venue_id
    );
$$;

revoke all on function public.score_is_in_venue(text, text) from public, anon;
grant execute on function public.score_is_in_venue(text, text) to authenticated;

drop policy if exists scores_insert on public.scores;
create policy scores_insert on public.scores
    for insert to authenticated
    with check (uid = auth.uid()
                and (venue_id is null or public.can_access_venue(venue_id)));

drop policy if exists scores_update on public.scores;
create policy scores_update on public.scores
    for update to authenticated
    using (uid = auth.uid())
    with check (uid = auth.uid()
                and (venue_id is null
                     or public.can_access_venue(venue_id)
                     or (deleted_at is not null
                         and public.score_is_in_venue(id, venue_id))));

drop table if exists backup.clips_pre_clip_graphs_20260929;
drop table if exists backup.drafts_pre_clip_graphs_20260929;
drop table if exists backup.clips_pre_laser_elements_20261025;
drop table if exists backup.drafts_pre_laser_elements_20261025;
drop table if exists backup.clips_pre_laser_figures_20261026;
drop table if exists backup.drafts_pre_laser_figures_20261026;
drop table if exists backup.clips_pre_group_references_20261110;
drop table if exists backup.perform_patterns_pre_group_references_20261110;
drop table if exists backup.perform_layouts_pre_group_references_20261110;
drop table if exists backup.drafts_pre_group_references_20261110;
drop table if exists backup.clips_pre_v4_20261129;
drop table if exists backup.perform_patterns_pre_v4_20261129;
drop table if exists backup.drafts_pre_v4_20261129;
drop table if exists backup.clips_pre_v5_20261130;
drop table if exists backup.perform_patterns_pre_v5_20261130;
drop table if exists backup.drafts_pre_v5_20261130;

commit;

notify pgrst, 'reload schema';
