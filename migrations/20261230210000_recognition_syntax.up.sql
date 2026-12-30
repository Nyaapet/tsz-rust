-- Short-lived recommendations, never a source of vocabulary, ownership or approval.
CREATE TABLE recognition.option_seeds (
  source_id uuid PRIMARY KEY REFERENCES recognition.sources(id) ON DELETE CASCADE,
  label text NOT NULL CHECK (char_length(label) BETWEEN 1 AND 12),
  us_sentence text NOT NULL CHECK (char_length(us_sentence) BETWEEN 1 AND 160),
  gb_sentence text NOT NULL CHECK (char_length(gb_sentence) BETWEEN 1 AND 160),
  previous text[] NOT NULL CHECK (cardinality(previous)=3),
  labels text[] NOT NULL CHECK (cardinality(labels)=3),
  created_at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE recognition.items ADD COLUMN baseline jsonb, ADD COLUMN assembly jsonb;

-- Always dereference the source publication, not the editable draft. Only
-- structures linked to this meaning's level-eligible definitions are returned.
CREATE VIEW recognition.source_syntax AS
 SELECT s.id,
    jsonb_build_object('sub_pos',COALESCE(m->>'sub_pos',''),
      'frames',COALESCE((
        SELECT jsonb_agg(f.txt ORDER BY f.txt) FROM (
         SELECT DISTINCT v->'content'->>'text' AS txt
         FROM jsonb_array_elements(COALESCE(p.snapshot->'draft'->'grammar_structures','[]')) g
         CROSS JOIN LATERAL jsonb_array_elements(g->'variants') v
         WHERE g->>'part_of_speech'=s.pos AND v->>'locale' IN ('en','en-US','en-GB')
          AND char_length(v->'content'->>'text') BETWEEN 1 AND 200
          AND EXISTS(SELECT FROM jsonb_array_elements(m->'definitions') d
            WHERE d->>'grammar_structure_id'=g->>'id' AND d->>'style'='definition'
            AND d->>'level'=ANY(public.cefr_levels_through(s.level)))
         ORDER BY txt LIMIT 6
        ) f
      ),'[]'::jsonb)) AS syntax
 FROM recognition.sources s JOIN lexicon_next.publications p ON p.id=s.publication_id AND p.entry_id=s.entry_id
 CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'draft'->'senses') m
 WHERE m->>'id'=s.meaning_id::text;
