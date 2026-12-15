-- Retain existing documents and the JSON validity check while raising the UTF-8 byte limit.
ALTER TABLE lexicon_next.studio_documents
    DROP CONSTRAINT studio_documents_document_check,
    ADD CONSTRAINT studio_documents_document_check
    CHECK (octet_length(document) <= 33554432 AND document IS JSON);
