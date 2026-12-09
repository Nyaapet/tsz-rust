ALTER TABLE lexicon_next.entry_assistant_tasks
    DROP CONSTRAINT entry_assistant_tasks_status_check,
    DROP CONSTRAINT entry_assistant_tasks_stage_check,
    ADD CHECK (status IN ('queued','running','needs_review','needs_attention','ready','failed','conflict')),
    ADD CHECK (stage IN ('generate','save','audio','publication_check')),
    ADD COLUMN audio_ready integer NOT NULL DEFAULT 0 CHECK (audio_ready BETWEEN 0 AND audio_total),
    ADD COLUMN audio_pending jsonb,
    ADD COLUMN preview_token text;

-- Resume B4 drafts without regenerating their saved content. Their B4 basis
-- predates the write, so the B5 worker will adopt current data only on retry.
-- Keep old rows readable instead of assuming no one edited the draft since B4.
