-- Repair the accidentally recreated legacy numeral catalog code when no
-- persisted content uses it. Keep the part ID and all its subcategories.
-- Databases with historical references retain the compatible alias.
DO $$
DECLARE
    legacy_id uuid;
BEGIN
    SELECT id INTO legacy_id
    FROM catalog.parts_of_speech
    WHERE kind = 'word' AND code = 'numural'
    FOR UPDATE;

    IF legacy_id IS NULL OR EXISTS (
        SELECT 1 FROM catalog.parts_of_speech WHERE code = 'numeral'
    ) THEN
        RETURN;
    END IF;

    IF EXISTS (SELECT 1 FROM lexicon.entry_pos WHERE part_of_speech_id = legacy_id)
        OR EXISTS (SELECT 1 FROM lexicon.entry_publication_part_of_speech_refs WHERE part_of_speech_id = legacy_id)
        OR EXISTS (
            SELECT 1 FROM lexicon.senses s
            JOIN catalog.sub_parts_of_speech p ON p.id = s.sub_part_of_speech_id
            WHERE p.part_of_speech_id = legacy_id
        )
        OR EXISTS (
            SELECT 1 FROM lexicon.entry_publication_sub_part_of_speech_refs s
            JOIN catalog.sub_parts_of_speech p ON p.id = s.sub_part_of_speech_id
            WHERE p.part_of_speech_id = legacy_id
        )
        OR EXISTS (SELECT 1 FROM lexicon_next.senses WHERE part_of_speech = 'numural')
        OR EXISTS (SELECT 1 FROM lexicon_next.draft_revisions WHERE document::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon_next.publications WHERE snapshot::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon_next.dictionary_publications WHERE snapshot::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon_next.entries WHERE creation_detection::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon.entry_publications WHERE snapshot::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon.entries WHERE detection_snapshot::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon.entry_editor_projection WHERE forms::text LIKE '%"numural"%' OR meanings::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon.content_completion_partitions WHERE pos = 'numural')
        OR EXISTS (SELECT 1 FROM lexicon.question_candidate_index WHERE part_of_speech = 'numural')
        OR EXISTS (SELECT 1 FROM lexicon.question_candidate_projection WHERE part_of_speech = 'numural')
        OR EXISTS (SELECT 1 FROM catalog.form_sharing_template WHERE groups::text LIKE '%"numural"%')
        OR EXISTS (SELECT 1 FROM lexicon_next.form_audio_preparations WHERE form_editor::text LIKE '%"numural"%')
        OR EXISTS (
            SELECT 1 FROM lexicon_next.entry_assistant_tasks
            WHERE basis::text LIKE '%"numural"%' OR agent_request::text LIKE '%"numural"%'
                OR agent_result::text LIKE '%"numural"%' OR save_plan::text LIKE '%"numural"%'
        ) THEN
        RETURN;
    END IF;

    UPDATE catalog.parts_of_speech
    SET code = 'numeral', revision = revision + 1, updated_at = now()
    WHERE id = legacy_id AND code = 'numural';

    UPDATE catalog.metadata SET version = version + 1, updated_at = now() WHERE id = TRUE;
END $$;
