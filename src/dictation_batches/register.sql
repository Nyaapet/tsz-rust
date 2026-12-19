INSERT INTO learning_dictation_materials
    (publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id)
SELECT i.publication_id,m.sense_id,m.sentence_id,m.accent,m.min_level,m.sentence,m.answer,i.asset_id
FROM dictation_batch_items i
JOIN dictation_batches b ON b.id=i.batch_id
CROSS JOIN LATERAL jsonb_to_record(i.candidate)
    m(sense_id uuid,sentence_id uuid,accent text,min_level text,sentence text,answer text)
JOIN learning_source.next_entries e ON e.id=i.entry_id AND e.current_publication_id=i.publication_id
JOIN lexicon_next.publications p ON p.id=e.current_publication_id
JOIN lexicon_next.publication_audio_references r ON r.publication_id=p.id
    AND r.asset_id=i.asset_id AND r.resource_id=m.sentence_id
JOIN lexicon.audio_assets a ON a.id=r.asset_id AND a.reclamation_started_at IS NULL
JOIN lexicon.audio_generations g ON g.asset_id=a.id AND g.state='ready'
    AND g.created_by_admin_id=b.actor_id AND g.request_id=i.id AND g.test_run_id IS NULL
WHERE i.batch_id=$1 AND i.accepted AND i.sha256 IS NOT NULL
  AND g.resolved_content->>'text'=m.sentence AND position(lower(m.answer) in lower(m.sentence))>0
  AND EXISTS (
    SELECT FROM jsonb_array_elements(p.snapshot#>'{draft,senses}') s
    WHERE s->>'id'=m.sense_id::text AND s->'sentence_ids' ? m.sentence_id::text
  )
  AND EXISTS (
    SELECT FROM jsonb_array_elements(p.snapshot->'sentence_resources') sr
    CROSS JOIN LATERAL jsonb_array_elements(sr#>'{draft,variants}') v
    CROSS JOIN LATERAL jsonb_array_elements(v#>'{voice_profile,voices}') vs
    JOIN speech.voices w ON w.alias=vs->>'voice_id' AND w.enabled AND w.provider='azure'
    WHERE sr->>'id'=m.sentence_id::text AND vs->>'audio_asset_id'=i.asset_id::text
      AND vs->>'enabled'='true' AND a.locale=vs->>'locale'
      AND v->>'locale'=CASE m.accent WHEN 'uk' THEN 'en-GB' ELSE 'en-US' END
      AND w.accent=CASE m.accent WHEN 'uk' THEN 'gb' ELSE 'us' END
      AND v#>>'{content,text}'=m.sentence AND v->>'id'=i.pin->>'variant_id'
  )
ON CONFLICT DO NOTHING
