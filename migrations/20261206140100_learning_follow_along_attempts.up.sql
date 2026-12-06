-- Both practice entry points use the same attempt and cancellation lifecycle.
ALTER TABLE follow_along_questions
    ALTER COLUMN run_id DROP NOT NULL,
    ADD COLUMN learning_question_id uuid REFERENCES learning_questions(id) ON DELETE CASCADE,
    DROP CONSTRAINT follow_along_questions_position_check,
    ADD CONSTRAINT follow_along_question_parent_check CHECK (
        (run_id IS NOT NULL AND learning_question_id IS NULL AND position BETWEEN 1 AND 10)
        OR (run_id IS NULL AND learning_question_id IS NOT NULL AND id = learning_question_id AND position >= 1)
    );
CREATE INDEX follow_along_questions_by_learning_question
    ON follow_along_questions(learning_question_id) WHERE learning_question_id IS NOT NULL;
