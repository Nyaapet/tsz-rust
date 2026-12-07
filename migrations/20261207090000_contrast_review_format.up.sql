-- Marks the first version that can read persisted contrast review versions.
-- The migration ledger prevents automatic recovery to an older binary after
-- this format may have been written.
SELECT 1;
