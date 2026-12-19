SELECT i.*
FROM dictation_batch_items i
WHERE i.batch_id=$1 AND ($2::uuid IS NULL OR i.entry_id=$2)
  AND ($2 IS NOT NULL OR NOT EXISTS (
      SELECT FROM dictation_batch_events e
      WHERE e.batch_id=i.batch_id AND e.kind='imported_entry'
        AND e.detail->>'entry'=i.entry_id::text
        AND e.detail->>'publication'=i.publication_id::text
  ))
