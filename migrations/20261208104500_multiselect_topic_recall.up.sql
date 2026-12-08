CREATE INDEX multiselect_evidence_topic_keys
    ON dictionary.multiselect_evidence_senses USING gin ((evidence->'topic_keys'));
