-- The fixture whose console number a light goes by (MVR's `multipatch`). No
-- foreign key: a link outlives the fixture it names, so that undo and the next
-- file still have it.
ALTER TABLE fixtures ADD COLUMN multipatch_of TEXT;
