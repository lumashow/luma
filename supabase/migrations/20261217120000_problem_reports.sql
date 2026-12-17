-- "Report a problem": what a person wrote, and the app's recent log where
-- they left it in.
--
-- The table takes rows through the function below and gives none back: no
-- client reads it, not even the account that wrote the report. People who
-- work on Luma read it in the dashboard. A report goes with its account.
--
-- Server only: nothing here syncs, so there is no local migration and no
-- sync rule.

begin;

create table public.problem_reports (
    id uuid primary key default gen_random_uuid(),
    uid uuid not null references auth.users (id) on delete cascade,
    note text not null check (length(note) between 1 and 10000),
    -- The build, the machine and the log, as the person read them.
    details text check (length(details) <= 200000),
    created_at timestamptz not null default now()
);

create index problem_reports_uid_idx on public.problem_reports (uid, created_at);

alter table public.problem_reports enable row level security;
revoke all on public.problem_reports from anon, public, authenticated;

-- File a report as the caller. Twenty a day is more than a person writes and
-- less than a program could fill the table with.
create function public.report_problem (note text, details text default null) returns void
language plpgsql
volatile
security definer
set search_path = ''
as $$
begin
    if (select count(*) from public.problem_reports held
        where held.uid = auth.uid()
          and held.created_at > now() - interval '1 day') >= 20 then
        raise exception 'too many reports today' using errcode = 'P0001';
    end if;
    insert into public.problem_reports (uid, note, details)
    values (auth.uid(), report_problem.note, report_problem.details);
end;
$$;

revoke all on function public.report_problem (text, text) from public, anon;
grant execute on function public.report_problem (text, text) to authenticated;

notify pgrst, 'reload schema';

commit;
