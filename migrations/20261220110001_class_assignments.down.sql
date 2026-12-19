DO $$ BEGIN
  IF EXISTS (SELECT FROM class_tasks WHERE assignment_version=2)
      OR EXISTS (SELECT FROM class_task_exclusions) THEN
    RAISE EXCEPTION 'Assignment recipients or v2 tasks still exist';
  END IF;
END $$;
DROP TABLE class_task_exclusions;
ALTER TABLE class_tasks DROP CONSTRAINT class_tasks_question_type_check,
    DROP COLUMN assignment_version, DROP COLUMN target_type, DROP COLUMN minimum_counts,
    DROP COLUMN ended_at, DROP COLUMN assigned_count,
    ADD CONSTRAINT class_tasks_question_type_check CHECK (
        (question_type IN ('spelling', 'mixed') AND question_types IS NULL)
        OR (kind IN ('daily','longterm') AND question_type = 'configured'
            AND jsonb_typeof(question_types) IS NOT DISTINCT FROM 'array' AND jsonb_array_length(question_types) BETWEEN 1 AND 5)
    );
DROP FUNCTION class_assignment_config_valid(jsonb,jsonb);
