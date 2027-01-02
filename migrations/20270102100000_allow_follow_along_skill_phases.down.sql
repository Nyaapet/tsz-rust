DO $$
BEGIN
    IF EXISTS (SELECT FROM learning_skill_goals WHERE skill='follow_along') THEN
        RAISE EXCEPTION 'Cannot remove follow-along skill phase support while goals exist';
    END IF;
END $$;
ALTER TABLE learning_skill_goals DROP CONSTRAINT IF EXISTS learning_skill_goals_skill_check;
ALTER TABLE learning_skill_goals ADD CONSTRAINT learning_skill_goals_skill_check
    CHECK(skill IN ('single_choice','multi_select','spelling','translation'));
