-- Empty by default. Only isolated, approved calibration accounts are enrolled.
CREATE TABLE pre_a1_pilot_students (
    user_id uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE
);
