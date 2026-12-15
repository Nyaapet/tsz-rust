LOCK TABLE lexicon_next.studio_documents IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT FROM lexicon_next.studio_documents) THEN
        RAISE EXCEPTION 'Cannot roll back after editors have saved their studio documents';
    END IF;
END $$;
DROP TABLE lexicon_next.studio_documents;
