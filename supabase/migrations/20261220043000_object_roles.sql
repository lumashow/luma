-- What an object is for, and the focus point a light is aimed at. Builds of
-- format 9 and older would drop both, so they wait for format 10.
--
-- `focus_id` has no foreign key on purpose: `flag_children` deletes whatever
-- references a deleted row, and a light outlives its focus point. The two
-- triggers below keep the link instead: it is only ever to a live focus point
-- of the same venue.
--
-- Symmetric with backend/migrations/20261220043000_object_roles.sql.
begin;

alter table public.venue_nodes
    add column role text,
    add column focus_id text,
    add constraint venue_nodes_role check (
        role is null or (kind = 'piece' and role in ('truss', 'video_screen', 'focus_point'))
    ),
    add constraint venue_nodes_focus check (focus_id is null or kind = 'fixture');

create index venue_nodes_focus_idx on public.venue_nodes (focus_id) where focus_id is not null;

create function public.require_focus_point() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if (new.role is not null or new.focus_id is not null) and public.data_format() < 10 then
        raise check_violation using message = 'An object role or focus requires sync format 10';
    end if;
    if new.focus_id is not null and new.deleted_at is null then
        -- Locked, so that it is not deleted while this link is written.
        perform 1 from public.venue_nodes
        where id = new.focus_id and venue_id = new.venue_id
          and role = 'focus_point' and deleted_at is null
        for share;
        if not found then
            raise foreign_key_violation using message = 'A light is aimed at a focus point of its venue';
        end if;
    end if;
    return new;
end;
$$;

create trigger venue_nodes_focus_point
before insert or update of role, focus_id, venue_id on public.venue_nodes
for each row execute function public.require_focus_point();

create function public.release_focus() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
begin
    update public.venue_nodes set focus_id = null
    where focus_id = new.id and deleted_at is null;
    return null;
end;
$$;
revoke all on function public.release_focus() from public, anon, authenticated;

create trigger venue_nodes_release_focus
after update of role, venue_id, deleted_at on public.venue_nodes
for each row
when (old.role = 'focus_point' and old.deleted_at is null
      and (new.deleted_at is not null or new.role is distinct from old.role
           or new.venue_id <> old.venue_id))
execute function public.release_focus();

commit;

notify pgrst, 'reload schema';
