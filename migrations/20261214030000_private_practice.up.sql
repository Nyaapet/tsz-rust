-- The public dictionary, search surfaces and choice index never see these rows.
CREATE SCHEMA private_practice;
CREATE TABLE private_practice.copies (
    run_id text NOT NULL REFERENCES lexicon_next.test_resource_runs,
    source_id uuid NOT NULL,
    source_versions jsonb NOT NULL,
    entry_id uuid UNIQUE NOT NULL REFERENCES lexicon_next.test_resource_entries ON DELETE CASCADE,
    PRIMARY KEY(run_id,source_id)
);
CREATE TABLE private_practice.sentences (
    run_id text NOT NULL REFERENCES lexicon_next.test_resource_runs,
    source_id uuid NOT NULL,
    revision bigint NOT NULL,
    sentence_id uuid UNIQUE NOT NULL REFERENCES lexicon_next.test_resource_sentences ON DELETE CASCADE,
    PRIMARY KEY(run_id,source_id)
);
CREATE TABLE private_practice.documents (
    publication_id uuid PRIMARY KEY REFERENCES lexicon_next.publications ON DELETE CASCADE,
    entry_id uuid NOT NULL REFERENCES lexicon_next.test_resource_entries ON DELETE CASCADE,
    run_id text NOT NULL REFERENCES lexicon_next.test_resource_runs,
    snapshot jsonb NOT NULL
);
CREATE TABLE private_practice.candidates (LIKE learning_source.next_choice_candidates INCLUDING ALL);
ALTER TABLE private_practice.candidates ADD FOREIGN KEY (publication_id)
    REFERENCES private_practice.documents ON DELETE CASCADE;

CREATE TABLE private_practice.grants (
    run_id text PRIMARY KEY REFERENCES lexicon_next.test_resource_runs,
    student_id uuid UNIQUE NOT NULL REFERENCES users,
    wordlist_id uuid UNIQUE NOT NULL REFERENCES wordlists,
    expires_at timestamptz NOT NULL CHECK (isfinite(expires_at)),
    stopped_at timestamptz
);
CREATE TABLE private_practice.members (
    wordlist_id uuid NOT NULL REFERENCES private_practice.grants(wordlist_id) ON DELETE CASCADE,
    entry_id uuid PRIMARY KEY REFERENCES lexicon_next.test_resource_entries,
    publication_id uuid UNIQUE NOT NULL REFERENCES private_practice.documents
);

-- The same predicate governs task/list pagination and individual reads.
-- A list without a grant is still subject to the ordinary ownership checks.
CREATE FUNCTION private_practice.readable(student uuid, lists uuid[]) RETURNS boolean
LANGUAGE sql STABLE AS $$
    SELECT NOT EXISTS (
        SELECT FROM private_practice.grants g
        JOIN lexicon_next.test_resource_runs r USING(run_id)
        WHERE g.wordlist_id=ANY(lists) AND (
            cardinality(lists)<>1 OR g.student_id IS DISTINCT FROM student
            OR g.stopped_at IS NOT NULL OR g.expires_at<=statement_timestamp()
            OR r.purge_request_id IS NOT NULL
            OR NOT (g.student_id::text=ANY(string_to_array(coalesce(current_setting('tsz.practice_users',true),''),',')))
            OR NOT (r.actor_id::text=ANY(string_to_array(coalesce(current_setting('tsz.practice_admins',true),''),',')))
        )
    )
$$;

-- Only set by the authenticated reader, local to its transaction. The selected
-- publication is pinned. Archive, republish and purge all invalidate membership.
CREATE VIEW private_practice.visible AS
SELECT m.entry_id, m.publication_id, e.kind, e.medium_locale, e.lifecycle_revision,
       d.snapshot, p.snapshot AS native
FROM private_practice.grants g
JOIN lexicon_next.test_resource_runs r ON r.run_id=g.run_id
JOIN wordlists w ON w.id=g.wordlist_id AND w.owner_user_id=g.student_id
JOIN private_practice.members m ON m.wordlist_id=w.id
JOIN wordlist_items i ON i.wordlist_id=w.id AND i.entry_id=m.entry_id
JOIN private_practice.documents d ON d.publication_id=m.publication_id AND d.run_id=r.run_id AND d.entry_id=m.entry_id
JOIN lexicon_next.test_resource_entries t ON t.entry_id=m.entry_id AND t.run_id=r.run_id AND t.actor_id=r.actor_id
JOIN lexicon_next.entries e ON e.id=t.entry_id AND e.owner_id=r.actor_id
JOIN lexicon_next.publications p ON p.entry_id=e.id AND p.id=d.publication_id AND p.lifecycle_revision=e.lifecycle_revision
WHERE g.run_id=nullif(current_setting('tsz.practice_run',true),'')
  AND g.student_id::text=current_setting('tsz.practice_student',true)
  AND g.stopped_at IS NULL AND g.expires_at>statement_timestamp() AND r.purge_request_id IS NULL
  AND w.state='draft' AND w.deleted_at IS NULL AND e.status='published' AND e.target_language='en';

