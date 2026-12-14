-- Clip graph version 4 (docs/specs/clip-graphs.md, docs/design/lasers.md):
--
--   * Rename `heads` ports to `points`, and `aim.point` / `base="point"` to
--     `aim.target` / `base="target"`. Rename any saved node whose id is now a
--     reserved builder name (such as `mask`) to `<id>_1`.
--   * Convert `strobe.rate` (0-1) to `strobe.hz` (0-20 Hz, * 20).
--   * Convert repeated-x jump curves into `mask` nodes (for windows/steps),
--     `"hold"` ease (for flat stairs), `curve * mask` (for zero-bounded ramps),
--     or epsilon-separated vertices (for interior sawtooths).
--   * Convert v3 `figure` + `laser` (+ `along`) graphs into single v4 `laser`
--     point-stream graphs (`shape`, `draw`, `count`, `points`, `x`, `y`, `size`,
--     `rotation`, `color`, `brightness`, `alpha`). Multi-figure laser clips split
--     into one `add` clip per extra figure with deterministic UUIDs.
--
-- Graphs live in `clips.graph_json`, `perform_patterns.graph_json`, and each
-- clip inside `drafts.base_json` and `drafts.state_json`.
--
-- Format 4. A build that reads format 3 is refused and told to update, and the
-- build that ships with this clears its copy and downloads again
-- (`PROJECTION_VERSION = 4`).
--
-- contract: after 0.9.0

begin;

create or replace function public.data_format() returns integer
language sql
stable
set search_path = ''
as $$ select 4 $$;

select set_config(
    'request.headers',
    '{"x-luma-actor": "migration:20261129180000_clip_graph_v4", "x-luma-format": "4"}',
    true);

create schema if not exists backup;
create table if not exists backup.clips_pre_v4_20261129 as
    select * from public.clips;
create table if not exists backup.perform_patterns_pre_v4_20261129 as
    select * from public.perform_patterns;
create table if not exists backup.drafts_pre_v4_20261129 as
    select * from public.drafts;

-- Deterministic UUIDv4-formatted id derived from text, for split laser clips.
create or replace function pg_temp.v4_det_uuid(seed text) returns text
language sql immutable as $$
    select substr(h, 1, 8) || '-' || substr(h, 9, 4) || '-4' || substr(h, 14, 3)
           || '-8' || substr(h, 18, 3) || '-' || substr(h, 21, 12)
    from (select md5(seed) as h) s
$$;

-- Pick the lowest free `<prefix><n>` (or `<prefix>_<n>` when `sep` = '_') not in `nodes`.
create or replace function pg_temp.v4_free_id(nodes jsonb, prefix text, sep text default '') returns text
language plpgsql immutable as $$
declare
    n int := 1;
    cand text;
begin
    loop
        cand := prefix || sep || n::text;
        if not (nodes ? cand) then
            return cand;
        end if;
        n := n + 1;
    end loop;
end;
$$;

-- Rewrite every `{"node": old}` wire in an input value according to `renames`.
create or replace function pg_temp.v4_rewrite_wire(val jsonb, renames jsonb) returns jsonb
language plpgsql immutable as $$
declare
    tgt text;
    elem jsonb;
    arr jsonb := '[]'::jsonb;
begin
    if jsonb_typeof(val) = 'object' and (val ? 'node') and (select count(*) from jsonb_object_keys(val)) = 1 then
        tgt := val ->> 'node';
        if renames ? tgt then
            return jsonb_build_object('node', renames ->> tgt);
        end if;
        return val;
    elsif jsonb_typeof(val) = 'array' then
        for elem in select * from jsonb_array_elements(val) loop
            arr := arr || jsonb_build_array(pg_temp.v4_rewrite_wire(elem, renames));
        end loop;
        return arr;
    end if;
    return val;
end;
$$;

-- Rename any node whose id is now a reserved v4 builder name (`mask`, etc.).
create or replace function pg_temp.v4_rename_reserved(nodes jsonb) returns jsonb
language plpgsql immutable as $$
declare
    reserved text[] := array[
        'time','space','random','audio','control','button','curve','mask','math',
        'value','mirror','shuffle','group','split','color','aim','strobe','laser',
        'preset','max','min'
    ];
    k text;
    new_id text;
    renames jsonb := '{}'::jsonb;
    out_nodes jsonb := nodes;
    node_val jsonb;
    inp_k text;
    inp_v jsonb;
    new_inputs jsonb;
begin
    for k in select key from jsonb_object_keys(nodes) as key loop
        if k = any(reserved) then
            new_id := pg_temp.v4_free_id(out_nodes, k, '_');
            out_nodes := (out_nodes - k) || jsonb_build_object(new_id, out_nodes -> k);
            renames := renames || jsonb_build_object(k, new_id);
        end if;
    end loop;
    if renames = '{}'::jsonb then
        return nodes;
    end if;
    for k, node_val in select key, value from jsonb_each(out_nodes) loop
        if jsonb_typeof(node_val -> 'inputs') = 'object' then
            new_inputs := '{}'::jsonb;
            for inp_k, inp_v in select key, value from jsonb_each(node_val -> 'inputs') loop
                new_inputs := new_inputs || jsonb_build_object(inp_k, pg_temp.v4_rewrite_wire(inp_v, renames));
            end loop;
            out_nodes := jsonb_set(out_nodes, array[k, 'inputs'], new_inputs);
        end if;
    end loop;
    return out_nodes;
end;
$$;

