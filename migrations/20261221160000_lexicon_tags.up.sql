ALTER TABLE catalog.lexicon_taxonomies
    DROP CONSTRAINT lexicon_taxonomies_kind_check,
    ADD CONSTRAINT lexicon_taxonomies_kind_check
      CHECK (kind IN ('registers', 'domains', 'tags'));
