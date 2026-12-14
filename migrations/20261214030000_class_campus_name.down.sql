LOCK TABLE campuses, teacher_classes IN ACCESS EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (
        SELECT FROM teacher_classes c
        LEFT JOIN campuses p ON p.id = c.campus_id
        WHERE c.campus_id IS NULL OR c.campus_name IS DISTINCT FROM p.name
    ) THEN
        RAISE EXCEPTION 'Cannot remove class campus names after teachers have saved them';
    END IF;
END $$;

CREATE OR REPLACE VIEW teacher_class_counts AS
 SELECT c.id,c.name,c.code,c.campus_id,c.created_at,c.teacher_id,p.name AS campus_name,
 (SELECT count(*) FROM class_members m WHERE m.class_id=c.id AND status='approved') AS member_count,
 (SELECT count(*) FROM class_members m LEFT JOIN student_profiles s ON s.user_id=m.student_id
    WHERE m.class_id=c.id AND status='approved' AND (s.cefr_level IS NULL OR s.english_variant IS NULL)) AS missing_settings,
 (SELECT count(*) FROM class_members m WHERE m.class_id=c.id AND status='pending') AS pending_count,
 (SELECT count(*) FROM class_sources s WHERE s.task_id=c.id) AS wordlist_count,
 (SELECT count(*) FROM class_targets t WHERE t.class_id=c.id
    AND EXISTS (SELECT 1 FROM class_sources s WHERE s.task_id=t.task_id)) AS task_count
 FROM teacher_classes c JOIN campuses p ON p.id=c.campus_id;

ALTER TABLE teacher_classes
    ALTER COLUMN campus_id SET NOT NULL,
    DROP COLUMN campus_name;
