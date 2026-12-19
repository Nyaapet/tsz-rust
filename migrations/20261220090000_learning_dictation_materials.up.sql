-- Audited publication/recording pairs. No student data or storage credentials.
CREATE TABLE learning_dictation_materials (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    publication_id uuid NOT NULL,
    sense_id uuid NOT NULL,
    sentence_id uuid NOT NULL,
    accent text NOT NULL CHECK (accent IN ('uk', 'us')),
    min_level text NOT NULL CHECK (min_level IN ('A1','A2','B1','B2','C1','C2')),
    sentence text NOT NULL CHECK (length(btrim(sentence)) BETWEEN 1 AND 1000),
    answer text NOT NULL CHECK (length(btrim(answer)) BETWEEN 1 AND 200),
    asset_id uuid NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    UNIQUE (publication_id, accent, sense_id, sentence_id, asset_id),
    FOREIGN KEY (publication_id, asset_id)
        REFERENCES lexicon_next.publication_audio_references(publication_id, asset_id)
        ON DELETE CASCADE
);
