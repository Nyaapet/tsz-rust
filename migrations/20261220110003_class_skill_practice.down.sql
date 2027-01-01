DO $$
DECLARE has_playbacks boolean;
BEGIN
    IF to_regclass('public.class_remedies') IS NOT NULL
       AND EXISTS (SELECT FROM class_remedies) THEN
        RAISE EXCEPTION 'Cannot downgrade while class corrections or playback authorizations exist';
    END IF;
    IF to_regclass('public.class_dictation_playbacks') IS NOT NULL THEN
        EXECUTE 'SELECT EXISTS (SELECT FROM class_dictation_playbacks)' INTO has_playbacks;
        IF has_playbacks THEN
            RAISE EXCEPTION 'Cannot downgrade while class corrections or playback authorizations exist';
        END IF;
    END IF;
END $$;
DROP VIEW class_remedy_targets;
DROP TABLE IF EXISTS class_dictation_playbacks;
DROP TABLE IF EXISTS class_remedies;
ALTER TABLE class_answers DROP CONSTRAINT class_answers_id_work_key;
