-- A node may hang on its parent by a transform instead of by a socket: a
-- piece or a light of an imported rig stands exactly where its file says,
-- and a piece with no sockets has a place at all.
--
-- `transform` is a JSON array as text, `[x, y, z, qx, qy, qz, qw]`: metres
-- and a unit quaternion in the parent's frame
-- (`luma_scene::venue::LocalTransform`). One column, so two devices moving the
-- same node end on one of the two places. A node is placed by a socket pair
-- and a roll or by a transform, never both. Every row keeps the placement it
-- has, and the policies, the history and the flags on the table cover the new
-- column as they do the others.
--
-- A build that reads format 7 cannot hold such a row: its own table requires
-- the sockets. So the server refuses one until the data is at format 8, which
-- a later migration raises once both channels publish a build that reads it.
--
-- Symmetric with backend/migrations/20261218130000_free_placement.sql.

begin;

alter table public.venue_nodes add column if not exists transform text;

alter table public.venue_nodes drop constraint if exists venue_nodes_placed;
alter table public.venue_nodes add constraint venue_nodes_placed check (
    case when kind = 'venue'
         then parent_id is null and my_socket is null
              and their_socket is null and roll is null and transform is null
         when transform is null
         then parent_id is not null and my_socket is not null
              and their_socket is not null and roll is not null
         else parent_id is not null and my_socket is null
              and their_socket is null and roll is null
    end
);

-- Seven numbers, less than 1000 km from the parent, with a rotation that is
-- one. `is true`, because a check passes on null.
alter table public.venue_nodes drop constraint if exists venue_nodes_transform;
alter table public.venue_nodes add constraint venue_nodes_transform check (
    transform is null or (
        case when jsonb_typeof(transform::jsonb) = 'array'
                  and jsonb_path_query_array(transform::jsonb, 'strict $[*].type()')
                      = '["number","number","number","number","number","number","number"]'::jsonb
             then abs((transform::jsonb ->> 0)::numeric) < 1000000
                  and abs((transform::jsonb ->> 1)::numeric) < 1000000
                  and abs((transform::jsonb ->> 2)::numeric) < 1000000
                  and abs((transform::jsonb ->> 3)::numeric) < 2
                  and abs((transform::jsonb ->> 4)::numeric) < 2
                  and abs((transform::jsonb ->> 5)::numeric) < 2
                  and abs((transform::jsonb ->> 6)::numeric) < 2
                  and abs((transform::jsonb ->> 3)::numeric ^ 2
                          + (transform::jsonb ->> 4)::numeric ^ 2
                          + (transform::jsonb ->> 5)::numeric ^ 2
                          + (transform::jsonb ->> 6)::numeric ^ 2 - 1) < 0.000001
             else false
        end) is true
);

create or replace function public.require_readable_placement() returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if new.transform is not null and public.data_format() < 8 then
        raise check_violation using message = 'A placement without sockets requires sync format 8';
    end if;
    return new;
end;
$$;

drop trigger if exists venue_nodes_readable_placement on public.venue_nodes;
create trigger venue_nodes_readable_placement before insert or update of transform on public.venue_nodes
for each row execute function public.require_readable_placement();

commit;

notify pgrst, 'reload schema';
