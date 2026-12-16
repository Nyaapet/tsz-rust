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
        EXECUTE format('DROP TRIGGER choice_preview_catalogue_version ON %s', source);
    END LOOP;
END $$;

DROP FUNCTION learning_source.bump_choice_preview_catalogue_version();
DROP TABLE learning_source.choice_preview_catalogue_version;
