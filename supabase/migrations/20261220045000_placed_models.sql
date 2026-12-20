-- A piece may draw one of its venue's models stretched, sheared or mirrored.
-- How it does follows the file in `catalog_ref`, `glb:<sha256>@` and twelve
-- numbers (`luma_scene::asset::Placement`), so every piece that draws a file
-- shares it.
--
-- A build that reads format 9 or less does not know the spelling. It keeps the
-- row and draws nothing for it, so the server refuses one until the data is at
-- format 10. A model drawn as it is keeps the spelling it has, and every build
-- from format 7 on can still write it.
--
-- Server only: the column stays text, and a device takes what the server
-- admitted.

begin;

create or replace function public.require_readable_geometry() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if new.catalog_ref like 'glb:%@%' and public.data_format() < 10 then
        raise check_violation using message = 'A model placed by a matrix requires sync format 10';
    end if;
    return new;
end;
$$;

drop trigger if exists venue_nodes_readable_geometry on public.venue_nodes;
create trigger venue_nodes_readable_geometry before insert or update of catalog_ref on public.venue_nodes
for each row execute function public.require_readable_geometry();

commit;

notify pgrst, 'reload schema';
