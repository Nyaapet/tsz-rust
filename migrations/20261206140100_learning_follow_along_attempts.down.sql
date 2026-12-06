DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM follow_along_questions WHERE learning_question_id IS NOT NULL) THEN
        RAISE EXCEPTION 'Cannot remove task follow-along support while its assessment data exists';
    END IF;
END $$;

DROP INDEX follow_along_questions_by_learning_question;
ALTER TABLE follow_along_questions
    DROP CONSTRAINT follow_along_question_parent_check,
    DROP COLUMN learning_question_id,
    ALTER COLUMN run_id SET NOT NULL,
    ADD CONSTRAINT follow_along_questions_position_check CHECK (position BETWEEN 1 AND 10);
