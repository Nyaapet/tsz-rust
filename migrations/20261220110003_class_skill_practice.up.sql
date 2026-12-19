-- A correction always refers to one first answer of the same execution.
-- Deliberately separate from personal learning runs and their reward sources.
ALTER TABLE class_answers ADD CONSTRAINT class_answers_id_work_key UNIQUE(id,work_id);
CREATE TABLE class_remedies (
    id uuid PRIMARY KEY,
    work_id uuid NOT NULL,
    answer_id uuid NOT NULL,
    attempt smallint NOT NULL CHECK (attempt IN (1,2)),
    issue_key uuid NOT NULL,
    exercise jsonb NOT NULL,
    answer_key uuid,
    answer_hash bytea,
    correct boolean,
    graded boolean,
    answered_at timestamptz,
    FOREIGN KEY(answer_id,work_id) REFERENCES class_answers(id,work_id) ON DELETE CASCADE,
    UNIQUE(work_id,issue_key),
    UNIQUE(work_id,answer_key),
    UNIQUE(id,work_id),
    UNIQUE(answer_id,attempt),
    CHECK ((answered_at IS NOT NULL) = (correct IS NOT NULL)
       AND (answered_at IS NOT NULL) = (graded IS NOT NULL)
       AND (answered_at IS NOT NULL) = (answer_key IS NOT NULL)
       AND (answered_at IS NOT NULL) = (answer_hash IS NOT NULL)
       AND (graded OR NOT correct))
);
CREATE UNIQUE INDEX class_remedies_current ON class_remedies(work_id) WHERE answered_at IS NULL;
CREATE TABLE class_dictation_playbacks (
    question_id uuid PRIMARY KEY,
    work_id uuid NOT NULL REFERENCES class_works ON DELETE CASCADE,
    goal_id uuid NOT NULL REFERENCES class_goals ON DELETE CASCADE,
    remedy_id uuid,
    FOREIGN KEY(remedy_id,work_id) REFERENCES class_remedies(id,work_id) ON DELETE CASCADE,
    CHECK (remedy_id IS NULL OR remedy_id=question_id)
);
CREATE INDEX class_dictation_playbacks_work ON class_dictation_playbacks(work_id,goal_id);

-- Use actual first-answer order, including unavailable goals skipped at delivery.
-- Daily quotas reset the display batch. A long-term batch survives day changes.
CREATE VIEW class_remedy_targets AS
SELECT work_id,id answer_id,goal_id,accepted_at,prior,last_try
FROM (
    SELECT ranked.*,
           count(*) OVER batch AS batch_size,
           sum(prior) OVER batch AS attempts
    FROM (
        SELECT a.work_id,a.id,a.goal_id,a.accepted_at,a.business_day,
               a.graded AND NOT a.correct OR a.skipped AS needs_practice,
               t.daily_count, w.completed_day,
               CASE WHEN t.kind='daily' THEN a.business_day END AS learning_day,
               (row_number() OVER (PARTITION BY a.work_id,CASE WHEN t.kind='daily' THEN a.business_day END
                                  ORDER BY a.accepted_at,a.id)-1)/20 AS batch_no,
               history.*
        FROM class_answers a JOIN class_works w ON w.id=a.work_id
        JOIN class_tasks t ON t.id=w.task_id AND t.assignment_version=2
        CROSS JOIN LATERAL (
            SELECT count(*) prior,coalesce(bool_or(r.correct),false) corrected,
                   coalesce(max(r.answered_at),a.accepted_at) last_try
            FROM class_remedies r WHERE r.answer_id=a.id
        ) history
    ) ranked
    WINDOW batch AS (PARTITION BY work_id,learning_day,batch_no)
) eligible
WHERE needs_practice AND NOT corrected AND prior<2 AND attempts < (batch_size+1)/2
  AND (batch_size=20 OR completed_day IS NOT NULL OR batch_no*20+batch_size=daily_count
       OR learning_day<(statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date);
