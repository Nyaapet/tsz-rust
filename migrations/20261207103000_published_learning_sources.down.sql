CREATE OR REPLACE VIEW learning_source.next_entries AS
SELECT e.id, CASE WHEN active.ok THEN r.publication_id END AS current_publication_id,
       CASE WHEN e.status='archived' THEN e.updated_at END AS archived_at,
       e.lifecycle_revision, r.version AS wordlist_archive_generation, active.ok AS teaching_eligible
FROM (SELECT DISTINCT ON (entry_id) entry_id,version,approved,publication_id,lifecycle_revision
      FROM learning_source.reviews ORDER BY entry_id,version DESC) r
JOIN lexicon_next.entries e ON e.id=r.entry_id
CROSS JOIN LATERAL (SELECT e.status='published' AND e.lifecycle_revision=r.lifecycle_revision AND r.approved AS ok) active;
