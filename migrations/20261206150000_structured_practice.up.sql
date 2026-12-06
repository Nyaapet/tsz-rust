ALTER TABLE learning_tasks DROP CONSTRAINT learning_tasks_question_type_check;
ALTER TABLE learning_tasks ADD CONSTRAINT learning_tasks_question_type_check
    CHECK (question_type IN ('spelling_zh_to_en', 'choice_zh_to_en', 'handwriting_zh_to_en', 'choice_en_to_zh', 'multi_select_en_to_zh', 'form_spelling_zh_to_en'));
ALTER TABLE learning_runs DROP CONSTRAINT learning_runs_question_type_check;
ALTER TABLE learning_runs ADD CONSTRAINT learning_runs_question_type_check
    CHECK (question_type IN ('spelling_zh_to_en', 'choice_zh_to_en', 'handwriting_zh_to_en', 'choice_en_to_zh', 'multi_select_en_to_zh', 'form_spelling_zh_to_en'));
ALTER TABLE learning_completions DROP CONSTRAINT learning_completions_question_type_check;
ALTER TABLE learning_completions ADD CONSTRAINT learning_completions_question_type_check
    CHECK (question_type IN ('spelling_zh_to_en', 'choice_zh_to_en', 'handwriting_zh_to_en', 'choice_en_to_zh', 'multi_select_en_to_zh', 'form_spelling_zh_to_en'));

ALTER TABLE learning_tasks DROP CONSTRAINT learning_tasks_check1;
ALTER TABLE learning_tasks ADD CONSTRAINT learning_tasks_check1 CHECK (
    (question_type = 'multi_select_en_to_zh' AND choice_policy IS NOT NULL
     AND choice_policy IN ('strict_tiered_v1','mixed_tiered_v1','multi_single_v1','multi_single_spelling_v1'))
    OR (question_type <> 'multi_select_en_to_zh' AND (choice_policy IS NULL
        OR (question_type IN ('choice_zh_to_en','choice_en_to_zh')
            AND choice_policy IN ('strict_tiered_v1','mixed_tiered_v1'))))
);
CREATE TABLE learning_question_spelling_hints (
    question_id uuid PRIMARY KEY REFERENCES learning_questions(id) ON DELETE CASCADE
);
