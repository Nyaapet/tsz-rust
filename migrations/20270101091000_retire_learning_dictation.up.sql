-- Retire the C端 dictation skill, its playback evidence and class check-in state.

-- Remove personal plans and runs whose frozen configuration or question data
-- still depends on the retired skill before tightening the skill constraint.
DELETE FROM learning_tasks
WHERE COALESCE(skill_text_config->'question_types' ? 'dictation', false);
DELETE FROM learning_runs
WHERE id IN (
    SELECT run_id FROM learning_questions
    WHERE answer_snapshot ? 'dictation'
);
DELETE FROM learning_skill_goals WHERE skill='dictation';

-- Remove dictation-only class assignments. Mixed assignments keep their other
-- question types and minima, while already-materialised dictation goals and
-- answers are discarded.
DELETE FROM class_tasks
WHERE question_type='configured'
  AND COALESCE(question_types ? 'dictation', false)
  AND jsonb_array_length(question_types)=1;
UPDATE class_tasks
SET question_types=(
        SELECT jsonb_agg(value ORDER BY ord)
        FROM jsonb_array_elements(question_types) WITH ORDINALITY AS e(value,ord)
        WHERE value <> '"dictation"'::jsonb
    ),
    minimum_counts=(
        SELECT COALESCE(jsonb_object_agg(key,value), '{}'::jsonb)
        FROM jsonb_each(minimum_counts)
        WHERE key <> 'dictation'
    ),
    revision=revision+1
WHERE question_type='configured' AND COALESCE(question_types ? 'dictation', false);
DELETE FROM class_progress_sources
WHERE answer_id IN (
    SELECT a.id
    FROM class_answers a
    LEFT JOIN class_goals g ON g.id=a.goal_id
    WHERE a.question_type='dictation' OR g.exercise#>'{answer,dictation}' IS NOT NULL
);
DELETE FROM class_answers a
USING class_goals g
WHERE a.goal_id=g.id
  AND (a.question_type='dictation' OR g.exercise#>'{answer,dictation}' IS NOT NULL);
DELETE FROM class_answers WHERE question_type='dictation';
DELETE FROM class_goals WHERE exercise#>'{answer,dictation}' IS NOT NULL;

DROP TRIGGER IF EXISTS check_in_class_dictation_material ON learning_dictation_materials;
DROP TRIGGER IF EXISTS check_in_class_dictation_asset ON lexicon.audio_assets;
DROP FUNCTION IF EXISTS check_in_class_dictation_event();
DROP VIEW IF EXISTS class_pending_dictations;
DROP INDEX IF EXISTS class_dictation_check_in_material, class_dictation_check_in_asset;
DROP TABLE IF EXISTS class_dictation_playbacks, learning_dictation_playbacks, learning_dictation_materials CASCADE;

ALTER TABLE learning_skill_goals DROP CONSTRAINT IF EXISTS learning_skill_goals_skill_check;
ALTER TABLE learning_skill_goals ADD CONSTRAINT learning_skill_goals_skill_check
    CHECK(skill IN ('single_choice','multi_select','spelling','translation'));

CREATE OR REPLACE FUNCTION class_assignment_config_valid(kinds jsonb, minima jsonb)
RETURNS boolean LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT CASE WHEN jsonb_typeof(kinds) <> 'array' OR jsonb_typeof(minima) <> 'object' THEN false ELSE
        jsonb_array_length(kinds) BETWEEN 1 AND 6
        AND (SELECT count(DISTINCT k) FROM jsonb_array_elements_text(kinds) k) = jsonb_array_length(kinds)
        AND kinds <@ '["single_choice","multi_select","spelling","follow_along","translation"]'::jsonb
        AND NOT EXISTS (SELECT FROM jsonb_each(minima) m
           WHERE NOT (kinds ? m.key) OR jsonb_typeof(m.value)<>'number' OR m.value::text !~ '^[0-9]+$')
    END
$$;

ALTER TABLE class_tasks DROP CONSTRAINT IF EXISTS class_tasks_question_type_check;
ALTER TABLE class_tasks ADD CONSTRAINT class_tasks_question_type_check CHECK (
    (assignment_version=1 AND target_type='classes' AND minimum_counts='{}'::jsonb AND (
        (question_type IN ('spelling','mixed') AND question_types IS NULL)
        OR (kind IN ('daily','longterm') AND question_type='configured'
            AND jsonb_typeof(question_types) IS NOT DISTINCT FROM 'array' AND jsonb_array_length(question_types) BETWEEN 1 AND 5)
    ))
    OR (assignment_version=2 AND question_type='configured' AND question_types IS NOT NULL
        AND class_assignment_config_valid(question_types,minimum_counts)
        AND (kind='longterm' OR (kind='daily' AND start_date IS NOT NULL AND end_date IS NOT NULL)))
);

-- Dropping the material table with CASCADE removes the historical availability
-- view. Recreate its remaining, non-dictation contract for class practice.
CREATE OR REPLACE VIEW class_available_goals AS
SELECT w.id AS work_id,g.id AS goal_id,g.position
FROM class_works w JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
JOIN class_tasks t ON t.id=w.task_id
WHERE w.closed_progress IS NULL
  AND EXISTS (SELECT FROM class_work_sources s
              WHERE s.work_id=w.id AND s.wordlist_id=ANY(g.sources) AND s.allowed)
  AND (g.entry_id IS NULL OR EXISTS(
      SELECT FROM learning_source.current_publications p
      WHERE p.entry_id=g.entry_id AND p.teaching_eligible
        AND p.wordlist_archive_generation=g.archive_generation))
  AND (t.assignment_version=1 OR check_in_available(g.exercise->'answer',true));
