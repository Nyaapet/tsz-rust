DO $$
BEGIN
    IF EXISTS (SELECT FROM private_practice.copies) OR EXISTS (SELECT FROM private_practice.sentences) OR EXISTS (SELECT FROM private_practice.grants) OR EXISTS (SELECT FROM private_practice.documents) THEN
        RAISE EXCEPTION 'Purge the private practice batches before rollback';
    END IF;
END $$;
DROP TRIGGER private_practice_immutable ON wordlists;
DROP FUNCTION private_practice.protect_list();
DROP FUNCTION private_practice.bind_list;
DROP FUNCTION private_practice.readable;
DROP VIEW private_practice.choice_candidates, private_practice.current_publications, private_practice.dictionary_publications;
DROP VIEW private_practice.visible;
DROP TABLE private_practice.members, private_practice.grants, private_practice.candidates, private_practice.documents;
DROP TABLE private_practice.copies, private_practice.sentences;
DROP SCHEMA private_practice;
