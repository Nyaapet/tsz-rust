CREATE TABLE learning_source.multiselect_review_jobs (
    cache_key bytea PRIMARY KEY CHECK (octet_length(cache_key) = 32),
    publication_id uuid NOT NULL REFERENCES lexicon_next.publications(id) ON DELETE CASCADE,
    context jsonb NOT NULL,
    result jsonb,
    pending boolean NOT NULL DEFAULT true,
    attempts smallint NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 3),
    recovered_after_cooldown boolean NOT NULL DEFAULT false,
    available_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    lease_token uuid,
    leased_until timestamptz,
    CHECK ((lease_token IS NULL) = (leased_until IS NULL))
);
CREATE INDEX multiselect_review_pending
    ON learning_source.multiselect_review_jobs (available_at, cache_key)
    WHERE pending AND attempts < 3;
CREATE INDEX multiselect_review_publication
    ON learning_source.multiselect_review_jobs (publication_id);
