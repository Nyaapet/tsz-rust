CREATE TABLE campuses (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL CHECK (name = btrim(name) AND char_length(name) BETWEEN 1 AND 50),
    enabled BOOLEAN NOT NULL DEFAULT true
);
CREATE UNIQUE INDEX campuses_name ON campuses(lower(name));

CREATE TABLE teacher_classes (
    id UUID PRIMARY KEY,
    teacher_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    campus_id UUID NOT NULL REFERENCES campuses(id),
    name TEXT NOT NULL CHECK (name = btrim(name) AND char_length(name) BETWEEN 1 AND 50),
    code TEXT NOT NULL UNIQUE CHECK (code ~ '^[A-Z0-9]{6}$'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX teacher_classes_owner ON teacher_classes(teacher_id, created_at DESC, id DESC);
CREATE INDEX teacher_classes_campus ON teacher_classes(campus_id);
