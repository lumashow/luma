-- A local transaction is one request and one server transaction. In particular,
-- a graph may write a child before its parent: deferred foreign keys must see
-- the whole transaction, not individual PostgREST requests.
-- Server only; deploy before the client that calls upload_transaction.
begin;

create function public.upload_transaction(operations jsonb) returns void
language plpgsql
security invoker
set search_path = ''
as $$
declare
    operation jsonb;
    table_name text;
    row_id text;
    verb text;
    data jsonb;
    metadata jsonb;
    original_headers jsonb := coalesce(nullif(current_setting('request.headers', true), '')::jsonb, '{}');
    headers jsonb;
    column_list text;
    assignments text;
    source boolean;
    changed bigint;
    visible boolean;
begin
    if auth.uid() is null then
        raise insufficient_privilege using message = 'sign in before uploading';
    end if;
    if jsonb_typeof(operations) is distinct from 'array' then
        raise invalid_parameter_value using message = 'operations must be an array';
    end if;

    for operation in select value from jsonb_array_elements(operations)
    loop
        table_name := operation ->> 'table';
        row_id := operation ->> 'id';
        verb := operation ->> 'op';
        -- The publication is the server's synced-table allowlist. Privileges
        -- and RLS still apply to every statement below, as on the REST routes.
        if not exists (
            select 1 from pg_catalog.pg_publication_tables
            where pubname = 'powersync' and schemaname = 'public' and tablename = table_name
        ) then
            raise invalid_parameter_value using message = 'unknown synced table';
        end if;
        if row_id is null or verb is null or verb not in ('PUT', 'PATCH', 'DELETE') then
            raise invalid_parameter_value using message = 'invalid upload operation';
        end if;

        metadata := operation -> 'metadata';
        -- Set each row's history attribution without losing the request's
        -- build/format headers or leaking the previous row's attribution.
        headers := original_headers - array['x-luma-actor', 'x-luma-thread', 'x-luma-message', 'x-luma-group'];
        headers := headers || jsonb_strip_nulls(jsonb_build_object(
            'x-luma-actor', metadata ->> 'actor',
            'x-luma-thread', metadata ->> 'thread',
            'x-luma-message', metadata ->> 'message',
            'x-luma-group', metadata ->> 'group'));
        perform set_config('request.headers', headers::text, true);

        select exists (
            select 1 from pg_catalog.pg_attribute
            where attrelid = format('public.%I', table_name)::regclass
              and attname = 'deleted_at' and not attisdropped
        ) into source;
        data := coalesce(nullif(operation -> 'data', 'null'::jsonb), '{}'::jsonb);
        if jsonb_typeof(data) is distinct from 'object' then
            raise invalid_parameter_value using message = 'row data must be an object';
        end if;
        if verb = 'PUT' then
            data := data || jsonb_build_object('id', row_id);
            if source then
                data := data || jsonb_build_object('deleted_at', null);
            end if;
        elsif verb = 'DELETE' and source then
            data := jsonb_build_object('deleted_at', clock_timestamp());
        elsif verb = 'PATCH' and data ? 'id' then
            raise invalid_parameter_value using message = 'a patch cannot change its id';
        end if;

        -- Quote identifiers and bind values. Populate only supplied columns:
        -- omitted insert columns retain their defaults, and a patch does not
        -- overwrite columns it did not name. Reject unknown/generated columns.
        if exists (
            select 1 from jsonb_object_keys(data) as key(name)
            where not exists (
                select 1 from pg_catalog.pg_attribute a
                where a.attrelid = format('public.%I', table_name)::regclass
                  and a.attname = key.name and a.attnum > 0 and not a.attisdropped
                  and a.attgenerated = '' and a.attidentity = ''
            )
        ) then
            raise undefined_column using message = 'unknown or unwritable upload column';
        end if;
        select string_agg(format('%I', key), ', ' order by key),
               string_agg(format('%1$I = incoming.%1$I', key), ', ' order by key)
        into column_list, assignments from jsonb_object_keys(data) as key;

        if verb = 'PUT' then
            select string_agg(format('%1$I = excluded.%1$I', key), ', ' order by key)
            into assignments from jsonb_object_keys(data) as key where key <> 'id';
            execute format(
                'insert into public.%1$I (%2$s)
                 select %2$s from jsonb_populate_record(null::public.%1$I, $1)
                 on conflict (id) do update set %3$s', table_name, column_list, assignments)
            using data;
        elsif verb = 'PATCH' or (verb = 'DELETE' and source) then
            if assignments is null then
                raise invalid_parameter_value using message = 'a patch must name a column';
            end if;
            execute format(
                'update public.%1$I as target set %2$s
                 from jsonb_populate_record(null::public.%1$I, $1) as incoming
                 where target.id = $2', table_name, assignments)
            using data, row_id;
        else
            execute format('delete from public.%I where id = $1', table_name) using row_id;
        end if;
        get diagnostics changed = row_count;
        if changed = 0 then
            -- An already-absent delete is idempotent. An edit filtered by RLS
            -- or keep_flag must refuse the entire transaction, not commit half.
            if verb = 'DELETE' then
                execute format('select exists (select 1 from public.%I where id = $1)', table_name)
                into visible using row_id;
                if not visible then
                    continue;
                end if;
            end if;
            raise insufficient_privilege using message = 'the server changed no row';
        end if;
    end loop;
    -- Surface deferred violations before returning; any failure rolls back
    -- every operation and its history, including earlier successful writes.
    set constraints all immediate;
    perform set_config('request.headers', original_headers::text, true);
end;
$$;

revoke all on function public.upload_transaction(jsonb) from public, anon;
grant execute on function public.upload_transaction(jsonb) to authenticated;
notify pgrst, 'reload schema';
commit;
