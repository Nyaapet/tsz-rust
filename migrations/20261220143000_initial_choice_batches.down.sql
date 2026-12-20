DROP TRIGGER IF EXISTS choice_preview_catalogue_version ON lexicon_next.test_resource_entries;
DROP TRIGGER initial_choice_delete ON learning_cycle_units;
DROP TRIGGER initial_choice_move ON learning_cycle_units;
DROP TRIGGER initial_choice_update ON learning_cycle_units;
DROP TRIGGER initial_choice_insert ON learning_cycle_units;
DROP FUNCTION invalidate_initial_choice_batch();
DROP TABLE learning_initial_choice_batches;
