DO $$ BEGIN
    IF EXISTS(SELECT FROM class_tasks WHERE assignment_version=2) THEN
        RAISE EXCEPTION 'Cannot discard v2 assignment settlements';
    END IF;
END $$;
DROP VIEW class_partial_works,class_invalid_goals,class_member_tasks;
DROP TRIGGER class_answer_end_revision ON class_answers;
DROP FUNCTION class_answer_end_revision();
CREATE OR REPLACE VIEW class_work_sources AS
 SELECT cw.id work_id,s.wordlist_id,s.position,
    CASE WHEN s.available THEN w.name ELSE '—' END AS name,
    s.available OR (cw.started_at IS NOT NULL AND s.public_generation IS NOT NULL
      AND w.id IS NOT NULL AND w.state<>'withdrawn' AND EXISTS (
        SELECT FROM wordlist_deletion_events d
        WHERE d.wordlist_id=s.wordlist_id AND d.prior_state='published' AND d.public_generation=s.public_generation
        AND d.deleted_at>cw.started_at AND d.grace_until>clock_timestamp()
        AND (t.kind<>'daily' OR (cw.started_at AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date =
           (statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date)
    )) AS allowed
 FROM class_works cw JOIN class_tasks t ON t.id=cw.task_id
 JOIN class_source_access s ON s.task_id=cw.task_id LEFT JOIN wordlists w ON w.id=s.wordlist_id;

-- Shared by the student list and question selection. A blocked goal stays in the denominator.
CREATE OR REPLACE VIEW class_available_goals AS
 SELECT w.id AS work_id,g.id AS goal_id,g.position
 FROM class_works w JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 WHERE w.closed_progress IS NULL
   AND EXISTS (SELECT FROM class_work_sources s WHERE s.work_id=w.id AND s.wordlist_id=ANY(g.sources) AND s.allowed)
   AND (g.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
        WHERE p.entry_id=g.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=g.archive_generation));
ALTER TABLE class_tasks DROP COLUMN ended_by, DROP COLUMN end_reason, DROP COLUMN end_revision;
ALTER TABLE class_works DROP COLUMN completed_day;
ALTER TABLE class_answers DROP COLUMN skipped;
