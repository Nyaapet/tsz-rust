DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM user_notifications WHERE kind IN ('wordlist_approved', 'wordlist_rejected')) THEN
        RAISE EXCEPTION 'cannot revert while wordlist review notifications exist';
    END IF;
END $$;
ALTER TABLE user_notifications DROP CONSTRAINT user_notifications_kind_check;
ALTER TABLE user_notifications ADD CONSTRAINT user_notifications_kind_check CHECK (kind IN (
    'teacher_approved', 'teacher_rejected', 'teacher_revoked',
    'wordlist_liked', 'wordlist_tipped', 'wordlist_deleted'
));
