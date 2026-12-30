ALTER TABLE recognition.batches ADD COLUMN gap_only boolean NOT NULL DEFAULT false;

CREATE TABLE recognition.semantic_groups (
 id uuid PRIMARY KEY,
 batch_id uuid NOT NULL REFERENCES recognition.batches(id) ON DELETE CASCADE,
 level text NOT NULL,
 pos text NOT NULL,
 topic text NOT NULL,
 state text NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','running','ready','failed')),
 claim uuid, started_at timestamptz,
 UNIQUE(batch_id,id)
);
CREATE INDEX recognition_groups_by_batch ON recognition.semantic_groups(batch_id,state,id);
ALTER TABLE recognition.items ADD COLUMN semantic_group_id uuid;
ALTER TABLE recognition.items ADD CONSTRAINT recognition_matching_group
 FOREIGN KEY (batch_id,semantic_group_id) REFERENCES recognition.semantic_groups(batch_id,id);
CREATE INDEX recognition_items_by_group ON recognition.items(semantic_group_id);

-- Edges carry the exact two sense versions and translations. Draft edges never
-- grant publication authority. Superseded evidence is retained for audit.
CREATE TABLE recognition.distractor_relations (
    item_id uuid NOT NULL REFERENCES recognition.items(id) ON DELETE CASCADE,
    revision bigint NOT NULL CHECK(revision>0),
    source_id uuid NOT NULL REFERENCES recognition.sources(id) ON DELETE CASCADE,
    peer_id uuid NOT NULL REFERENCES recognition.sources(id) ON DELETE CASCADE,
    label text NOT NULL, peer_label text NOT NULL,
    kind text NOT NULL CHECK(kind IN ('proposal','checked','confirmed')),
    frame text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    CHECK (source_id<>peer_id),
    CHECK (char_length(label) BETWEEN 1 AND 12 AND char_length(peer_label) BETWEEN 1 AND 12),
    CHECK (char_length(frame) BETWEEN 1 AND 160),
    PRIMARY KEY(item_id,revision,kind,peer_id,frame)
);
CREATE INDEX recognition_lookup_relation ON recognition.distractor_relations(source_id,peer_id,kind);
CREATE INDEX recognition_inverse_relation ON recognition.distractor_relations(peer_id,source_id) WHERE kind='confirmed';
CREATE VIEW recognition.confirmed_relations AS
 SELECT r.* FROM recognition.distractor_relations r
 JOIN recognition.items i ON i.id=r.item_id AND i.revision=r.revision AND i.source_id=r.source_id
 JOIN recognition.live l ON l.id=i.id
 WHERE r.kind='confirmed' AND r.peer_id=ANY(i.peers)
    AND r.label=i.draft->>'short_definition' AND EXISTS(
     SELECT FROM jsonb_array_elements(i.draft->'distractors') d
      WHERE d->>'id'=r.peer_id::text AND d->>'definition'=r.peer_label
    );

-- Backfill only explicit, signed-off option indices from the current approval
-- receipt. An existing question does not license three unreviewed swaps.
INSERT INTO recognition.distractor_relations(item_id,revision,source_id,peer_id,label,peer_label,kind,frame)
 SELECT i.id,i.revision,i.source_id,(p.data->>'id')::uuid,i.draft->>'short_definition',
        p.data->>'definition','confirmed',i.draft->>'us_sentence'
 FROM recognition.items i JOIN recognition.receipts log ON log.actor=i.reviewer
 CROSS JOIN LATERAL jsonb_array_elements(log.request->'review'->'items') a
 CROSS JOIN LATERAL jsonb_array_elements(i.draft->'distractors') WITH ORDINALITY AS p(data,num)
 WHERE i.status='approved' AND log.request->'review'->>'action'='approve'
  AND a->>'item_id'=i.id::text AND (a->>'revision')::bigint=i.revision-1
  AND a->'draft'=i.draft AND a->'credible' @> jsonb_build_array(p.num-1)
 ON CONFLICT DO NOTHING;
