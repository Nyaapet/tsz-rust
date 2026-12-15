-- Stop writers first. Restore complete documents and their global revisions
-- before dropping the index. The original JSON/size check remains in force.
LOCK TABLE lexicon_next.studio_documents IN ACCESS EXCLUSIVE MODE;
UPDATE lexicon_next.studio_documents d
SET document = e.document
FROM lexicon_next.studio_exports e
WHERE d.actor_id = e.actor_id AND d.document IS NULL;
DROP VIEW lexicon_next.studio_exports;
DROP TABLE lexicon_next.studio_threads;
ALTER TABLE lexicon_next.studio_documents
    ALTER COLUMN document SET NOT NULL,
    DROP CONSTRAINT studio_parts_valid,
    DROP COLUMN catalog,
    DROP COLUMN catalog_revision;
