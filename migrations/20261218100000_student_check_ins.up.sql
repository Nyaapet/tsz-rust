-- One row represents identical daily obligations over [starts_on, ends_before).
-- Positive progress is always a single learning day. No midnight sweep or user
-- visit is required to record an unattended day, including across downtime.
CREATE FUNCTION check_in_day(at_time timestamptz) RETURNS date LANGUAGE sql IMMUTABLE AS $$
 SELECT (at_time AT TIME ZONE 'Asia/Shanghai' - interval '4 hours')::date
$$;
CREATE TABLE check_in_calendar (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    enabled_day date NOT NULL
);
INSERT INTO check_in_calendar(enabled_day) VALUES (check_in_day(statement_timestamp()));

CREATE TABLE check_in_slots (
    user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    source text NOT NULL CHECK (source IN ('personal','class')),
    task_id uuid NOT NULL,
    starts_on date NOT NULL,
    ends_before date NOT NULL,
    name text NOT NULL,
    answered integer NOT NULL CHECK (answered >= 0),
    total integer NOT NULL CHECK (total > 0 AND answered <= total),
    PRIMARY KEY (source,task_id,starts_on),
    CHECK (starts_on < ends_before AND (answered=0 OR ends_before=starts_on+1))
);
CREATE INDEX check_in_calendar_user ON check_in_slots(user_id,ends_before,starts_on);

-- Legacy tasks have no cycle units. Record candidate entries (one per
-- eligible question) from the same selection as their preview.
ALTER TABLE learning_tasks ADD COLUMN legacy_daily_entries uuid[];
CREATE INDEX check_in_legacy_pending ON learning_tasks(id)
    WHERE task_type='daily' AND generation_policy='legacy_v1' AND state='active' AND legacy_daily_entries IS NULL;
CREATE INDEX check_in_source_tasks ON learning_tasks USING gin(wordlist_ids)
    WHERE task_type='daily' AND state='active';

-- Replace only the mutable tail. References to mutable tasks and work grants
-- are deliberately not cascading foreign keys: the student owns the history.
CREATE FUNCTION check_in_cut(kind text, subject_id uuid, d date) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM check_in_slots WHERE source=kind AND task_id=subject_id AND starts_on>=d;
    UPDATE check_in_slots SET ends_before=d
    WHERE source=kind AND task_id=subject_id AND starts_on<d AND ends_before>d;
END $$;

CREATE FUNCTION check_in_personal(tid uuid, d date) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    t record;
    r record;
    first_day date;
    stop_day date;
    done integer;
    quota integer;
