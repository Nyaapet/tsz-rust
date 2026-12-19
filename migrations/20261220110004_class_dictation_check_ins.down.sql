-- Keep all recorded days. Removing the listeners only stops future refreshes.
DROP TRIGGER check_in_class_dictation_material ON learning_dictation_materials;
DROP TRIGGER check_in_class_dictation_asset ON lexicon.audio_assets;
DROP FUNCTION check_in_class_dictation_event();
DROP VIEW class_pending_dictations;
DROP INDEX class_dictation_check_in_material, class_dictation_check_in_asset;
