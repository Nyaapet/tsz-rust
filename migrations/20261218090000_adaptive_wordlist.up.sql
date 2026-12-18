ALTER TABLE learning_tasks DROP CONSTRAINT learning_tasks_generation_policy_check,
 ADD CONSTRAINT learning_tasks_generation_policy_check CHECK (
   generation_policy IN ('legacy_v1','coverage_v1','mastery_v1')
   OR (generation_policy='adaptive_v1' AND task_type='longterm' AND cardinality(wordlist_ids)=1)
 );
ALTER TABLE learning_runs DROP CONSTRAINT learning_runs_practice_mode_check,
 DROP CONSTRAINT learning_practice_size,
 DROP CONSTRAINT learning_runs_target_count_check,
 ADD CONSTRAINT learning_runs_practice_mode_check CHECK (practice_mode IN ('mastery_v1','adaptive_v1')),
 ADD CONSTRAINT learning_practice_size CHECK (practice_mode IS DISTINCT FROM 'mastery_v1' OR target_count<=30),
 ADD CONSTRAINT learning_runs_target_count_check CHECK (target_count BETWEEN 1 AND CASE WHEN practice_mode='adaptive_v1' THEN 8000 ELSE 2000 END);
ALTER TABLE learning_cycle_units ADD COLUMN adaptive jsonb;
ALTER TABLE learning_questions ADD COLUMN adaptive_round smallint CHECK (adaptive_round BETWEEN 1 AND 4);
CREATE UNIQUE INDEX learning_adaptive_turn ON learning_questions(run_id,cycle_unit_id,adaptive_round)
 WHERE adaptive_round IS NOT NULL;

CREATE OR REPLACE FUNCTION check_learning_run_policy() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM learning_tasks WHERE id=NEW.task_id AND
   ((generation_policy<>'legacy_v1')<>(NEW.cycle_id IS NOT NULL) OR
    (CASE WHEN generation_policy IN ('mastery_v1','adaptive_v1') THEN generation_policy END)
    IS DISTINCT FROM NEW.practice_mode)) THEN
  RAISE EXCEPTION 'learning run generation policy mismatch' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION check_learning_practice_answer() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM learning_questions q JOIN learning_runs r ON r.id=q.run_id
  WHERE q.id=NEW.question_id AND NEW.is_repeat=(q.practice_kind<>'new')
  AND (q.practice_kind='new' OR r.practice_mode IN ('mastery_v1','adaptive_v1'))) THEN
  RAISE EXCEPTION 'learning repeat answer policy mismatch' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;
