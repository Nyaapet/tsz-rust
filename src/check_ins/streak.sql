WITH cutoff AS (
    SELECT greatest($3::date, max(least(ends_before,$2::date))) AS first_possible
    FROM check_in_slots
    WHERE user_id=$1 AND answered < total AND starts_on < $2
)
SELECT count(DISTINCT starts_on)
FROM check_in_slots, cutoff
WHERE user_id=$1 AND answered=total AND starts_on BETWEEN first_possible AND $2
  AND (starts_on < $2 OR NOT EXISTS (
      SELECT FROM check_in_slots
      WHERE user_id=$1 AND starts_on <= $2 AND ends_before > $2 AND answered < total
  ))
