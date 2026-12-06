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
DROP INDEX learning_source.next_choice_gloss_fragments;
DROP FUNCTION learning_source.structured_gloss_fragments(text[]);
