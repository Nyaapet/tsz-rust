-- Keep all recorded days. Removing the listeners only stops future refreshes.
DO $$ BEGIN
    IF to_regclass('public.learning_dictation_materials') IS NOT NULL THEN
        DROP TRIGGER IF EXISTS check_in_class_dictation_material ON learning_dictation_materials;
    END IF;
END $$;
DROP TRIGGER IF EXISTS check_in_class_dictation_asset ON lexicon.audio_assets;
DROP FUNCTION IF EXISTS check_in_class_dictation_event();
DROP VIEW IF EXISTS class_pending_dictations;
DROP INDEX IF EXISTS class_dictation_check_in_material, class_dictation_check_in_asset;
