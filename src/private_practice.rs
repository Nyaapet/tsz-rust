//! Student scopes are set on the transaction, never on a pooled session or
//! from X-TSZ-Test-Run. Ordinary reads keep the original public projections.
use crate::error::AppError;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

pub(crate) async fn authorize(
    tx: &mut Transaction<'_, Postgres>,
    student: Uuid,
    lists: &[Uuid],
) -> Result<Option<String>, AppError> {
    let grant: Option<(String, bool)> = sqlx::query_as(
        "SELECT g.run_id, g.student_id=$1 AND g.stopped_at IS NULL
             AND g.expires_at>clock_timestamp() AND r.purge_request_id IS NULL
             AND g.student_id::text=ANY(string_to_array(coalesce(current_setting('tsz.practice_users',true),''),','))
             AND r.actor_id::text=ANY(string_to_array(coalesce(current_setting('tsz.practice_admins',true),''),','))
         FROM private_practice.grants g JOIN lexicon_next.test_resource_runs r USING(run_id)
         WHERE g.wordlist_id=ANY($2) FOR SHARE OF g",
    ).bind(student).bind(lists).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    let Some((run, allowed)) = grant else {
        return Ok(None);
    };
    if !allowed || lists.len() != 1 {
        return Err(AppError::not_found("wordlist not found"));
    }
    sqlx::query(
        "SELECT set_config('tsz.practice_run',$1,true), set_config('tsz.practice_student',$2,true)",
    )
    .bind(&run)
    .bind(student.to_string())
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(Some(run))
}

pub(crate) async fn require_editable(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), AppError> {
    let managed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM private_practice.grants WHERE wordlist_id=$1)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if managed {
        return Err(crate::learning_tasks::repository::conflict(
            "测试词表仅供本人练习",
        ));
    }
    Ok(())
}
/// Only release dependencies inside the purge's first transaction. Its ordinary
/// archive, external-reference and asset checks can still roll everything back.
pub(crate) async fn detach(
    tx: &mut Transaction<'_, Postgres>,
    batch: &str,
    actor: Uuid,
) -> Result<(), AppError> {
    let grant: Option<(Uuid,Uuid,bool)> = sqlx::query_as(
        "SELECT g.wordlist_id,g.student_id,g.stopped_at IS NOT NULL OR g.expires_at<=clock_timestamp()
         FROM private_practice.grants g JOIN lexicon_next.test_resource_runs r USING(run_id)
         WHERE r.run_id=$1 AND r.actor_id=$2 FOR UPDATE OF g NOWAIT")
        .bind(batch).bind(actor).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    let Some((list, student, ended)) = grant else {
        return Ok(());
    };
    if !ended {
        return Err(crate::test_resources::scope_conflict());
    }
    let safe:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM wordlists WHERE id=$1 AND owner_user_id=$2 AND state='draft' AND deleted_at IS NULL)
        AND NOT EXISTS(SELECT FROM learning_tasks WHERE $1=ANY(wordlist_ids) AND (user_id<>$2 OR cardinality(wordlist_ids)<>1))
        AND NOT EXISTS(SELECT FROM wordlist_items i WHERE i.wordlist_id=$1 AND NOT EXISTS(
            SELECT FROM private_practice.members m WHERE m.wordlist_id=$1 AND m.entry_id=i.entry_id))
        AND NOT EXISTS(SELECT FROM wordlist_review_requests WHERE wordlist_id=$1)
        AND NOT EXISTS(SELECT FROM wordlist_library_nodes WHERE wordlist_id=$1 AND (user_id<>$2 OR space<>'owned'))
        AND NOT EXISTS(SELECT FROM learning_tasks t JOIN learning_runs r ON r.task_id=t.id
            JOIN learning_questions q ON q.run_id=r.id JOIN follow_along_questions f ON f.learning_question_id=q.id
            JOIN follow_along_attempts a ON a.question_id=f.id
            WHERE $1=ANY(t.wordlist_ids) AND a.lease_id IS NOT NULL AND a.lease_expires_at>clock_timestamp())")
        .bind(list).bind(student).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    if !safe {
        return Err(crate::test_resources::scope_conflict());
    }
    sqlx::query("DELETE FROM learning_tasks WHERE user_id=$1 AND wordlist_ids=ARRAY[$2]::uuid[]")
        .bind(student)
        .bind(list)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("DELETE FROM private_practice.grants WHERE run_id=$1")
        .bind(batch)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("DELETE FROM wordlists WHERE id=$1 AND owner_user_id=$2")
        .bind(list)
        .bind(student)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}
