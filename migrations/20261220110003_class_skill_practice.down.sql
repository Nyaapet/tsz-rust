DO $$
BEGIN
    IF EXISTS (SELECT FROM class_remedies) OR EXISTS (SELECT FROM class_dictation_playbacks) THEN
        RAISE EXCEPTION 'Cannot downgrade while class corrections or playback authorizations exist';
    END IF;
END $$;
DROP VIEW class_remedy_targets;
DROP TABLE class_dictation_playbacks;
DROP TABLE class_remedies;
ALTER TABLE class_answers DROP CONSTRAINT class_answers_id_work_key;