BEGIN
    SELECT lt.*,c.id cycle,c.state cycle_state,c.earliest_day INTO t
    FROM learning_tasks lt LEFT JOIN LATERAL (
        SELECT * FROM learning_cycles WHERE task_id=lt.id ORDER BY cycle_number DESC LIMIT 1
    ) c ON true WHERE lt.id=tid AND lt.task_type='daily';
    IF NOT FOUND THEN RETURN; END IF;
    IF pg_trigger_depth()>0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('check-ins/' || tid::text,0));
    END IF;
    PERFORM check_in_cut('personal',tid,d);
    IF EXISTS (SELECT FROM private_practice.grants WHERE wordlist_id=ANY(t.wordlist_ids)) THEN RETURN; END IF;
    first_day := greatest(d,t.start_date,t.earliest_day);
    stop_day := coalesce(t.end_date+1,check_in_day(t.ends_at-interval '1 microsecond')+1,'infinity'::date);

    -- A completed batch survives archiving or starting the next cycle that day.
    SELECT id,target_count,state,started_at INTO r FROM learning_runs
    WHERE task_id=tid AND business_day=d AND state IN ('active','completed')
    ORDER BY (state='completed') DESC,started_at DESC,id DESC LIMIT 1;
    IF FOUND AND (r.state='completed' OR t.state='active') THEN
        SELECT count(*) INTO done FROM learning_answers WHERE run_id=r.id;
        quota := r.target_count;
        IF done < quota THEN
            -- Deleted public lists can still grant the existing run a grace period.
            SELECT done + count(*) INTO quota FROM learning_questions q
            WHERE q.run_id=r.id AND NOT EXISTS(SELECT FROM learning_answers a WHERE a.question_id=q.id)
            AND (q.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
                    WHERE p.entry_id=q.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=q.entry_archive_generation))
            AND (EXISTS (SELECT FROM wordlists w JOIN wordlist_items i ON i.wordlist_id=w.id
                    WHERE w.id=q.source_wordlist_id AND w.deleted_at IS NULL
                    AND i.learning_membership_id=q.source_membership_id
                    AND (q.custom_item_id IS NULL OR (i.custom_word->>'word'=q.answer_snapshot#>>'{custom_word,word}'
                        AND i.custom_word->>'definition'=q.answer_snapshot#>>'{custom_word,definition}'))
                    AND (w.owner_user_id=t.user_id OR (w.state='published' AND w.learning_public_generation=q.source_public_generation)))
                OR EXISTS (SELECT FROM wordlist_deletion_events e JOIN wordlists w ON w.id=e.wordlist_id
                    WHERE e.wordlist_id=q.source_wordlist_id AND w.state<>'withdrawn' AND e.prior_state='published'
                    AND e.deleted_at>r.started_at AND e.grace_until>statement_timestamp()
                    AND (q.source_public_generation IS NULL OR e.public_generation=q.source_public_generation)));
        END IF;
        IF quota > 0 THEN
            INSERT INTO check_in_slots VALUES(t.user_id,'personal',tid,d,d+1,t.name,done,quota);
        END IF;
        first_day := greatest(first_day,d+1);
    END IF;
    IF t.state<>'active' OR first_day>=stop_day THEN RETURN; END IF;
    IF t.generation_policy='legacy_v1' THEN
        -- Legacy starts require every list and enough eligible questions.
        IF (SELECT count(*) FROM wordlists WHERE id=ANY(t.wordlist_ids) AND deleted_at IS NULL
            AND (owner_user_id=t.user_id OR state='published')) <> cardinality(t.wordlist_ids) THEN RETURN; END IF;
        IF t.legacy_daily_entries IS NULL THEN
            -- Pre-upgrade tasks lack a preview snapshot. Use their prior successful
            -- batch size only while the original source is still reachable.
            SELECT max(target_count) INTO quota FROM learning_runs WHERE task_id=tid;
        ELSE
            SELECT count(*) INTO quota FROM unnest(t.legacy_daily_entries) e(id)
            WHERE EXISTS(SELECT FROM wordlist_items i JOIN learning_source.current_publications p ON p.entry_id=i.entry_id
                         WHERE i.wordlist_id=ANY(t.wordlist_ids) AND i.entry_id=e.id AND p.is_next AND p.teaching_eligible);
        END IF;
        IF quota BETWEEN t.daily_question_count AND 2000 THEN
            INSERT INTO check_in_slots VALUES(t.user_id,'personal',tid,first_day,stop_day,t.name,0,t.daily_question_count);
        END IF;
        RETURN;
    END IF;
    IF t.cycle_state IS DISTINCT FROM 'active' THEN RETURN; END IF;

    -- Without another answer, coverage is constant. Mastery can additionally
    -- become due on a review date. Keep only changes up to the daily cap.
    INSERT INTO check_in_slots
    WITH eligible AS (
        SELECT CASE WHEN t.generation_policy='mastery_v1' THEN coalesce(u.entry_id,u.custom_item_id)
                    WHEN t.question_type='multi_select_en_to_zh' THEN coalesce((u.answer_snapshot#>>'{multi_select,structure_id}')::uuid,u.id)
                    ELSE u.id END AS unit,
               CASE WHEN u.covered_answer_id IS NULL THEN first_day
                    ELSE greatest(first_day,u.practice_next_day,u.practice_last_day+1) END AS due
        FROM learning_cycle_units u
        JOIN wordlists w ON w.id=u.source_wordlist_id AND w.deleted_at IS NULL
        JOIN wordlist_items i ON i.wordlist_id=w.id AND i.learning_membership_id=u.source_membership_id
        WHERE u.cycle_id=t.cycle
          AND (w.owner_user_id=t.user_id OR (w.state='published' AND w.learning_public_generation=u.source_public_generation))
          AND (u.covered_answer_id IS NULL OR (t.generation_policy='mastery_v1' AND u.practice_next_day IS NOT NULL))
          AND (u.custom_item_id IS NULL OR (i.custom_word->>'word'=u.answer_snapshot#>>'{custom_word,word}'
            AND i.custom_word->>'definition'=u.answer_snapshot#>>'{custom_word,definition}'))
          AND (u.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
                WHERE p.entry_id=u.entry_id AND p.is_next AND p.teaching_eligible AND p.wordlist_archive_generation=u.entry_archive_generation))
    ), batches AS (
        SELECT min(due) AS due FROM eligible WHERE due<stop_day GROUP BY unit
        ORDER BY min(due) LIMIT t.daily_question_count
    )
    SELECT t.user_id,'personal',tid,due,lead(due,1,stop_day) OVER (ORDER BY due),t.name,0,
           sum(count(*)) OVER (ORDER BY due)::integer
    FROM batches GROUP BY due;
END $$;

-- A class work, not a class membership, is one assignment. A student may
-- receive the same work from multiple classes. Count only reachable goals.
CREATE FUNCTION check_in_class(wid uuid, d date) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    w record;
    done integer;
    pending integer := 0;
    future_pending integer := 0;
    first_day date;
    stop_day date;
BEGIN
    SELECT cw.student_id,cw.closed_progress,t.* INTO w FROM class_works cw
    JOIN class_tasks t ON t.id=cw.task_id WHERE cw.id=wid AND t.kind='daily';
    IF NOT FOUND THEN RETURN; END IF;
    IF pg_trigger_depth()>0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('check-ins/' || wid::text,0));
    END IF;
    PERFORM check_in_cut('class',wid,d);
    first_day := greatest(d,w.start_date);
    stop_day := coalesce(w.end_date+1,'infinity'::date);
    IF first_day>=stop_day THEN RETURN; END IF;
    SELECT count(*) INTO done FROM class_answers a JOIN class_goals g ON g.id=a.goal_id
        WHERE a.work_id=wid AND a.business_day=d;
    IF w.closed_progress IS NULL AND EXISTS(
        SELECT FROM teacher_profiles p JOIN users u ON u.id=p.user_id
        WHERE p.user_id=w.teacher_id AND p.verified AND u.status='active'
          AND NOT EXISTS(SELECT FROM account_deletion_requests a WHERE a.user_id=u.id
                         AND a.status='pending' AND a.effective_at<=statement_timestamp())
    ) THEN
        -- Today's started work may retain a deleted source. Never carry
        -- that exception past 04:00; only live grants qualify tomorrow.
        SELECT count(*),count(*) FILTER (WHERE EXISTS(
            SELECT FROM class_source_access s WHERE s.task_id=w.id AND s.available
              AND s.wordlist_id=ANY(g.sources)
        )) INTO pending,future_pending
        FROM class_available_goals a JOIN class_goals g ON g.id=a.goal_id
        WHERE a.work_id=wid AND NOT EXISTS(
            SELECT FROM class_answers ca WHERE ca.work_id=wid AND ca.goal_id=g.id);
    END IF;
    IF first_day=d AND (done>0 OR pending<>future_pending) THEN
        IF (done+pending>0) AND (w.closed_progress IS NULL OR done>=w.daily_count
            OR (w.closed_progress->>'total')::bigint=(w.closed_progress->>'answered')::bigint) THEN
            INSERT INTO check_in_slots VALUES(w.student_id,'class',wid,d,d+1,w.name,done,
                greatest(done,least(w.daily_count,done+pending)));
        END IF;
        first_day := d+1;
    END IF;
    IF future_pending>0 AND first_day<stop_day THEN
        INSERT INTO check_in_slots VALUES(w.student_id,'class',wid,first_day,stop_day,w.name,0,least(w.daily_count,future_pending));
    END IF;
END $$;

-- Read final state once all questions, retry targets and coverage have been
-- written. Idempotency replays do not insert a second answer.
CREATE FUNCTION check_in_learning_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    tid uuid;
    d date;
BEGIN
    CASE TG_TABLE_NAME
        WHEN 'learning_tasks' THEN tid := NEW.id;
        WHEN 'learning_cycle_requests' THEN tid := NEW.task_id;
        WHEN 'learning_runs' THEN tid := NEW.task_id; d := NEW.business_day;
        WHEN 'learning_answers' THEN
            SELECT task_id,business_day INTO tid,d FROM learning_runs WHERE id=NEW.run_id AND task_type='daily';
            IF NOT FOUND THEN RETURN NULL; END IF;
    END CASE;
    PERFORM check_in_personal(tid,coalesce(d,check_in_day(statement_timestamp())));
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_assignment AFTER INSERT OR UPDATE OF name,state,legacy_daily_entries ON learning_tasks
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.task_type='daily') EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_cycle AFTER INSERT ON learning_cycle_requests
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_run AFTER INSERT ON learning_runs
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.task_type='daily') EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_answer AFTER INSERT ON learning_answers
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_learning_event();

CREATE FUNCTION check_in_work_event() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME='class_answers' THEN
        PERFORM check_in_class(NEW.work_id,NEW.business_day);
    ELSE
        PERFORM check_in_class(NEW.id,check_in_day(statement_timestamp()));
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_work AFTER INSERT OR UPDATE OF closed_progress,added,removed ON class_works
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_work_event();
CREATE CONSTRAINT TRIGGER check_in_class_answer AFTER INSERT ON class_answers
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_work_event();

-- Removal or withdrawal changes the reachable workload even for a student
-- who never opens the task. Use final membership and grace after the edit.
CREATE FUNCTION check_in_source_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    d date := check_in_day(statement_timestamp());
    lists uuid[];
BEGIN
    IF TG_TABLE_NAME='wordlists' THEN
        lists := ARRAY[NEW.id];
    ELSE
        SELECT array_agg(wordlist_id) INTO lists FROM wordlist_items WHERE entry_id=NEW.id;
        IF lists IS NULL THEN RETURN NULL; END IF;
    END IF;
    PERFORM check_in_personal(id,d) FROM learning_tasks
        WHERE task_type='daily' AND state='active' AND wordlist_ids && lists
        AND (end_date IS NULL OR end_date>=d) ORDER BY id;
    PERFORM check_in_class(w.id,d) FROM class_works w
        JOIN class_tasks t ON t.id=w.task_id AND t.kind='daily'
        WHERE EXISTS (SELECT FROM class_sources s WHERE s.task_id=t.id AND s.wordlist_id=ANY(lists))
        AND w.closed_progress IS NULL AND (t.end_date IS NULL OR t.end_date>=d) ORDER BY w.id;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_list AFTER UPDATE OF state,deleted_at,revision ON wordlists
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (NEW.state<>OLD.state OR NEW.deleted_at IS DISTINCT FROM OLD.deleted_at OR NEW.revision<>OLD.revision)
    EXECUTE FUNCTION check_in_source_event();

CREATE CONSTRAINT TRIGGER check_in_entry AFTER UPDATE OF status,lifecycle_revision ON lexicon_next.entries
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (NEW.status<>OLD.status OR NEW.lifecycle_revision<>OLD.lifecycle_revision)
    EXECUTE FUNCTION check_in_source_event();
CREATE CONSTRAINT TRIGGER check_in_entry AFTER UPDATE OF archived_at ON lexicon.entries
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (NEW.archived_at IS DISTINCT FROM OLD.archived_at) EXECUTE FUNCTION check_in_source_event();

CREATE FUNCTION check_in_teacher_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    owner_id uuid;
BEGIN
    IF TG_TABLE_NAME='users' THEN owner_id := NEW.id; ELSE owner_id := NEW.user_id; END IF;
    PERFORM check_in_class(w.id,check_in_day(statement_timestamp())) FROM class_works w
        JOIN class_tasks t ON t.id=w.task_id
        WHERE t.teacher_id=owner_id AND t.kind='daily' AND w.closed_progress IS NULL ORDER BY w.id;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_teacher AFTER UPDATE OF verified ON teacher_profiles
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.verified<>OLD.verified)
    EXECUTE FUNCTION check_in_teacher_event();
CREATE CONSTRAINT TRIGGER check_in_teacher_account AFTER UPDATE OF status ON users
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.status<>OLD.status)
    EXECUTE FUNCTION check_in_teacher_event();

-- Establish the first day's schedule for pre-existing students. Never infer
-- pre-launch attendance from today's roster, task names or availability.
SELECT check_in_personal(t.id,c.enabled_day) FROM learning_tasks t CROSS JOIN check_in_calendar c
WHERE t.task_type='daily' AND (t.state='active' OR EXISTS (
    SELECT FROM learning_completions a WHERE a.task_id=t.id AND a.business_day=c.enabled_day));
SELECT check_in_class(w.id,c.enabled_day) FROM class_works w JOIN class_tasks t ON t.id=w.task_id
CROSS JOIN check_in_calendar c WHERE t.kind='daily' AND w.closed_progress IS NULL;
