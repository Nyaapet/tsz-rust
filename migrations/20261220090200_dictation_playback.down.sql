DO $$
BEGIN
    IF EXISTS (SELECT FROM learning_dictation_playbacks) THEN
        RAISE EXCEPTION 'Cannot remove existing dictation playback evidence';
    END IF;
END $$;
DROP TABLE learning_dictation_playbacks;
