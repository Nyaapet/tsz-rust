LOCK TABLE recognition.batches,recognition.semantic_groups,recognition.distractor_relations IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
 IF EXISTS(SELECT FROM recognition.semantic_groups) OR
    EXISTS(SELECT FROM recognition.distractor_relations WHERE kind<>'confirmed') THEN
    RAISE EXCEPTION 'cannot downgrade with retained semantic generation evidence';
 END IF;
END $$;
DROP VIEW recognition.confirmed_relations;
DROP TABLE recognition.distractor_relations;
ALTER TABLE recognition.items DROP COLUMN semantic_group_id;
DROP TABLE recognition.semantic_groups;
ALTER TABLE recognition.batches DROP COLUMN gap_only;
