-- B1 / AmE pilot. A grant identifies exactly one student, list and run.
-- Submissions are immutable. A correction always gets a new id.
CREATE TABLE private_practice.multiselect_reviews (
    id uuid PRIMARY KEY,
    run_id text NOT NULL REFERENCES private_practice.grants ON DELETE CASCADE,
    publication_id uuid NOT NULL REFERENCES private_practice.members(publication_id) DEFERRABLE INITIALLY DEFERRED,
    structure_id uuid NOT NULL,
    form_id uuid NOT NULL,
    material jsonb NOT NULL,
    material_hash text NOT NULL,
    proposal jsonb NOT NULL,
    author_id uuid NOT NULL REFERENCES admins,
    reviewer_id uuid REFERENCES admins,
    revision bigint NOT NULL DEFAULT 1,
    state text NOT NULL DEFAULT 'draft'
        CHECK (state IN ('draft','submitted','approved','returned','published','withdrawn','superseded')),
    review_comment text,
    published_at timestamptz,
    withdrawn_at timestamptz,
    emergency_scope text CHECK (emergency_scope IN ('combination','structure')),
    emergency_cleared_at timestamptz,
    blocked text CHECK (blocked IN ('combination','structure')),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK (reviewer_id IS DISTINCT FROM author_id),
    CHECK (state IN ('draft','withdrawn','superseded') OR reviewer_id IS NOT NULL),
    CHECK (state NOT IN ('approved','published','returned') OR review_comment IS NOT NULL),
    CHECK (blocked IS NULL OR state='withdrawn')
);
CREATE INDEX multiselect_reviews_by_grant ON private_practice.multiselect_reviews(run_id,state);
CREATE UNIQUE INDEX one_private_multiselect_release
    ON private_practice.multiselect_reviews(run_id,publication_id,structure_id,form_id)
    WHERE state='published';

-- The actor, request hash and result are also the audit trail for the transition.
CREATE TABLE private_practice.multiselect_commands (
    run_id text NOT NULL REFERENCES private_practice.grants ON DELETE CASCADE,
    actor_id uuid NOT NULL REFERENCES admins,
    request_id uuid NOT NULL,
    request_hash bytea NOT NULL,
    command jsonb NOT NULL,
    receipt jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (run_id,actor_id,request_id)
);
