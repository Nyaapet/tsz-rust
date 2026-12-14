LOCK TABLE campuses, teacher_classes IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM campuses) OR EXISTS (SELECT 1 FROM teacher_classes) THEN
        RAISE EXCEPTION 'Cannot remove a populated campus directory or teacher classes';
    END IF;
END $$;
DROP TABLE teacher_classes;
DROP TABLE campuses;
