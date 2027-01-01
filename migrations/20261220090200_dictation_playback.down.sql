DO $$
DECLARE has_playbacks boolean;
BEGIN
    IF to_regclass('public.learning_dictation_playbacks') IS NOT NULL THEN
        EXECUTE 'SELECT EXISTS (SELECT FROM learning_dictation_playbacks)' INTO has_playbacks;
        IF has_playbacks THEN
            RAISE EXCEPTION 'Cannot remove existing dictation playback evidence';
        END IF;
    END IF;
END $$;
DROP TABLE IF EXISTS learning_dictation_playbacks;
