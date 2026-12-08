-- Run only with an approved, read-only source connection and exact wordlist/candidate IDs.
-- psql -XqAt -v ON_ERROR_STOP=1 -v list_id='<uuid>' -v candidates='{}' -f this-file.sql
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;

WITH members AS MATERIALIZED (
    SELECT i.entry_id, i.position FROM wordlist_items i
    JOIN wordlists w ON w.id=i.wordlist_id AND w.deleted_at IS NULL
    WHERE i.wordlist_id=:'list_id'::uuid
), ids AS (
    SELECT entry_id FROM members WHERE entry_id IS NOT NULL
    UNION SELECT unnest(:'candidates'::uuid[])
), publications AS MATERIALIZED (
    SELECT p.id AS publication_id, p.entry_id, p.revision, p.lifecycle_revision AS publication_lifecycle,
           e.lifecycle_revision, n.wordlist_archive_generation, e.headword, e.kind, e.medium_locale,
           v.snapshot AS learner_document,
           jsonb_build_object(
             'draft',jsonb_build_object('senses',coalesce((
                 SELECT jsonb_agg(jsonb_build_object(
                    'id',s->'id','equivalents',s->'equivalents','sentence_ids',s->'sentence_ids'
                 )) FROM jsonb_array_elements(p.snapshot#>'{draft,senses}') s
             ),'[]'::jsonb)),
             'sentence_resources',coalesce((
                 SELECT jsonb_agg(jsonb_build_object('id',sr->'id','draft',jsonb_build_object(
                     'variants',coalesce((
                         SELECT jsonb_agg(jsonb_build_object('id',v->'id','locale',v->'locale',
                             'content',jsonb_build_object('text',v#>'{content,text}'),
                             'associations',coalesce((
                                 SELECT jsonb_agg(jsonb_build_object('target',jsonb_build_object(
                                    'state',a#>'{target,state}', 'target_source',a#>'{target,target_source}',
                                    'target_entry_id',a#>'{target,target_entry_id}',
                                    'target_pos_id',a#>'{target,target_pos_id}',
                                    'target_sense_id',a#>'{target,target_sense_id}'
                                 ))) FROM jsonb_array_elements(nullif(v->'associations','null'::jsonb)) a
                             ),'[]'::jsonb)
                         )) FROM jsonb_array_elements(sr#>'{draft,variants}') v
                     ),'[]'::jsonb)
                 ))) FROM jsonb_array_elements(p.snapshot->'sentence_resources') sr
             ),'[]'::jsonb)
           ) AS lookup_document
    FROM ids JOIN lexicon_next.entries e ON e.id=ids.entry_id
    JOIN learning_source.next_entries n ON n.id=e.id AND n.teaching_eligible
    JOIN lexicon_next.publications p ON p.id=n.current_publication_id
    JOIN learning_source.reviewed_publications v ON v.id=p.id
), indexed AS MATERIALIZED (
    SELECT c.* FROM publications p JOIN learning_source.next_choice_candidates c
      ON c.entry_id=p.entry_id AND c.publication_id=p.publication_id
    WHERE c.answer_profile='AmE'
), spellings AS (
    SELECT lexicon.question_candidate_key_v1(value) AS term
    FROM publications p
    JOIN learning_source.next_surfaces s ON s.publication_id=p.publication_id
    CROSS JOIN LATERAL (VALUES (s.surface),(p.headword)) a(value)
    UNION
    SELECT lexicon.question_candidate_key_v1(k)
    FROM indexed c CROSS JOIN LATERAL unnest(c.accepted_keys || ARRAY[c.spelling]) a(k)
), dict AS MATERIALIZED (
    SELECT c.dataset_id,c.source_key,c.normalized_term,c.pos,c.source_locator,
           coalesce((
               SELECT jsonb_agg(CASE WHEN dictionary.choice_supported(raw) THEN
                   jsonb_strip_nulls(jsonb_build_object(
                       'tags',raw->'tags','glosses',raw->'glosses','topics',dictionary.choice_strings(raw,'topics'),
                       'synonyms',dictionary.choice_words(raw,'synonyms'),
                       'alt_of',dictionary.choice_words(raw,'alt_of'),
                       'form_of',dictionary.choice_words(raw,'form_of'),
                       'hypernyms',dictionary.choice_words(raw,'hypernyms'),
                       'hyponyms',dictionary.choice_words(raw,'hyponyms'),
                       'coordinate_terms',dictionary.choice_words(raw,'coordinate_terms'),
                       'antonyms',dictionary.choice_words(raw,'antonyms'),
                       'translations',coalesce((
                           SELECT jsonb_agg(jsonb_build_object(
                               'code',coalesce(t->>'code',t->>'lang_code'),'word',t->>'word'
                           ))
                           FROM jsonb_array_elements(coalesce(raw->'translations','[]')) t
                           WHERE coalesce(t->>'code',t->>'lang_code') IN ('zh','cmn','zho')
                       ),'[]'::jsonb)
                   ))
               ELSE '{"glosses":null}'::jsonb END ORDER BY ord)
               FROM jsonb_array_elements(c.senses) WITH ORDINALITY x(raw,ord)
           ),'[]'::jsonb) AS senses
    FROM dictionary.entry_contents c JOIN dictionary.datasets d ON d.id=c.dataset_id
    WHERE d.status='active' AND c.normalized_term IN (SELECT term FROM spellings)
), semantics AS (
    SELECT s.* FROM dictionary.choice_semantics s JOIN dict c USING(dataset_id,source_key)
)
SELECT jsonb_build_object(
    'version',1,'cefr_level','C2','english_variant','AmE',
    'members',coalesce((SELECT jsonb_agg(entry_id ORDER BY position) FROM members),'[]'::jsonb),
    'candidate_ids',to_jsonb(:'candidates'::uuid[]),
    'publications',coalesce((SELECT jsonb_agg(to_jsonb(p) ORDER BY entry_id) FROM publications p),'[]'::jsonb),
    'index',coalesce((SELECT jsonb_agg(to_jsonb(c)) FROM indexed c),'[]'::jsonb),
    'dictionary',coalesce((SELECT jsonb_agg(to_jsonb(c)) FROM dict c),'[]'::jsonb),
    'semantics',coalesce((SELECT jsonb_agg(to_jsonb(s)) FROM semantics s),'[]'::jsonb),
    'dictionary_release',(SELECT jsonb_build_object(
        'version',d.version,'source_version',d.source_version,'input_sha256',i.input_sha256,
        'source_locator',i.source_locator,'contents_version',i.source_version,'parser_version',i.parser_version
    ) FROM dictionary.datasets d LEFT JOIN dictionary.content_imports i ON i.dataset_id=d.id WHERE d.status='active')
);
COMMIT;
