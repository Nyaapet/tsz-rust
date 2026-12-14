SELECT c.dataset_id,c.source_key,c.normalized_term,
    CASE c.pos WHEN 'adj' THEN 'adjective' WHEN 'adv' THEN 'adverb' WHEN 'prep' THEN 'preposition'
        WHEN 'pron' THEN 'pronoun' WHEN 'det' THEN 'determiner' WHEN 'conj' THEN 'conjunction'
        WHEN 'intj' THEN 'interjection' WHEN 'num' THEN 'numeral' ELSE c.pos END AS pos,
    COALESCE(s.meanings, CASE WHEN ($2 OR nullif(current_setting('tsz.practice_run',true),'') IS NOT NULL) AND jsonb_array_length(c.senses)<=256 THEN (
        SELECT jsonb_agg(jsonb_build_object(
            'supported',dictionary.choice_supported(m), 'tags',dictionary.choice_strings(m,'tags'),
            'glosses',dictionary.choice_strings(m,'glosses'),
            'equivalents',dictionary.choice_words(m,'synonyms')||dictionary.choice_words(m,'alt_of')||dictionary.choice_words(m,'form_of'),
            'parents',dictionary.choice_words(m,'hypernyms'), 'children',dictionary.choice_words(m,'hyponyms'),
            'coordinates',dictionary.choice_words(m,'coordinate_terms'), 'antonyms',dictionary.choice_words(m,'antonyms'),
            'translations',COALESCE((SELECT jsonb_agg(t->>'word')
                FROM jsonb_array_elements(CASE WHEN jsonb_typeof(m->'translations')='array' THEN m->'translations' ELSE '[]' END) t
                WHERE COALESCE(t->>'code',t->>'lang_code') IN ('zh','cmn','zho') AND jsonb_typeof(t->'word')='string'),'[]')
        ) ORDER BY n)
        FROM jsonb_array_elements(c.senses) WITH ORDINALITY AS x(m,n)
    ) END) AS meanings,
    CASE WHEN $3 AND jsonb_array_length(c.senses)<=256 THEN (
        SELECT jsonb_agg(jsonb_build_object(
            'glosses',dictionary.choice_strings(m,'glosses'),
            'topics',dictionary.choice_strings(m,'topics')
        ))
        FROM jsonb_array_elements(c.senses) AS m
        WHERE dictionary.choice_supported(m)
    ) END AS sense_topics
FROM dictionary.entry_contents c
JOIN dictionary.datasets d ON d.id=c.dataset_id
LEFT JOIN dictionary.choice_semantics s ON s.dataset_id=c.dataset_id AND s.source_key=c.source_key
WHERE d.status='active' AND c.normalized_term=ANY($1)
ORDER BY c.source_key FOR SHARE OF c;
