-- Restore the previous schema shape only. Deleted relation data cannot be reconstructed.
ALTER TABLE learning_source.reviewed_publications DROP CONSTRAINT reviewed_publication_without_multiselect_contrasts;
ALTER TABLE lexicon_next.publications DROP CONSTRAINT publication_without_multiselect_contrasts;
ALTER TABLE lexicon_next.draft_revisions DROP CONSTRAINT draft_without_multiselect_contrasts;
