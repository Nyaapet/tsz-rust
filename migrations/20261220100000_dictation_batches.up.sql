CREATE TABLE dictation_batches (
    id uuid PRIMARY KEY,
    actor_id uuid NOT NULL REFERENCES admins(id),
    request_id uuid NOT NULL,
    input_hash text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    state text NOT NULL DEFAULT 'draft' CHECK (state IN ('draft','checking','ready','generating','review','publishing','importing','completed','paused','revoked','expired','blocked')),
    resume_state text CHECK (resume_state IN ('generating','review','publishing','importing')),
    manifest_hash text,
    quoted_characters bigint NOT NULL DEFAULT 0,
    spent_characters bigint NOT NULL DEFAULT 0 CHECK (spent_characters >= 0),
    max_characters bigint NOT NULL DEFAULT 0 CHECK (max_characters >= spent_characters),
    expires_at timestamptz,
    authorization_id uuid,
    lease_token uuid,
    lease_until timestamptz,
    error text,
    UNIQUE (actor_id,request_id)
);
CREATE INDEX dictation_batch_queue ON dictation_batches(state,created_at);
CREATE TABLE dictation_batch_authorizations (
    id uuid PRIMARY KEY,
    batch_id uuid NOT NULL REFERENCES dictation_batches(id),
    actor_id uuid NOT NULL REFERENCES admins(id),
    security_version bigint NOT NULL,
    permission_version bigint NOT NULL,
    manifest_hash text NOT NULL,
    max_characters bigint NOT NULL CHECK(max_characters > 0),
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    UNIQUE(batch_id,id)
);
ALTER TABLE dictation_batches ADD CONSTRAINT dictation_batch_grant
    FOREIGN KEY(id,authorization_id) REFERENCES dictation_batch_authorizations(batch_id,id);
CREATE TABLE dictation_batch_items (
    id uuid PRIMARY KEY,
    batch_id uuid NOT NULL REFERENCES dictation_batches(id),
    position integer NOT NULL,
    entry_id uuid NOT NULL,
    candidate jsonb NOT NULL,
    pin jsonb,
    characters integer NOT NULL DEFAULT 0 CHECK(characters >= 0),
    asset_id uuid UNIQUE,
    sha256 text,
    accepted boolean,
    publication_id uuid,
    error text,
    UNIQUE(batch_id,position),
    CHECK(accepted IS NULL OR (sha256 IS NOT NULL AND asset_id IS NOT NULL)),
    CHECK(publication_id IS NULL OR accepted IS TRUE)
);
CREATE INDEX dictation_batch_entry ON dictation_batch_items(batch_id,entry_id);
CREATE INDEX dictation_batch_unchecked ON dictation_batch_items(batch_id,position) WHERE pin IS NULL;
CREATE INDEX dictation_batch_unbound ON dictation_batch_items(batch_id,position) WHERE publication_id IS NULL;
CREATE TABLE dictation_batch_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    batch_id uuid NOT NULL REFERENCES dictation_batches(id),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    kind text NOT NULL,
    detail jsonb NOT NULL
);
CREATE INDEX dictation_batch_history ON dictation_batch_events(batch_id,id);
