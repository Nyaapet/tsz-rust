CREATE TABLE lexicon_next.lookup_issues (
    id uuid PRIMARY KEY,
    dedupe_key text NOT NULL UNIQUE,
    category text NOT NULL CHECK (category IN ('missing_word','missing_sense','definition','example','audio')),
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','in_progress','verification','resolved','rejected')),
    revision bigint NOT NULL DEFAULT 1,
    term text,
    headword text,
    entry_id uuid,
    publication_id uuid,
    resolution_publication_id uuid,
    verified_at timestamptz,
    target_id uuid,
    assignee_id uuid REFERENCES admins(id),
    reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE lexicon_next.lookup_feedback_receipts (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    idempotency_key uuid NOT NULL,
    payload_hash bytea NOT NULL,
    issue_id uuid NOT NULL REFERENCES lexicon_next.lookup_issues(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id,idempotency_key)
);
CREATE INDEX lookup_feedback_receipts_user_time ON lexicon_next.lookup_feedback_receipts(user_id,created_at);
CREATE INDEX lookup_feedback_receipts_issue_time ON lexicon_next.lookup_feedback_receipts(issue_id,created_at);
