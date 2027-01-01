-- The admin dictation batch pipeline and its worker are retired. Existing batch
-- receipts, approvals, items and event history are intentionally discarded.
DROP TABLE IF EXISTS
    dictation_batch_events,
    dictation_batch_items,
    dictation_batch_authorizations,
    dictation_batches
CASCADE;
