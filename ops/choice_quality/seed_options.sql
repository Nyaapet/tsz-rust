-- Import ONE trusted offline diagnostic as a repair hint, not a question.
-- $1 source, $2 publication, $3 meaning, $4 short label, $5 and $6 sentences,
-- $7 three English rejected options, $8 their three short labels in the same order.
-- Requires a separate, authorized operation. Never provide a student-facing route.
INSERT INTO recognition.option_seeds(source_id,label,us_sentence,gb_sentence,previous,labels)
SELECT s.id,$4,$5,$6,$7::text[],$8::text[] FROM recognition.current_sources s
WHERE s.id=$1 AND s.publication_id=$2 AND s.meaning_id=$3 AND s.unchanged
 AND s.level=s.entry_level AND NOT EXISTS (
    SELECT FROM recognition.live l WHERE l.entry_id=s.entry_id AND l.level=s.level)
 AND NOT EXISTS (
    SELECT FROM recognition.items i WHERE i.source_id=s.id
      AND (i.status IN ('running','queued','failed','approved') OR
           (i.status='review' AND (i.reviewer IS NOT NULL OR cardinality(i.issues)=0))))
 AND (SELECT count(DISTINCT lower(w)) FROM unnest($7::text[]) w
      WHERE char_length(btrim(w)) BETWEEN 1 AND 200 AND lower(w)<>lower(s.word))=3
 AND (SELECT count(DISTINCT v) FROM unnest($8::text[]) v WHERE char_length(btrim(v)) BETWEEN 1 AND 12)=3
 AND NOT $4=ANY($8::text[])
ON CONFLICT DO NOTHING
RETURNING source_id;
