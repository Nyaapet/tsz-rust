-- Never reinterpret a published or saved level during rollback.
DO $$
DECLARE has_legacy_dictation boolean := false;
BEGIN
  IF to_regclass('public.dictation_batch_items') IS NOT NULL THEN
    EXECUTE 'SELECT EXISTS (SELECT FROM dictation_batch_items WHERE jsonb_path_exists(candidate, ''$.**.min_level ? (@ == "Pre-A1")''))'
      INTO has_legacy_dictation;
  END IF;
  IF EXISTS (SELECT FROM lexicon_next.draft_revisions WHERE jsonb_path_exists(document, '$.**.level ? (@ == "Pre-A1")'))
    OR EXISTS (SELECT FROM lexicon_next.publications WHERE jsonb_path_exists(snapshot, '$.**.level ? (@ == "Pre-A1")'))
    OR EXISTS (SELECT FROM lexicon_next.sentences WHERE jsonb_path_exists(document, '$.**.level ? (@ == "Pre-A1")'))
    OR EXISTS (SELECT FROM lexicon_next.draft_revisions WHERE jsonb_path_exists(dialect_senses, '$.**.level ? (@ == "Pre-A1")'))
    OR EXISTS (SELECT FROM lexicon.shared_sentences WHERE jsonb_path_exists(content, '$.**.level ? (@ == "Pre-A1")'))
    OR EXISTS (SELECT FROM lexicon.shared_sentence_publications WHERE jsonb_path_exists(snapshot, '$.**.level ? (@ == "Pre-A1")'))
    OR EXISTS (SELECT FROM lexicon.entry_publications WHERE jsonb_path_exists(snapshot, '$.**.level ? (@ == "Pre-A1")'))
    OR has_legacy_dictation
    OR EXISTS (SELECT FROM question_bank WHERE question_level = 'Pre-A1')
    OR EXISTS (SELECT FROM learning_memories WHERE checked_cefr_level = 'Pre-A1')
    OR EXISTS (SELECT FROM class_works WHERE profile LIKE 'Pre-A1/%')
    OR EXISTS (SELECT FROM class_goals WHERE profile LIKE 'Pre-A1/%')
  THEN RAISE EXCEPTION 'Pre-A1 data exists; roll forward instead'; END IF;
END $$;

