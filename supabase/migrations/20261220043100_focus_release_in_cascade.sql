-- A delete flags a parent before what hangs on it. A focus point that goes
-- with it released its lights in between, and `live_parents` refused the
-- write to a light whose own parent was flagged already: the whole delete
-- failed. Such a light is about to be flagged too, so it is left as it is.
--
-- Server only; the local schema does not change.
begin;

create or replace function public.release_focus() returns trigger
language plpgsql
security definer
set search_path = ''
as $$
begin
    update public.venue_nodes light set focus_id = null
    where light.focus_id = new.id and light.deleted_at is null
      and not exists (
          select 1 from public.venue_nodes parent
          where parent.id = light.parent_id and parent.deleted_at is not null
      );
    return null;
end;
$$;

commit;

notify pgrst, 'reload schema';
