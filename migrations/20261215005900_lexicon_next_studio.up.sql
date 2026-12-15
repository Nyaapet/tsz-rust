-- Preserve the exact JSON text sent by the editor, including formatting.
CREATE TABLE lexicon_next.studio_documents (
    actor_id uuid PRIMARY KEY REFERENCES admins(id) ON DELETE CASCADE,
    revision bigint NOT NULL CHECK (revision > 0),
    document text NOT NULL CHECK (octet_length(document) <= 2097152 AND document IS JSON),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
