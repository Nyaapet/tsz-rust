LOCK TABLE recognition.distractor_relations IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
 IF EXISTS (SELECT FROM recognition.distractor_relations WHERE screen_id IS NOT NULL) THEN
   RAISE EXCEPTION 'cannot downgrade with retained screening receipts';
 END IF;
END $$;
DROP VIEW recognition.screened_relations;
ALTER TABLE recognition.distractor_relations DROP COLUMN screen_id;