CREATE VIEW private_practice.current_publications AS
SELECT * FROM learning_source.current_publications WHERE nullif(current_setting('tsz.practice_run',true),'') IS NULL
UNION ALL
SELECT entry_id,publication_id,snapshot,-lifecycle_revision,true,true FROM private_practice.visible;

CREATE VIEW private_practice.dictionary_publications AS
SELECT * FROM lexicon_next.dictionary_publications WHERE nullif(current_setting('tsz.practice_run',true),'') IS NULL
UNION ALL
SELECT entry_id,kind,medium_locale,publication_id,native FROM private_practice.visible;

CREATE VIEW private_practice.choice_candidates AS
SELECT * FROM learning_source.choice_candidates WHERE nullif(current_setting('tsz.practice_run',true),'') IS NULL
UNION ALL
SELECT c.*,true,NULL::timestamptz FROM private_practice.candidates c
JOIN private_practice.visible v USING (publication_id,entry_id);

-- Provisioning is an operator action. Do not expose this as a client-controlled
-- wordlist mutation. Require the complete set, including the frozen revisions.
CREATE FUNCTION private_practice.bind_list(batch text, actor uuid, student uuid, list_id uuid,
    releases uuid[], deadline timestamptz, title text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    expected uuid[];
BEGIN
    PERFORM 1 FROM users u JOIN user_roles ur ON ur.user_id=u.id
        WHERE u.id=student AND ur.role='student' AND u.status='active' FOR UPDATE OF u;
    IF NOT FOUND OR deadline<=clock_timestamp() OR cardinality(releases) NOT BETWEEN 1 AND 100 THEN
        RAISE EXCEPTION 'invalid practice student, releases or expiry';
    END IF;
    PERFORM 1 FROM lexicon_next.test_resource_runs WHERE run_id=batch AND actor_id=actor AND purge_request_id IS NULL FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'unknown or sealed practice run'; END IF;
    SELECT array_agg(p.id ORDER BY p.id) INTO expected
      FROM lexicon_next.test_resource_entries t
      JOIN lexicon_next.entries e ON e.id=t.entry_id AND e.owner_id=actor AND e.status='published'
      JOIN lexicon_next.publications p ON p.entry_id=e.id AND p.lifecycle_revision=e.lifecycle_revision
      JOIN private_practice.documents d ON d.publication_id=p.id AND d.entry_id=e.id AND d.run_id=batch
      WHERE t.run_id=batch AND t.actor_id=actor AND e.target_language='en';
    IF expected IS DISTINCT FROM ARRAY(SELECT unnest(releases) ORDER BY 1)
       OR cardinality(expected)<>(SELECT count(*) FROM lexicon_next.test_resource_entries WHERE run_id=batch) THEN
        RAISE EXCEPTION 'practice releases do not match the full batch';
    END IF;
    IF EXISTS (SELECT FROM private_practice.grants g JOIN wordlists w ON w.id=g.wordlist_id
               WHERE g.run_id=batch AND g.wordlist_id=list_id AND g.student_id=student AND g.stopped_at IS NULL
               AND g.expires_at=deadline AND w.name=title
               AND releases=ARRAY(SELECT m.publication_id FROM private_practice.members m
                 JOIN wordlist_items i USING(wordlist_id,entry_id) WHERE m.wordlist_id=list_id ORDER BY i.position)) THEN
        RETURN;
    END IF;
    INSERT INTO wordlists(id,owner_user_id,name,create_key,create_hash)
        VALUES(list_id,student,title,list_id,sha256(convert_to(batch,'UTF8')));
    INSERT INTO private_practice.grants VALUES(batch,student,list_id,deadline,NULL);
    INSERT INTO private_practice.members
        SELECT list_id,entry_id,publication_id FROM private_practice.documents WHERE publication_id=ANY(releases);
    -- Identity is an FK anchor only. Do not add a public document or searchable surface.
    INSERT INTO learning_source.identities(id,next_id)
        SELECT entry_id,entry_id FROM private_practice.members WHERE wordlist_id=list_id;
    INSERT INTO wordlist_items(wordlist_id,entry_id,position)
        SELECT list_id,entry_id,array_position(releases,publication_id)-1
        FROM private_practice.members WHERE wordlist_id=list_id;
    INSERT INTO wordlist_library_nodes(id,user_id,space,wordlist_id)
        VALUES(gen_random_uuid(),student,'owned',list_id);
END $$;
REVOKE ALL ON FUNCTION private_practice.bind_list FROM PUBLIC;

CREATE FUNCTION private_practice.protect_list() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM private_practice.grants WHERE wordlist_id=OLD.id) THEN
        RAISE EXCEPTION 'practice wordlist is managed by its batch';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER private_practice_immutable BEFORE UPDATE OF state,owner_user_id,deleted_at ON wordlists
FOR EACH ROW EXECUTE FUNCTION private_practice.protect_list();
