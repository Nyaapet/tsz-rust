LOCK TABLE lexicon_next.studio_documents IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT FROM lexicon_next.studio_documents WHERE octet_length(document) > 2097152) THEN
        RAISE EXCEPTION 'Cannot restore the 2 MiB studio limit while larger documents exist';
    END IF;
END $$;
ALTER TABLE lexicon_next.studio_documents
    DROP CONSTRAINT studio_documents_document_check,
    ADD CONSTRAINT studio_documents_document_check
    CHECK (octet_length(document) <= 2097152 AND document IS JSON);
