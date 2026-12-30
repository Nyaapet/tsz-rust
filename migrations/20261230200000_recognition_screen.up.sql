-- A machine receipt is a ranking hint, never a reviewer signature.
ALTER TABLE recognition.distractor_relations
    ADD COLUMN screen_id uuid UNIQUE,
    ADD CONSTRAINT recognition_only_screen_checks CHECK (screen_id IS NULL OR kind='checked');

CREATE VIEW recognition.screened_relations AS
SELECT r.* FROM recognition.distractor_relations r
JOIN recognition.items i ON i.id=r.item_id AND i.revision=r.revision AND i.source_id=r.source_id
JOIN recognition.current_sources t ON t.id=r.source_id AND t.unchanged
JOIN recognition.current_sources p ON p.id=r.peer_id AND p.unchanged
WHERE r.screen_id IS NOT NULL AND r.kind='checked'
  AND i.status='review' AND i.reviewer IS NULL AND cardinality(i.issues)=0
  AND i.draft->>'short_definition'=r.label AND i.draft->>'us_sentence'=r.frame
  AND p.entry_id<>t.entry_id AND t.pos=p.pos AND p.id=ANY(i.peers)
  AND EXISTS(SELECT FROM jsonb_array_elements(i.draft->'distractors') d
             WHERE d->>'id'=p.id::text AND d->>'definition'=r.peer_label);
