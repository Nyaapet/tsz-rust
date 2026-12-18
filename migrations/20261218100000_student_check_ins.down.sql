-- Student history cannot be rebuilt from current memberships.
DO $$
BEGIN
    IF EXISTS (SELECT FROM check_in_slots) THEN
        RAISE EXCEPTION 'retained check-in history requires student_check_ins';
    END IF;
END $$;
DROP TRIGGER check_in_teacher_account ON users;
DROP TRIGGER check_in_teacher ON teacher_profiles;
DROP TRIGGER check_in_profile ON student_profiles;
DROP TRIGGER check_in_audio ON lexicon.audio_assets;
DROP TRIGGER check_in_list_removed ON wordlists;
DROP TRIGGER check_in_entry ON lexicon.entries;
DROP TRIGGER check_in_entry ON lexicon_next.entries;
DROP TRIGGER check_in_list ON wordlists;
DROP TRIGGER check_in_class_answer ON class_answers;
DROP TRIGGER check_in_work ON class_works;
DROP TRIGGER check_in_answer ON learning_answers;
DROP TRIGGER check_in_run ON learning_runs;
DROP TRIGGER check_in_replacement ON check_in_replacements;
DROP TRIGGER check_in_remove_cycle ON learning_cycles;
DROP FUNCTION check_in_remove_replacements();
DROP TABLE check_in_replacements;
DROP INDEX check_in_multi_active;
DROP TRIGGER check_in_cycle ON learning_cycle_requests;
DROP TRIGGER check_in_assignment ON learning_tasks;
DROP FUNCTION check_in_source_event(),check_in_work_event(),check_in_learning_event();
DROP FUNCTION check_in_class(uuid,date),check_in_personal(uuid,date),check_in_cut(text,uuid,date);
DROP TABLE check_in_slots,check_in_calendar,check_in_legacy_supply;
DROP FUNCTION check_in_day(timestamptz);
DROP INDEX check_in_source_tasks,check_in_legacy_pending;
ALTER TABLE learning_tasks DROP COLUMN legacy_supply_ready;
DROP INDEX check_in_question_dependencies,check_in_unit_dependencies,check_in_goal_dependencies;
DROP FUNCTION check_in_available(jsonb,boolean),check_in_dependencies(jsonb),check_in_owner_enabled(uuid);
