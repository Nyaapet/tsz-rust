DO $$
DECLARE has_materials boolean;
BEGIN
    IF to_regclass('public.learning_dictation_materials') IS NOT NULL THEN
        EXECUTE 'SELECT EXISTS (SELECT FROM learning_dictation_materials)' INTO has_materials;
        IF has_materials THEN
            RAISE EXCEPTION 'Cannot remove registered dictation materials';
        END IF;
    END IF;
END $$;
DROP TABLE IF EXISTS learning_dictation_materials;
