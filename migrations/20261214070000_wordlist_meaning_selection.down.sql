LOCK TABLE wordlist_items, wordlist_review_requests IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT FROM wordlist_items WHERE meaning_selection IS NOT NULL)
        OR EXISTS (SELECT FROM wordlist_review_requests WHERE item_snapshots @? '$[*].meaning_selection') THEN
        RAISE EXCEPTION 'Cannot drop active wordlist meaning selections';
    END IF;
END $$;
ALTER TABLE wordlist_items DROP COLUMN meaning_selection;