-- Convert one jump curve node `cid` in `nodes` into `mask`, `hold` ease,
-- `curve * mask`, or epsilon-separated vertices.
create or replace function pg_temp.v4_convert_one_jump_curve(nodes jsonb, cid text) returns jsonb
language plpgsql immutable as $$
declare
    node jsonb := nodes -> cid;
    kind_setting text := coalesce(node -> 'settings' ->> 'kind', 'number');
    pts jsonb := node -> 'inputs' -> 'shape' -> 'points';
    n int;
    i int;
    has_jump boolean := false;
    xs double precision[];
    ys double precision[];
    es jsonb[];
    jump_idxs int[] := '{}';
    all_flat boolean := true;
    flat_before_jumps boolean := true;
    lo jsonb := node -> 'inputs' -> 'low';
    hi jsonb := node -> 'inputs' -> 'high';
    lo_num double precision;
    hi_num double precision;
    x_in jsonb := node -> 'inputs' -> 'x';
    m_inputs jsonb;
    new_pts jsonb := '[]'::jsonb;
    prev_x double precision;
    cur_x double precision;
    cur_y double precision;
    e_val jsonb;
    first_nz int;
    last_nz int;
    start_x double precision;
    end_x double precision;
    inner_pts jsonb := '[]'::jsonb;
    inner_id text;
    mask_id text;
    eps double precision := 1e-4;
