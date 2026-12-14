use super::{model::*, service};
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use deadpool_redis::redis::Script;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

pub(super) async fn find(
    state: &AppState,
    owner: Uuid,
    query: ClassNameSuggestionQuery,
) -> Result<ClassNameSuggestions, AppError> {
    {
        let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
        service::verify(&mut conn, owner).await?;
    }
    let q = query.q.trim();
    let school = query.school_name.as_deref().unwrap_or_default().trim();
    if [q, school]
        .into_iter()
        .any(|value| value.chars().count() > 50 || value.chars().any(char::is_control))
        || q.nfkc().filter(|c| !c.is_whitespace()).take(2).count() < 2
    {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidQuery,
            "名称联想需要至少 2 个有效字符，最多 50 个字符",
        ));
    }
    check_rate(state, owner).await?;

    let items = sqlx::query_scalar(
        r#"
        WITH search AS (
            SELECT regexp_replace(lower(normalize($4, NFKC)), '[[:space:]]+', '', 'g') AS q,
                   nullif(regexp_replace(lower(normalize($5, NFKC)), '[[:space:]]+', '', 'g'), '') AS school
        ), visible AS (
            SELECT c.teacher_id, c.name, c.campus_name,
                   regexp_replace(lower(normalize(c.campus_name, NFKC)), '[[:space:]]+', '', 'g') AS school_key
            FROM teacher_classes c
            JOIN teacher_profiles t ON t.user_id = c.teacher_id AND t.verified
            JOIN users u ON u.id = c.teacher_id AND u.status = 'active'
            WHERE ($2 OR c.teacher_id = $1)
              AND NOT EXISTS (
                  SELECT FROM account_deletion_requests d
                  WHERE d.user_id = u.id AND d.status = 'pending' AND d.effective_at <= now()
              )
        ), names AS (
            SELECT CASE WHEN $3 THEN campus_name ELSE name END AS label,
                   CASE WHEN $3 THEN school_key
                        ELSE regexp_replace(lower(normalize(name, NFKC)), '[[:space:]]+', '', 'g')
                   END COLLATE "C" AS key
            FROM visible, search
            WHERE $3 OR CASE
                WHEN search.school IS NOT NULL
                  AND EXISTS (SELECT FROM visible v WHERE v.school_key = search.school)
                THEN visible.school_key = search.school
                ELSE teacher_id = $1
            END
        )
        SELECT min(label COLLATE "C")
        FROM names, search
        WHERE length(search.q) >= 2 AND strpos(key, search.q) > 0
        GROUP BY key, search.q
        ORDER BY CASE WHEN key = search.q THEN 0 WHEN strpos(key, search.q) = 1 THEN 1 ELSE 2 END, key
        LIMIT 8
        "#,
    )
    .bind(owner)
    .bind(state.class_name_suggestions_shared)
    .bind(matches!(query.kind, ClassNameKind::School))
    .bind(q)
    .bind(school)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::internal)?;

    Ok(ClassNameSuggestions { items })
}

async fn check_rate(state: &AppState, owner: Uuid) -> Result<(), AppError> {
    let mut conn = state.redis.get().await.map_err(AppError::internal)?;
    let attempts: u32 = Script::new(
        "local count = redis.call('INCR', KEYS[1])
         if count == 1 then redis.call('EXPIRE', KEYS[1], 60) end
         return count",
    )
    .key(format!(
        "{}:class-name-suggestions:{owner}",
        state.login_throttle_prefix
    ))
    .invoke_async(&mut conn)
    .await
    .map_err(AppError::internal)?;
    if attempts > 120 {
        return Err(AppError::rate_limited(
            ErrorCode::ClassNameSuggestionsRateLimited,
            "名称联想过于频繁，请稍后重试",
        )
        .with_retry_after(60));
    }
    Ok(())
}
