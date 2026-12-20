alter table public.fixtures add column if not exists fixture_number text;

notify pgrst, 'reload schema';
