CREATE OR REPLACE VIEW recognition.live AS
SELECT i.id,
       i.source_id,
       i.batch_id,
       s.level,
       s.entry_level,
       s.entry_id,
       i.draft
FROM recognition.items i
JOIN recognition.current_sources s ON i.source_id = s.id
WHERE i.status = 'approved'
  AND NOT EXISTS (
    SELECT
    FROM unnest(i.peers) WITH ORDINALITY AS x(peer_id, ord)
    WHERE NOT EXISTS (
        SELECT FROM recognition.peer_sources v
        WHERE v.id = x.peer_id
          AND v.definition = i.draft->'distractors'->(x.ord::int - 1)->>'definition'
    )
      AND NOT EXISTS (
        SELECT FROM recognition.pool_sources v
        WHERE v.batch_id = i.batch_id
          AND v.id = x.peer_id
          AND v.suggested
          AND v.definition = i.draft->'distractors'->(x.ord::int - 1)->>'definition'
    )
  );
