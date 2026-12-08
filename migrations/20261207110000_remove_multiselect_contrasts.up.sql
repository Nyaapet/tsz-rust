-- Scrub retired relations without changing publication IDs or learning snapshots.
CREATE FUNCTION pg_temp.without_next_contrast_relations(senses jsonb)
RETURNS jsonb LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT coalesce(jsonb_agg(
        CASE WHEN jsonb_path_exists(sense, '$.relations[*] ? (@.relation == "contrast")')
            THEN jsonb_set(sense, '{relations}', coalesce((
                SELECT jsonb_agg(relation ORDER BY relation_order)
                FROM jsonb_array_elements(sense->'relations')
                    WITH ORDINALITY AS rows(relation, relation_order)
                WHERE relation->>'relation' IS DISTINCT FROM 'contrast'
            ), '[]'::jsonb))
            ELSE sense
        END ORDER BY sense_order
    ), '[]'::jsonb)
    FROM jsonb_array_elements(senses) WITH ORDINALITY AS rows(sense, sense_order);
$$;

LOCK TABLE lexicon_next.draft_revisions, lexicon_next.publications,
    learning_source.reviewed_publications IN ACCESS EXCLUSIVE MODE;

UPDATE lexicon_next.draft_revisions
SET document = jsonb_set(document, '{senses}', pg_temp.without_next_contrast_relations(document->'senses'))
WHERE jsonb_path_exists(document, '$.senses[*].relations[*] ? (@.relation == "contrast")');

-- Successful publications serialize one target per bound relation, in relation order.
-- Match both the position and the target so a shared synonym or antonym is retained.
ALTER TABLE lexicon_next.publications DISABLE TRIGGER publications_immutable;
UPDATE lexicon_next.publications publication
SET snapshot = jsonb_set(
    jsonb_set(snapshot, '{draft,senses}', pg_temp.without_next_contrast_relations(snapshot#>'{draft,senses}')),
    '{relation_targets}',
    coalesce((
        SELECT jsonb_agg(target ORDER BY target_order)
        FROM jsonb_array_elements(snapshot->'relation_targets') WITH ORDINALITY AS targets(target, target_order)
        WHERE NOT EXISTS (
            SELECT 1
            FROM (
                SELECT relation, row_number() OVER (ORDER BY sense_order, relation_order) AS bound_order
                FROM jsonb_array_elements(snapshot#>'{draft,senses}') WITH ORDINALITY AS senses(sense, sense_order)
                CROSS JOIN LATERAL jsonb_array_elements(
                    CASE WHEN jsonb_typeof(sense->'relations') = 'array'
                        THEN sense->'relations' ELSE '[]'::jsonb END
                ) WITH ORDINALITY AS relations(relation, relation_order)
                WHERE relation->>'target_word_id' IS NOT NULL AND relation->>'target_sense_id' IS NOT NULL
            ) bound
            WHERE bound.relation->>'relation' = 'contrast'
              AND bound.bound_order = target_order
              AND bound.relation->>'target_word_id' = target->>'entry_id'
              AND bound.relation->>'target_sense_id' = target->>'sense_id'
        )
    ), '[]'::jsonb)
)
WHERE jsonb_path_exists(snapshot, '$.draft.senses[*].relations[*] ? (@.relation == "contrast")');
ALTER TABLE lexicon_next.publications ENABLE TRIGGER publications_immutable;

UPDATE learning_source.reviewed_publications
SET snapshot = jsonb_set(snapshot, '{meanings,pos}', (
    SELECT jsonb_agg(jsonb_set(pos, '{senses}', pg_temp.without_next_contrast_relations(pos->'senses')) ORDER BY pos_order)
    FROM jsonb_array_elements(snapshot#>'{meanings,pos}') WITH ORDINALITY AS rows(pos, pos_order)
))
WHERE jsonb_path_exists(snapshot, '$.meanings.pos[*].senses[*].relations[*] ? (@.relation == "contrast")');

-- Stop a stale writer from reintroducing the retired data during a rolling upgrade.
ALTER TABLE lexicon_next.draft_revisions ADD CONSTRAINT draft_without_multiselect_contrasts
    CHECK (NOT jsonb_path_exists(document, '$.senses[*].relations[*] ? (@.relation == "contrast")'));
ALTER TABLE lexicon_next.publications ADD CONSTRAINT publication_without_multiselect_contrasts
    CHECK (NOT jsonb_path_exists(snapshot, '$.draft.senses[*].relations[*] ? (@.relation == "contrast")'));
ALTER TABLE learning_source.reviewed_publications ADD CONSTRAINT reviewed_publication_without_multiselect_contrasts
    CHECK (NOT jsonb_path_exists(snapshot, '$.meanings.pos[*].senses[*].relations[*] ? (@.relation == "contrast")'));

DROP FUNCTION pg_temp.without_next_contrast_relations(jsonb);
