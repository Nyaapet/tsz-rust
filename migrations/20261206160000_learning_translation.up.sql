ALTER TABLE learning_tasks
    ADD COLUMN translation_mode text
    CHECK (
        translation_mode IS NULL OR
        (translation_mode IN ('mixed_v1', 'only_v1') AND generation_policy <> 'legacy_v1')
    );

ALTER TABLE learning_questions
    ADD COLUMN translation_progress jsonb
    CHECK (translation_progress IS NULL OR jsonb_typeof(translation_progress) = 'object');
