DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM learning_tasks WHERE follow_along_mode IS NOT NULL) THEN
        RAISE EXCEPTION 'Cannot remove follow-along support from existing learning tasks';
    END IF;
END $$;

ALTER TABLE learning_tasks DROP COLUMN follow_along_mode;