ALTER TABLE student_profiles DROP CONSTRAINT student_profiles_cefr_level_check,
    ADD CONSTRAINT student_profiles_cefr_level_check CHECK (cefr_level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE lexicon.senses DROP CONSTRAINT lexicon_senses_level_check,
    ADD CONSTRAINT lexicon_senses_level_check CHECK (level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE lexicon.definitions DROP CONSTRAINT lexicon_definitions_level_check,
    ADD CONSTRAINT lexicon_definitions_level_check CHECK (level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE lexicon.sentences DROP CONSTRAINT lexicon_sentences_level_check,
    ADD CONSTRAINT lexicon_sentences_level_check CHECK (level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE question_generations DROP CONSTRAINT question_generations_question_level_check,
    ADD CONSTRAINT question_generations_question_level_check CHECK (question_level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE lexicon.question_candidate_index DROP CONSTRAINT question_candidate_index_level_check,
    ADD CONSTRAINT question_candidate_index_level_check CHECK (level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE learning_source.next_choice_candidates DROP CONSTRAINT question_candidate_index_level_check,
    ADD CONSTRAINT question_candidate_index_level_check CHECK (level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE private_practice.candidates DROP CONSTRAINT question_candidate_index_level_check,
    ADD CONSTRAINT question_candidate_index_level_check CHECK (level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));
ALTER TABLE learning_dictation_materials DROP CONSTRAINT learning_dictation_materials_min_level_check,
    ADD CONSTRAINT learning_dictation_materials_min_level_check CHECK (min_level = ANY(ARRAY['A1','A2','B1','B2','C1','C2']));

CREATE OR REPLACE VIEW lexicon.question_candidate_projection AS
WITH bound_forms AS NOT MATERIALIZED (
 SELECT p.entry_id,p.id AS publication_id,p.snapshot,fp.value AS pos,s.value AS sense,resolved.value AS form
 FROM lexicon.entry_publications p
 CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{forms,pos}') fp(value)
 CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{meanings,pos}') mp(value)
 CROSS JOIN LATERAL jsonb_array_elements(mp.value->'senses') s(value)
 CROSS JOIN LATERAL jsonb_array_elements(fp.value->'forms') f(value)
 CROSS JOIN LATERAL (
   SELECT CASE WHEN p.snapshot#>>'{forms,forms_format}'='shared_v1' THEN
     jsonb_build_object('id',f.value->'id','form_type',f.value->'form_type','regional_variants',(
       SELECT content.value->'regional_variants' FROM jsonb_array_elements(p.snapshot#>'{forms,contents}') content(value)
       WHERE content.value->>'id'=f.value->>'content_id'
     )) ELSE f.value END AS value
 ) resolved
 CROSS JOIN LATERAL (
   SELECT g.value FROM jsonb_array_elements(fp.value->'form_groups') WITH ORDINALITY g(value,ord)
   WHERE EXISTS(SELECT 1 FROM jsonb_array_elements(g.value->'members') m(value) WHERE m.value->>'form_id'=f.value->>'id')
   ORDER BY g.ord LIMIT 1
 ) fg
 WHERE p.content_schema_version=3 AND fp.value->>'pos_id'=mp.value->>'pos_id'
   AND f.value->>'form_type'='base' AND NOT COALESCE((s.value->>'depends_on_context')::boolean,false)
   AND (fg.value->>'scope'='general' OR CASE WHEN jsonb_typeof(s.value->'form_group_ids')='array'
       THEN (s.value->'form_group_ids') ? (fg.value->>'id') ELSE s.value->>'form_group_id'=fg.value->>'id' END)
), accepted AS NOT MATERIALIZED (
 SELECT publication_id,pos->>'pos_id' AS pos_id,sense->>'id' AS sense_id,
        count(DISTINCT lexicon.question_candidate_trim_v1(v.spelling)) FILTER(WHERE lexicon.question_candidate_trim_v1(v.spelling)<>'') AS raw_count,
        array_agg(DISTINCT lexicon.question_candidate_key_v1(v.spelling)) FILTER(WHERE lexicon.question_candidate_trim_v1(v.spelling)<>'') AS keys
 FROM bound_forms CROSS JOIN LATERAL (VALUES(form#>>'{regional_variants,common,spelling}'),(form#>>'{regional_variants,uk,spelling}'),(form#>>'{regional_variants,us,spelling}')) v(spelling)
 GROUP BY publication_id,pos->>'pos_id',sense->>'id'
), definitions AS NOT MATERIALIZED (
 SELECT p.id AS publication_id,count(*) AS definition_count,array_agg(DISTINCT lexicon.question_candidate_key_v1(d.value#>>'{content,text}')) AS keys
 FROM lexicon.entry_publications p
 CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{meanings,pos}') mp(value)
 CROSS JOIN LATERAL jsonb_array_elements(mp.value->'senses') s(value)
 CROSS JOIN LATERAL jsonb_array_elements(s.value->'definitions') d(value)
 WHERE p.content_schema_version=3 AND d.value->>'definition_mode'='zh_definition' AND lexicon.question_candidate_trim_v1(d.value#>>'{content,text}')<>''
 GROUP BY p.id
)
SELECT b.publication_id,b.entry_id,(b.pos->>'pos_id')::uuid AS pos_id,(b.sense->>'id')::uuid AS sense_id,
       (d.value->>'id')::uuid AS definition_id,(b.form->>'id')::uuid AS form_id,v.profile AS answer_profile,
       d.value->>'level' AS level,lexicon.question_candidate_trim_v1(b.pos->>'pos') AS part_of_speech,
       lexicon.question_candidate_trim_v1(COALESCE(b.form#>>'{regional_variants,common,spelling}',b.form#>>ARRAY['regional_variants',v.side,'spelling'])) AS spelling,
       lexicon.question_candidate_trim_v1(d.value#>>'{content,text}') AS definition,
       COALESCE(a.keys,'{}'::text[]) AS accepted_keys,all_def.keys AS definition_keys
FROM bound_forms b
JOIN accepted a ON a.publication_id=b.publication_id AND a.pos_id=b.pos->>'pos_id' AND a.sense_id=b.sense->>'id'
JOIN definitions all_def ON all_def.publication_id=b.publication_id
CROSS JOIN LATERAL jsonb_array_elements(b.sense->'definitions') d(value)
CROSS JOIN (VALUES('BrE','uk'),('AmE','us')) v(profile,side)
WHERE d.value->>'definition_mode'='zh_definition' AND d.value->>'level'=ANY(ARRAY['A1','A2','B1','B2','C1','C2'])
  AND lexicon.question_candidate_trim_v1(d.value#>>'{content,text}')<>'' AND a.raw_count<=30 AND all_def.definition_count<=101;

DROP FUNCTION public.cefr_levels_through(text);
