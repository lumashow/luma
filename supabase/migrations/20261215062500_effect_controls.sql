-- Both updater channels must already carry readers that retain editor fields.
create or replace function public.data_format() returns integer
language sql
stable
set search_path = ''
as $$ select 7 $$;
