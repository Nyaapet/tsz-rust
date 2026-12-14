DO $$
BEGIN
    LOCK TABLE private_practice.multiselect_reviews, private_practice.multiselect_commands IN ACCESS EXCLUSIVE MODE;
    IF EXISTS (SELECT FROM private_practice.multiselect_reviews)
       OR EXISTS (SELECT FROM private_practice.multiselect_commands) THEN
        RAISE EXCEPTION 'private multiselect records must be purged with their grants before rollback';
    END IF;
END $$;
DROP TABLE private_practice.multiselect_commands, private_practice.multiselect_reviews;
