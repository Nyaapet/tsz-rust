CREATE FUNCTION lexicon_next.lookup_snapshot_keys(document jsonb)
RETURNS TABLE(surface text) LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT DISTINCT lexicon_next.headword_key(source.value)
    FROM (
        SELECT document#>>'{draft,headword}' AS value
        UNION ALL
        SELECT item->>'text' FROM jsonb_array_elements(
            CASE WHEN jsonb_typeof(document#>'{draft,forms}')='array'
                 THEN document#>'{draft,forms}' ELSE '[]'::jsonb END
        ) item
        UNION ALL
        SELECT value#>>'{}' FROM jsonb_path_query(document,
            '$.draft.form_editor.contents[*].regional_variants.*.spelling') value
        WHERE jsonb_typeof(value)='string'
    ) source
    WHERE NULLIF(lexicon_next.headword_key(source.value),'') IS NOT NULL
$$;

CREATE TABLE lexicon_next.lookup_snapshot_surfaces (
    publication_id uuid NOT NULL REFERENCES lexicon_next.publications(id) ON DELETE CASCADE,
    surface text NOT NULL,
    PRIMARY KEY (publication_id,surface)
);
CREATE INDEX lookup_snapshot_surface_prefix ON lexicon_next.lookup_snapshot_surfaces(surface text_pattern_ops);
CREATE INDEX lookup_snapshot_surface_trgm ON lexicon_next.lookup_snapshot_surfaces USING gin(surface gin_trgm_ops);

CREATE FUNCTION lexicon_next.index_lookup_snapshot()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO lexicon_next.lookup_snapshot_surfaces(publication_id,surface)
    SELECT NEW.id, surface FROM lexicon_next.lookup_snapshot_keys(NEW.snapshot);
    RETURN NEW;
END $$;
CREATE TRIGGER index_lookup_snapshot AFTER INSERT ON lexicon_next.publications
FOR EACH ROW EXECUTE FUNCTION lexicon_next.index_lookup_snapshot();

INSERT INTO lexicon_next.lookup_snapshot_surfaces(publication_id,surface)
SELECT p.id, keys.surface FROM lexicon_next.publications p
CROSS JOIN LATERAL lexicon_next.lookup_snapshot_keys(p.snapshot) keys;
