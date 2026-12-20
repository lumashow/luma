-- A node held by a transform may be held by a part of its parent instead of by
-- the parent itself: `parent_geometry` is the geometry of the parent's GDTF
-- that `transform` is measured from, named as an MVR's `ChildPosition` names
-- it. Every row keeps the placement it has, and the policies, the history and
-- the flags on the table cover the new column as they do the others.
--
-- A build that reads format 9 does not know the column: it would measure the
-- transform from the parent itself, and move the node by that. So the server
-- refuses one until the data is at format 10, which a later migration raises
-- once both channels publish a build that reads it.
--
-- Symmetric with backend/migrations/20261220044000_geometry_links.sql.
begin;

alter table public.venue_nodes add column parent_geometry text
    check (parent_geometry is null or (parent_geometry <> '' and transform is not null));

create or replace function public.require_readable_geometry_link() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if new.parent_geometry is not null and public.data_format() < 10 then
        raise check_violation using message = 'A placement on a part of a fixture requires sync format 10';
    end if;
    return new;
end;
$$;

create trigger venue_nodes_readable_geometry_link
before insert or update of parent_geometry on public.venue_nodes
for each row execute function public.require_readable_geometry_link();

commit;

notify pgrst, 'reload schema';
