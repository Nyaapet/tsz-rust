DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM lexicon_next.draft_revisions
        WHERE jsonb_path_exists(document, '$.senses[*].relations[*] ? (@.relation == "contrast" && exists(@.target_publication_id))')
    ) OR EXISTS (
        SELECT 1 FROM lexicon_next.publications
        WHERE jsonb_path_exists(snapshot->'draft', '$.senses[*].relations[*] ? (@.relation == "contrast" && exists(@.target_publication_id))')
    ) THEN
        RAISE EXCEPTION 'cannot roll back: persisted contrast review versions require the newer reader';
    END IF;
END $$;
