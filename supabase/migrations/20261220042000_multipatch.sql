-- The fixture whose console number a light goes by. No foreign key: a link
-- outlives the fixture it names, and rows arrive in any order.
--
-- Builds up to format 9 do not know the column and would lose the link when
-- they copy or restore the light, so the server refuses one until then.
--
-- Symmetric with backend/migrations/20261220042000_multipatch.sql.
begin;

alter table public.fixtures add column if not exists multipatch_of text;

create or replace function public.require_readable_multipatch() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if new.multipatch_of is not null and public.data_format() < 10 then
        raise check_violation using message = 'A multipatch link requires sync format 10';
    end if;
    return new;
end;
$$;

drop trigger if exists fixtures_readable_multipatch on public.fixtures;
create trigger fixtures_readable_multipatch before insert or update of multipatch_of on public.fixtures
for each row execute function public.require_readable_multipatch();

commit;

notify pgrst, 'reload schema';