begin
    if pts is null or jsonb_typeof(pts) <> 'array' then
        return nodes;
    end if;
    n := jsonb_array_length(pts);
    if n < 2 then
        return nodes;
    end if;

    xs := array_fill(0.0::double precision, array[n]);
    ys := array_fill(0.0::double precision, array[n]);
    es := array_fill(null::jsonb, array[n]);
    for i in 1..n loop
        xs[i] := (pts -> (i - 1) ->> 0)::double precision;
        ys[i] := (pts -> (i - 1) ->> 1)::double precision;
        if jsonb_array_length(pts -> (i - 1)) >= 3 then
            es[i] := pts -> (i - 1) -> 2;
        end if;
    end loop;

    for i in 1..(n - 1) loop
        if xs[i + 1] <= xs[i] then
            has_jump := true;
            jump_idxs := array_append(jump_idxs, i);
        else
            if abs(ys[i + 1] - ys[i]) > 1e-9 then
                all_flat := false;
            end if;
        end if;
    end loop;
    if not has_jump then
        return nodes;
    end if;

    -- Case A: single step or single window on a number curve -> mask node.
    if kind_setting = 'number' and all_flat then
        -- Single step (1 jump): y0 before xj, y1 from xj onward.
        if array_length(jump_idxs, 1) = 1 then
            i := jump_idxs[1];
            lo_num := case when lo is null then 0.0
                           when jsonb_typeof(lo) = 'number' then lo::text::double precision
                           else null end;
            hi_num := case when hi is null then 1.0
                           when jsonb_typeof(hi) = 'number' then hi::text::double precision
                           else null end;
            if lo_num is not null and hi_num is not null then
                -- Step up: [xj, +inf), Step down: (-inf, xj)
                if ys[i + 1] > ys[i] then
                    m_inputs := jsonb_build_object(
                        'x', x_in,
                        'start', to_jsonb(xs[i]),
                        'low', to_jsonb(lo_num + ys[i] * (hi_num - lo_num)),
                        'high', to_jsonb(lo_num + ys[i + 1] * (hi_num - lo_num))
                    );
                else
                    m_inputs := jsonb_build_object(
                        'x', x_in,
                        'end', to_jsonb(xs[i]),
                        'low', to_jsonb(lo_num + ys[i + 1] * (hi_num - lo_num)),
                        'high', to_jsonb(lo_num + ys[i] * (hi_num - lo_num))
                    );
                end if;
                return jsonb_set(nodes, array[cid], jsonb_build_object('kind', 'mask', 'inputs', m_inputs));
            end if;
        -- Two jumps: window [x1, x2) where outside values match.
        elsif array_length(jump_idxs, 1) = 2 then
            lo_num := case when lo is null then 0.0
                           when jsonb_typeof(lo) = 'number' then lo::text::double precision
                           else null end;
            hi_num := case when hi is null then 1.0
                           when jsonb_typeof(hi) = 'number' then hi::text::double precision
                           else null end;
            if lo_num is not null and hi_num is not null
               and abs(ys[jump_idxs[1]] - ys[jump_idxs[2] + 1]) < 1e-9 then
                start_x := xs[jump_idxs[1]];
                end_x := xs[jump_idxs[2]];
                m_inputs := jsonb_build_object(
                    'x', x_in,
                    'low', to_jsonb(lo_num + ys[jump_idxs[1]] * (hi_num - lo_num)),
                    'high', to_jsonb(lo_num + ys[jump_idxs[1] + 1] * (hi_num - lo_num))
                );
                if not (abs(start_x) < 1e-9 and abs(end_x - 1.0) < 1e-9) then
                    m_inputs := m_inputs || jsonb_build_object('start', to_jsonb(start_x), 'end', to_jsonb(end_x));
                end if;
                return jsonb_set(nodes, array[cid], jsonb_build_object('kind', 'mask', 'inputs', m_inputs));
            end if;
        end if;
    end if;

    -- Case B: flat before every jump (stairs) -> strictly increasing with "hold" ease.
    for i in 1..array_length(jump_idxs, 1) loop
        if jump_idxs[i] = 1 then
            flat_before_jumps := false;
        elsif abs(ys[jump_idxs[i]] - ys[jump_idxs[i] - 1]) > 1e-9 then
            flat_before_jumps := false;
        end if;
    end loop;
    if flat_before_jumps then
        -- Deduplicate vertices at jump x, setting "hold" ease on the previous point.
        new_pts := '[]'::jsonb;
        for i in 1..n loop
            if i < n and xs[i + 1] <= xs[i] then
                -- Skip the pre-jump vertex; mark the already-emitted previous vertex as "hold".
                if jsonb_array_length(new_pts) > 0 then
                    declare
                        last_idx int := jsonb_array_length(new_pts) - 1;
                        prev_p jsonb := new_pts -> last_idx;
                    begin
                        new_pts := jsonb_set(new_pts, array[last_idx::text], jsonb_build_array(prev_p -> 0, prev_p -> 1, to_jsonb('hold'::text)));
                    end;
                end if;
                continue;
            end if;
            if es[i] is not null then
                new_pts := new_pts || jsonb_build_array(jsonb_build_array(to_jsonb(xs[i]), to_jsonb(ys[i]), es[i]));
            else
                new_pts := new_pts || jsonb_build_array(jsonb_build_array(to_jsonb(xs[i]), to_jsonb(ys[i])));
            end if;
        end loop;
        if jsonb_array_length(new_pts) >= 2 then
            -- Verify strictly increasing.
            declare
                strict_ok boolean := true;
                j int;
            begin
                for j in 0..(jsonb_array_length(new_pts) - 2) loop
                    if (new_pts -> (j + 1) ->> 0)::double precision <= (new_pts -> j ->> 0)::double precision then
                        strict_ok := false;
                    end if;
                end loop;
                if strict_ok then
                    return jsonb_set(nodes, array[cid, 'inputs', 'shape', 'points'], new_pts);
                end if;
            end;
        end if;
    end if;

    -- Case C: zero-bounded ramp on a number curve -> inner curve * mask.
    if kind_setting = 'number' and (lo is null or (jsonb_typeof(lo) = 'number' and abs(lo::text::double precision) < 1e-9)) then
        first_nz := null;
        last_nz := null;
        for i in 1..n loop
            if abs(ys[i]) > 1e-9 then
                if first_nz is null then first_nz := i; end if;
                last_nz := i;
            end if;
        end loop;
        if first_nz is not null and last_nz > first_nz then
            declare
                inner_strict boolean := true;
            begin
                for i in first_nz..(last_nz - 1) loop
                    if xs[i + 1] <= xs[i] then
                        inner_strict := false;
                    end if;
                end loop;
                if inner_strict then
                    start_x := xs[first_nz];
                    end_x := xs[last_nz];
                    inner_pts := '[]'::jsonb;
                    if start_x > 1e-9 then
                        inner_pts := inner_pts || jsonb_build_array(jsonb_build_array(to_jsonb(0.0::double precision), to_jsonb(ys[first_nz])));
                    end if;
                    for i in first_nz..last_nz loop
                        if es[i] is not null and i < last_nz then
                            inner_pts := inner_pts || jsonb_build_array(jsonb_build_array(to_jsonb(xs[i]), to_jsonb(ys[i]), es[i]));
                        else
                            inner_pts := inner_pts || jsonb_build_array(jsonb_build_array(to_jsonb(xs[i]), to_jsonb(ys[i])));
                        end if;
                    end loop;
                    if end_x < 1.0 - 1e-9 then
                        inner_pts := inner_pts || jsonb_build_array(jsonb_build_array(to_jsonb(1.0::double precision), to_jsonb(ys[last_nz])));
                    end if;
                    inner_id := pg_temp.v4_free_id(nodes, 'curve');
                    nodes := nodes || jsonb_build_object(inner_id, jsonb_set(node, array['inputs', 'shape', 'points'], inner_pts));
                    mask_id := pg_temp.v4_free_id(nodes, 'mask');
                    m_inputs := jsonb_build_object('x', x_in);
                    if not (first_nz > 1 and last_nz < n and abs(start_x) < 1e-9 and abs(end_x - 1.0) < 1e-9) then
                        if first_nz > 1 then
                            m_inputs := m_inputs || jsonb_build_object('start', to_jsonb(start_x));
                        end if;
                        if last_nz < n then
                            m_inputs := m_inputs || jsonb_build_object('end', to_jsonb(end_x));
                        end if;
                    end if;
                    nodes := nodes || jsonb_build_object(mask_id, jsonb_build_object('kind', 'mask', 'inputs', m_inputs));
                    nodes := jsonb_set(nodes, array[cid], jsonb_build_object(
                        'kind', 'math',
                        'settings', jsonb_build_object('op', '*'),
                        'inputs', jsonb_build_object('values', jsonb_build_array(
                            jsonb_build_object('node', inner_id),
                            jsonb_build_object('node', mask_id)
                        ))
                    ));
                    return nodes;
                end if;
            end;
        end if;
    end if;

    -- Case D: rare interior sawtooth fallback -> separate duplicate x by 1e-4,
    -- keeping first point at x = 0 and last point at x = 1.
    for i in 1..(n - 1) loop
        if xs[i + 1] <= xs[i] then
            if xs[i] >= 1.0 - eps then
                xs[i] := greatest(0.0, xs[i + 1] - eps);
            else
                xs[i + 1] := least(1.0, xs[i] + eps);
            end if;
        end if;
    end loop;
    xs[1] := 0.0;
    xs[n] := 1.0;
    new_pts := '[]'::jsonb;
    prev_x := -1e9;
    for i in 1..n loop
        cur_x := xs[i];
        if i = n then
            cur_x := 1.0;
        elsif cur_x <= prev_x then
            cur_x := least(1.0 - eps, prev_x + eps);
            if cur_x <= prev_x then
                continue;
            end if;
        end if;
        prev_x := cur_x;
        if es[i] is not null and i < n then
            new_pts := new_pts || jsonb_build_array(jsonb_build_array(to_jsonb(cur_x), to_jsonb(ys[i]), es[i]));
        else
            new_pts := new_pts || jsonb_build_array(jsonb_build_array(to_jsonb(cur_x), to_jsonb(ys[i])));
        end if;
    end loop;
    return jsonb_set(nodes, array[cid, 'inputs', 'shape', 'points'], new_pts);
end;
$$;

