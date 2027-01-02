ALTER TABLE learning_runs
    ADD COLUMN active_phase_index smallint NOT NULL DEFAULT 0 CHECK (active_phase_index >= 0),
    ADD COLUMN phase_state text NOT NULL DEFAULT 'active'
        CHECK (phase_state IN ('active', 'awaiting_summary', 'completed'));

UPDATE learning_runs
SET state='invalidated', phase_state='completed'
WHERE practice_mode='skill_v1' AND state='active';

CREATE TABLE learning_run_phases (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES learning_runs(id) ON DELETE CASCADE,
    phase_index smallint NOT NULL CHECK (phase_index >= 0),
    kind text NOT NULL CHECK (kind IN ('follow_along', 'single_choice', 'dictation', 'multi_select', 'translation')),
    state text NOT NULL CHECK (state IN ('pending', 'active', 'awaiting_summary', 'completed', 'skipped')),
    question_count integer NOT NULL CHECK (question_count >= 0),
    answered_count integer NOT NULL DEFAULT 0 CHECK (answered_count >= 0),
    correct_count integer NOT NULL DEFAULT 0 CHECK (correct_count >= 0),
    skipped_count integer NOT NULL DEFAULT 0 CHECK (skipped_count >= 0),
    summary jsonb,
    started_at timestamptz,
    completed_at timestamptz,
    UNIQUE (id, run_id),
    UNIQUE (run_id, phase_index),
    UNIQUE (run_id, kind),
    CHECK (answered_count + skipped_count <= question_count),
    CHECK ((state = 'pending' AND started_at IS NULL AND completed_at IS NULL)
        OR (state = 'active' AND started_at IS NOT NULL AND completed_at IS NULL)
        OR (state = 'awaiting_summary' AND started_at IS NOT NULL AND completed_at IS NULL)
        OR (state IN ('completed', 'skipped') AND completed_at IS NOT NULL))
);
CREATE INDEX learning_run_phases_run_order ON learning_run_phases(run_id, phase_index);

ALTER TABLE learning_questions
    ADD COLUMN phase_id uuid,
    ADD COLUMN phase_index smallint,
    ADD CONSTRAINT learning_question_phase_pair CHECK ((phase_id IS NULL) = (phase_index IS NULL)),
    ADD CONSTRAINT learning_question_phase_fk
        FOREIGN KEY (phase_id, run_id)
        REFERENCES learning_run_phases(id, run_id)
        ON DELETE CASCADE;
CREATE INDEX learning_questions_active_phase ON learning_questions(run_id, phase_index, position);
