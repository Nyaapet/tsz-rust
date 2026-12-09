CREATE TABLE lexicon_next.entry_assistant_tasks (
    id uuid PRIMARY KEY,
    entry_id uuid NOT NULL REFERENCES lexicon_next.entries(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL REFERENCES admins(id),
    security_version bigint NOT NULL,
    session_id uuid,
    base_revision bigint NOT NULL CHECK (base_revision > 0),
    target_locale text NOT NULL CHECK (target_locale IN ('en-GB','en-US')),
    medium_locale text NOT NULL CHECK (medium_locale IN ('zh-Hans','zh-Hant')),
    model text NOT NULL,
    test_run text,
    status text NOT NULL CHECK (status IN ('queued','running','needs_attention','failed','conflict')),
    stage text NOT NULL CHECK (stage IN ('generate','save')),
    basis jsonb NOT NULL,
    run_id uuid NOT NULL,
    generated_calls integer NOT NULL DEFAULT 0,
    agent_request jsonb,
    agent_result jsonb,
    save_plan jsonb,
    issues jsonb NOT NULL DEFAULT '[]',
    audio_total integer NOT NULL DEFAULT 0,
    next_run_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    lease_id uuid,
    lease_until timestamptz,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK ((lease_id IS NULL) = (lease_until IS NULL))
);
CREATE UNIQUE INDEX entry_assistant_one_active ON lexicon_next.entry_assistant_tasks(entry_id)
    WHERE status IN ('queued','running');
CREATE INDEX entry_assistant_due ON lexicon_next.entry_assistant_tasks(next_run_at,id)
    WHERE status IN ('queued','running');
CREATE INDEX entry_assistant_latest ON lexicon_next.entry_assistant_tasks(entry_id,created_at DESC,id DESC);

CREATE TABLE lexicon_next.entry_assistant_commands (
    actor_id uuid NOT NULL REFERENCES admins(id),
    request_id uuid NOT NULL,
    task_id uuid NOT NULL REFERENCES lexicon_next.entry_assistant_tasks(id) ON DELETE CASCADE,
    payload jsonb NOT NULL,
    PRIMARY KEY (actor_id,request_id)
);
