CREATE TABLE lexicon_next.example_review_items (
    id uuid PRIMARY KEY,
    entry_id uuid NOT NULL REFERENCES lexicon_next.entries(id) ON DELETE CASCADE,
    item_key text NOT NULL,
    family_key text NOT NULL,
    superseded boolean NOT NULL DEFAULT false,
    checked_version text NOT NULL,
    verdict text NOT NULL CHECK (verdict IN ('consistent','mismatch','unclear')),
    needs_confirmation boolean NOT NULL,
    model text NOT NULL,
    confirmed_version text,
    UNIQUE(entry_id, item_key)
);

CREATE INDEX ON lexicon_next.example_review_items(entry_id, family_key)
WHERE needs_confirmation AND NOT superseded;

CREATE TABLE lexicon_next.example_review_confirmations (
    actor_id uuid NOT NULL REFERENCES admins(id),
    request_id uuid NOT NULL,
    item_id uuid NOT NULL REFERENCES lexicon_next.example_review_items(id) ON DELETE CASCADE,
    base_revision bigint NOT NULL CHECK (base_revision > 0),
    content_version text NOT NULL,
    confirmed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(actor_id, request_id)
);

CREATE TABLE lexicon_next.example_review_leases (
    entry_id uuid PRIMARY KEY REFERENCES lexicon_next.entries(id) ON DELETE CASCADE,
    claim_id uuid NOT NULL,
    expires_at timestamptz NOT NULL
);
