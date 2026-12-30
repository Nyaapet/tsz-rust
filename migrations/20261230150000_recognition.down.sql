-- Never silently drop reviewer decisions, receipts or learner progress.
LOCK TABLE recognition.batches, recognition.items, recognition.receipts,
 recognition.selection, recognition.sessions, recognition.progress IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
 IF EXISTS (SELECT FROM recognition.batches) OR EXISTS (SELECT FROM recognition.items)
    OR EXISTS (SELECT FROM recognition.receipts) OR EXISTS (SELECT FROM recognition.selection)
    OR EXISTS (SELECT FROM recognition.sessions) OR EXISTS (SELECT FROM recognition.progress)
 THEN RAISE EXCEPTION 'cannot downgrade with retained recognition activity';
 END IF;
END $$;
DROP VIEW recognition.live;
DROP VIEW recognition.peer_sources;
DROP VIEW recognition.current_sources;
DROP TABLE recognition.sessions, recognition.progress, recognition.selection;
DROP TABLE recognition.items, recognition.receipts;
DROP TABLE recognition.batches, recognition.sources;
DROP TABLE recognition.indexed;
DROP SCHEMA recognition;
