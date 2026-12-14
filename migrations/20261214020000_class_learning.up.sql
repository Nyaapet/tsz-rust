-- One row per application episode. Old task grants never follow a student back into a class.
CREATE TABLE class_members (
    id uuid PRIMARY KEY,
    class_id uuid NOT NULL REFERENCES teacher_classes ON DELETE CASCADE,
    student_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    status text NOT NULL CHECK (status IN ('pending','approved','rejected','removed')),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    joined_at timestamptz,
    removed_at timestamptz,
    UNIQUE (id, class_id, student_id),
    CHECK ((status IN ('approved','removed')) = (joined_at IS NOT NULL)),
    CHECK ((status='removed') = (removed_at IS NOT NULL))
);
CREATE UNIQUE INDEX class_members_current ON class_members(class_id,student_id)
    WHERE status IN ('approved','pending');
CREATE INDEX class_members_student ON class_members(student_id,created_at DESC);
CREATE INDEX class_members_roster ON class_members(class_id,status,joined_at,id);
CREATE TABLE class_lookup_limits (
    student_id uuid PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    window_start timestamptz NOT NULL,
    attempts integer NOT NULL
);
CREATE TABLE class_tasks (
    id uuid PRIMARY KEY,
    teacher_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    kind text NOT NULL CHECK (kind IN ('fixed','daily','longterm')),
    question_type text NOT NULL CHECK (question_type IN ('spelling','mixed')),
    daily_count integer,
    start_date date,
    end_date date,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    revision bigint NOT NULL DEFAULT 1,
    -- Roster changes advance report revisions without invalidating in-flight questions.
    scope_revision bigint NOT NULL DEFAULT 1,
    CHECK ((kind='daily') = (daily_count IS NOT NULL)),
    CHECK (daily_count BETWEEN 1 AND 200),
    CHECK ((start_date IS NULL AND end_date IS NULL) OR
        (kind='daily' AND start_date IS NOT NULL AND end_date IS NOT NULL AND start_date<=end_date))
);
CREATE INDEX class_tasks_teacher ON class_tasks(teacher_id,created_at DESC);
CREATE TABLE class_targets (
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    class_id uuid NOT NULL REFERENCES teacher_classes ON DELETE CASCADE,
    PRIMARY KEY(task_id,class_id)
);
CREATE INDEX class_targets_class ON class_targets(class_id);
CREATE TABLE class_sources (
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    wordlist_id uuid NOT NULL,
    position integer NOT NULL,
    revision bigint NOT NULL,
    public_generation bigint,
    content_hash bytea NOT NULL,
    platform_entry_ids uuid[] NOT NULL,
    item_count bigint NOT NULL,
    custom_count bigint NOT NULL,
    PRIMARY KEY(task_id,wordlist_id)
);
CREATE INDEX class_sources_list ON class_sources(wordlist_id);
-- Shared by a cohort, never project the answer snapshot into the learner DTO.
CREATE TABLE class_goals (
    id uuid PRIMARY KEY,
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    profile text NOT NULL,
    unit_key text NOT NULL,
    position integer NOT NULL,
    entry_id uuid,
    archive_generation bigint,
    exercise jsonb NOT NULL,
    sources uuid[] NOT NULL CHECK (cardinality(sources)>0),
    memberships uuid[] NOT NULL CHECK (cardinality(sources)=cardinality(memberships)),
    UNIQUE(task_id,profile,unit_key)
);
CREATE TABLE class_works (
    id uuid PRIMARY KEY,
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    student_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    profile text,
    started_at timestamptz,
    closed_revision bigint,
    closed_progress jsonb,
    added integer NOT NULL DEFAULT 0,
    removed integer NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE(id,task_id,student_id)
);
CREATE INDEX class_works_student ON class_works(student_id,created_at DESC);
CREATE INDEX class_works_task ON class_works(task_id,profile);
CREATE TABLE class_recipients (
    task_id uuid NOT NULL,
    class_id uuid NOT NULL,
    student_id uuid NOT NULL,
    work_id uuid NOT NULL,
    member_id uuid NOT NULL,
    FOREIGN KEY(work_id,task_id,student_id) REFERENCES class_works(id,task_id,student_id) ON DELETE CASCADE,
    FOREIGN KEY(task_id,class_id) REFERENCES class_targets ON DELETE CASCADE,
    FOREIGN KEY(member_id,class_id,student_id) REFERENCES class_members(id,class_id,student_id) ON DELETE CASCADE,
    PRIMARY KEY (task_id,member_id)
);
CREATE INDEX class_recipients_work ON class_recipients(work_id);
CREATE INDEX class_recipients_member ON class_recipients(member_id);
-- Retain facts after removal of a goal. New grants get fresh work and goal identities.
CREATE TABLE class_answers (
    id uuid PRIMARY KEY,
    work_id uuid NOT NULL REFERENCES class_works ON DELETE CASCADE,
    goal_id uuid NOT NULL,
    unit_key text NOT NULL,
    request_key uuid NOT NULL,
    request_hash bytea NOT NULL,
    business_day date NOT NULL,
    accepted_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    correct boolean NOT NULL,
    question_type text NOT NULL,
    UNIQUE(work_id,goal_id),
    UNIQUE(work_id,request_key)
);
CREATE TABLE class_progress_sources (
    answer_id uuid NOT NULL REFERENCES class_answers ON DELETE CASCADE,
    wordlist_id uuid NOT NULL,
    membership uuid NOT NULL,
    public_generation bigint,
    custom_word jsonb,
    PRIMARY KEY(answer_id,wordlist_id)
);
CREATE INDEX class_progress_source ON class_progress_sources(wordlist_id,membership);
CREATE TABLE class_receipts (
    teacher_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    key uuid NOT NULL,
    request_hash bytea NOT NULL,
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    PRIMARY KEY(teacher_id,key)
);
CREATE TABLE class_task_reports (
    task_id uuid NOT NULL REFERENCES class_tasks ON DELETE CASCADE,
    scope_id uuid NOT NULL,
    revision bigint NOT NULL,
    summary jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(task_id,scope_id,revision)
);

