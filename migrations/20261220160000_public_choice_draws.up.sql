-- Rebuildable public material only. Replace the previous generation in place.
CREATE UNLOGGED TABLE learning_source.public_choice_draws (
    slot bytea PRIMARY KEY CHECK (octet_length(slot)=32),
    catalogue numeric NOT NULL,
    material bytea NOT NULL
);