-- Apply common v3 -> v4 transforms to `nodes`: reserved-id rename, port renames,
-- strobe.rate -> strobe.hz (* 20), and jump-curve conversion.
create or replace function pg_temp.v4_common(nodes jsonb) returns jsonb
language plpgsql immutable as $$
declare
    k text;
    v jsonb;
    kind text;
    inputs jsonb;
    settings jsonb;
    rate_val jsonb;
    hz_val jsonb;
    src_id text;
    src_node jsonb;
    src_lo double precision;
    src_hi double precision;
    cloned_id text;
    math_id text;
    curve_keys text[];
begin
    nodes := pg_temp.v4_rename_reserved(nodes);

    -- 1. Rename ports (`heads` -> `points`, `aim.point` -> `aim.target`).
    for k, v in select key, value from jsonb_each(nodes) loop
        kind := v ->> 'kind';
        inputs := coalesce(v -> 'inputs', '{}'::jsonb);
        if inputs ? 'heads' then
            inputs := (inputs - 'heads') || jsonb_build_object('points', inputs -> 'heads');
            v := jsonb_set(v, '{inputs}', inputs);
        end if;
        if kind = 'aim' then
            if inputs ? 'point' then
                inputs := (inputs - 'point') || jsonb_build_object('target', inputs -> 'point');
                v := jsonb_set(v, '{inputs}', inputs);
            end if;
            settings := coalesce(v -> 'settings', '{}'::jsonb);
            if settings ->> 'base' = 'point' then
                v := jsonb_set(v, '{settings,base}', to_jsonb('target'::text));
            end if;
        end if;
        nodes := jsonb_set(nodes, array[k], v);
    end loop;

    -- 2. Convert strobe.rate -> strobe.hz (* 20).
    for k, v in select key, value from jsonb_each(nodes) loop
        if v ->> 'kind' = 'strobe' and (v -> 'inputs') ? 'rate' then
            rate_val := v -> 'inputs' -> 'rate';
            inputs := (v -> 'inputs') - 'rate';
            if jsonb_typeof(rate_val) = 'number' then
                hz_val := to_jsonb(least(20.0, greatest(0.0, (rate_val::text::double precision) * 20.0)));
            elsif jsonb_typeof(rate_val) = 'object' and (rate_val ? 'node') then
                src_id := rate_val ->> 'node';
                src_node := nodes -> src_id;
                -- Clone and scale number curves so a curve shared with `alpha` (share) stays valid.
                if src_node is not null
                   and src_node ->> 'kind' = 'curve'
                   and coalesce(src_node -> 'settings' ->> 'kind', 'number') = 'number'
                   and (not ((src_node -> 'inputs') ? 'low') or jsonb_typeof(src_node -> 'inputs' -> 'low') = 'number')
                   and (not ((src_node -> 'inputs') ? 'high') or jsonb_typeof(src_node -> 'inputs' -> 'high') = 'number')
                then
                    src_lo := coalesce((src_node -> 'inputs' ->> 'low')::double precision, 0.0);
                    src_hi := coalesce((src_node -> 'inputs' ->> 'high')::double precision, 1.0);
                    cloned_id := pg_temp.v4_free_id(nodes, 'curve');
                    src_node := jsonb_set(
                        src_node,
                        '{inputs}',
                        coalesce(src_node -> 'inputs', '{}'::jsonb)
                            || jsonb_build_object(
                                'low', to_jsonb(least(20.0, greatest(0.0, src_lo * 20.0))),
                                'high', to_jsonb(least(20.0, greatest(0.0, src_hi * 20.0)))
                            )
                    );
                    nodes := nodes || jsonb_build_object(cloned_id, src_node);
                    hz_val := jsonb_build_object('node', cloned_id);
                else
                    math_id := pg_temp.v4_free_id(nodes, 'math');
                    nodes := nodes || jsonb_build_object(math_id, jsonb_build_object(
                        'kind', 'math',
                        'settings', jsonb_build_object('op', '*'),
                        'inputs', jsonb_build_object('values', jsonb_build_array(rate_val, to_jsonb(20.0)))
                    ));
                    hz_val := jsonb_build_object('node', math_id);
                end if;
            else
                hz_val := rate_val;
            end if;
            inputs := inputs || jsonb_build_object('hz', hz_val);
            nodes := jsonb_set(nodes, array[k, 'inputs'], inputs);
        end if;
    end loop;

    -- 3. Convert jump curves to mask / hold / curve*mask.
    select array_agg(key) into curve_keys
    from jsonb_each(nodes)
    where value ->> 'kind' = 'curve';
    if curve_keys is not null then
        foreach k in array curve_keys loop
            nodes := pg_temp.v4_convert_one_jump_curve(nodes, k);
        end loop;
    end if;

    return nodes;
end;
$$;

-- Keep only nodes reachable from `root_id`.
create or replace function pg_temp.v4_prune(nodes jsonb, root_id text) returns jsonb
language plpgsql immutable as $$
declare
    keep text[] := array[root_id];
    idx int := 1;
    cur text;
    inp_v jsonb;
    elem jsonb;
    tgt text;
    res jsonb := '{}'::jsonb;
begin
    while idx <= array_length(keep, 1) loop
        cur := keep[idx];
        idx := idx + 1;
        if nodes ? cur and jsonb_typeof(nodes -> cur -> 'inputs') = 'object' then
            for inp_v in select value from jsonb_each(nodes -> cur -> 'inputs') loop
                if jsonb_typeof(inp_v) = 'object' and (inp_v ? 'node') then
                    tgt := inp_v ->> 'node';
                    if not (tgt = any(keep)) then keep := array_append(keep, tgt); end if;
                elsif jsonb_typeof(inp_v) = 'array' then
                    for elem in select * from jsonb_array_elements(inp_v) loop
                        if jsonb_typeof(elem) = 'object' and (elem ? 'node') then
                            tgt := elem ->> 'node';
                            if not (tgt = any(keep)) then keep := array_append(keep, tgt); end if;
                        end if;
                    end loop;
                end if;
            end loop;
        end if;
    end loop;
    foreach cur in array keep loop
        if nodes ? cur then
            res := res || jsonb_build_object(cur, nodes -> cur);
        end if;
    end loop;
    return res;
