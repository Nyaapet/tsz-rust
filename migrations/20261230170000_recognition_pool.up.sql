-- Stage 1 produces suggestions only. Nothing written here updates published lexicon documents.
ALTER TABLE recognition.items ADD COLUMN profile jsonb;
ALTER TABLE recognition.batches ADD COLUMN pool_ready boolean NOT NULL DEFAULT false;
CREATE TABLE recognition.pool (
    batch_id uuid NOT NULL REFERENCES recognition.batches(id) ON DELETE CASCADE,
    source_id uuid NOT NULL REFERENCES recognition.sources(id) ON DELETE CASCADE,
    definition text NOT NULL CHECK (length(definition) BETWEEN 1 AND 12),
    topic text NOT NULL,
    suggested boolean NOT NULL,
    PRIMARY KEY (batch_id,source_id)
);
CREATE INDEX recognition_pool_source ON recognition.pool(source_id);

-- A frozen provisional gloss is private to its batch. An independent staff-approved
-- gloss takes precedence. Withdrawing such a gloss must invalidate old dependencies.
CREATE VIEW recognition.pool_sources AS
 SELECT p.batch_id,p.source_id AS id,p.definition,p.topic,p.suggested,s.pos,s.level,s.word,s.entry_id,
    s.material || jsonb_build_object('context_only',false,'default_label',p.definition,
      'conflicts', (s.material->'conflicts') || COALESCE(i.profile->'avoid','[]'::jsonb)) AS material
 FROM recognition.pool p
 JOIN recognition.current_sources s ON s.id=p.source_id
 LEFT JOIN recognition.items i ON i.batch_id=p.batch_id AND i.source_id=p.source_id
 LEFT JOIN recognition.peer_sources a ON a.id=p.source_id
 WHERE (NOT p.suggested AND a.definition=p.definition)
   OR (p.suggested AND NOT EXISTS (
       SELECT FROM recognition.items override
       WHERE override.source_id=s.id AND override.status='approved'
        AND override.draft->>'standalone_gloss'='true'
        AND override.draft->>'short_definition'<>p.definition));

-- Approval confirms the actual four labels for this item only. Never turn all
-- staged labels into dictionary-wide distractors or release another draft.
CREATE OR REPLACE VIEW recognition.live AS
 SELECT i.id,i.source_id,i.batch_id,s.level,s.entry_level,s.entry_id,i.draft
 FROM recognition.items i JOIN recognition.current_sources s ON i.source_id=s.id
 WHERE i.status='approved' AND NOT EXISTS (
   SELECT FROM unnest(i.peers) WITH ORDINALITY AS x(peer_id,ord)
   WHERE NOT EXISTS (
      SELECT FROM recognition.peer_sources v WHERE v.id=x.peer_id
        AND v.definition=i.draft->'distractors'->(x.ord::int-1)->>'definition'
   ) AND NOT EXISTS (
      SELECT FROM recognition.pool_sources v WHERE v.batch_id=i.batch_id AND v.id=x.peer_id
        AND v.suggested AND v.definition=i.draft->'distractors'->(x.ord::int-1)->>'definition'
   )
 );
