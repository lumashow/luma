-- A light may stand in the room without a DMX address: an imported rig has
-- lights its file gives none, or puts on channels another light has. Such a
-- row has a null `universe` and `address`, together, and is not pinned. Every
-- row keeps the address it has.
--
-- Format 8 was published before a build could read such a row: that build's
-- own table requires an address, so one row would stop its sync. Every build
-- of format 9 can read it. So the server refuses one until the data is at
-- format 9, whatever else that format turns out to be for.
--
-- Symmetric with backend/migrations/20261219121000_optional_patch.sql.

begin;

alter table public.fixtures alter column universe drop not null;
alter table public.fixtures alter column address drop not null;

alter table public.fixtures drop constraint if exists fixtures_address_whole;
alter table public.fixtures add constraint fixtures_address_whole check (
    (universe is null) = (address is null)
    and (address is not null or not address_pinned)
);

create or replace function public.require_readable_patch() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if new.address is null and public.data_format() < 9 then
        raise check_violation using message = 'A fixture without an address requires sync format 9';
    end if;
    return new;
end;
$$;

drop trigger if exists fixtures_readable_patch on public.fixtures;
create trigger fixtures_readable_patch before insert or update of universe, address on public.fixtures
for each row execute function public.require_readable_patch();

commit;

notify pgrst, 'reload schema';
