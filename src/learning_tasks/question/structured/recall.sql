-- Local list members and curated relation targets are already present. Supplement
-- each target independently with indexed, dictionary-attested neighbours.
WITH targets AS (
    SELECT c.entry_id, c.part_of_speech, array_agg(DISTINCT lexicon.question_candidate_key_v1(term)) AS keys
    FROM learning_source.next_choice_candidates c
    JOIN learning_source.next_entries e ON e.id=c.entry_id AND e.current_publication_id=c.publication_id
    CROSS JOIN LATERAL unnest(c.accepted_keys) term
    WHERE c.entry_id=ANY($1) AND c.answer_profile=$2 AND c.level = ANY(public.cefr_levels_through($3))
    GROUP BY c.entry_id,c.part_of_speech
), evidence AS MATERIALIZED (
    SELECT t.entry_id,t.part_of_speech,s.domains,s.antonyms,s.meanings
    FROM targets t
    JOIN dictionary.choice_semantics s ON s.normalized_term=ANY(t.keys) AND s.pos=t.part_of_speech
    JOIN dictionary.datasets d ON d.id=s.dataset_id AND d.status='active'
), indexed_features AS (
    SELECT t.*,
        ARRAY(SELECT DISTINCT domain FROM evidence e,unnest(e.domains) domain WHERE e.entry_id=t.entry_id AND e.part_of_speech=t.part_of_speech) AS domains,
        ARRAY(SELECT term FROM evidence e,unnest(e.antonyms) term WHERE e.entry_id=t.entry_id AND e.part_of_speech=t.part_of_speech
              UNION SELECT term FROM evidence e,jsonb_array_elements(e.meanings) m,
                  jsonb_array_elements_text(m->'coordinates') term WHERE e.entry_id=t.entry_id AND e.part_of_speech=t.part_of_speech) AS related
    FROM targets t
), features AS (
    SELECT entry_id,part_of_speech,
        COALESCE(i.keys,'{}') || COALESCE(t.keys,'{}') AS keys,
        COALESCE(i.domains,'{}') || COALESCE(t.domains,'{}') AS domains,
        COALESCE(i.related,'{}') || COALESCE(t.related,'{}') AS related
    FROM indexed_features i
    FULL JOIN jsonb_to_recordset($4) AS t(entry_id uuid,part_of_speech text,keys text[],domains text[],related text[])
        USING (entry_id,part_of_speech)
)
SELECT DISTINCT hit.entry_id
FROM features f
CROSS JOIN LATERAL (
    SELECT c.entry_id, bool_or(s.normalized_term=ANY(f.related) OR s.antonyms && f.keys) AS direct
    FROM dictionary.choice_semantics s
    JOIN dictionary.datasets d ON d.id=s.dataset_id AND d.status='active'
    JOIN learning_source.next_choice_candidates c ON c.part_of_speech=f.part_of_speech
        AND c.answer_profile=$2 AND c.level = ANY(public.cefr_levels_through($3)) AND lexicon.question_candidate_key_v1(c.spelling)=s.normalized_term
    JOIN learning_source.next_entries e ON e.id=c.entry_id AND e.current_publication_id=c.publication_id
    WHERE s.pos=f.part_of_speech AND c.entry_id<>f.entry_id
      AND (s.domains && f.domains OR s.normalized_term=ANY(f.related) OR s.antonyms && f.keys)
    GROUP BY c.entry_id
    ORDER BY direct DESC, md5(c.entry_id::text || f.entry_id::text),c.entry_id
    LIMIT 32
) hit
ORDER BY 1;
