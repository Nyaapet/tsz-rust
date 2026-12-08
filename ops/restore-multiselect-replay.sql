-- Parameters: $1 = allowlisted bundle, $2 = locally created admin ID.
-- Executed only by the isolated replay test, in its SQLx-created database.
WITH p AS (
    SELECT * FROM jsonb_to_recordset($1::jsonb->'publications') AS records(
        publication_id uuid,entry_id uuid,revision bigint,publication_lifecycle bigint,
        lifecycle_revision bigint,wordlist_archive_generation bigint,headword text,
        kind text,medium_locale text,learner_document jsonb,lookup_document jsonb
    )
), entries AS (
    INSERT INTO lexicon_next.entries(id,target_language,kind,headword,owner_id,revision,status,lifecycle_revision,medium_locale)
    SELECT entry_id,'en',kind,headword,$2,revision,'published',lifecycle_revision,medium_locale FROM p
    RETURNING id
), drafts AS (
    INSERT INTO lexicon_next.draft_revisions(entry_id,revision,actor_id,document)
    SELECT p.entry_id,p.revision,$2,'{"schema_version":1}'::jsonb FROM p JOIN entries e ON e.id=p.entry_id
    RETURNING entry_id
), publications AS (
    INSERT INTO lexicon_next.publications(id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot)
    SELECT p.publication_id,p.entry_id,p.revision,p.publication_lifecycle,$2,p.lookup_document
    FROM p JOIN drafts d USING(entry_id)
    RETURNING id,entry_id
), identities AS (
    INSERT INTO learning_source.identities(id,next_id)
    SELECT id,id FROM entries ON CONFLICT(next_id) DO NOTHING
), reviewed AS (
    INSERT INTO learning_source.reviewed_publications(id,entry_id,snapshot)
    SELECT i.id,i.entry_id,
           CASE WHEN jsonb_path_exists(p.learner_document,'$.meanings.pos[*].senses[*].relations[*] ? (@.relation == "contrast")')
             THEN jsonb_set(p.learner_document,'{meanings,pos}',(
                 SELECT jsonb_agg(jsonb_set(pos,'{senses}',(
                     SELECT jsonb_agg(
                         CASE WHEN jsonb_path_exists(sense,'$.relations[*] ? (@.relation == "contrast")')
                           THEN jsonb_set(sense,'{relations}',coalesce((
                               SELECT jsonb_agg(relation ORDER BY relation_order)
                               FROM jsonb_array_elements(sense->'relations')
                                 WITH ORDINALITY AS rels(relation,relation_order)
                               WHERE relation->>'relation' IS DISTINCT FROM 'contrast'
                           ),'[]'::jsonb))
                           ELSE sense END ORDER BY sense_order)
                     FROM jsonb_array_elements(pos->'senses') WITH ORDINALITY AS senses(sense,sense_order)
                 )) ORDER BY pos_order)
                 FROM jsonb_array_elements(p.learner_document#>'{meanings,pos}')
                   WITH ORDINALITY AS parts(pos,pos_order)
             ))
             ELSE p.learner_document END
    FROM publications i JOIN p ON p.publication_id=i.id
    RETURNING id
), generations AS (
    INSERT INTO learning_source.reviews(version,entry_id,publication_id,lifecycle_revision,approved,actor_id)
    OVERRIDING SYSTEM VALUE
    SELECT p.wordlist_archive_generation,p.entry_id,p.publication_id,p.lifecycle_revision,true,$2
    FROM p JOIN reviewed r ON r.id=p.publication_id WHERE p.wordlist_archive_generation>0
), candidate_index AS (
    INSERT INTO learning_source.next_choice_candidates
    SELECT c.* FROM jsonb_populate_recordset(NULL::learning_source.next_choice_candidates, $1::jsonb->'index') c
    JOIN reviewed p ON p.id=c.publication_id
)
SELECT count(*) FROM reviewed;
