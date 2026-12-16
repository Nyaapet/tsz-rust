LOCK TABLE lexicon_next.teaching_review_receipts IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT FROM lexicon_next.teaching_review_receipts) THEN
        RAISE EXCEPTION 'teaching review receipts exist; preserve them before rollback';
    END IF;
END $$;
DROP TABLE lexicon_next.teaching_review_receipts;
DROP FUNCTION lexicon_next.reject_teaching_review_receipt_update();
