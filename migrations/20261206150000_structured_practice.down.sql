DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM learning_tasks WHERE question_type IN ('multi_select_en_to_zh','form_spelling_zh_to_en'))
        OR EXISTS (SELECT 1 FROM learning_runs WHERE question_type IN ('multi_select_en_to_zh','form_spelling_zh_to_en'))
        OR EXISTS (SELECT 1 FROM learning_completions WHERE question_type IN ('multi_select_en_to_zh','form_spelling_zh_to_en'))
        OR EXISTS (SELECT 1 FROM learning_answers WHERE grading_version='meaning_set_v1')
        OR EXISTS (SELECT 1 FROM learning_question_spelling_hints) THEN
        RAISE EXCEPTION 'cannot roll back structured practice while its records exist';
    END IF;
END $$;
DROP TABLE learning_question_spelling_hints;
ALTER TABLE learning_tasks DROP CONSTRAINT learning_tasks_question_type_check;
ALTER TABLE learning_tasks ADD CONSTRAINT learning_tasks_question_type_check
    CHECK (question_type IN ('spelling_zh_to_en', 'choice_zh_to_en', 'handwriting_zh_to_en', 'choice_en_to_zh'));
ALTER TABLE learning_runs DROP CONSTRAINT learning_runs_question_type_check;
ALTER TABLE learning_runs ADD CONSTRAINT learning_runs_question_type_check
    CHECK (question_type IN ('spelling_zh_to_en', 'choice_zh_to_en', 'handwriting_zh_to_en', 'choice_en_to_zh'));
ALTER TABLE learning_completions DROP CONSTRAINT learning_completions_question_type_check;
ALTER TABLE learning_completions ADD CONSTRAINT learning_completions_question_type_check
    CHECK (question_type IN ('spelling_zh_to_en', 'choice_zh_to_en', 'handwriting_zh_to_en', 'choice_en_to_zh'));
ALTER TABLE learning_tasks DROP CONSTRAINT learning_tasks_check1;
ALTER TABLE learning_tasks ADD CONSTRAINT learning_tasks_check1
    CHECK (choice_policy IS NULL OR (
        choice_policy IN ('strict_tiered_v1', 'mixed_tiered_v1') AND question_type IN ('choice_zh_to_en', 'choice_en_to_zh')
    ));
