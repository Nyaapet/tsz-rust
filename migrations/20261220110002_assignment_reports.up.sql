ALTER TABLE class_answers ADD COLUMN skipped boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT class_answers_skip_check CHECK (NOT skipped OR (question_type='follow_along' AND NOT graded));
ALTER TABLE class_works ADD COLUMN completed_day date;
ALTER TABLE class_tasks
    ADD COLUMN ended_by uuid REFERENCES users ON DELETE CASCADE,
    ADD COLUMN end_reason text,
    ADD COLUMN end_revision bigint NOT NULL DEFAULT 1,
    ADD CONSTRAINT class_tasks_end_check CHECK (
        (ended_at IS NULL AND ended_by IS NULL AND end_reason IS NULL)
        OR (assignment_version=2 AND ended_at IS NOT NULL AND ended_by IS NOT DISTINCT FROM teacher_id
            AND end_reason IS NOT DISTINCT FROM 'teacher'));

-- Independent from the question identity and frozen report generation. A first
-- answer committed while a teacher is confirming closure invalidates the prompt.
CREATE FUNCTION class_answer_end_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE class_tasks t SET end_revision=end_revision+1
    FROM class_works w WHERE w.id=NEW.work_id AND t.id=w.task_id AND t.assignment_version=2 AND t.ended_at IS NULL;
    RETURN NULL;
END $$;
CREATE TRIGGER class_answer_end_revision AFTER INSERT ON class_answers
    FOR EACH ROW EXECUTE FUNCTION class_answer_end_revision();

-- Student cards and direct links must start at the same membership episode.
-- Whole-class synopses remain visible without granting a work or its sources.
CREATE VIEW class_member_tasks AS
SELECT m.id member_id,m.class_id,t.id task_id,t.assignment_version,r.work_id
FROM class_members m JOIN class_targets x ON x.class_id=m.class_id
JOIN teacher_classes c ON c.id=x.class_id
JOIN class_tasks t ON t.id=x.task_id AND t.teacher_id=c.teacher_id
LEFT JOIN class_recipients r ON r.task_id=t.id AND r.class_id=x.class_id AND r.member_id=m.id
WHERE m.status='approved' AND (t.target_type='classes' OR r.work_id IS NOT NULL)
  AND EXISTS(SELECT FROM class_sources s WHERE s.task_id=t.id);

-- Legacy deletion grace does not transfer to a v2 assignment. A closed
-- assignment cannot issue a fresh question, audio grant or daily obligation.
CREATE OR REPLACE VIEW class_work_sources AS
 SELECT cw.id work_id,s.wordlist_id,s.position,
    CASE WHEN s.available THEN w.name ELSE '—' END AS name,
    t.ended_at IS NULL AND (s.available OR (t.assignment_version=1 AND cw.started_at IS NOT NULL AND s.public_generation IS NOT NULL
      AND w.id IS NOT NULL AND w.state<>'withdrawn' AND EXISTS (
        SELECT FROM wordlist_deletion_events d
        WHERE d.wordlist_id=s.wordlist_id AND d.prior_state='published' AND d.public_generation=s.public_generation
        AND d.deleted_at>cw.started_at AND d.grace_until>clock_timestamp()
        AND (t.kind<>'daily' OR (cw.started_at AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date =
           (statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date)
    ))) AS allowed
 FROM class_works cw JOIN class_tasks t ON t.id=cw.task_id
 JOIN class_source_access s ON s.task_id=cw.task_id LEFT JOIN wordlists w ON w.id=s.wordlist_id;

CREATE OR REPLACE VIEW class_available_goals AS
 SELECT w.id AS work_id,g.id AS goal_id,g.position
 FROM class_works w JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 JOIN class_tasks t ON t.id=w.task_id
 WHERE w.closed_progress IS NULL
   AND EXISTS (SELECT FROM class_work_sources s WHERE s.work_id=w.id AND s.wordlist_id=ANY(g.sources) AND s.allowed)
   AND (g.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
        WHERE p.entry_id=g.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=g.archive_generation))
   AND (t.assignment_version=1 OR (check_in_available(g.exercise->'answer',true)
        AND (g.exercise#>'{answer,dictation}' IS NULL OR EXISTS (
            SELECT FROM learning_dictation_materials m JOIN lexicon.audio_assets asset ON asset.id=m.asset_id
            WHERE m.id=(g.exercise#>>'{answer,dictation,material_id}')::uuid
              AND m.asset_id=(g.exercise#>>'{answer,dictation,asset_id}')::uuid AND m.enabled
              AND asset.reclamation_started_at IS NULL))));

-- Only irreversible generation changes or a permanently retired recording
-- settle an unanswered goal. A disabled owner, unavailable service or a
-- temporarily disabled material only suspends access.
CREATE VIEW class_invalid_goals AS
 SELECT w.id work_id,g.id goal_id
 FROM class_works w JOIN class_tasks t ON t.id=w.task_id AND t.assignment_version=2
 JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 WHERE w.closed_progress IS NULL AND t.ended_at IS NULL
   AND NOT EXISTS(SELECT FROM class_answers a WHERE a.work_id=w.id AND a.goal_id=g.id)
   AND (
      NOT EXISTS (SELECT FROM class_sources s JOIN wordlists l ON l.id=s.wordlist_id
        WHERE s.task_id=t.id AND s.wordlist_id=ANY(g.sources) AND s.grant_generation=l.classroom_generation
          AND (s.public_generation IS NULL OR s.public_generation=l.learning_public_generation))
      OR EXISTS(SELECT FROM learning_source.entries e WHERE e.id=g.entry_id
            AND e.wordlist_archive_generation<>g.archive_generation)
      -- A newer Next publication permanently supersedes the frozen option.
      -- A temporarily unavailable current publication only pauses practice.
      OR EXISTS (
          SELECT FROM (
            SELECT opt FROM jsonb_path_query(g.exercise, '$.answer.choice.content.options[*].candidate.source') opt
            WHERE (g.exercise#>>'{answer,choice,deferred}') IS DISTINCT FROM 'true'
            UNION ALL SELECT opt FROM jsonb_path_query(g.exercise, '$.answer.multi_select.options[*].source') opt
          ) options
          JOIN lexicon_next.publications original ON original.id=(opt->>'publication_id')::uuid
            AND original.entry_id=(opt->>'entry_id')::uuid
          JOIN lexicon_next.publications newer ON newer.entry_id=original.entry_id
            AND newer.lifecycle_revision>original.lifecycle_revision)
      OR (COALESCE(g.exercise#>>'{answer,dictation,asset_id}',g.exercise#>>'{answer,follow_along,asset_id}') IS NOT NULL
          AND NOT EXISTS(SELECT FROM lexicon.audio_assets a WHERE a.id=COALESCE(
              g.exercise#>>'{answer,dictation,asset_id}',g.exercise#>>'{answer,follow_along,asset_id}')::uuid
              AND a.reclamation_started_at IS NULL))
   );

CREATE VIEW class_partial_works AS
 SELECT i.work_id,count(*) invalid_count
 FROM class_invalid_goals i JOIN class_coverage v ON v.work_id=i.work_id
 GROUP BY i.work_id,v.total,v.answered HAVING count(*)=v.total-v.answered;
