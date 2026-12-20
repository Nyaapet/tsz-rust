-- A derived identity only. Membership, catalogue access and availability
-- are always evaluated under the current learner's source locks.
CREATE TABLE learning_initial_choice_batches (
    cycle_id uuid PRIMARY KEY REFERENCES learning_cycles(id) ON DELETE CASCADE,
    signature bytea NOT NULL CHECK (octet_length(signature) = 32)
);

-- A later edit, materialization or progress change invalidates the identity.
-- Use transition tables so a bulk operation does not fire one query per unit.
CREATE FUNCTION invalidate_initial_choice_batch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM learning_initial_choice_batches
    WHERE cycle_id IN (SELECT cycle_id FROM changed_units);
    RETURN NULL;
END
$$;
CREATE TRIGGER initial_choice_insert AFTER INSERT ON learning_cycle_units
    REFERENCING NEW TABLE AS changed_units
    FOR EACH STATEMENT EXECUTE FUNCTION invalidate_initial_choice_batch();
CREATE TRIGGER initial_choice_update AFTER UPDATE ON learning_cycle_units
    REFERENCING OLD TABLE AS changed_units
    FOR EACH STATEMENT EXECUTE FUNCTION invalidate_initial_choice_batch();
CREATE TRIGGER initial_choice_move AFTER UPDATE ON learning_cycle_units
    REFERENCING NEW TABLE AS changed_units
    FOR EACH STATEMENT EXECUTE FUNCTION invalidate_initial_choice_batch();
CREATE TRIGGER initial_choice_delete AFTER DELETE ON learning_cycle_units
    REFERENCING OLD TABLE AS changed_units
    FOR EACH STATEMENT EXECUTE FUNCTION invalidate_initial_choice_batch();

-- Registering or removing test-only publications changes next_entries even
-- when the entry itself was not edited by the same transaction.
CREATE TRIGGER choice_preview_catalogue_version
    AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON lexicon_next.test_resource_entries
    FOR EACH STATEMENT EXECUTE FUNCTION learning_source.bump_choice_preview_catalogue_version();