end;
$$;

-- Return (center, half_span) if `cid` is a linear ramp `[[0,0],[1,1]]` over
-- `space(kind='order', wrap='no', points=split(by='fixture'))` with constant low < high.
create or replace function pg_temp.v4_linear_fan_curve(nodes jsonb, cid text) returns jsonb
language plpgsql immutable as $$
declare
    n jsonb := nodes -> cid;
    inp jsonb;
    x_id text;
    sp jsonb;
    sp_inp jsonb;
    split_id text;
    spl jsonb;
    pts jsonb;
    lo double precision;
    hi double precision;
begin
    if n is null or n ->> 'kind' <> 'curve' then return null; end if;
    if coalesce(n -> 'settings' ->> 'kind', 'number') <> 'number' then return null; end if;
    inp := n -> 'inputs';
    if inp is null or jsonb_typeof(inp -> 'x') <> 'object' or not ((inp -> 'x') ? 'node') then return null; end if;
    x_id := inp -> 'x' ->> 'node';
    sp := nodes -> x_id;
    if sp is null or sp ->> 'kind' <> 'space' then return null; end if;
    if sp -> 'settings' ->> 'kind' <> 'order' or coalesce(sp -> 'settings' ->> 'wrap', 'no') <> 'no' then return null; end if;
    sp_inp := coalesce(sp -> 'inputs', '{}'::jsonb);
    if (select count(*) from jsonb_object_keys(sp_inp)) <> 1 or not (sp_inp ? 'points') then return null; end if;
    if jsonb_typeof(sp_inp -> 'points') <> 'object' or not ((sp_inp -> 'points') ? 'node') then return null; end if;
    split_id := sp_inp -> 'points' ->> 'node';
    spl := nodes -> split_id;
    if spl is null or spl ->> 'kind' <> 'split' then return null; end if;
    if coalesce(spl -> 'settings' ->> 'by', 'fixture') <> 'fixture' then return null; end if;
    if spl ? 'inputs' and jsonb_typeof(spl -> 'inputs') = 'object'
       and (select count(*) from jsonb_object_keys(spl -> 'inputs')) > 0 then return null; end if;

    if inp ? 'shape' then
        pts := inp -> 'shape' -> 'points';
        if pts is null or jsonb_typeof(pts) <> 'array' or jsonb_array_length(pts) <> 2 then return null; end if;
        if abs((pts -> 0 ->> 0)::double precision) > 1e-9
           or abs((pts -> 0 ->> 1)::double precision) > 1e-9
           or abs((pts -> 1 ->> 0)::double precision - 1.0) > 1e-9
           or abs((pts -> 1 ->> 1)::double precision - 1.0) > 1e-9 then return null; end if;
        if jsonb_array_length(pts -> 0) >= 3 and coalesce(pts -> 0 ->> 2, 'linear') <> 'linear' then return null; end if;
    end if;

    if inp ? 'low' and jsonb_typeof(inp -> 'low') <> 'number' then return null; end if;
    if inp ? 'high' and jsonb_typeof(inp -> 'high') <> 'number' then return null; end if;
    lo := coalesce((inp ->> 'low')::double precision, 0.0);
    hi := coalesce((inp ->> 'high')::double precision, 1.0);
    if hi <= lo then return null; end if;
    return jsonb_build_object('center', (lo + hi) * 0.5, 'half', (hi - lo) * 0.5);
end;
$$;

-- True if `nid` is a number curve or mask whose constant bounds fit `laser.size` (0..2).
create or replace function pg_temp.v4_can_wire_size(nodes jsonb, nid text) returns boolean
language plpgsql immutable as $$
declare
    n jsonb := nodes -> nid;
    k text;
    inp jsonb;
    lo double precision;
    hi double precision;
begin
    if n is null then return false; end if;
    k := n ->> 'kind';
    if k = 'curve' and coalesce(n -> 'settings' ->> 'kind', 'number') <> 'number' then return false; end if;
    if k not in ('curve', 'mask') then return false; end if;
    inp := coalesce(n -> 'inputs', '{}'::jsonb);
    if inp ? 'low' and jsonb_typeof(inp -> 'low') <> 'number' then return false; end if;
    if inp ? 'high' and jsonb_typeof(inp -> 'high') <> 'number' then return false; end if;
    lo := coalesce((inp ->> 'low')::double precision, 0.0);
    hi := coalesce((inp ->> 'high')::double precision, 1.0);
    return lo >= 0.0 and lo <= 2.0 and hi >= 0.0 and hi <= 2.0;
end;
$$;

-- Recognize a direct fan curve or `math('*', [fan(center=0), factor])`.
create or replace function pg_temp.v4_extract_fan(nodes jsonb, nid text) returns jsonb
language plpgsql immutable as $$
declare
    fan jsonb;
    c double precision;
    h double precision;
    n jsonb := nodes -> nid;
    vals jsonb;
    fi int;
    oi int;
    other jsonb;
    sz double precision;
