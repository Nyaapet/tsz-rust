-- Authorization was issued, not a claim that the device finished playback.
CREATE TABLE learning_dictation_playbacks (
    question_id uuid PRIMARY KEY REFERENCES learning_questions(id) ON DELETE CASCADE,
    authorized_at timestamptz NOT NULL DEFAULT now()
);
