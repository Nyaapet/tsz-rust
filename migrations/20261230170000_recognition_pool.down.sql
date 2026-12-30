-- Never discard staged translations, approval dependencies or paid work silently.
LOCK TABLE recognition.batches, recognition.items, recognition.pool IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
  IF EXISTS (SELECT FROM recognition.pool) OR EXISTS (SELECT FROM recognition.items WHERE profile IS NOT NULL) THEN
    RAISE EXCEPTION 'cannot downgrade with retained recognition pool evidence';
  END IF;
END $$;
CREATE OR REPLACE VIEW recognition.live AS
 SELECT i.id,i.source_id,i.batch_id,s.level,s.entry_level,s.entry_id,i.draft
 FROM recognition.items i JOIN recognition.current_sources s ON i.source_id=s.id
 JOIN recognition.peer_sources p1 ON p1.id=i.peers[1] AND p1.definition=i.draft->'distractors'->0->>'definition'
 JOIN recognition.peer_sources p2 ON p2.id=i.peers[2] AND p2.definition=i.draft->'distractors'->1->>'definition'
 JOIN recognition.peer_sources p3 ON p3.id=i.peers[3] AND p3.definition=i.draft->'distractors'->2->>'definition'
 WHERE i.status='approved';
DROP VIEW recognition.pool_sources;
DROP TABLE recognition.pool;
ALTER TABLE recognition.batches DROP COLUMN pool_ready;
ALTER TABLE recognition.items DROP COLUMN profile;
