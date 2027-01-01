-- Availability is resolved against the exact frozen material and recording
-- by class_available_goals. Only their unanswered daily obligations can change.
CREATE INDEX class_dictation_check_in_material ON class_goals
    ((exercise#>>'{answer,dictation,material_id}'))
    WHERE exercise#>'{answer,dictation}' IS NOT NULL;
CREATE INDEX class_dictation_check_in_asset ON class_goals
    ((exercise#>>'{answer,dictation,asset_id}'))
    WHERE exercise#>'{answer,dictation}' IS NOT NULL;

CREATE VIEW class_pending_dictations AS
 SELECT w.id work_id,
        g.exercise#>>'{answer,dictation,material_id}' material_id,
        g.exercise#>>'{answer,dictation,asset_id}' asset_id
 FROM class_goals g
 JOIN class_tasks t ON t.id=g.task_id
 JOIN class_works w ON w.task_id=g.task_id AND w.profile=g.profile
 WHERE g.exercise#>'{answer,dictation}' IS NOT NULL
   AND t.assignment_version=2 AND t.kind='daily' AND t.ended_at IS NULL
   AND t.end_date>=check_in_day(statement_timestamp())
   AND w.closed_progress IS NULL AND w.completed_day IS NULL
   AND NOT EXISTS (SELECT FROM class_answers a WHERE a.work_id=w.id AND a.goal_id=g.id);

CREATE FUNCTION check_in_class_dictation_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    material_ids text[];
    recording text;
BEGIN
    IF TG_TABLE_NAME='audio_assets' THEN
        recording:=NEW.id::text;
    ELSIF TG_OP='DELETE' THEN
        material_ids:=ARRAY[OLD.id::text];
    ELSIF TG_OP='INSERT' THEN
        material_ids:=ARRAY[NEW.id::text];
    ELSE
        IF (OLD.id,OLD.asset_id,OLD.enabled) IS NOT DISTINCT FROM (NEW.id,NEW.asset_id,NEW.enabled) THEN
            RETURN NULL;
        END IF;
        material_ids:=ARRAY[OLD.id::text,NEW.id::text];
    END IF;
    -- As in check_in_source_event, lock each work in ID order and recompute
    -- only the mutable tail, after all cascaded material changes have settled.
    PERFORM check_in_class(work_id,check_in_day(statement_timestamp()))
    FROM (SELECT DISTINCT work_id FROM class_pending_dictations
          WHERE material_id=ANY(material_ids) OR asset_id=recording) affected
    ORDER BY work_id;
    RETURN NULL;
END $$;

DO $$ BEGIN
    IF to_regclass('public.learning_dictation_materials') IS NOT NULL THEN
        EXECUTE 'CREATE CONSTRAINT TRIGGER check_in_class_dictation_material
            AFTER INSERT OR DELETE OR UPDATE OF enabled,asset_id,id ON learning_dictation_materials
            DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_in_class_dictation_event()';
    END IF;
END $$;
CREATE CONSTRAINT TRIGGER check_in_class_dictation_asset
    AFTER UPDATE OF reclamation_started_at ON lexicon.audio_assets
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (NEW.reclamation_started_at IS DISTINCT FROM OLD.reclamation_started_at)
    EXECUTE FUNCTION check_in_class_dictation_event();

-- Repair any open schedules written before these triggers existed.
SELECT check_in_class(work_id,check_in_day(statement_timestamp()))
FROM (SELECT DISTINCT work_id FROM class_pending_dictations) affected ORDER BY work_id;
