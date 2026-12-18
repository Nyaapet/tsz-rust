ALTER TABLE learning_tasks DROP CONSTRAINT learning_tasks_generation_policy_check,
 ADD CONSTRAINT learning_tasks_generation_policy_check CHECK (
   generation_policy IN ('legacy_v1','coverage_v1','mastery_v1')
   OR (generation_policy='skill_v1' AND (daily_question_count IS NULL OR daily_question_count<=20))
   OR (generation_policy='adaptive_v1' AND task_type='longterm' AND cardinality(wordlist_ids)=1)
 );
ALTER TABLE learning_runs DROP CONSTRAINT learning_runs_practice_mode_check,
 DROP CONSTRAINT learning_practice_size,
 DROP CONSTRAINT learning_runs_target_count_check,
 ADD CONSTRAINT learning_runs_practice_mode_check CHECK (practice_mode IN ('mastery_v1','adaptive_v1','skill_v1')),
 ADD CONSTRAINT learning_practice_size CHECK (practice_mode IS DISTINCT FROM 'mastery_v1' OR target_count<=30),
 ADD CONSTRAINT learning_runs_target_count_check CHECK (target_count BETWEEN 1 AND CASE WHEN practice_mode='skill_v1' THEN 20 WHEN practice_mode='adaptive_v1' THEN 8000 ELSE 2000 END);
ALTER TABLE learning_tasks DROP CONSTRAINT learning_plan_schedule;
ALTER TABLE learning_tasks ADD CONSTRAINT learning_plan_schedule CHECK((start_date IS NULL AND end_date IS NULL) OR (generation_policy IN ('coverage_v1','mastery_v1','skill_v1') AND task_type='daily' AND start_date IS NOT NULL AND end_date IS NOT NULL AND end_date>=start_date));
CREATE OR REPLACE FUNCTION check_learning_run_policy() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM learning_tasks WHERE id=NEW.task_id AND
   ((generation_policy<>'legacy_v1')<>(NEW.cycle_id IS NOT NULL) OR
    (CASE WHEN generation_policy IN ('mastery_v1','adaptive_v1','skill_v1') THEN generation_policy END)
    IS DISTINCT FROM NEW.practice_mode)) THEN
  RAISE EXCEPTION 'learning run generation policy mismatch' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION check_learning_practice_answer() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM learning_questions q JOIN learning_runs r ON r.id=q.run_id
  WHERE q.id=NEW.question_id AND NEW.is_repeat=(q.practice_kind<>'new')
  AND (q.practice_kind='new' OR r.practice_mode IN ('mastery_v1','adaptive_v1','skill_v1'))) THEN
  RAISE EXCEPTION 'learning repeat answer policy mismatch' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;

-- The existing cycle unit owns the frozen prompt, coverage and due dates.
-- The original reward key deliberately does not include the skill.
CREATE TABLE learning_skill_goals (
    unit_id uuid PRIMARY KEY REFERENCES learning_cycle_units(id) ON DELETE CASCADE,
    goal_key text NOT NULL,
    skill text NOT NULL CHECK(skill IN ('single_choice','spelling')),
    word_key text NOT NULL,
    frequency integer NOT NULL DEFAULT 0,
    material_history bytea[] NOT NULL DEFAULT '{}',
    waiting_batches bigint NOT NULL DEFAULT 0,
    failed boolean NOT NULL DEFAULT false
);
CREATE TABLE learning_skill_slots (
    question_id uuid PRIMARY KEY REFERENCES learning_questions(id) ON DELETE CASCADE,
    reward_key text NOT NULL,
    group_index integer NOT NULL CHECK(group_index>=1),
    group_size integer NOT NULL CHECK(group_size BETWEEN 1 AND 10),
    exposed boolean NOT NULL DEFAULT false
);
CREATE TABLE learning_skill_evidence (
    answer_id uuid PRIMARY KEY REFERENCES learning_answers(id) ON DELETE CASCADE,
    independent boolean NOT NULL,
    assisted boolean NOT NULL,
    graded boolean NOT NULL DEFAULT true,
    CHECK(NOT independent OR (graded AND NOT assisted))
);
CREATE TABLE learning_skill_remedies (
    id uuid PRIMARY KEY,
    run_id uuid NOT NULL,
    question_id uuid NOT NULL,
    attempt smallint NOT NULL CHECK(attempt BETWEEN 1 AND 2),
    issue_key uuid NOT NULL,
    snapshot jsonb NOT NULL,
    answer_key uuid,
    answer_hash bytea,
    correct boolean,
    answered_at timestamptz,
    UNIQUE(question_id,attempt), UNIQUE(run_id,issue_key), UNIQUE(run_id,answer_key),
    FOREIGN KEY (question_id,run_id) REFERENCES learning_questions(id,run_id) ON DELETE CASCADE,
    CHECK ((answer_key IS NULL)=(correct IS NULL) AND (correct IS NULL)=(answered_at IS NULL))
);
CREATE UNIQUE INDEX learning_remedy_pending ON learning_skill_remedies(run_id) WHERE answered_at IS NULL;
CREATE OR REPLACE FUNCTION check_in_personal(tid uuid, d date) RETURNS void LANGUAGE plpgsql AS $$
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

    IF t.generation_policy='skill_v1' THEN
        -- A replacement inherits the first batch's budget. Even if no suitable
        -- replacement remains today, losing a source cannot complete the task.
        SELECT target_count INTO quota FROM learning_runs WHERE task_id=tid AND business_day=d
        ORDER BY started_at,id LIMIT 1;
        prior := 0;
        IF quota IS NOT NULL THEN
            SELECT count(*) INTO done FROM learning_runs lr JOIN learning_answers a ON a.run_id=lr.id
            WHERE lr.task_id=tid AND lr.business_day=d;
            INSERT INTO check_in_slots VALUES(t.user_id,'personal',tid,d,d+1,t.name,done,greatest(done,quota));
            first_day := greatest(first_day,d+1);
        END IF;
    ELSE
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
               CASE WHEN t.generation_policy='skill_v1' THEN split_part(u.unit_key,'#',1) END AS skill_goal,
               CASE WHEN t.generation_policy='skill_v1' THEN coalesce(u.entry_id::text,split_part(u.unit_key,'#',1)) END AS skill_word,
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
          AND (u.covered_answer_id IS NULL OR (t.generation_policy IN ('mastery_v1','skill_v1') AND u.practice_next_day IS NOT NULL))
          AND (u.custom_item_id IS NULL OR (i.custom_word->>'word'=u.answer_snapshot#>>'{custom_word,word}'
            AND i.custom_word->>'definition'=u.answer_snapshot#>>'{custom_word,definition}'))
          AND (u.entry_id IS NULL OR EXISTS(SELECT FROM learning_source.current_publications p
                WHERE p.entry_id=u.entry_id AND p.is_next AND p.teaching_eligible AND p.wordlist_archive_generation=u.entry_archive_generation))
    ), goals AS (
        -- Units are inserted before learning_skill_goals is populated.
        SELECT min(due) AS due,skill_word FROM eligible WHERE due<stop_day
        GROUP BY CASE WHEN skill_goal IS NULL THEN unit END,custom_list,skill_goal,skill_word
    ), ranked AS (
        SELECT due,skill_word,row_number() OVER (PARTITION BY skill_word ORDER BY due) AS n FROM goals
    ), batches AS (
        SELECT due FROM ranked WHERE skill_word IS NULL OR n<=2
        ORDER BY due LIMIT t.daily_question_count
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
