-- A laser projector is the built-in `builtin:laser-projector`. One was
-- patched under the old file path after `20261112150000_laser_projectors`
-- had moved the rest, and no build can load that path any more: a fixture is
-- a built-in or a fixture of the library. This moves it the way that
-- migration moved the others.
--
-- Every build that reads the current format reads the built-in, so the
-- format does not change.

begin;

select set_config(
    'request.headers',
    '{"x-luma-actor": "migration:20261213120000_laser_projector_path", "x-luma-format": "6"}',
    true);

update public.fixtures
set fixture_path = 'builtin:laser-projector',
    model = 'Laser Projector',
    num_channels = 0,
    universe = 1,
    address = 1
where fixture_path like 'Generic/Generic-ILDA-Laser-Projector.%';

update public.venue_nodes
set catalog_ref = 'builtin:laser-projector'
where catalog_ref like 'Generic/Generic-ILDA-Laser-Projector.%';

commit;
