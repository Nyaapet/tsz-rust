-- This constraint rejects rollback while any configured task still exists.
ALTER TABLE class_tasks
    DROP CONSTRAINT class_tasks_question_type_check,
    ADD CONSTRAINT class_tasks_question_type_check CHECK (question_type IN ('spelling', 'mixed')),
    DROP COLUMN question_types;

ALTER TABLE follow_along_questions
    DROP CONSTRAINT follow_along_question_parent_check,
    ADD CONSTRAINT follow_along_question_parent_check CHECK (
        (run_id IS NOT NULL AND learning_question_id IS NULL AND position BETWEEN 1 AND 10)
        OR (run_id IS NULL AND learning_question_id IS NOT NULL AND id = learning_question_id AND position >= 1)
    ),
    DROP COLUMN class_work_id;
DROP TABLE class_translation_progress;
DROP VIEW class_coverage;
ALTER TABLE class_answers DROP COLUMN graded;
CREATE VIEW class_coverage AS
 SELECT w.id AS work_id, count(g.id) AS total,count(a.id) AS answered,
        count(a.id) FILTER (WHERE a.correct) AS correct,
        count(a.id) FILTER (WHERE a.business_day=(statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date) AS today_answered
 FROM class_works w LEFT JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 LEFT JOIN class_answers a ON a.work_id=w.id AND a.goal_id=g.id
 GROUP BY w.id;
