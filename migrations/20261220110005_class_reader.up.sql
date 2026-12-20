ALTER TABLE class_sources ADD COLUMN reading_items jsonb;

-- Never backfill a later draft into an existing grant.
WITH frozen AS (
    SELECT i.wordlist_id, jsonb_agg(jsonb_build_object('item_id',i.item_id,'position',i.position,'custom_word',i.custom_word,
            'entry_id',i.entry_id,'publication_id',cp.publication_id,'generation',cp.wordlist_archive_generation) ORDER BY i.position) AS items,
        sha256(convert_to(jsonb_agg(jsonb_build_array(i.item_id,i.learning_membership_id,i.custom_word,
            cp.publication_id,cp.wordlist_archive_generation,cp.teaching_eligible) ORDER BY i.position)::text,'UTF8')) AS hash
    FROM wordlist_items i LEFT JOIN learning_source.current_publications cp ON cp.entry_id=i.entry_id
    WHERE EXISTS (SELECT FROM class_sources s JOIN class_tasks t ON t.id=s.task_id
                  WHERE t.kind='fixed' AND s.wordlist_id=i.wordlist_id)
    GROUP BY i.wordlist_id
)
UPDATE class_sources s SET reading_items=f.items FROM frozen f, class_tasks t
WHERE s.task_id=t.id AND t.kind='fixed' AND s.wordlist_id=f.wordlist_id AND s.content_hash=f.hash;
