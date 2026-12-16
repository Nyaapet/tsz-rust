-- A preview uses the whole teaching catalogue to find wrong answers, not
-- just the entries in its list. Track changes transactionally on the inputs.
-- A shared counter row would serialize publications with long imports. Each
-- PostgreSQL connection advances only its own row, at most once per transaction.
-- The sum advances for every commit, even when writers commit out of order.
CREATE TABLE learning_source.choice_preview_catalogue_version (
    writer_pid integer PRIMARY KEY,
    revision bigint NOT NULL DEFAULT 1
);

CREATE FUNCTION learning_source.bump_choice_preview_catalogue_version()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('learning_source.choice_preview_catalogue_marked', true) = '1' THEN
        RETURN NULL;
    END IF;
    INSERT INTO learning_source.choice_preview_catalogue_version AS versions (writer_pid)
    VALUES (pg_backend_pid())
    ON CONFLICT (writer_pid) DO UPDATE SET revision=versions.revision+1;
    PERFORM set_config('learning_source.choice_preview_catalogue_marked', '1', true);
    RETURN NULL;
END $$;

DO $$
DECLARE
    source text;
BEGIN
    FOREACH source IN ARRAY ARRAY[
        'lexicon.entries', 'lexicon.entry_publications', 'lexicon.question_candidate_index',
        'lexicon_next.entries', 'lexicon_next.publications',
        'learning_source.identities', 'learning_source.reviews',
        'learning_source.reviewed_publications', 'learning_source.next_choice_candidates',
        'dictionary.datasets', 'dictionary.entry_contents', 'dictionary.choice_semantics'
    ] LOOP
        EXECUTE format('CREATE TRIGGER choice_preview_catalogue_version
            AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON %s
            FOR EACH STATEMENT EXECUTE FUNCTION learning_source.bump_choice_preview_catalogue_version()', source);
    END LOOP;
END $$;
