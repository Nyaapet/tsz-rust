ALTER TABLE learning_tasks ADD COLUMN skill_text_config jsonb,
 ADD CONSTRAINT skill_text_policy CHECK(skill_text_config IS NULL OR generation_policy='skill_v1');
ALTER TABLE learning_skill_goals DROP CONSTRAINT learning_skill_goals_skill_check,
 ADD CONSTRAINT learning_skill_goals_skill_check CHECK(skill IN ('single_choice','multi_select','spelling','translation')),
 ADD COLUMN recognition_keys text[] NOT NULL DEFAULT '{}';
ALTER TABLE learning_skill_evidence ADD COLUMN independent_use boolean,
 ADD COLUMN assisted_use boolean,
 ADD COLUMN missed text[] NOT NULL DEFAULT '{}',
 ADD COLUMN confused uuid[] NOT NULL DEFAULT '{}';
ALTER TABLE learning_skill_remedies ADD COLUMN translation_progress jsonb,
 ADD COLUMN graded boolean NOT NULL DEFAULT true;
-- Shared by single and multiple choice within this cycle. List-specific keys include the list id.
CREATE TABLE learning_skill_recognition(
 cycle_id uuid REFERENCES learning_cycles(id) ON DELETE CASCADE,
 goal_key text NOT NULL,
 days smallint NOT NULL DEFAULT 0,
 interval_step smallint NOT NULL DEFAULT 0,
 history bytea[] NOT NULL DEFAULT '{}',
 failed boolean NOT NULL DEFAULT false,
 last_day date NOT NULL,
 next_day date,
 PRIMARY KEY(cycle_id,goal_key)
);
