DO $$
BEGIN
  IF EXISTS (SELECT FROM pre_a1_pilot_students)
    OR EXISTS (SELECT FROM student_profiles WHERE cefr_level='Pre-A1')
  THEN RAISE EXCEPTION 'Pre-A1 enrollment exists; roll forward instead'; END IF;
END $$;
DROP TABLE pre_a1_pilot_students;
