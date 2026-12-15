ALTER TABLE wordlist_items ADD COLUMN meaning_selection jsonb
    CHECK (meaning_selection IS NULL OR (entry_id IS NOT NULL AND
        jsonb_typeof(meaning_selection) = 'object' AND
        meaning_selection ?& ARRAY['publication_id', 'definition_ids'] AND
        jsonb_typeof(meaning_selection->'publication_id') = 'string' AND
        jsonb_typeof(meaning_selection->'definition_ids') = 'array' AND
        jsonb_array_length(meaning_selection->'definition_ids') <= 3));
