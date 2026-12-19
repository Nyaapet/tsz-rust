DO $$
BEGIN
 IF EXISTS(SELECT FROM learning_tasks WHERE skill_text_config->'question_types' ? 'dictation') THEN
  RAISE EXCEPTION 'cannot downgrade while dictation plans exist';
 END IF;
END $$;
ALTER TABLE learning_skill_goals DROP CONSTRAINT learning_skill_goals_skill_check,
 ADD CONSTRAINT learning_skill_goals_skill_check CHECK(skill IN ('single_choice','multi_select','spelling','translation'));
