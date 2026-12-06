ALTER TABLE learning_tasks ADD COLUMN follow_along_mode text
    CHECK (
        follow_along_mode IS NULL OR
        (follow_along_mode IN ('mixed_v1', 'only_v1') AND generation_policy <> 'legacy_v1')
    );
