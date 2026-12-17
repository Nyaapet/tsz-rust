ALTER TABLE class_tasks
    ADD COLUMN question_types jsonb,
    DROP CONSTRAINT class_tasks_question_type_check,
    ADD CONSTRAINT class_tasks_question_type_check CHECK (
        (question_type IN ('spelling', 'mixed') AND question_types IS NULL)
        OR (kind IN ('daily', 'longterm') AND question_type = 'configured'
            AND jsonb_typeof(question_types) IS NOT DISTINCT FROM 'array' AND jsonb_array_length(question_types) BETWEEN 1 AND 5)
    );

ALTER TABLE class_answers ADD COLUMN graded boolean NOT NULL DEFAULT true;
ALTER TABLE class_answers ADD CONSTRAINT class_answers_correct_requires_grade CHECK (graded OR NOT correct);
CREATE OR REPLACE VIEW class_coverage AS
 SELECT w.id AS work_id, count(g.id) AS total,count(a.id) AS answered,
        count(a.id) FILTER (WHERE a.correct) AS correct,
        count(a.id) FILTER (WHERE a.business_day=(statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date) AS today_answered,
        count(a.id) FILTER (WHERE a.graded) AS graded
 FROM class_works w LEFT JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 LEFT JOIN class_answers a ON a.work_id=w.id AND a.goal_id=g.id
 GROUP BY w.id;

CREATE TABLE class_translation_progress (
    question_id uuid PRIMARY KEY,
    work_id uuid NOT NULL REFERENCES class_works ON DELETE CASCADE,
    goal_id uuid NOT NULL REFERENCES class_goals ON DELETE CASCADE,
    progress jsonb NOT NULL
);
CREATE INDEX class_translation_progress_work ON class_translation_progress(work_id);
CREATE INDEX class_translation_progress_goal ON class_translation_progress(goal_id);

ALTER TABLE follow_along_questions
    ADD COLUMN class_work_id uuid REFERENCES class_works ON DELETE CASCADE,
    DROP CONSTRAINT follow_along_question_parent_check,
    ADD CONSTRAINT follow_along_question_parent_check CHECK (
        (class_work_id IS NULL AND run_id IS NOT NULL AND learning_question_id IS NULL AND position BETWEEN 1 AND 10)
        OR (class_work_id IS NULL AND run_id IS NULL AND learning_question_id IS NOT NULL AND id = learning_question_id AND position >= 1)
        OR (class_work_id IS NOT NULL AND run_id IS NULL AND learning_question_id IS NULL AND position >= 1)
    );
CREATE INDEX follow_along_questions_by_class_work ON follow_along_questions(class_work_id) WHERE class_work_id IS NOT NULL;
