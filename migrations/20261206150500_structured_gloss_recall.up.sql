-- Narrow recall before comparing reviewed Chinese glosses across word lists. Language
-- independent code-point bigrams are an index key only; the scorer checks whole glosses.
CREATE FUNCTION learning_source.structured_gloss_fragments(text[]) RETURNS text[]
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT ARRAY(
        SELECT DISTINCT substr(atom, i, 2)
        FROM unnest($1) gloss
        CROSS JOIN LATERAL regexp_split_to_table(lexicon.question_candidate_key_v1(gloss), '[；;,，、/／|\n]') piece
        CROSS JOIN LATERAL (SELECT rtrim(regexp_replace(piece, '[[:space:][:punct:]]', '', 'g'), '的') AS atom) clean
        CROSS JOIN LATERAL generate_series(1, greatest(1, char_length(atom)-1)) i
        WHERE atom <> ''
        ORDER BY 1
    )
$$;
CREATE INDEX next_choice_gloss_fragments ON learning_source.next_choice_candidates
    USING gin (learning_source.structured_gloss_fragments(definition_keys));
