ALTER TABLE private_practice.multiselect_reviews
    ADD COLUMN changes jsonb,
    ADD COLUMN comparison_id uuid REFERENCES private_practice.multiselect_reviews DEFERRABLE INITIALLY DEFERRED;
-- A candidate concern follows the exact sense across rearrangements and
-- substitute partners. A deferred frame has no candidate.
CREATE TABLE private_practice.recommendation_feedback (
    run_id text NOT NULL REFERENCES private_practice.grants ON DELETE CASCADE,
    publication_id uuid NOT NULL REFERENCES private_practice.members(publication_id) DEFERRABLE INITIALLY DEFERRED,
    structure_id uuid NOT NULL,
    form_id uuid NOT NULL,
    candidate_publication_id uuid REFERENCES private_practice.members(publication_id) DEFERRABLE INITIALLY DEFERRED,
    candidate_sense_id uuid,
    kind text NOT NULL CHECK (kind IN ('defer','dispute','unrelated')),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK ((kind='defer') = (candidate_sense_id IS NULL)),
    CHECK ((candidate_publication_id IS NULL) = (candidate_sense_id IS NULL)),
    UNIQUE NULLS NOT DISTINCT (run_id,publication_id,structure_id,form_id,candidate_publication_id,candidate_sense_id)
);
