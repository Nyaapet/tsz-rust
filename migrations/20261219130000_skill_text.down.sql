DO $$ BEGIN
 IF EXISTS(SELECT FROM learning_tasks WHERE skill_text_config IS NOT NULL)
 OR EXISTS(SELECT FROM learning_skill_recognition) THEN
   RAISE EXCEPTION 'Cannot discard skill text practice history';
 END IF;
END $$;
DROP TABLE learning_skill_recognition;
ALTER TABLE learning_skill_remedies DROP COLUMN graded, DROP COLUMN translation_progress;
ALTER TABLE learning_skill_evidence DROP COLUMN confused,DROP COLUMN missed,DROP COLUMN assisted_use,DROP COLUMN independent_use;
ALTER TABLE learning_skill_goals DROP COLUMN recognition_keys, DROP CONSTRAINT learning_skill_goals_skill_check,
 ADD CONSTRAINT learning_skill_goals_skill_check CHECK(skill IN ('single_choice','spelling'));
ALTER TABLE learning_tasks DROP COLUMN skill_text_config;
