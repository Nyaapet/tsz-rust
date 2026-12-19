use super::model::*;
use crate::error::{AppError, ErrorCode};
use rand::RngExt;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

fn invalid() -> AppError {
    AppError::unprocessable(ErrorCode::InvalidRequestBody, "名称须为 1 至 50 个字符")
}

fn name(value: &str) -> Result<&str, AppError> {
    let value = value.trim();
    if !(1..=50).contains(&value.chars().count()) || value.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(value)
}

impl ClassSearch {
    pub(super) fn params(&self) -> Result<(&str, i64, i64), AppError> {
        let page = self.page.unwrap_or(1);
        let size = self.page_size.unwrap_or(20);
        let q = self.q.as_deref().unwrap_or_default().trim();
        if page == 0
            || !(1..=100).contains(&size)
            || q.chars().count() > 100
            || q.chars().any(char::is_control)
        {
            return Err(AppError::unprocessable(
                ErrorCode::InvalidQuery,
                "搜索条件无效",
            ));
        }
        Ok((q, i64::from(size), i64::from(page - 1) * i64::from(size)))
    }
}

fn campus_name(value: Option<&str>) -> Result<Option<&str>, AppError> {
    let Some(value) = value.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    name(value).map(Some).map_err(|_| {
        AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "学校名称须为 50 个字符以内的单行文字",
        )
    })
}

// 写入时在同一事务内锁定认证状态，避免撤销资格后继续写入。
pub async fn verify(conn: &mut PgConnection, owner: Uuid) -> Result<(), AppError> {
    // Match certification revocation's account-before-profile lock order. Otherwise
    // a subsequent teacher_id FK check can wait on the very transaction revoking us.
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR KEY SHARE")
        .bind(owner)
        .execute(&mut *conn)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("SELECT user_id FROM teacher_profiles WHERE user_id=$1 AND verified FOR SHARE")
        .bind(owner)
        .fetch_optional(conn)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::forbidden(ErrorCode::Forbidden, "需要通过教师认证"))?;
    Ok(())
}

const PROJECT_CLASS: &str =
    "t.id,t.name,t.code,t.campus_name,t.created_at,t.member_count,t.pending_count,
    t.wordlist_count,t.missing_settings, CASE WHEN versions.v2 THEN t.task_count ELSE
    (SELECT count(*) FROM class_targets x JOIN class_tasks a ON a.id=x.task_id
        WHERE x.class_id=t.id AND a.assignment_version=1
          AND EXISTS(SELECT FROM class_sources s WHERE s.task_id=x.task_id)) END AS task_count";

pub async fn classes(
    pool: &PgPool,
    owner: Uuid,
    query: ClassSearch,
    ids: Option<&[Uuid]>,
    v2: bool,
) -> Result<TeacherClassList, AppError> {
    let (q, limit, offset) = query.params()?;
    let mut conn = pool.begin().await.map_err(AppError::internal)?;
    verify(&mut conn, owner).await?;
    if let Some(ids) = ids {
        if !(1..=100).contains(&ids.len()) {
            return Err(super::common::invalid("请选择 1 至 100 份词表"));
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM wordlists w WHERE w.id=ANY($1) AND w.owner_user_id=$2 AND w.deleted_at IS NULL AND NOT EXISTS (SELECT FROM private_practice.grants g WHERE g.wordlist_id=w.id)")
            .bind(ids).bind(owner).fetch_one(&mut *conn).await.map_err(AppError::internal)?;
        if count != ids.len() as i64 {
            return Err(AppError::not_found("词表不存在"));
        }
    }
    const FILTER: &str = " WHERE t.teacher_id=$1 AND (strpos(lower(t.name),lower($2))>0
        OR strpos(t.code,upper($2))>0 OR strpos(lower(t.campus_name),lower($2))>0)";
    let items = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {PROJECT_CLASS}, CASE WHEN $5::uuid[] IS NOT NULL THEN
        (SELECT count(*) FROM class_sources s WHERE s.task_id=t.id AND s.wordlist_id=ANY($5)) END AS matched_wordlist_count FROM (SELECT $6::boolean v2) versions, teacher_class_counts t{FILTER}
        ORDER BY t.created_at DESC,t.id DESC LIMIT $3 OFFSET $4"
    )))
    .bind(owner)
    .bind(q)
    .bind(limit)
    .bind(offset)
    .bind(ids)
    .bind(v2)
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM teacher_class_counts t {FILTER}"
    )))
    .bind(owner)
    .bind(q)
    .fetch_one(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    conn.commit().await.map_err(AppError::internal)?;
    Ok(TeacherClassList { items, total })
}

pub async fn detail(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    v2: bool,
) -> Result<TeacherClass, AppError> {
    let mut conn = pool.acquire().await.map_err(AppError::internal)?;
    verify(&mut conn, owner).await?;
    owned_detail(&mut conn, owner, id, v2).await
}

async fn owned_detail(
    conn: &mut PgConnection,
    owner: Uuid,
    id: Uuid,
    v2: bool,
) -> Result<TeacherClass, AppError> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {PROJECT_CLASS} FROM (SELECT $3::boolean v2) versions, teacher_class_counts t
        WHERE t.teacher_id=$1 AND t.id=$2"
    )))
    .bind(owner)
    .bind(id)
    .bind(v2)
    .fetch_optional(conn)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("班级不存在"))
}

fn class_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    (0..6)
        .map(|_| char::from(ALPHABET[rng.random_range(0..ALPHABET.len())]))
        .collect()
}

pub async fn create(
    pool: &PgPool,
    owner: Uuid,
    input: CreateTeacherClass,
) -> Result<TeacherClass, AppError> {
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    verify(&mut tx, owner).await?;
    let class_name = name(&input.name)?;
    let campus = campus_name(input.campus_name.as_deref())?;
    for _ in 0..8 {
        let row = sqlx::query_as(
            "INSERT INTO teacher_classes(id,teacher_id,campus_name,name,code)
            VALUES($1,$2,$3,$4,$5) ON CONFLICT(code) DO NOTHING
            RETURNING id,name,code,campus_name,created_at,0::bigint AS member_count,0::bigint AS pending_count,0::bigint AS missing_settings,0::bigint AS task_count,0::bigint AS wordlist_count",
        )
        .bind(Uuid::now_v7())
        .bind(owner)
        .bind(campus)
        .bind(class_name)
        .bind(class_code())
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if let Some(class) = row {
            tx.commit().await.map_err(AppError::internal)?;
            return Ok(class);
        }
    }
    Err(AppError::internal(std::io::Error::other(
        "class code allocation failed",
    )))
}

pub async fn update_campus(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    input: UpdateClassCampus,
    v2: bool,
) -> Result<TeacherClass, AppError> {
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    verify(&mut tx, owner).await?;
    let campus = campus_name(input.campus_name.as_deref())?;
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM teacher_classes WHERE id=$1 AND teacher_id=$2 FOR NO KEY UPDATE",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("班级不存在"))?;
    crate::account_deletion::ensure_not_effective_in(&mut tx, owner).await?;
    sqlx::query("UPDATE teacher_classes SET campus_name=$3 WHERE id=$1 AND teacher_id=$2")
        .bind(id)
        .bind(owner)
        .bind(campus)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let class = owned_detail(&mut tx, owner, id, v2).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(class)
}
