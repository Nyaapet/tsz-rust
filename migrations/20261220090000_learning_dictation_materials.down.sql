DO $$
BEGIN
    IF EXISTS (SELECT FROM learning_dictation_materials) THEN
        RAISE EXCEPTION 'Cannot remove registered dictation materials';
    END IF;
END $$;
DROP TABLE learning_dictation_materials;