begin
    fan := pg_temp.v4_linear_fan_curve(nodes, nid);
    if fan is not null then
        c := (fan ->> 'center')::double precision;
        h := (fan ->> 'half')::double precision;
        if h >= 0.0 and h <= 2.0 and c >= -1.0 and c <= 1.0 then
            return jsonb_build_object('center', c, 'size', to_jsonb(h));
        end if;
        return null;
    end if;
    if n is null or n ->> 'kind' <> 'math' or coalesce(n -> 'settings' ->> 'op', '*') <> '*' then
        return null;
    end if;
    vals := n -> 'inputs' -> 'values';
    if vals is null or jsonb_typeof(vals) <> 'array' or jsonb_array_length(vals) <> 2 then
        return null;
    end if;
    for fi in 0..1 loop
        oi := 1 - fi;
        if jsonb_typeof(vals -> fi) = 'object' and ((vals -> fi) ? 'node') then
            fan := pg_temp.v4_linear_fan_curve(nodes, vals -> fi ->> 'node');
            if fan is not null and abs((fan ->> 'center')::double precision) < 1e-9 then
                h := (fan ->> 'half')::double precision;
                other := vals -> oi;
                if jsonb_typeof(other) = 'number' then
                    sz := h * (other::text::double precision);
                    if sz >= 0.0 and sz <= 2.0 then
                        return jsonb_build_object('center', 0.0, 'size', to_jsonb(sz));
                    end if;
                elsif jsonb_typeof(other) = 'object' and (other ? 'node') then
                    if abs(h - 1.0) < 1e-9 and pg_temp.v4_can_wire_size(nodes, other ->> 'node') then
                        return jsonb_build_object('center', 0.0, 'size', other);
                    end if;
                end if;
            end if;
        end if;
    end loop;
    return null;
end;
$$;

-- Collapse v3 `figure(kind='beams')` manual fan math into idiomatic v4 `laser(size=..., x=...)`
-- and upgrade v3 laser `random(scale <= 0.05)` to `scale = 0`.
create or replace function pg_temp.v4_simplify_laser(nodes jsonb, laser_id text) returns jsonb
language plpgsql immutable as $$
declare
    k text;
    v jsonb;
    sc double precision;
    laser jsonb;
    linp jsonb;
    x_id text;
    fan jsonb;
    sz_val jsonb;
    ctr double precision;
    x_node jsonb;
    vals jsonb;
    i int;
    found_idx int := -1;
    rest jsonb := '[]'::jsonb;
    mid text;
begin
    for k, v in select key, value from jsonb_each(nodes) loop
        if v ->> 'kind' = 'random' and (v -> 'inputs') ? 'scale' and jsonb_typeof(v -> 'inputs' -> 'scale') = 'number' then
            sc := (v -> 'inputs' ->> 'scale')::double precision;
            if sc > 0.0 and sc <= 0.05 then
                nodes := jsonb_set(nodes, array[k, 'inputs', 'scale'], to_jsonb(0.0::double precision));
            end if;
        end if;
    end loop;

    laser := nodes -> laser_id;
    if laser is null or laser -> 'settings' ->> 'shape' <> 'line' then
        return nodes;
    end if;
    linp := coalesce(laser -> 'inputs', '{}'::jsonb);
    if not (linp ? 'size') or jsonb_typeof(linp -> 'size') <> 'number'
       or abs((linp ->> 'size')::double precision) > 1e-9 then
        return nodes;
    end if;
    if not (linp ? 'x') or jsonb_typeof(linp -> 'x') <> 'object' or not ((linp -> 'x') ? 'node') then
        return nodes;
    end if;
    x_id := linp -> 'x' ->> 'node';

    fan := pg_temp.v4_extract_fan(nodes, x_id);
    if fan is not null then
        sz_val := fan -> 'size';
        ctr := (fan ->> 'center')::double precision;
        if jsonb_typeof(sz_val) = 'number' and abs(sz_val::text::double precision - 1.0) < 1e-9 then
            linp := linp - 'size';
        else
            linp := linp || jsonb_build_object('size', sz_val);
        end if;
        if abs(ctr) < 1e-9 then
            linp := linp - 'x';
        else
            linp := linp || jsonb_build_object('x', to_jsonb(ctr));
        end if;
        return jsonb_set(nodes, array[laser_id, 'inputs'], linp);
    end if;

    x_node := nodes -> x_id;
    if x_node is null or x_node ->> 'kind' <> 'math' or x_node -> 'settings' ->> 'op' <> '+' then
        return nodes;
    end if;
    vals := x_node -> 'inputs' -> 'values';
    if vals is null or jsonb_typeof(vals) <> 'array' then
        return nodes;
    end if;
    for i in 0..(jsonb_array_length(vals) - 1) loop
        if jsonb_typeof(vals -> i) = 'object' and ((vals -> i) ? 'node') then
            fan := pg_temp.v4_extract_fan(nodes, vals -> i ->> 'node');
            if fan is not null and abs((fan ->> 'center')::double precision) < 1e-9 then
                found_idx := i;
                sz_val := fan -> 'size';
                exit;
            end if;
        end if;
    end loop;
    if found_idx < 0 then
        return nodes;
    end if;
    for i in 0..(jsonb_array_length(vals) - 1) loop
        if i <> found_idx then
            rest := rest || jsonb_build_array(vals -> i);
        end if;
    end loop;
    if jsonb_typeof(sz_val) = 'number' and abs(sz_val::text::double precision - 1.0) < 1e-9 then
        linp := linp - 'size';
    else
        linp := linp || jsonb_build_object('size', sz_val);
    end if;
    if jsonb_array_length(rest) = 0 then
        linp := linp - 'x';
    elsif jsonb_array_length(rest) = 1 then
        linp := linp || jsonb_build_object('x', rest -> 0);
    else
        mid := pg_temp.v4_free_id(nodes, 'math');
        nodes := nodes || jsonb_build_object(mid, jsonb_build_object(
            'kind', 'math',
            'settings', jsonb_build_object('op', '+'),
            'inputs', jsonb_build_object('values', rest)
        ));
        linp := linp || jsonb_build_object('x', jsonb_build_object('node', mid));
    end if;
    return jsonb_set(nodes, array[laser_id, 'inputs'], linp);
end;
$$;

-- Deduplicate identical pure nodes (`time`, `split`, `space`, `mirror`, `group`, `value`).
create or replace function pg_temp.v4_dedup_pure(nodes jsonb) returns jsonb
language plpgsql immutable as $$
declare
    k text;
    v jsonb;
    sig text;
    by_sig jsonb;
    renames jsonb;
    inp_k text;
    inp_v jsonb;
    new_inputs jsonb;
    canon text;
