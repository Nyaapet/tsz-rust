ALTER TABLE learning_skill_goals DROP CONSTRAINT learning_skill_goals_skill_check,
 ADD CONSTRAINT learning_skill_goals_skill_check CHECK(skill IN ('single_choice','multi_select','spelling','translation','dictation'));
