CREATE TABLE dictionary.multiselect_evidence_release (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    revision text NOT NULL,
    manifest jsonb NOT NULL
);

CREATE TABLE dictionary.multiselect_evidence_senses (
    spelling text NOT NULL,
    pos text NOT NULL CHECK (pos IN ('noun','verb')),
    synset text NOT NULL,
    evidence jsonb NOT NULL,
    PRIMARY KEY (spelling,pos,synset)
);

CREATE TABLE learning_source.multiselect_publish_preparations (
    publication_id uuid PRIMARY KEY REFERENCES lexicon_next.publications(id) ON DELETE CASCADE,
    entry_id uuid NOT NULL,
    attempts smallint NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 3),
    available_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX multiselect_publish_preparations_ready
    ON learning_source.multiselect_publish_preparations (available_at,publication_id);
