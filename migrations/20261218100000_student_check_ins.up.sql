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
    -- The profile has the same account lifetime. Referencing users here
    -- would take a student account lock after an unrelated source write.
    user_id uuid NOT NULL REFERENCES student_profiles(user_id) ON DELETE CASCADE,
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

-- The same publication is shared by all legacy tasks. Store counts for
-- both dialects and all learner levels, never student answers or content.
ALTER TABLE learning_tasks ADD COLUMN legacy_supply_ready boolean NOT NULL DEFAULT false;
CREATE TABLE check_in_legacy_supply (
    publication_id uuid PRIMARY KEY,
    counts jsonb NOT NULL
);
CREATE INDEX check_in_legacy_pending ON learning_tasks(id)
    WHERE task_type='daily' AND generation_policy='legacy_v1' AND state='active' AND NOT legacy_supply_ready;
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

CREATE FUNCTION check_in_owner_enabled(owner_id uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT owner_id IS NULL OR EXISTS (
        SELECT FROM users u WHERE u.id=owner_id AND u.status='active'
        AND NOT EXISTS (SELECT FROM account_deletion_requests a WHERE a.user_id=u.id
                        AND a.status='pending' AND a.effective_at<=statement_timestamp()))
$$;

-- Options can reference entries outside the assignment's own wordlists.
-- Keep their identifiers searchable without scanning every learner's history.
CREATE FUNCTION check_in_dependencies(answer jsonb) RETURNS uuid[] LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT ARRAY(
        SELECT (s->>'entry_id')::uuid FROM jsonb_path_query(answer,'$.choice.content.options[*].candidate.source') s
        UNION ALL SELECT (s->>'entry_id')::uuid FROM jsonb_path_query(answer,'$.multi_select.options[*].source') s
        UNION ALL SELECT (answer#>>'{follow_along,asset_id}')::uuid WHERE answer#>>'{follow_along,asset_id}' IS NOT NULL)
$$;
CREATE INDEX check_in_question_dependencies ON learning_questions USING gin(check_in_dependencies(answer_snapshot));
CREATE INDEX check_in_unit_dependencies ON learning_cycle_units USING gin(check_in_dependencies(answer_snapshot));
CREATE INDEX check_in_goal_dependencies ON class_goals USING gin(check_in_dependencies(exercise->'answer'));

CREATE FUNCTION check_in_available(answer jsonb, strict_choice boolean) RETURNS boolean LANGUAGE plpgsql STABLE AS $$
BEGIN
    IF answer#>>'{follow_along,asset_id}' IS NOT NULL AND NOT EXISTS (
        SELECT FROM lexicon.audio_assets WHERE id=(answer#>>'{follow_along,asset_id}')::uuid AND reclamation_started_at IS NULL
    ) THEN RETURN false; END IF;
    IF answer->>'multi_select' IS NULL AND (NOT strict_choice OR answer->>'choice' IS NULL) THEN RETURN true; END IF;
    RETURN NOT EXISTS(
        SELECT FROM (
            SELECT s FROM jsonb_path_query(answer,'$.choice.content.options[*].candidate.source') s
                WHERE strict_choice AND (answer#>>'{choice,deferred}') IS DISTINCT FROM 'true'
            UNION ALL SELECT s FROM jsonb_path_query(answer,'$.multi_select.options[*].source') s
        ) options WHERE NOT EXISTS (
            SELECT FROM learning_source.current_publications p
            WHERE p.entry_id=(s->>'entry_id')::uuid AND p.publication_id=(s->>'publication_id')::uuid
                AND p.teaching_eligible)
    );
END $$;

-- A replacement can be another multi-select group or an independent
-- spelling/single-choice item. The planner supplies the real grouping key.
CREATE INDEX check_in_multi_active ON learning_tasks(id)
    WHERE task_type='daily' AND question_type='multi_select_en_to_zh' AND state='active';
CREATE TABLE check_in_replacements (
    task_id uuid PRIMARY KEY,
    cycle_id uuid NOT NULL,
    groups_by_unit jsonb NOT NULL,
    dependencies uuid[] NOT NULL
);
CREATE INDEX check_in_replacement_sources ON check_in_replacements USING gin(dependencies);
CREATE FUNCTION check_in_remove_replacements() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM check_in_replacements WHERE task_id=OLD.task_id AND cycle_id=OLD.id;
    RETURN NULL;
END $$;
CREATE TRIGGER check_in_remove_cycle AFTER DELETE ON learning_cycles
    FOR EACH ROW EXECUTE FUNCTION check_in_remove_replacements();

CREATE FUNCTION check_in_personal(tid uuid, d date) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    t record;
    r record;
    first_day date;
    stop_day date;
    done integer;
    prior integer;
    quota integer;
    whole_run boolean;
BEGIN
    IF pg_trigger_depth()>0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('check-ins/' || tid::text,0));
    END IF;
    SELECT lt.*,c.id cycle,c.state cycle_state,c.earliest_day INTO t
    -- Historical account-level learning facts can predate a student profile.
    -- Project only enrolled students; never block the underlying fact write.
    FROM learning_tasks lt JOIN student_profiles sp ON sp.user_id=lt.user_id
    LEFT JOIN LATERAL (
        SELECT * FROM learning_cycles WHERE task_id=lt.id ORDER BY cycle_number DESC LIMIT 1
    ) c ON true WHERE lt.id=tid AND lt.task_type='daily';
    IF NOT FOUND THEN RETURN; END IF;
    PERFORM check_in_cut('personal',tid,d);
    IF EXISTS (SELECT FROM private_practice.grants WHERE wordlist_id=ANY(t.wordlist_ids)) THEN RETURN; END IF;
    first_day := greatest(d,t.start_date,t.earliest_day);
    stop_day := coalesce(t.end_date+1,check_in_day(t.ends_at-interval '1 microsecond')+1,'infinity'::date);

    -- A completed batch survives archiving or starting the next cycle that day.
    SELECT id,target_count,state,started_at INTO r FROM learning_runs
    WHERE task_id=tid AND business_day=d AND state IN ('active','completed')
    ORDER BY (state='completed') DESC,started_at DESC,id DESC LIMIT 1;
    -- Refreshing a source or restarting can replace the active run without
    -- removing the answers already accepted earlier on this learning day.
    SELECT count(*) INTO prior FROM learning_runs lr JOIN learning_answers a ON a.run_id=lr.id
        WHERE lr.task_id=tid AND lr.business_day=d AND lr.id IS DISTINCT FROM r.id;
    IF r.id IS NOT NULL AND (r.state='completed' OR t.state='active') THEN
        SELECT count(*) INTO done FROM learning_answers WHERE run_id=r.id;
        quota := r.target_count;
        IF done < quota THEN
            -- Deleted public lists can still grant the existing run a grace period.
            -- Legacy, mastery and structured runs are invalidated as a whole,
            -- including when only the source of an answered question disappears.
            whole_run := t.generation_policy IN ('legacy_v1','mastery_v1') OR t.question_type='multi_select_en_to_zh';
            SELECT CASE WHEN whole_run THEN 0 ELSE done END + count(*) INTO quota FROM learning_questions q
            WHERE q.run_id=r.id AND (whole_run OR NOT EXISTS(SELECT FROM learning_answers a WHERE a.question_id=q.id))
            AND check_in_available(q.answer_snapshot,true)
            AND (q.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
                    WHERE p.entry_id=q.entry_id AND p.teaching_eligible AND p.wordlist_archive_generation=q.entry_archive_generation))
            AND (EXISTS (SELECT FROM wordlists w JOIN wordlist_items i ON i.wordlist_id=w.id
                    WHERE w.id=q.source_wordlist_id AND w.deleted_at IS NULL AND check_in_owner_enabled(w.owner_user_id)
                    AND i.learning_membership_id=q.source_membership_id
                    AND (q.custom_item_id IS NULL OR (i.custom_word->>'word'=q.answer_snapshot#>>'{custom_word,word}'
                        AND i.custom_word->>'definition'=q.answer_snapshot#>>'{custom_word,definition}'))
                    AND (w.owner_user_id=t.user_id OR (w.state='published' AND w.learning_public_generation=q.source_public_generation)))
                OR EXISTS (SELECT FROM wordlist_deletion_events e JOIN wordlists w ON w.id=e.wordlist_id
                    WHERE e.wordlist_id=q.source_wordlist_id AND w.state<>'withdrawn' AND e.prior_state='published'
                    AND e.deleted_at>r.started_at AND e.grace_until>statement_timestamp()
                    AND (q.source_public_generation IS NULL OR e.public_generation=q.source_public_generation)));
        END IF;
        IF whole_run AND quota<r.target_count THEN
            -- Keep earlier answers and derive the replacement from current supply.
            prior := prior+done;
        ELSE
            IF prior+quota > 0 THEN
                INSERT INTO check_in_slots VALUES(t.user_id,'personal',tid,d,d+1,t.name,prior+done,prior+quota);
            END IF;
            first_day := greatest(first_day,d+1);
            prior := 0;
        END IF;
    END IF;
    IF t.state<>'active' THEN RETURN; END IF;
    IF prior>0 THEN
        INSERT INTO check_in_slots VALUES(t.user_id,'personal',tid,d,d+1,t.name,prior,prior);
    END IF;
    IF first_day>=stop_day THEN RETURN; END IF;
    IF t.generation_policy='legacy_v1' THEN
        -- Legacy starts require every list and enough eligible questions.
        IF (SELECT count(*) FROM wordlists WHERE id=ANY(t.wordlist_ids) AND deleted_at IS NULL
            AND check_in_owner_enabled(owner_user_id) AND (owner_user_id=t.user_id OR state='published')) <> cardinality(t.wordlist_ids) THEN RETURN; END IF;
        WITH members AS (
            SELECT DISTINCT entry_id FROM wordlist_items
            WHERE wordlist_id=ANY(t.wordlist_ids) AND entry_id IS NOT NULL
            LIMIT 1001
        )
        SELECT CASE WHEN count(*)<=1000 THEN coalesce(sum(
            (s.counts->>(sp.cefr_level || '/' || sp.english_variant))::integer),0) ELSE 0 END
        INTO quota FROM members i JOIN student_profiles sp ON sp.user_id=t.user_id
        LEFT JOIN learning_source.current_publications p ON p.entry_id=i.entry_id AND p.is_next AND p.teaching_eligible
        LEFT JOIN check_in_legacy_supply s ON s.publication_id=p.publication_id;
        IF quota BETWEEN t.daily_question_count AND 2000 THEN
            IF prior>0 AND first_day=d THEN
                UPDATE check_in_slots SET total=prior+t.daily_question_count WHERE source='personal' AND task_id=tid AND starts_on=d;
                first_day := d+1;
            END IF;
            IF first_day<stop_day THEN
                INSERT INTO check_in_slots VALUES(t.user_id,'personal',tid,first_day,stop_day,t.name,0,t.daily_question_count);
            END IF;
        END IF;
        RETURN;
    END IF;
    IF t.cycle_state IS DISTINCT FROM 'active' THEN RETURN; END IF;

    -- Without another answer, coverage is constant. Mastery can additionally
    -- become due on a review date. Keep only changes up to the daily cap.
    INSERT INTO check_in_slots
    WITH eligible AS (
        SELECT CASE WHEN t.generation_policy='mastery_v1' THEN coalesce(u.entry_id,u.custom_item_id)
                    WHEN x.groups_by_unit ? u.id::text AND NOT check_in_available(u.answer_snapshot,true)
                        THEN (x.groups_by_unit->>u.id::text)::uuid
                    WHEN t.question_type='multi_select_en_to_zh' THEN coalesce((u.answer_snapshot#>>'{multi_select,structure_id}')::uuid,u.id)
                    ELSE u.id END AS unit,
               CASE WHEN t.generation_policy='mastery_v1' AND u.custom_item_id IS NOT NULL THEN u.source_wordlist_id END AS custom_list,
               CASE WHEN u.covered_answer_id IS NULL THEN first_day
                    ELSE greatest(first_day,u.practice_next_day,u.practice_last_day+1) END AS due
        FROM learning_cycle_units u
        LEFT JOIN check_in_replacements x ON x.task_id=tid AND x.cycle_id=u.cycle_id
        JOIN wordlists w ON w.id=u.source_wordlist_id AND w.deleted_at IS NULL
        JOIN wordlist_items i ON i.wordlist_id=w.id AND i.learning_membership_id=u.source_membership_id
        WHERE u.cycle_id=t.cycle
          AND check_in_owner_enabled(w.owner_user_id)
          AND (check_in_available(u.answer_snapshot,true) OR (x.groups_by_unit ? u.id::text
               AND EXISTS(SELECT FROM learning_source.current_publications p
                          WHERE p.entry_id=u.entry_id AND p.publication_id=u.publication_id)))
          AND (w.owner_user_id=t.user_id OR (w.state='published' AND w.learning_public_generation=u.source_public_generation))
          AND (u.covered_answer_id IS NULL OR (t.generation_policy='mastery_v1' AND u.practice_next_day IS NOT NULL))
          AND (u.custom_item_id IS NULL OR (i.custom_word->>'word'=u.answer_snapshot#>>'{custom_word,word}'
            AND i.custom_word->>'definition'=u.answer_snapshot#>>'{custom_word,definition}'))
          AND (u.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
                WHERE p.entry_id=u.entry_id AND p.is_next AND p.teaching_eligible AND p.wordlist_archive_generation=u.entry_archive_generation))
    ), batches AS (
        SELECT min(due) AS due FROM eligible WHERE due<stop_day GROUP BY unit,custom_list
        ORDER BY min(due) LIMIT t.daily_question_count
    ), intervals AS (
        SELECT due,lead(due,1,stop_day) OVER (ORDER BY due) AS until_day,
               sum(count(*)) OVER (ORDER BY due)::integer AS required
        FROM batches GROUP BY due
    )
    SELECT t.user_id,'personal',tid,greatest(due,d+1),until_day,t.name,0,required
    FROM intervals WHERE prior>0 AND greatest(due,d+1)<until_day
    UNION ALL
    SELECT t.user_id,'personal',tid,due,CASE WHEN prior>0 THEN d+1 ELSE until_day END,t.name,prior,prior+required
    FROM intervals WHERE prior=0 OR due=d
    ON CONFLICT (source,task_id,starts_on) DO UPDATE SET total=excluded.total;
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
    IF pg_trigger_depth()>0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('check-ins/' || wid::text,0));
    END IF;
    SELECT cw.student_id,cw.closed_progress,t.* INTO w FROM class_works cw
    JOIN student_profiles sp ON sp.user_id=cw.student_id
    JOIN class_tasks t ON t.id=cw.task_id WHERE cw.id=wid AND t.kind='daily';
    IF NOT FOUND THEN RETURN; END IF;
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
        WHERE a.work_id=wid AND check_in_available(g.exercise->'answer',w.question_types IS NOT NULL) AND NOT EXISTS(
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
        WHEN 'learning_cycle_requests', 'check_in_replacements' THEN tid := NEW.task_id;
        WHEN 'learning_runs' THEN tid := NEW.task_id; d := NEW.business_day;
        WHEN 'learning_answers' THEN
            SELECT task_id,business_day INTO tid,d FROM learning_runs WHERE id=NEW.run_id AND task_type='daily';
            IF NOT FOUND THEN RETURN NULL; END IF;
    END CASE;
    PERFORM check_in_personal(tid,coalesce(d,check_in_day(statement_timestamp())));
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_assignment AFTER INSERT OR UPDATE OF name,state,legacy_supply_ready ON learning_tasks
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.task_type='daily') EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_replacement AFTER INSERT OR UPDATE ON check_in_replacements
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_cycle AFTER INSERT ON learning_cycle_requests
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_run AFTER INSERT ON learning_runs
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.task_type='daily') EXECUTE FUNCTION check_in_learning_event();
CREATE CONSTRAINT TRIGGER check_in_answer AFTER INSERT ON learning_answers
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_learning_event();

CREATE FUNCTION check_in_work_event() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' THEN
        PERFORM check_in_cut('class',OLD.id,check_in_day(statement_timestamp()));
    ELSIF TG_TABLE_NAME='class_answers' THEN
        PERFORM check_in_class(NEW.work_id,NEW.business_day);
    ELSE
        PERFORM check_in_class(NEW.id,check_in_day(statement_timestamp()));
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_work AFTER INSERT OR DELETE OR UPDATE OF closed_progress,added,removed ON class_works
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_work_event();
CREATE CONSTRAINT TRIGGER check_in_class_answer AFTER INSERT ON class_answers
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_work_event();

-- Removal or withdrawal changes the reachable workload even for a student
-- who never opens the task. Use final membership and grace after the edit.
CREATE FUNCTION check_in_source_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    d date := check_in_day(statement_timestamp());
    lists uuid[];
    dependency uuid;
    teacher uuid;
BEGIN
    CASE TG_TABLE_NAME
        WHEN 'wordlists' THEN lists := ARRAY[CASE WHEN TG_OP='DELETE' THEN OLD.id ELSE NEW.id END];
        WHEN 'users' THEN
            teacher := NEW.id;
            SELECT array_agg(id) INTO lists FROM wordlists WHERE owner_user_id=NEW.id;
        WHEN 'student_profiles' THEN
            PERFORM check_in_personal(id,d) FROM learning_tasks
                WHERE user_id=NEW.user_id AND state='active' AND task_type='daily'
                  AND generation_policy='legacy_v1' ORDER BY id;
            RETURN NULL;
        WHEN 'teacher_profiles' THEN teacher := NEW.user_id;
        ELSE
            dependency := CASE WHEN TG_OP='DELETE' THEN OLD.id ELSE NEW.id END;
            SELECT array_agg(wordlist_id) INTO lists FROM wordlist_items WHERE entry_id=dependency;
    END CASE;
    PERFORM check_in_personal(id,d) FROM learning_tasks
        WHERE task_type='daily' AND state='active' AND (end_date IS NULL OR end_date>=d)
        AND (wordlist_ids && lists OR (dependency IS NOT NULL AND id IN (
            SELECT r.task_id FROM learning_questions q JOIN learning_runs r ON r.id=q.run_id
              WHERE r.business_day=d AND r.state='active' AND check_in_dependencies(q.answer_snapshot) @> ARRAY[dependency]
            UNION ALL SELECT c.task_id FROM learning_cycle_units u JOIN learning_cycles c ON c.id=u.cycle_id
              WHERE c.state='active' AND check_in_dependencies(u.answer_snapshot) @> ARRAY[dependency])))
        ORDER BY id;
    PERFORM check_in_class(w.id,d) FROM class_works w JOIN class_tasks t ON t.id=w.task_id AND t.kind='daily'
        WHERE w.closed_progress IS NULL AND (t.end_date IS NULL OR t.end_date>=d)
          AND (t.teacher_id=teacher OR t.id IN (SELECT task_id FROM class_sources WHERE wordlist_id=ANY(lists))
            OR (dependency IS NOT NULL AND t.id IN (SELECT task_id FROM class_goals
                    WHERE check_in_dependencies(exercise->'answer') @> ARRAY[dependency])))
        ORDER BY w.id;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER check_in_list_removed AFTER DELETE ON wordlists
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_source_event();
CREATE CONSTRAINT TRIGGER check_in_audio AFTER UPDATE OF reclamation_started_at ON lexicon.audio_assets
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.reclamation_started_at IS DISTINCT FROM OLD.reclamation_started_at)
    EXECUTE FUNCTION check_in_source_event();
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

CREATE CONSTRAINT TRIGGER check_in_profile AFTER UPDATE OF cefr_level,english_variant ON student_profiles
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (NEW.cefr_level IS DISTINCT FROM OLD.cefr_level OR NEW.english_variant IS DISTINCT FROM OLD.english_variant)
    EXECUTE FUNCTION check_in_source_event();
CREATE CONSTRAINT TRIGGER check_in_teacher AFTER UPDATE OF verified ON teacher_profiles
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.verified<>OLD.verified)
    EXECUTE FUNCTION check_in_source_event();
CREATE CONSTRAINT TRIGGER check_in_teacher_account AFTER UPDATE OF status ON users
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.status<>OLD.status)
    EXECUTE FUNCTION check_in_source_event();

-- Establish the first day's schedule for pre-existing students. Never infer
-- pre-launch attendance from today's roster, task names or availability.
SELECT check_in_personal(t.id,c.enabled_day) FROM learning_tasks t CROSS JOIN check_in_calendar c
WHERE t.task_type='daily' AND (t.state='active' OR EXISTS (
    SELECT FROM learning_completions a WHERE a.task_id=t.id AND a.business_day=c.enabled_day));
SELECT check_in_class(w.id,c.enabled_day) FROM class_works w JOIN class_tasks t ON t.id=w.task_id
CROSS JOIN check_in_calendar c WHERE t.kind='daily' AND w.closed_progress IS NULL;
