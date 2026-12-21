-- Each surface opens separately. Existing readers never need an enrollment flag.
CREATE TABLE pre_a1_controls (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    editing boolean NOT NULL DEFAULT false,
    publishing boolean NOT NULL DEFAULT false,
    admitting boolean NOT NULL DEFAULT false
);
INSERT INTO pre_a1_controls DEFAULT VALUES;

CREATE TABLE pre_a1_promotions (
    user_id uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    request_key uuid NOT NULL,
    promoted_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- A new revision is a new immutable registration. Retired registrations preserve history.
CREATE TABLE starter_groups (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    position smallint NOT NULL CHECK (position BETWEEN 1 AND 20),
    title text NOT NULL CHECK (length(btrim(title)) BETWEEN 1 AND 48),
    level text NOT NULL CHECK (level IN ('Pre-A1','A1')),
    wordlist_id uuid NOT NULL,
    revision bigint NOT NULL,
    public_generation bigint NOT NULL,
    entry_ids uuid[] NOT NULL CHECK (cardinality(entry_ids)=5),
    sense_ids uuid[] NOT NULL CHECK (cardinality(sense_ids)=5),
    publication_ids uuid[] NOT NULL CHECK (cardinality(publication_ids)=5),
    first_lesson boolean NOT NULL DEFAULT false,
    enabled boolean NOT NULL DEFAULT false,
    -- Both dialects verified before signing off for the chosen playback mode.
    audio_checked boolean NOT NULL DEFAULT false,
    CHECK (NOT enabled OR audio_checked)
);
CREATE UNIQUE INDEX starter_group_slot ON starter_groups(level,position) WHERE enabled;
CREATE UNIQUE INDEX starter_group_list ON starter_groups(wordlist_id,level) WHERE enabled;
CREATE TABLE starter_plans (
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    group_id uuid NOT NULL REFERENCES starter_groups(id),
    task_id uuid NOT NULL UNIQUE REFERENCES learning_tasks(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id,group_id)
);

-- Enforce the boundary also for batch publication, import and legacy writers.
CREATE FUNCTION pre_a1_control_write() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE data jsonb; allowed boolean;
BEGIN
 data := to_jsonb(NEW)->TG_ARGV[0];
 IF data IS NULL OR NOT (data = '"Pre-A1"'::jsonb OR jsonb_path_exists(data, '$.**.level ? (@ == "Pre-A1")') OR jsonb_path_exists(data, '$.**.min_level ? (@ == "Pre-A1")')) THEN RETURN NEW; END IF;
 IF TG_OP='UPDATE' AND data IS NOT DISTINCT FROM to_jsonb(OLD)->TG_ARGV[0] THEN RETURN NEW; END IF;
 SELECT CASE WHEN TG_ARGV[1]='publish' THEN publishing ELSE editing END INTO allowed FROM pre_a1_controls WHERE singleton FOR SHARE;
 IF allowed IS NOT TRUE THEN RAISE EXCEPTION 'Pre-A1 % is disabled', TG_ARGV[1] USING ERRCODE='23514', CONSTRAINT='pre_a1_control'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER control_pre_a1_draft BEFORE INSERT OR UPDATE OF document ON lexicon_next.draft_revisions FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('document','edit');
CREATE TRIGGER control_pre_a1_sentence BEFORE INSERT OR UPDATE OF document ON lexicon_next.sentences FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('document','edit');
CREATE TRIGGER control_pre_a1_pub BEFORE INSERT OR UPDATE OF snapshot ON lexicon_next.publications FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('snapshot','publish');
CREATE TRIGGER control_pre_a1_shared BEFORE INSERT OR UPDATE OF content ON lexicon.shared_sentences FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('content','edit');
CREATE TRIGGER control_pre_a1_shared_pub BEFORE INSERT OR UPDATE OF snapshot ON lexicon.shared_sentence_publications FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('snapshot','publish');
CREATE TRIGGER control_pre_a1_entry_pub BEFORE INSERT OR UPDATE OF snapshot ON lexicon.entry_publications FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('snapshot','publish');
CREATE TRIGGER control_pre_a1_senses BEFORE INSERT OR UPDATE OF level ON lexicon.senses FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('level','edit');
CREATE TRIGGER control_pre_a1_defs BEFORE INSERT OR UPDATE OF level ON lexicon.definitions FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('level','edit');
CREATE TRIGGER control_pre_a1_sentences_old BEFORE INSERT OR UPDATE OF level ON lexicon.sentences FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('level','edit');
CREATE TRIGGER control_pre_a1_dictation BEFORE INSERT OR UPDATE OF candidate ON dictation_batch_items FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('candidate','edit');
CREATE TRIGGER control_pre_a1_dictation_min BEFORE INSERT OR UPDATE OF min_level ON learning_dictation_materials FOR EACH ROW EXECUTE FUNCTION pre_a1_control_write('min_level','publish');

-- A process already serving at migration time can submit an old, complete draft
-- without any level fields. Check the prior document even when NEW has none.
CREATE FUNCTION protect_pre_a1_revision() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE previous jsonb;
BEGIN
    IF TG_OP = 'INSERT' THEN
        SELECT document INTO previous FROM lexicon_next.draft_revisions
        WHERE entry_id = NEW.entry_id AND revision = NEW.revision - 1;
    ELSE
        previous := to_jsonb(OLD)->TG_ARGV[0];
    END IF;
    IF jsonb_path_exists(previous, '$.**.level ? (@ == "Pre-A1")') THEN
        IF current_setting('tsz.pre_a1_editor', true) IS DISTINCT FROM 'v1' THEN
            RAISE EXCEPTION 'Pre-A1 editor upgrade required'
                USING ERRCODE='23514', CONSTRAINT='pre_a1_editor_required';
        END IF;
        IF (SELECT editing FROM pre_a1_controls WHERE singleton FOR SHARE) IS NOT TRUE THEN
            RAISE EXCEPTION 'Pre-A1 editing is disabled'
                USING ERRCODE='23514', CONSTRAINT='pre_a1_control';
        END IF;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER protect_pre_a1_draft BEFORE INSERT ON lexicon_next.draft_revisions
    FOR EACH ROW WHEN (NEW.revision > 1) EXECUTE FUNCTION protect_pre_a1_revision();
CREATE TRIGGER protect_pre_a1_sentence BEFORE UPDATE OF document ON lexicon_next.sentences
    FOR EACH ROW WHEN (OLD.document IS DISTINCT FROM NEW.document) EXECUTE FUNCTION protect_pre_a1_revision('document');
CREATE TRIGGER protect_pre_a1_v3 BEFORE UPDATE OF meanings ON lexicon.entry_editor_projection
    FOR EACH ROW WHEN (OLD.meanings IS DISTINCT FROM NEW.meanings) EXECUTE FUNCTION protect_pre_a1_revision('meanings');
CREATE TRIGGER protect_pre_a1_shared BEFORE UPDATE OF content ON lexicon.shared_sentences
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content) EXECUTE FUNCTION protect_pre_a1_revision('content');
