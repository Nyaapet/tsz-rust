DO $$
BEGIN
    RAISE EXCEPTION 'retire_dictation_batches is irreversible because batch data was deleted';
END $$;
