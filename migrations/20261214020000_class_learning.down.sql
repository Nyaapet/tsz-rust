LOCK TABLE class_members, class_tasks IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM class_members) OR EXISTS (SELECT 1 FROM class_tasks) THEN
        RAISE EXCEPTION 'Cannot roll back class membership and learning history';
    END IF;
END $$;
DROP TRIGGER class_learning_settings ON student_profiles;
DROP FUNCTION activate_class_learning();
DROP VIEW class_available_goals;
DROP VIEW class_work_sources;
DROP VIEW class_coverage, class_source_access;
DROP TRIGGER wordlist_classroom_grant ON wordlists;
DROP FUNCTION revoke_classroom_source();
ALTER TABLE wordlists DROP COLUMN classroom_generation;
DROP VIEW teacher_class_counts;
DROP TABLE class_task_reports, class_receipts, class_progress_sources, class_answers,
    class_recipients, class_works, class_goals, class_sources, class_targets, class_tasks,
    class_lookup_limits, class_members;
