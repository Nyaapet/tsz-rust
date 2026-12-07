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

-- Previously inactive projections can lack semantic evidence from imports made
-- while the old review rule excluded them. New projections are indexed by Rust.
WITH reactivated_spellings AS (
    SELECT DISTINCT lexicon.question_candidate_key_v1(candidate.spelling) AS spelling
    FROM learning_source.next_entries entry
    JOIN learning_source.next_choice_candidates candidate
      ON candidate.entry_id = entry.id AND candidate.publication_id = entry.current_publication_id
    WHERE entry.wordlist_archive_generation < 0
)
SELECT dictionary.refresh_choice_semantics(content.dataset_id, content.source_key)
FROM reactivated_spellings
JOIN dictionary.entry_contents content ON content.normalized_term = reactivated_spellings.spelling
WHERE jsonb_array_length(content.senses) <= 256
  AND NOT EXISTS (
      SELECT FROM dictionary.choice_semantics existing
      WHERE existing.dataset_id = content.dataset_id AND existing.source_key = content.source_key
  )
ORDER BY content.dataset_id, content.source_key;
