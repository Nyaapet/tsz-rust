DO $$
DECLARE has_batches boolean;
BEGIN
    IF to_regclass('public.dictation_batches') IS NOT NULL THEN
        EXECUTE 'SELECT EXISTS (SELECT FROM dictation_batches)' INTO has_batches;
        IF has_batches THEN
            RAISE EXCEPTION 'Cannot discard dictation batch receipts or approvals';
        END IF;
    END IF;
END $$;
DROP TABLE IF EXISTS dictation_batch_events, dictation_batch_items;
ALTER TABLE dictation_batches DROP CONSTRAINT IF EXISTS dictation_batch_grant;
DROP TABLE IF EXISTS dictation_batch_authorizations, dictation_batches;
