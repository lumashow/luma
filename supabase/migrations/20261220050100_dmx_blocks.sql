-- A fixture may have an address for each of its DMX breaks.
--
-- Its whole patch is then in `dmx_blocks`, and `universe` and `address` are
-- NULL: a row has one address, or blocks, or neither, and never two answers.
-- Each block is `[break, universe, address, channels]`, with breaks numbered
-- from 0 as in MVR and ascending. A fixture whose whole mode is break 0 keeps
-- the plain address, which is what older builds read. `num_channels` is what
-- the mode takes over all its breaks, and a pin is on the whole patch.
--
-- Builds before format 10 cannot drive such a fixture, so the server refuses
-- one until the data is at format 10. No row changes, and none may be filled
-- in here: a build without the column would drop the value and, once updated,
-- still not have it.
--
-- Symmetric with backend/migrations/20261220050100_dmx_blocks.sql.

begin;

alter table public.fixtures add column if not exists dmx_blocks text;

-- Compact JSON only, which is what keeps every cast below from failing.
create or replace function public.valid_dmx_blocks(blocks text, width bigint) returns boolean
language sql
immutable
set search_path = ''
as $$
    with block as (
        select ord, (value ->> 0)::bigint as number, (value ->> 1)::bigint as universe,
               (value ->> 2)::bigint as address, (value ->> 3)::bigint as channels
        from jsonb_array_elements(
            case when blocks ~ '^\[\[\d{1,10}(,\d{1,10}){3}\](,\[\d{1,10}(,\d{1,10}){3}\])*\]$'
                 then blocks::jsonb else '[]'::jsonb end
        ) with ordinality as item (value, ord)
    )
    select count(*) between 1 and 64
       and bool_and(number <= 4294967295 and universe <= 65535 and address >= 1
                    and channels >= 1 and address + channels - 1 <= 512)
       and sum(channels) <= width
       and not (count(*) = 1 and min(number) = 0 and min(channels) = width)
       and not exists (
           select 1 from block a join block b on a.ord < b.ord
           where a.number >= b.number
              or (a.universe = b.universe and a.address < b.address + b.channels
                  and b.address < a.address + a.channels))
    from block;
$$;

-- `is true`, because a check passes on null.
alter table public.fixtures drop constraint if exists fixtures_address_whole;
alter table public.fixtures add constraint fixtures_address_whole check (
    (universe is null) = (address is null)
    and (address is null or dmx_blocks is null)
    and (address is not null or dmx_blocks is not null or not address_pinned)
    and (dmx_blocks is null or public.valid_dmx_blocks(dmx_blocks, num_channels) is true)
);

create or replace function public.require_readable_dmx_blocks() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if new.dmx_blocks is not null and public.data_format() < 10 then
        raise check_violation using message = 'A fixture patched by DMX break requires sync format 10';
    end if;
    return new;
end;
$$;

drop trigger if exists fixtures_readable_dmx_blocks on public.fixtures;
create trigger fixtures_readable_dmx_blocks before insert or update of dmx_blocks on public.fixtures
for each row execute function public.require_readable_dmx_blocks();

commit;

notify pgrst, 'reload schema';
