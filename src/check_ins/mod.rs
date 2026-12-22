//! A check-in is a projection of assigned work, never a reward or a write on page load.
mod legacy;
use crate::{
    api::{ApiPath, ApiQuery},
    auth::extract::AuthUser,
    error::AppError,
    learning_tasks::{
        question::business_window,
        repository::{self, Tx},
    },
    state::AppState,
};
use axum::{Json, Router, extract::State, routing::get};
use chrono::{DateTime, Datelike, Months, NaiveDate, Utc};

pub(crate) use legacy::{ensure_supply, list_changed, publication_changed};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

pub async fn backfill(pool: &sqlx::PgPool) -> Result<(), AppError> {
    legacy::backfill_legacy(pool).await?;
    crate::learning_tasks::plans::backfill_replacements(pool).await?;
    // Bound startup work. The worker continues sweeping after handoff.
    if let Err(error) = crate::learning_tasks::plans::warm_next_board(pool, None).await {
        tracing::warn!(
            event = "study_warm_failed",
            status = error.status_code().as_u16()
        );
    }
    Ok(())
}

#[derive(Serialize, ToSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CheckInStatus {
    Completed,
    Incomplete,
    InProgress,
    Rest,
}

#[derive(Serialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum CheckInSource {
    Personal,
    Class,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct CheckInTask {
    name: String,
    source: CheckInSource,
    answered: i32,
    total: i32,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckInDay {
    date: NaiveDate,
    status: CheckInStatus,
    answered: i64,
    total: i64,
}

impl CheckInDay {
    fn new(date: NaiveDate, today: NaiveDate, answered: i64, total: i64) -> Self {
        let status = if total == 0 {
            CheckInStatus::Rest
        } else if answered == total {
            CheckInStatus::Completed
        } else if date == today {
            CheckInStatus::InProgress
        } else {
            CheckInStatus::Incomplete
        };
        Self {
            date,
            status,
            answered,
            total,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckInDetail {
    day: CheckInDay,
    tasks: Vec<CheckInTask>,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct CheckInQuery {
    month: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckInMonth {
    month: String,
    business_day: NaiveDate,
    next_day_at: DateTime<Utc>,
    first_day: NaiveDate,
    streak: i64,
    completed_days: i64,
    days: Vec<CheckInDay>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/me/check-ins", get(month))
        .route("/api/v1/me/check-ins/{date}", get(detail))
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("private, no-store"),
                );
                response
            },
        ))
}

struct Calendar {
    tx: Tx<'static>,
    first_day: NaiveDate,
    today: NaiveDate,
    next_day_at: DateTime<Utc>,
}

async fn calendar(state: &AppState, auth: &AuthUser) -> Result<Calendar, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    repository::learner(&mut tx, auth).await?;
    let (at, created, enabled): (DateTime<Utc>, DateTime<Utc>, NaiveDate) = sqlx::query_as(
        "SELECT transaction_timestamp(),u.created_at,c.enabled_day
            FROM users u CROSS JOIN check_in_calendar c WHERE u.id=$1",
    )
    .bind(auth.subject)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let (today, _, next_day_at) = business_window(at);
    Ok(Calendar {
        tx,
        first_day: business_window(created).0.max(enabled),
        today,
        next_day_at,
    })
}

fn parse_date(text: &str) -> Result<NaiveDate, AppError> {
    text.parse::<NaiveDate>()
        .ok()
        .filter(|day| day.year() > 0 && text.len() == 10 && day.to_string() == text)
        .ok_or_else(|| repository::invalid("请选择有效的日期"))
}

#[utoipa::path(get,path="/api/v1/me/check-ins",tag="learning_tasks",security(("bearer_auth"=[])),params(CheckInQuery),
    responses((status=200,description="我的打卡月历，默认当前学习月",body=CheckInMonth),
    (status=400,description="月份无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=409,description="需要学习设置")))]
pub async fn month(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(q): ApiQuery<CheckInQuery>,
) -> Result<Json<CheckInMonth>, AppError> {
    let Calendar {
        mut tx,
        first_day,
        today,
        next_day_at,
    } = calendar(&state, &auth).await?;
    let month = q.month.unwrap_or_else(|| today.format("%Y-%m").to_string());
    let start = parse_date(&format!("{month}-01"))?;
    let end = (start + Months::new(1)).min(today.succ_opt().expect("current date"));
    // Expand only the requested month. A missing slot is rest, including long gaps offline.
    let rows: Vec<(NaiveDate,i64,i64)> = sqlx::query_as(
        "SELECT $2::date+i, COALESCE(sum(s.answered),0), COALESCE(sum(s.total),0)
         FROM generate_series(0,$3::date-$2::date-1) i
         LEFT JOIN check_in_slots s ON s.user_id=$1 AND s.starts_on <= $2::date+i AND s.ends_before > $2::date+i
         GROUP BY i ORDER BY i")
        .bind(auth.subject).bind(start.max(first_day)).bind(end)
        .fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    let days: Vec<_> = rows
        .into_iter()
        .map(|(date, a, n)| CheckInDay::new(date, today, a, n))
        .collect();
    let completed_days = days
        .iter()
        .filter(|d| d.status == CheckInStatus::Completed)
        .count() as i64;
    // Answered slots are single-day facts. Unanswered intervals break the streak on
    // their last elapsed day, while rest and today's unfinished work are neutral.
    let streak: i64 = sqlx::query_scalar(include_str!("streak.sql"))
        .bind(auth.subject)
        .bind(today)
        .bind(first_day)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(CheckInMonth {
        month,
        business_day: today,
        next_day_at,
        first_day,
        streak,
        completed_days,
        days,
    }))
}

#[utoipa::path(get,path="/api/v1/me/check-ins/{date}",tag="learning_tasks",security(("bearer_auth"=[])),params(("date"=String,Path,description="学习日 YYYY-MM-DD")),
    responses((status=200,description="本人当日任务明细",body=CheckInDetail),
    (status=400,description="日期无效"),(status=401,description="会话失效"),(status=403,description="需要已绑定手机的学生资格"),(status=404,description="日期不在记录范围"),(status=409,description="需要学习设置")))]
pub async fn detail(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(text): ApiPath<String>,
) -> Result<Json<CheckInDetail>, AppError> {
    let date = parse_date(&text)?;
    let Calendar {
        mut tx,
        first_day,
        today,
        ..
    } = calendar(&state, &auth).await?;
    if date < first_day || date > today {
        return Err(AppError::not_found("该日期没有打卡记录"));
    }
    let tasks: Vec<CheckInTask> = sqlx::query_as(
        "SELECT name,source,answered,total FROM check_in_slots
         WHERE user_id=$1 AND starts_on <= $2 AND ends_before > $2 ORDER BY source,name,task_id",
    )
    .bind(auth.subject)
    .bind(date)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let answered = tasks.iter().map(|t| i64::from(t.answered)).sum();
    let total = tasks.iter().map(|t| i64::from(t.total)).sum();
    Ok(Json(CheckInDetail {
        day: CheckInDay::new(date, today, answered, total),
        tasks,
    }))
}
