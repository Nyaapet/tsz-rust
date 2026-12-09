UPDATE lexicon_next.entry_assistant_tasks
SET status = CASE WHEN status IN ('ready','needs_review') THEN 'needs_attention'
                  WHEN status IN ('queued','running') THEN 'failed' ELSE status END,
    stage = 'save',
    lease_id = NULL, lease_until = NULL
WHERE stage IN ('audio','publication_check');

ALTER TABLE lexicon_next.entry_assistant_tasks
    DROP COLUMN audio_pending,
    DROP COLUMN audio_ready,
    DROP COLUMN preview_token,
    DROP CONSTRAINT entry_assistant_tasks_status_check,
    DROP CONSTRAINT entry_assistant_tasks_stage_check,
    ADD CHECK (status IN ('queued','running','needs_attention','failed','conflict')),
    ADD CHECK (stage IN ('generate','save'));
