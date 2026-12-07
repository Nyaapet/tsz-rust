-- Projected publications are admitted by the entry's publication lifecycle.
-- Preserve the generation of already-active sources so existing runs keep their snapshots.
CREATE OR REPLACE VIEW learning_source.next_entries AS
SELECT e.id,
       CASE WHEN e.status = 'published' THEN p.id END AS current_publication_id,
       CASE WHEN e.status = 'archived' THEN e.updated_at END AS archived_at,
       e.lifecycle_revision,
       CASE WHEN r.approved AND r.publication_id = p.id AND r.lifecycle_revision = e.lifecycle_revision
            THEN r.version
            -- Historical review generations are positive.
            ELSE -e.lifecycle_revision END AS wordlist_archive_generation,
       e.status = 'published' AS teaching_eligible
FROM lexicon_next.entries e
JOIN LATERAL (
    SELECT id FROM lexicon_next.publications
    WHERE entry_id = e.id ORDER BY lifecycle_revision DESC LIMIT 1
) p ON true
JOIN learning_source.reviewed_publications projected ON projected.id = p.id AND projected.entry_id = e.id
LEFT JOIN LATERAL (
    SELECT version, approved, publication_id, lifecycle_revision FROM learning_source.reviews
    WHERE entry_id = e.id ORDER BY version DESC LIMIT 1
) r ON true
WHERE e.target_language = 'en'
  AND NOT EXISTS (SELECT FROM lexicon_next.test_resource_entries t WHERE t.entry_id = e.id);
