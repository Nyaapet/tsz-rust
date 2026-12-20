-- Rebuild only pristine cycles. The caller holds the parent task lock.
INSERT INTO learning_initial_choice_batches(cycle_id,signature)
SELECT u.cycle_id,sha256(string_agg(u.fingerprint,''::bytea ORDER BY u.position))
FROM learning_cycle_units u
JOIN learning_cycles c ON c.id=u.cycle_id
JOIN learning_tasks t ON t.id=c.task_id
WHERE u.cycle_id=$1 AND t.generation_policy='mastery_v1'
  AND t.question_type IN ('choice_en_to_zh','choice_zh_to_en')
  AND t.choice_policy='strict_tiered_v1'
  AND t.follow_along_mode IS NULL AND t.translation_mode IS NULL
  AND NOT EXISTS (SELECT FROM learning_runs r WHERE r.task_id=c.task_id AND r.cycle_id=u.cycle_id)
GROUP BY u.cycle_id,c.total_count
HAVING count(*)=c.total_count
  AND bool_and(u.covered_answer_id IS NULL AND u.practice_success_days=0
      AND u.practice_next_day IS NULL AND u.practice_last_day IS NULL
      AND u.custom_item_id IS NULL AND octet_length(u.fingerprint)=32)
ON CONFLICT (cycle_id) DO NOTHING;
