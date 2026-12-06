DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM learning_tasks WHERE translation_mode IS NOT NULL)
        OR EXISTS (SELECT 1 FROM learning_questions WHERE translation_progress IS NOT NULL) THEN
        RAISE EXCEPTION 'Cannot remove translation tasks or in-progress answers';
    END IF;
END $$;

ALTER TABLE learning_questions DROP COLUMN translation_progress;
ALTER TABLE learning_tasks DROP COLUMN translation_mode;
