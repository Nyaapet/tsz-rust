-- Resolve an indexed lexical hit back to a current teaching publication.
-- The caller checks the exact published reading before using the hit.
SELECT c.entry_id
FROM dictionary.multiselect_evidence_senses s
JOIN learning_source.next_choice_candidates c
  ON lexicon.question_candidate_key_v1(c.spelling)=s.spelling
  AND c.part_of_speech=s.pos AND c.answer_profile=$4 AND c.level = ANY(public.cefr_levels_through($5))
JOIN learning_source.next_entries e ON e.id=c.entry_id
  AND e.current_publication_id=c.publication_id AND e.teaching_eligible
WHERE s.pos=$1 AND (s.evidence->'topic_keys') ?| $2::text[]
  AND c.entry_id<>$6 AND NOT (c.entry_id=ANY($7))
GROUP BY c.entry_id
ORDER BY bool_or((s.evidence->'topic_keys') ?| $3::text[]) DESC, c.entry_id
LIMIT $8;