begin
    loop
        by_sig := '{}'::jsonb;
        renames := '{}'::jsonb;
        for k, v in select key, value from jsonb_each(nodes) order by key loop
            if v ->> 'kind' not in ('time', 'split', 'space', 'mirror', 'group', 'value') then
                continue;
            end if;
            sig := jsonb_build_object(
                'kind', v ->> 'kind',
                'settings', coalesce(v -> 'settings', '{}'::jsonb),
                'inputs', coalesce(v -> 'inputs', '{}'::jsonb)
            )::text;
            if by_sig ? sig then
                canon := by_sig ->> sig;
                renames := renames || jsonb_build_object(k, canon);
            else
                by_sig := by_sig || jsonb_build_object(sig, k);
            end if;
        end loop;
        exit when renames = '{}'::jsonb;
        for k in select key from jsonb_object_keys(renames) as key loop
            nodes := nodes - k;
        end loop;
        for k, v in select key, value from jsonb_each(nodes) loop
            if jsonb_typeof(v -> 'inputs') = 'object' then
                new_inputs := '{}'::jsonb;
                for inp_k, inp_v in select key, value from jsonb_each(v -> 'inputs') loop
                    new_inputs := new_inputs || jsonb_build_object(inp_k, pg_temp.v4_rewrite_wire(inp_v, renames));
                end loop;
                nodes := jsonb_set(nodes, array[k, 'inputs'], new_inputs);
            end if;
        end loop;
    end loop;
    return nodes;
end;
$$;

-- Migrate one v3 graph JSONB to a JSONB array of 1+ v4 graphs.
create or replace function pg_temp.v4_migrate_graph(graph jsonb) returns jsonb
language plpgsql immutable as $$
declare
    ver int := coalesce((graph ->> 'version')::int, 0);
    nodes jsonb := graph -> 'nodes';
    laser_id text;
    laser_node jsonb;
    fig_ref jsonb;
    fig_id text;
    fig_node jsonb;
    f_kind text;
    shape_s text;
    draw_s text;
    cnt jsonb;
    sides_val jsonb;
    f_inputs jsonb;
    out_inputs jsonb;
    work jsonb;
    split_id text;
    along_id text;
    k text;
    v jsonb;
    res jsonb := '[]'::jsonb;
begin
    if ver >= 4 or nodes is null then
        return jsonb_build_array(graph);
    end if;

    -- Check for v3 laser clip with `figures`.
    select key, value into laser_id, laser_node
    from jsonb_each(nodes)
    where value ->> 'kind' = 'laser' and (value -> 'inputs') ? 'figures'
    limit 1;

    if laser_id is not null then
        for fig_ref in select * from jsonb_array_elements(laser_node -> 'inputs' -> 'figures') loop
            fig_id := fig_ref ->> 'node';
            fig_node := nodes -> fig_id;
            if fig_node is null then
                continue;
            end if;
            work := nodes - laser_id - fig_id;
            f_kind := coalesce(fig_node -> 'settings' ->> 'kind', 'beams');
            f_inputs := coalesce(fig_node -> 'inputs', '{}'::jsonb);
            sides_val := f_inputs -> 'sides';

            if f_kind = 'beams' then
                shape_s := 'line'; draw_s := 'beams';
                cnt := coalesce(f_inputs -> 'count', to_jsonb(8));
            elsif f_kind = 'grid' then
                shape_s := 'grid'; draw_s := 'beams';
                cnt := coalesce(f_inputs -> 'count', to_jsonb(16));
            elsif f_kind = 'line' then
                shape_s := 'line'; draw_s := 'line';
                cnt := to_jsonb(16);
            elsif f_kind = 'ring' then
                shape_s := 'ring'; draw_s := 'loop';
                cnt := to_jsonb(24);
            elsif f_kind = 'polygon' then
                shape_s := 'ring'; draw_s := 'loop';
                cnt := coalesce(sides_val, to_jsonb(3));
            else
                shape_s := 'line'; draw_s := 'beams';
                cnt := coalesce(f_inputs -> 'count', to_jsonb(8));
            end if;

            -- Replace any `along` node with `space(split(), kind="order")`.
            for k, v in select key, value from jsonb_each(work) loop
                if v ->> 'kind' = 'along' then
                    split_id := pg_temp.v4_free_id(work, 'split');
                    work := work || jsonb_build_object(split_id, jsonb_build_object(
                        'kind', 'split', 'settings', jsonb_build_object('by', 'fixture'), 'inputs', '{}'::jsonb
                    ));
                    work := jsonb_set(work, array[k], jsonb_build_object(
                        'kind', 'space',
                        'settings', jsonb_build_object('kind', 'order', 'wrap', 'no'),
                        'inputs', jsonb_build_object('points', jsonb_build_object('node', split_id))
                    ));
                end if;
            end loop;

            out_inputs := '{}'::jsonb;
            out_inputs := out_inputs || jsonb_build_object('count', cnt);
            if f_inputs ? 'heads' then out_inputs := out_inputs || jsonb_build_object('points', f_inputs -> 'heads'); end if;
            if f_inputs ? 'x' then out_inputs := out_inputs || jsonb_build_object('x', f_inputs -> 'x'); end if;
            if f_inputs ? 'y' then out_inputs := out_inputs || jsonb_build_object('y', f_inputs -> 'y'); end if;
            if f_kind in ('beams', 'grid') and (f_inputs ? 'x') then
                out_inputs := out_inputs || jsonb_build_object('size', to_jsonb(0.0::double precision));
            elsif f_inputs ? 'size' then
                out_inputs := out_inputs || jsonb_build_object('size', f_inputs -> 'size');
            else
                -- v3 figure defaulted size to 0.5; v4 defaults to 1.0.
                out_inputs := out_inputs || jsonb_build_object('size', to_jsonb(0.5));
            end if;
            if f_inputs ? 'rotation' then out_inputs := out_inputs || jsonb_build_object('rotation', f_inputs -> 'rotation'); end if;
            if f_inputs ? 'color' then out_inputs := out_inputs || jsonb_build_object('color', f_inputs -> 'color'); end if;
            if (laser_node -> 'inputs') ? 'alpha' then
                out_inputs := out_inputs || jsonb_build_object('alpha', laser_node -> 'inputs' -> 'alpha');
            end if;

            work := work || jsonb_build_object(laser_id, jsonb_build_object(
                'kind', 'laser',
                'settings', jsonb_build_object('shape', shape_s, 'draw', draw_s),
                'inputs', out_inputs
            ));
            work := pg_temp.v4_prune(work, laser_id);
            work := pg_temp.v4_common(work);
            work := pg_temp.v4_simplify_laser(work, laser_id);
            work := pg_temp.v4_dedup_pure(work);
            work := pg_temp.v4_prune(work, laser_id);
            res := res || jsonb_build_array(jsonb_build_object('version', 4, 'nodes', work));
        end loop;
        if jsonb_array_length(res) > 0 then
            return res;
        end if;
    end if;

    nodes := pg_temp.v4_common(nodes);
    nodes := pg_temp.v4_dedup_pure(nodes);
    -- Prune any orphaned nodes (e.g. a strobe.rate curve cloned for hz scaling).
    declare
        out_id text;
    begin
        select key into out_id
        from jsonb_each(nodes)
        where value ->> 'kind' in ('color', 'strobe', 'aim', 'laser')
        limit 1;
        if out_id is not null then
            nodes := pg_temp.v4_prune(nodes, out_id);
        end if;
    end;
    return jsonb_build_array(jsonb_build_object('version', 4, 'nodes', nodes));
