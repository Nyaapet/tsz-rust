-- Board reads may refresh these derived grouping IDs without changing check-in
-- history. The FK also removes derived data when a cycle is deleted.
CREATE TABLE study_replacement_cache (
    cycle_id uuid PRIMARY KEY REFERENCES learning_cycles(id) ON DELETE CASCADE,
    version jsonb NOT NULL,
    groups_by_unit jsonb NOT NULL
);
