-- Kind and order belong to the venue tree. Existing clients neither
-- recognise the new frame kinds nor retain order when moving a node.
begin;

alter table public.venue_nodes add column sibling_order bigint
    check (sibling_order is null or (parent_id is not null and sibling_order between 0 and 4294967295)),
    add constraint venue_nodes_frame check (
        kind not in ('layer', 'group') or (transform is not null and catalog_ref is null)
    );

create or replace function public.require_readable_hierarchy() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if (new.kind in ('layer', 'group') or new.sibling_order is not null)
        and public.data_format() < 9 then
        raise check_violation using message = 'An ordered placement, layer or group requires sync format 9';
    end if;
    if new.kind = 'layer' and not exists (
        select 1 from public.venue_nodes
        where id = new.parent_id and venue_id = new.venue_id and kind = 'venue' and deleted_at is null
    ) then
        raise check_violation using message = 'A layer belongs directly to its venue';
    end if;
    return new;
end;
$$;

create trigger venue_nodes_readable_hierarchy
before insert or update of kind, parent_id, venue_id, sibling_order on public.venue_nodes
for each row execute function public.require_readable_hierarchy();

commit;

notify pgrst, 'reload schema';
