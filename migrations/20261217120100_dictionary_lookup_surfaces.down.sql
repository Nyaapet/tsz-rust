DROP TRIGGER index_lookup_snapshot ON lexicon_next.publications;
DROP FUNCTION lexicon_next.index_lookup_snapshot();
DROP TABLE lexicon_next.lookup_snapshot_surfaces;
DROP FUNCTION lexicon_next.lookup_snapshot_keys(jsonb);
