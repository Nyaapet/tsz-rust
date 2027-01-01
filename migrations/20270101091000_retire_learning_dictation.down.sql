DO $$
BEGIN
    RAISE EXCEPTION 'retire_learning_dictation is irreversible because dictation materials and playback records were deleted';
END $$;
