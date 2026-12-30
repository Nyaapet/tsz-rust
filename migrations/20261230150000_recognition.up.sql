-- Separate, append-only source versions. Authoring documents are never rewritten by enrichment.
CREATE SCHEMA recognition;
CREATE TABLE recognition.indexed (
    publication_id uuid PRIMARY KEY REFERENCES lexicon_next.publications(id) ON DELETE CASCADE,
    lifecycle_revision bigint NOT NULL,
    indexed_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE recognition.sources (
    id uuid PRIMARY KEY,
    entry_id uuid NOT NULL REFERENCES lexicon_next.entries(id) ON DELETE CASCADE,
    publication_id uuid NOT NULL REFERENCES recognition.indexed(publication_id) ON DELETE CASCADE,
    meaning_id uuid NOT NULL,
    lifecycle_revision bigint NOT NULL,
    level text NOT NULL,
    entry_level text NOT NULL,
    pos text NOT NULL,
    word text NOT NULL,
    definition text NOT NULL,
    context_only boolean NOT NULL,
    material jsonb NOT NULL,
    UNIQUE(publication_id,meaning_id,lifecycle_revision)
);
CREATE INDEX recognition_pool ON recognition.sources(pos,level,word);
CREATE INDEX recognition_entries ON recognition.sources(entry_id,publication_id);
CREATE VIEW recognition.current_sources AS
 SELECT s.*, e.owner_id, e.revision=p.revision AS unchanged
 FROM recognition.sources s
 JOIN lexicon_next.entries e ON e.id=s.entry_id
 JOIN lexicon_next.publications p ON p.id=s.publication_id AND p.entry_id=e.id
 JOIN learning_source.reviewed_publications r ON r.id=p.id AND r.entry_id=e.id
 WHERE e.status='published' AND e.target_language='en' AND e.kind='word'
   AND e.lifecycle_revision=s.lifecycle_revision
   AND NOT EXISTS(SELECT FROM lexicon_next.test_resource_entries tr WHERE tr.entry_id=e.id)
   AND NOT EXISTS(SELECT FROM private_practice.copies c WHERE c.entry_id=e.id);

CREATE TABLE recognition.batches (
    id uuid PRIMARY KEY, creator uuid NOT NULL REFERENCES admins(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    level text, use_ai boolean NOT NULL, paused boolean NOT NULL DEFAULT false
);
CREATE TABLE recognition.items (
    id uuid PRIMARY KEY, batch_id uuid NOT NULL REFERENCES recognition.batches(id),
    source_id uuid NOT NULL REFERENCES recognition.sources(id) ON DELETE CASCADE,
    status text NOT NULL CHECK(status IN ('queued','running','review','rejected','approved','withdrawn','failed','stale','replaced')),
    revision bigint NOT NULL DEFAULT 1,
    draft jsonb, issues text[] NOT NULL DEFAULT '{}', peers uuid[] NOT NULL DEFAULT '{}',
    claim uuid, updated_at timestamptz NOT NULL DEFAULT now(),
    reviewer uuid REFERENCES admins(id), note text NOT NULL DEFAULT '',
    UNIQUE(batch_id,source_id),
    CHECK(status <> 'approved' OR (draft IS NOT NULL AND cardinality(peers)=3 AND reviewer IS NOT NULL))
);
CREATE UNIQUE INDEX recognition_one_approved ON recognition.items(source_id) WHERE status='approved';
CREATE UNIQUE INDEX recognition_one_pending ON recognition.items(source_id) WHERE status IN ('queued','running','review','failed');
CREATE INDEX recognition_work ON recognition.items(batch_id,status,id);
CREATE INDEX recognition_sources_by_status ON recognition.items(status,source_id);
CREATE TABLE recognition.receipts (
    actor uuid NOT NULL REFERENCES admins(id), request_id uuid NOT NULL,
    request jsonb NOT NULL, response jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(actor,request_id)
);
-- A reviewer can explicitly release a stand-alone short gloss for use by other
-- meanings. It does not depend on the validity of the original question's peers.
CREATE VIEW recognition.peer_sources AS
 SELECT s.id,s.entry_id,s.pos,s.level,s.word,
        COALESCE(a.draft->>'short_definition',s.definition) AS definition,
        COALESCE(a.draft->>'category',s.material->>'category') AS category,
        CASE WHEN a.id IS NULL THEN s.material ELSE
           s.material || jsonb_build_object('context_only',false,'default_label',a.draft->>'short_definition',
                                            'category',a.draft->>'category') END AS material
 FROM recognition.current_sources s
 LEFT JOIN recognition.items a ON a.source_id=s.id AND a.status='approved' AND a.draft->>'standalone_gloss'='true'
 WHERE a.id IS NOT NULL OR (NOT s.context_only AND s.definition<>'');

-- Invalidate on a change of publication of any of the four words, without a cache window.
CREATE VIEW recognition.live AS
 SELECT i.id,i.source_id,i.batch_id,s.level,s.entry_level,s.entry_id,i.draft
 FROM recognition.items i JOIN recognition.current_sources s ON i.source_id=s.id
 JOIN recognition.peer_sources p1 ON p1.id=i.peers[1] AND p1.definition=i.draft->'distractors'->0->>'definition'
 JOIN recognition.peer_sources p2 ON p2.id=i.peers[2] AND p2.definition=i.draft->'distractors'->1->>'definition'
 JOIN recognition.peer_sources p3 ON p3.id=i.peers[3] AND p3.definition=i.draft->'distractors'->2->>'definition'
 WHERE i.status='approved';

CREATE TABLE recognition.selection (
    user_id uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    account_level text NOT NULL,
    level text NOT NULL
);
CREATE TABLE recognition.sessions (
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    level text NOT NULL, profile text NOT NULL,
    question_id uuid NOT NULL UNIQUE, item_id uuid NOT NULL REFERENCES recognition.items(id) ON DELETE CASCADE,
    options jsonb NOT NULL, correct_id uuid NOT NULL, chosen_id uuid,
    previous_id uuid, updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(user_id,level,profile)
);
CREATE TABLE recognition.progress (
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    entry_id uuid NOT NULL REFERENCES lexicon_next.entries(id) ON DELETE CASCADE,
    attempts bigint NOT NULL DEFAULT 1, last_correct boolean NOT NULL, last_answered timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(user_id,entry_id)
);
CREATE INDEX recognition_recent ON recognition.progress(user_id,last_answered DESC);
