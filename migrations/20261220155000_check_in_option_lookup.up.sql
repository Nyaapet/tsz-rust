CREATE OR REPLACE FUNCTION check_in_available(answer jsonb, strict_choice boolean) RETURNS boolean LANGUAGE plpgsql STABLE AS $$
BEGIN
    IF answer#>>'{follow_along,asset_id}' IS NOT NULL AND NOT EXISTS (
        SELECT FROM lexicon.audio_assets WHERE id=(answer#>>'{follow_along,asset_id}')::uuid AND reclamation_started_at IS NULL
    ) THEN RETURN false; END IF;
    IF answer->>'multi_select' IS NULL AND (NOT strict_choice OR answer->>'choice' IS NULL) THEN RETURN true; END IF;
    RETURN NOT EXISTS(
        SELECT FROM (
            SELECT s FROM jsonb_path_query(answer,'$.choice.content.options[*].candidate.source') s
                WHERE strict_choice AND (answer#>>'{choice,deferred}') IS DISTINCT FROM 'true'
            UNION ALL SELECT s FROM jsonb_path_query(answer,'$.multi_select.options[*].source') s
        ) options WHERE NOT EXISTS (
            SELECT FROM learning_source.current_publications p
            WHERE p.entry_id=(s->>'entry_id')::uuid AND p.publication_id=(s->>'publication_id')::uuid
                AND p.teaching_eligible
            -- Keep this EXISTS correlated. The JSON SRF estimate otherwise
            -- favors scanning the whole publication view for a handful of options.
            OFFSET 0)
    );
END $$;
