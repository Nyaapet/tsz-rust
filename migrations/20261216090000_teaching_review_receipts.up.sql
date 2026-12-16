CREATE TABLE lexicon_next.teaching_review_receipts (
    id uuid PRIMARY KEY,
    entry_id uuid NOT NULL REFERENCES lexicon_next.entries(id) ON DELETE CASCADE,
    publication_id uuid NOT NULL REFERENCES lexicon_next.publications(id) ON DELETE CASCADE,
    publication_revision bigint NOT NULL CHECK (publication_revision > 0),
    lifecycle_revision bigint NOT NULL CHECK (lifecycle_revision > 0),
    reviewer text CHECK (reviewer IS NULL OR char_length(btrim(reviewer)) BETWEEN 1 AND 200),
    reviewed_at timestamptz,
    decision text NOT NULL CHECK (char_length(btrim(decision)) BETWEEN 1 AND 2000),
    source_reference text NOT NULL CHECK (char_length(btrim(source_reference)) BETWEEN 1 AND 2048),
    source_digest bytea NOT NULL CHECK (source_digest = sha256(convert_to(source_reference, 'UTF8'))),
    batch_reference text CHECK (batch_reference IS NULL OR char_length(btrim(batch_reference)) BETWEEN 1 AND 200),
    note text CHECK (note IS NULL OR char_length(btrim(note)) BETWEEN 1 AND 5000),
    recorded_by_admin_id uuid NOT NULL REFERENCES admins(id),
    request_id uuid NOT NULL,
    request jsonb NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (recorded_by_admin_id, request_id),
    UNIQUE (entry_id, publication_id, lifecycle_revision, source_digest)
);
CREATE INDEX ON lexicon_next.teaching_review_receipts (entry_id, recorded_at, id);
CREATE FUNCTION lexicon_next.reject_teaching_review_receipt_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'teaching review receipts are immutable';
END $$;
CREATE TRIGGER teaching_review_receipts_immutable BEFORE UPDATE ON lexicon_next.teaching_review_receipts
    FOR EACH ROW EXECUTE FUNCTION lexicon_next.reject_teaching_review_receipt_update();
