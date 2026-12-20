-- A light whose pan or tilt motor runs against its definition is sent that
-- channel's DMX inverted.
--
-- Builds of format 9 were published that ignore these columns, and would
-- drive such a light the wrong way. So the server refuses a set flag until
-- the data is at format 10, which those builds cannot open.
--
-- Symmetric with backend/migrations/20261220041000_fixture_inversion.sql.

begin;

alter table public.fixtures
    add column if not exists invert_pan boolean not null default false,
    add column if not exists invert_tilt boolean not null default false;

create or replace function public.require_readable_inversion() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if (new.invert_pan or new.invert_tilt) and public.data_format() < 10 then
        raise check_violation using message = 'A fixture with inverted pan or tilt requires sync format 10';
    end if;
    return new;
end;
$$;

create or replace trigger fixtures_readable_inversion
before insert or update of invert_pan, invert_tilt on public.fixtures
for each row execute function public.require_readable_inversion();

commit;

notify pgrst, 'reload schema';
