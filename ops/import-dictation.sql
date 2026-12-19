\set ON_ERROR_STOP on
-- Use psql -X -f ops/import-dictation.sql < approved.csv. No header.
-- The approved manifest pins exactly one recording per sentence/meaning/accent.
BEGIN;
CREATE TEMP TABLE approved (
    publication_id uuid, sense_id uuid, sentence_id uuid, accent text,
    min_level text, sentence text, answer text, asset_id uuid,
    PRIMARY KEY (publication_id, accent, sense_id, sentence_id)
) ON COMMIT DROP;
\copy approved FROM pstdin WITH (FORMAT csv)
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM approved) OR EXISTS (
        SELECT FROM approved m WHERE NOT EXISTS (
            SELECT FROM learning_source.next_entries e
            JOIN lexicon_next.publications p ON p.id=e.current_publication_id
            JOIN lexicon_next.publication_audio_references r ON r.publication_id=p.id
            JOIN lexicon.audio_assets a ON a.id=r.asset_id AND a.reclamation_started_at IS NULL
            JOIN lexicon.audio_generations ag ON ag.asset_id=a.id AND ag.state='ready'
            CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{draft,senses}') s
            CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'sentence_resources') sr
            CROSS JOIN LATERAL jsonb_array_elements(sr#>'{draft,variants}') v
            CROSS JOIN LATERAL jsonb_array_elements(v#>'{voice_profile,voices}') vs
            JOIN speech.voices w ON w.alias=vs->>'voice_id' AND w.enabled AND w.provider='azure'
            WHERE p.id=m.publication_id AND r.asset_id=m.asset_id
              AND s->>'id'=m.sense_id::text AND s->'sentence_ids' ? m.sentence_id::text
              AND sr->>'id'=m.sentence_id::text AND vs->>'audio_asset_id'=m.asset_id::text
              AND vs->>'enabled'='true' AND a.locale=vs->>'locale'
              AND v->>'locale' IN ('en', CASE m.accent WHEN 'uk' THEN 'en-GB' ELSE 'en-US' END)
              AND w.accent=CASE m.accent WHEN 'uk' THEN 'gb' ELSE 'us' END
              AND btrim(v#>>'{content,text}')=m.sentence
              AND btrim(ag.resolved_content->>'text')=m.sentence
              AND position(lower(m.answer) in lower(m.sentence))>0
        )
    ) THEN
        RAISE EXCEPTION 'Missing or stale dictation source';
    END IF;
END $$;
INSERT INTO learning_dictation_materials
    (publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id)
SELECT * FROM approved ON CONFLICT DO NOTHING;
-- Never re-enable revoked material or silently accept a changed manifest.
DO $$
BEGIN
    IF EXISTS (
        SELECT * FROM approved
        EXCEPT
        SELECT publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id
        FROM learning_dictation_materials WHERE enabled
    ) THEN
        RAISE EXCEPTION 'Disabled or conflicting dictation material';
    END IF;
END $$;
COMMIT;
