DO $$
BEGIN
    IF EXISTS (SELECT FROM dictation_batches) THEN
        RAISE EXCEPTION 'Cannot discard dictation batch receipts or approvals';
    END IF;
END $$;
DROP TABLE dictation_batch_events, dictation_batch_items;
ALTER TABLE dictation_batches DROP CONSTRAINT dictation_batch_grant;
DROP TABLE dictation_batch_authorizations, dictation_batches;
