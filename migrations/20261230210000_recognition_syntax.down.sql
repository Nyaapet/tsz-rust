LOCK TABLE recognition.items, recognition.option_seeds IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
 IF EXISTS(SELECT FROM recognition.items WHERE assembly IS NOT NULL OR baseline IS NOT NULL)
   OR EXISTS(SELECT FROM recognition.option_seeds) THEN
   RAISE EXCEPTION 'cannot discard recorded sentence or option evidence';
 END IF;
END $$;
DROP VIEW recognition.source_syntax;
DROP TABLE recognition.option_seeds;
ALTER TABLE recognition.items DROP COLUMN baseline, DROP COLUMN assembly;
