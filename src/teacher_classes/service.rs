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

pub async fn campuses(
    pool: &PgPool,
    query: ClassSearch,
    enabled_only: bool,
) -> Result<CampusList, AppError> {
    let (q, limit, offset) = query.params()?;
    let items = sqlx::query_as(
        "SELECT id,name,enabled FROM campuses
        WHERE (NOT $1 OR enabled) AND strpos(lower(name),lower($2)) > 0
        ORDER BY lower(name)=lower($2) DESC, lower(name) LIMIT $3 OFFSET $4",
    )
    .bind(enabled_only)
    .bind(q)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .map_err(AppError::internal)?;
    let total = sqlx::query_scalar(
        "SELECT count(*) FROM campuses
        WHERE (NOT $1 OR enabled) AND strpos(lower(name),lower($2)) > 0",
    )
    .bind(enabled_only)
    .bind(q)
    .fetch_one(pool)
    .await
    .map_err(AppError::internal)?;
    Ok(CampusList { items, total })
}

fn campus_error(error: sqlx::Error) -> AppError {
    if error.as_database_error().and_then(|e| e.constraint()) == Some("campuses_name") {
        return AppError::conflict(ErrorCode::ReferenceConflict, Some("name"), "校区名称已存在");
    }
    AppError::internal(error)
}

pub async fn add(pool: &PgPool, input: CreateCampus) -> Result<Campus, AppError> {
    sqlx::query_as("INSERT INTO campuses(id,name) VALUES($1,$2) RETURNING id,name,enabled")
        .bind(Uuid::now_v7())
        .bind(name(&input.name)?)
        .fetch_one(pool)
        .await
        .map_err(campus_error)
}

pub async fn edit(pool: &PgPool, id: Uuid, input: UpdateCampus) -> Result<Campus, AppError> {
    if input.name.is_none() && input.enabled.is_none() {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "请填写校区名称或启用状态",
        ));
    }
    sqlx::query_as(
        "UPDATE campuses SET name=COALESCE($2,name), enabled=COALESCE($3,enabled)
        WHERE id=$1 RETURNING id,name,enabled",
    )
    .bind(id)
    .bind(input.name.as_deref().map(name).transpose()?)
    .bind(input.enabled)
    .fetch_optional(pool)
    .await
    .map_err(campus_error)?
    .ok_or_else(|| AppError::not_found("校区不存在"))
}

// 创建时在和写入相同的事务内锁定认证状态，避免撤销资格后继续写入。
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

pub async fn classes(
    pool: &PgPool,
    owner: Uuid,
    query: ClassSearch,
) -> Result<TeacherClassList, AppError> {
    let (q, limit, offset) = query.params()?;
    let mut conn = pool.acquire().await.map_err(AppError::internal)?;
    verify(&mut conn, owner).await?;
    const FILTER: &str = " FROM teacher_class_counts t
        WHERE t.teacher_id=$1 AND (strpos(lower(t.name),lower($2))>0
        OR strpos(t.code,upper($2))>0 OR strpos(lower(t.campus_name),lower($2))>0)";
    let items = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.* {FILTER}
        ORDER BY t.created_at DESC,t.id DESC LIMIT $3 OFFSET $4"
    )))
    .bind(owner)
    .bind(q)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {FILTER}")))
        .bind(owner)
        .bind(q)
        .fetch_one(&mut *conn)
        .await
        .map_err(AppError::internal)?;
    Ok(TeacherClassList { items, total })
}

pub async fn detail(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<TeacherClass, AppError> {
    let mut conn = pool.acquire().await.map_err(AppError::internal)?;
    verify(&mut conn, owner).await?;
    sqlx::query_as(
        "SELECT t.*
        FROM teacher_class_counts t WHERE t.teacher_id=$1 AND t.id=$2",
    )
    .bind(owner)
    .bind(id)
    .fetch_optional(&mut *conn)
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
    let campus: String =
        sqlx::query_scalar("SELECT name FROM campuses WHERE id=$1 AND enabled FOR SHARE")
            .bind(input.campus_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| {
                AppError::conflict(
                    ErrorCode::ReferenceConflict,
                    Some("campus_id"),
                    "校区不可用，请重新选择",
                )
            })?;
    for _ in 0..8 {
        let row = sqlx::query_as(
            "INSERT INTO teacher_classes(id,teacher_id,campus_id,name,code)
            VALUES($1,$2,$3,$4,$5) ON CONFLICT(code) DO NOTHING
            RETURNING id,name,code,campus_id,$6::text AS campus_name,created_at,0::bigint AS member_count,0::bigint AS pending_count,0::bigint AS missing_settings,0::bigint AS task_count,0::bigint AS wordlist_count",
        )
        .bind(Uuid::now_v7())
        .bind(owner)
        .bind(input.campus_id)
        .bind(class_name)
        .bind(class_code())
        .bind(&campus)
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
