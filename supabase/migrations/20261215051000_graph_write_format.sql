-- The client header says what the writer can read. The server minimum
-- determines what every other connected reader can read. Graph fields
-- beyond version and nodes require format 7, regardless of who wrote them.
create or replace function public.require_readable_graph() returns trigger
language plpgsql
set search_path = ''
as $$
declare
    graph jsonb;
begin
    if public.data_format() >= 7 then
        return new;
    end if;

    if tg_table_name = 'drafts' then
        for graph in
            select jsonb_path_query(new.base_json::jsonb, '$.clips.*.graph')
            union all
            select jsonb_path_query(new.state_json::jsonb, '$.clips.*.graph')
        loop
            if graph - array['version', 'nodes'] <> '{}'::jsonb then
                raise check_violation using message = 'Graph editor fields require sync format 7';
            end if;
        end loop;
    elsif nullif(new.graph_json, '')::jsonb - array['version', 'nodes'] <> '{}'::jsonb then
        raise check_violation using message = 'Graph editor fields require sync format 7';
    end if;
    return new;
end;
$$;

create trigger clips_readable_graph before insert or update of graph_json on public.clips
for each row execute function public.require_readable_graph();

create trigger perform_readable_graph before insert or update of graph_json on public.perform_patterns
for each row execute function public.require_readable_graph();

create trigger drafts_readable_graph before insert or update of base_json, state_json on public.drafts
for each row execute function public.require_readable_graph();