end;
$$;

-- Migrate a draft's score JSON (clips map), splitting multi-figure laser clips into `add` clips.
create or replace function pg_temp.v4_migrate_draft(score_text text) returns text
language plpgsql immutable as $$
declare
    doc jsonb := score_text::jsonb;
    clips jsonb := doc -> 'clips';
    new_clips jsonb := '{}'::jsonb;
    cid text;
    clip jsonb;
    graphs jsonb;
    i int;
    extra_id text;
begin
    if clips is null or jsonb_typeof(clips) <> 'object' then
        return score_text;
    end if;
    for cid, clip in select key, value from jsonb_each(clips) loop
        graphs := pg_temp.v4_migrate_graph(clip -> 'graph');
        new_clips := new_clips || jsonb_build_object(cid, jsonb_set(clip, '{graph}', graphs -> 0));
        if jsonb_array_length(graphs) > 1 then
            for i in 1..(jsonb_array_length(graphs) - 1) loop
                extra_id := pg_temp.v4_det_uuid(cid || ':fig:' || i::text);
                new_clips := new_clips || jsonb_build_object(
                    extra_id,
                    jsonb_set(
                        jsonb_set(clip, '{graph}', graphs -> i),
                        '{blend_mode}',
                        to_jsonb('add'::text)
                    )
                );
            end loop;
        end if;
    end loop;
    return jsonb_set(doc, '{clips}', new_clips)::text;
end;
$$;

-- ---------------------------------------------------------------------------
-- 1. Migrate clips (and insert extra `add` clips for multi-figure lasers).
-- ---------------------------------------------------------------------------

create temp table v4_clip_splits (
    orig_id text not null,
    graphs jsonb not null
);

insert into v4_clip_splits (orig_id, graphs)
select id, pg_temp.v4_migrate_graph(graph_json::jsonb)
from public.clips
where graph_json <> ''
  and graph_json <> '{}'
  and coalesce((graph_json::jsonb ->> 'version')::int, 0) < 4;

update public.clips c
set graph_json = (s.graphs -> 0)::text,
    updated_at = now()
from v4_clip_splits s
where c.id = s.orig_id;

insert into public.clips (
    id, uid, score_id, graph, "start", duration, seed, selection_seed,
    selection_json, z_index, blend_mode, inputs_json, name, graph_json,
    label, deleted_at
)
select
    pg_temp.v4_det_uuid(c.id || ':fig:' || idx::text),
    c.uid,
    c.score_id,
    c.graph,
    c."start",
    c.duration,
    c.seed,
    c.selection_seed,
    c.selection_json,
    c.z_index,
    'add',
    c.inputs_json,
    c.name,
    (s.graphs -> idx)::text,
    c.label,
    c.deleted_at
from v4_clip_splits s
join public.clips c on c.id = s.orig_id
cross join lateral generate_series(1, jsonb_array_length(s.graphs) - 1) as idx
where jsonb_array_length(s.graphs) > 1
on conflict (id) do nothing;

-- ---------------------------------------------------------------------------
-- 2. Migrate perform_patterns.
-- ---------------------------------------------------------------------------

update public.perform_patterns
set graph_json = (pg_temp.v4_migrate_graph(graph_json::jsonb) -> 0)::text,
    updated_at = now()
where graph_json <> ''
  and graph_json <> '{}'
  and coalesce((graph_json::jsonb ->> 'version')::int, 0) < 4;

-- ---------------------------------------------------------------------------
-- 3. Migrate drafts.
-- ---------------------------------------------------------------------------

update public.drafts
set base_json = pg_temp.v4_migrate_draft(base_json),
    state_json = pg_temp.v4_migrate_draft(state_json),
    updated_at = now()
where base_json like '%"version":3%'
   or base_json like '%"version": 3%'
   or state_json like '%"version":3%'
   or state_json like '%"version": 3%';

commit;
