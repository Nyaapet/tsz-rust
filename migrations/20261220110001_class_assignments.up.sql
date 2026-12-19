ALTER TABLE class_tasks
    ADD COLUMN assignment_version smallint NOT NULL DEFAULT 1 CHECK (assignment_version IN (1,2)),
    ADD COLUMN target_type text NOT NULL DEFAULT 'classes' CHECK (target_type IN ('classes','members')),
    ADD COLUMN minimum_counts jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN ended_at timestamptz,
    ADD COLUMN assigned_count bigint,
    DROP CONSTRAINT class_tasks_question_type_check;

CREATE FUNCTION class_assignment_config_valid(kinds jsonb, minima jsonb)
RETURNS boolean LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT CASE WHEN jsonb_typeof(kinds) <> 'array' OR jsonb_typeof(minima) <> 'object' THEN false ELSE
        jsonb_array_length(kinds) BETWEEN 1 AND 6
        AND (SELECT count(DISTINCT k) FROM jsonb_array_elements_text(kinds) k) = jsonb_array_length(kinds)
        AND kinds <@ '["single_choice","multi_select","spelling","follow_along","translation","dictation"]'::jsonb
        AND NOT EXISTS (SELECT FROM jsonb_each(minima) m
           WHERE NOT (kinds ? m.key) OR jsonb_typeof(m.value)<>'number' OR m.value::text !~ '^[0-9]+$')
    END
$$;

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

-- Exclusion facts never grant access to the task or its private sources.
CREATE TABLE class_task_exclusions (
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    class_id uuid NOT NULL,
    member_id uuid NOT NULL,
    student_id uuid NOT NULL,
    reason text NOT NULL CHECK(reason IN ('missing_settings','no_questions')),
    PRIMARY KEY (task_id,member_id),
    FOREIGN KEY(member_id,class_id,student_id) REFERENCES class_members(id,class_id,student_id) ON DELETE CASCADE
);
CREATE INDEX class_task_exclusions_scope ON class_task_exclusions(task_id,class_id,student_id);
