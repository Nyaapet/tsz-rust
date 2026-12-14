ALTER TABLE teacher_classes
    ADD COLUMN campus_name TEXT CHECK (
        campus_name = btrim(campus_name) AND char_length(campus_name) BETWEEN 1 AND 50
    ),
    ALTER COLUMN campus_id DROP NOT NULL;

UPDATE teacher_classes c SET campus_name = p.name
FROM campuses p WHERE p.id = c.campus_id;

-- Keep the legacy FK and directory until all deployments have switched.
CREATE OR REPLACE VIEW teacher_class_counts AS
 SELECT c.id,c.name,c.code,c.campus_id,c.created_at,c.teacher_id,c.campus_name,
 (SELECT count(*) FROM class_members m WHERE m.class_id=c.id AND status='approved') AS member_count,
 (SELECT count(*) FROM class_members m LEFT JOIN student_profiles s ON s.user_id=m.student_id
    WHERE m.class_id=c.id AND status='approved' AND (s.cefr_level IS NULL OR s.english_variant IS NULL)) AS missing_settings,
 (SELECT count(*) FROM class_members m WHERE m.class_id=c.id AND status='pending') AS pending_count,
 (SELECT count(*) FROM class_sources s WHERE s.task_id=c.id) AS wordlist_count,
 (SELECT count(*) FROM class_targets t WHERE t.class_id=c.id
    AND EXISTS (SELECT 1 FROM class_sources s WHERE s.task_id=t.task_id)) AS task_count
 FROM teacher_classes c;
