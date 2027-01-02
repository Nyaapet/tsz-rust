ALTER TABLE learning_skill_goals DROP CONSTRAINT IF EXISTS learning_skill_goals_skill_check;
ALTER TABLE learning_skill_goals ADD CONSTRAINT learning_skill_goals_skill_check
    CHECK(skill IN ('follow_along','single_choice','multi_select','spelling','translation'));
