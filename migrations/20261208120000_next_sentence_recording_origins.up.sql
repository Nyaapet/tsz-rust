CREATE TABLE lexicon_next.sentence_recording_origins (
    asset_id UUID PRIMARY KEY REFERENCES lexicon.audio_assets(id) ON DELETE CASCADE,
    source_text_hash BYTEA CHECK (octet_length(source_text_hash) = 32)
);

-- An existing attachment does not prove which revision was recorded. Preserve
-- it as unverified so editing or reattaching it cannot silently rebind its text.
INSERT INTO lexicon_next.sentence_recording_origins (asset_id)
SELECT history.asset_id
FROM (
    SELECT r.asset_id FROM lexicon_next.sentence_audio_asset_references r
    UNION
    SELECT r.asset_id FROM lexicon_next.publication_audio_references r
    JOIN lexicon_next.publications p ON p.id = r.publication_id
    WHERE r.resource_id <> p.entry_id
) AS history
WHERE NOT EXISTS (
    SELECT 1 FROM lexicon.audio_generations g WHERE g.asset_id = history.asset_id
);
