DO $$
BEGIN
 IF EXISTS (SELECT FROM pre_a1_promotions) OR EXISTS (SELECT FROM starter_groups)
    OR EXISTS (SELECT FROM student_profiles WHERE cefr_level='Pre-A1') THEN
   RAISE EXCEPTION 'Starter records exist; close enrollment and roll forward';
 END IF;
END $$;
DROP TRIGGER protect_pre_a1_draft ON lexicon_next.draft_revisions;
DROP TRIGGER protect_pre_a1_sentence ON lexicon_next.sentences;
DROP TRIGGER protect_pre_a1_v3 ON lexicon.entry_editor_projection;
DROP TRIGGER protect_pre_a1_shared ON lexicon.shared_sentences;
DROP FUNCTION protect_pre_a1_revision();
DROP TRIGGER IF EXISTS control_pre_a1_draft ON lexicon_next.draft_revisions;
DROP TRIGGER IF EXISTS control_pre_a1_sentence ON lexicon_next.sentences;
DROP TRIGGER IF EXISTS control_pre_a1_pub ON lexicon_next.publications;
DROP TRIGGER IF EXISTS control_pre_a1_shared ON lexicon.shared_sentences;
DROP TRIGGER IF EXISTS control_pre_a1_shared_pub ON lexicon.shared_sentence_publications;
DROP TRIGGER IF EXISTS control_pre_a1_entry_pub ON lexicon.entry_publications;
DROP TRIGGER IF EXISTS control_pre_a1_senses ON lexicon.senses;
DROP TRIGGER IF EXISTS control_pre_a1_defs ON lexicon.definitions;
DROP TRIGGER IF EXISTS control_pre_a1_sentences_old ON lexicon.sentences;
DO $$ BEGIN
    IF to_regclass('public.dictation_batch_items') IS NOT NULL THEN
        DROP TRIGGER IF EXISTS control_pre_a1_dictation ON dictation_batch_items;
    END IF;
    IF to_regclass('public.learning_dictation_materials') IS NOT NULL THEN
        DROP TRIGGER IF EXISTS control_pre_a1_dictation_min ON learning_dictation_materials;
    END IF;
END $$;
DROP FUNCTION IF EXISTS pre_a1_control_write();
DROP TABLE starter_plans, starter_groups, pre_a1_promotions, pre_a1_controls;
