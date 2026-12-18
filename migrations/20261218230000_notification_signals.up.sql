-- PostgreSQL delivers NOTIFY only on commit, folding identical channel/payload
-- pairs in one transaction (including a mark-all operation).
CREATE FUNCTION signal_user_notifications() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.read_at IS NOT DISTINCT FROM NEW.read_at THEN
        RETURN NULL;
    END IF;
    PERFORM pg_notify('tsz_notification_changed', COALESCE(NEW.user_id, OLD.user_id)::text);
    RETURN NULL;
END
$$;

CREATE TRIGGER signal_user_notifications
AFTER INSERT OR UPDATE OF read_at OR DELETE ON user_notifications
FOR EACH ROW EXECUTE FUNCTION signal_user_notifications();