CREATE VIEW teacher_class_counts AS
 SELECT c.id,c.name,c.code,c.campus_id,c.created_at,c.teacher_id,p.name AS campus_name,
 (SELECT count(*) FROM class_members m WHERE m.class_id=c.id AND status='approved') AS member_count,
 (SELECT count(*) FROM class_members m LEFT JOIN student_profiles s ON s.user_id=m.student_id
    WHERE m.class_id=c.id AND status='approved' AND (s.cefr_level IS NULL OR s.english_variant IS NULL)) AS missing_settings,
 (SELECT count(*) FROM class_members m WHERE m.class_id=c.id AND status='pending') AS pending_count,
 (SELECT count(*) FROM class_sources s WHERE s.task_id=c.id) AS wordlist_count,
 (SELECT count(*) FROM class_targets t WHERE t.class_id=c.id
    AND EXISTS (SELECT 1 FROM class_sources s WHERE s.task_id=t.task_id)) AS task_count
 FROM teacher_classes c JOIN campuses p ON p.id=c.campus_id;

-- A title change does not alter the learning material. A moderation decision invalidates
-- the grant even if the author subsequently returns the list to draft.
ALTER TABLE wordlists ADD COLUMN classroom_generation bigint NOT NULL DEFAULT 0;
CREATE FUNCTION revoke_classroom_source() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.state IN ('withdrawn','rejected') AND NEW.state<>OLD.state)
       OR (NEW.deleted_at IS NOT NULL AND OLD.deleted_at IS NULL)
       OR (OLD.state='published' AND NEW.state<>'published') THEN
        NEW.classroom_generation := OLD.classroom_generation+1;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER wordlist_classroom_grant BEFORE UPDATE ON wordlists
    FOR EACH ROW EXECUTE FUNCTION revoke_classroom_source();
