-- For an authorized offline screening worker only. Bind the paid receipt to
-- the exact checked revision and pair. Replaying the same receipt is harmless.
-- $1 receipt, $2 item, $3 revision, $4 source, $5 peer, $6-$7 labels, $8 sentence.
UPDATE recognition.distractor_relations r SET screen_id=$1
FROM recognition.items i,
     recognition.current_sources t, recognition.current_sources p
WHERE r.item_id=$2 AND r.revision=$3 AND r.source_id=$4 AND r.peer_id=$5
  AND r.label=$6 AND r.peer_label=$7 AND r.frame=$8
  AND (r.screen_id IS NULL OR r.screen_id=$1) AND r.kind='checked'
  AND i.id=r.item_id AND i.revision=r.revision AND i.source_id=r.source_id
  AND i.status='review' AND i.reviewer IS NULL AND cardinality(i.issues)=0
  AND t.id=r.source_id AND p.id=r.peer_id AND t.unchanged AND p.unchanged
  AND i.draft->>'short_definition'=r.label AND i.draft->>'us_sentence'=r.frame
  AND p.id=ANY(i.peers) AND t.pos=p.pos AND t.entry_id<>p.entry_id
  AND EXISTS(SELECT FROM jsonb_array_elements(i.draft->'distractors') d
             WHERE d->>'id'=p.id::text AND d->>'definition'=r.peer_label)
RETURNING r.item_id;
