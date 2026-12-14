DO $$
BEGIN
    LOCK TABLE private_practice.recommendation_feedback IN ACCESS EXCLUSIVE MODE;
    IF EXISTS (SELECT FROM private_practice.recommendation_feedback) OR EXISTS (SELECT FROM private_practice.multiselect_reviews WHERE changes IS NOT NULL) THEN
        RAISE EXCEPTION 'purge scoped recommendation feedback before rollback';
    END IF;
END $$;
DROP TABLE private_practice.recommendation_feedback;
ALTER TABLE private_practice.multiselect_reviews DROP COLUMN changes, DROP COLUMN comparison_id;