ALTER TABLE class_sources ADD COLUMN grant_generation bigint NOT NULL;

CREATE VIEW class_source_access AS
 SELECT s.*,
    COALESCE(w.deleted_at IS NULL AND w.classroom_generation=s.grant_generation
    AND ((w.owner_user_id IS NULL AND w.owner_admin_id IS NOT NULL) OR
      (u.status='active' AND NOT EXISTS (SELECT FROM account_deletion_requests d
        WHERE d.user_id=u.id AND d.status='pending' AND d.effective_at<=clock_timestamp())))
    AND CASE WHEN s.public_generation IS NULL THEN
        w.owner_user_id=t.teacher_id AND w.state IN ('draft','pending','published')
        ELSE w.state='published' AND w.learning_public_generation=s.public_generation END,false) AS available
 FROM class_sources s JOIN class_tasks t ON t.id=s.task_id
 LEFT JOIN wordlists w ON w.id=s.wordlist_id LEFT JOIN users u ON u.id=w.owner_user_id;

CREATE VIEW class_coverage AS
 SELECT w.id AS work_id, count(g.id) AS total,count(a.id) AS answered,
        count(a.id) FILTER (WHERE a.correct) AS correct,
        count(a.id) FILTER (WHERE a.business_day=(statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date) AS today_answered
 FROM class_works w LEFT JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 LEFT JOIN class_answers a ON a.work_id=w.id AND a.goal_id=g.id
 GROUP BY w.id;

-- A public list's deletion grace is scoped to an already started execution.
-- Revocation, private material and a new learning day cannot acquire this exception.
CREATE VIEW class_work_sources AS
 SELECT cw.id work_id,s.wordlist_id,s.position,
    CASE WHEN s.available THEN w.name ELSE '—' END AS name,
    s.available OR (cw.started_at IS NOT NULL AND s.public_generation IS NOT NULL
      AND w.id IS NOT NULL AND w.state<>'withdrawn' AND EXISTS (
        SELECT FROM wordlist_deletion_events d
        WHERE d.wordlist_id=s.wordlist_id AND d.prior_state='published' AND d.public_generation=s.public_generation
        AND d.deleted_at>cw.started_at AND d.grace_until>clock_timestamp()
        AND (t.kind<>'daily' OR (cw.started_at AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date =
           (statement_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date)
    )) AS allowed
 FROM class_works cw JOIN class_tasks t ON t.id=cw.task_id
 JOIN class_source_access s ON s.task_id=cw.task_id LEFT JOIN wordlists w ON w.id=s.wordlist_id;

-- Shared by the student list and question selection. A blocked goal stays in the denominator.
CREATE VIEW class_available_goals AS
 SELECT w.id AS work_id,g.id AS goal_id,g.position
 FROM class_works w JOIN class_goals g ON g.task_id=w.task_id AND g.profile=w.profile
 WHERE w.closed_progress IS NULL
   AND EXISTS (SELECT FROM class_work_sources s WHERE s.work_id=w.id AND s.wordlist_id=ANY(g.sources) AND s.allowed)
   AND (g.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
        WHERE p.entry_id=g.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=g.archive_generation));

CREATE FUNCTION activate_class_learning() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.cefr_level IS NOT NULL AND NEW.english_variant IS NOT NULL THEN
        UPDATE class_works w SET profile=NEW.cefr_level || '/' || NEW.english_variant
        FROM class_tasks t WHERE w.student_id=NEW.user_id AND w.profile IS NULL AND t.id=w.task_id
        AND t.kind='fixed' AND w.closed_progress IS NULL;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER class_learning_settings AFTER INSERT OR UPDATE OF cefr_level,english_variant
    ON student_profiles FOR EACH ROW EXECUTE FUNCTION activate_class_learning();
