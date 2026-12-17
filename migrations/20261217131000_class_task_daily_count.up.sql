ALTER TABLE class_tasks
    DROP CONSTRAINT class_tasks_daily_count_check,
    ADD CONSTRAINT class_tasks_daily_count_check CHECK (daily_count BETWEEN 1 AND 999);
