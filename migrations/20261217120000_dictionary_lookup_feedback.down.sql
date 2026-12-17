DO $$
BEGIN
    IF EXISTS (SELECT FROM lexicon_next.lookup_feedback_receipts) OR EXISTS (SELECT FROM lexicon_next.lookup_issues) THEN
        RAISE EXCEPTION 'dictionary feedback contains business data';
    END IF;
END $$;
DROP TABLE lexicon_next.lookup_feedback_receipts;
DROP TABLE lexicon_next.lookup_issues;
