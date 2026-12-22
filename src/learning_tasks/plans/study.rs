//! Student-facing summaries. Opening a board never fetches a question or starts a run.
use super::{handler::plan_filter, queries, *};
use crate::{
    api::{ApiPath, ApiQuery, PaginationMeta, page_meta},
    state::AppState,
    teacher_classes::{handler::assignment_v2, model::ClassWork, practice},
};
use axum::{
    Json,
    extract::{FromRequestParts, State},
    http::{HeaderMap, request::Parts},
};
use serde::{Deserialize, Serialize};
use std::{cmp::Reverse, collections::HashMap};
use utoipa::{IntoParams, ToSchema};

#[derive(Serialize, ToSchema, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum StudyAction {
    Resume,
    Start,
    Review,
    Record,
    Details,
    Wait,
    Unavailable,
}
#[derive(Serialize, ToSchema, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum StudySource {
    Personal,
    Class,
    Practice,
}
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StudyUnit {
    Question,
    Meaning,
    Skill,
    Word,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StudyTask {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    assignment_version: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    invalid_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    shortfall: Option<i64>,
    id: Uuid,
    name: String,
    source: StudySource,
    kind: String,
    status: String,
    action: StudyAction,
    revision: i64,
    legacy: bool,
    #[schema(required = true)]
    run_id: Option<Uuid>,
    value: i64,
    total: i64,
    unit: StudyUnit,
    class_names: Vec<String>,
    #[schema(required = true)]
    end_date: Option<NaiveDate>,
    #[schema(required = true)]
    next_review_day: Option<NaiveDate>,
    blocked: bool,
}
#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct StudyToday {
    total: i64,
    completed: i64,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StudyOverview {
    business_day: NaiveDate,
    server_time: DateTime<Utc>,
    next_day_at: DateTime<Utc>,
    today: StudyToday,
    #[schema(required = true)]
    featured: Option<StudyTask>,
    upcoming: Vec<StudyTask>,
    upcoming_total: usize,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StudyTaskPage {
    items: Vec<StudyTask>,
    pagination: PaginationMeta,
}

#[derive(Deserialize, ToSchema, Default, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum StudyFilter {
    #[default]
    All,
    Personal,
    Class,
}
#[derive(Deserialize, ToSchema, Default, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum StudyView {
    #[default]
    Current,
    Pending,
    History,
}
#[derive(Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub struct StudyQuery {
    source: Option<StudyFilter>,
    view: Option<StudyView>,
    page: Option<u32>,
    page_size: Option<u32>,
}

struct Candidate {
    item: StudyTask,
    last: Option<DateTime<Utc>>,
    created: DateTime<Utc>,
}
impl Candidate {
    fn priority(&self, day: NaiveDate) -> u8 {
        let t = &self.item;
        match t.action {
            StudyAction::Resume => 0,
            StudyAction::Start | StudyAction::Review
                if t.source == StudySource::Class && t.end_date == Some(day) =>
            {
                1
            }
            StudyAction::Start | StudyAction::Review if t.kind == "daily" => 2,
            StudyAction::Review => 3,
            StudyAction::Start => 4,
            _ => 5,
        }
    }
    fn personal(p: &LearningPlan, direct: bool, last: Option<DateTime<Utc>>) -> Self {
        let r = p.current_run.as_ref();
        let daily = p.task.task_type == LearningTaskType::Daily;
        let legacy = p.mode == "legacy_v1";
        let active = r.is_some_and(|r| r.state == LearningRunState::Active);
        let completed = r.is_some_and(|r| r.state == LearningRunState::Completed);
        let archived = p.task.state == LearningTaskState::Archived;
        let action = if !archived && p.can_start && active {
            StudyAction::Resume
        } else if !archived && !direct && p.can_start {
            if p.mastery.as_ref().is_some_and(|m| m.due_count > 0) {
                StudyAction::Review
            } else {
                StudyAction::Start
            }
        } else if p.status == "review_waiting" {
            StudyAction::Wait
        } else if completed {
            StudyAction::Record
        } else if p.status == "source_blocked" {
            StudyAction::Unavailable
        } else {
            StudyAction::Details
        };
        let c = p.current_cycle.as_ref();
        let (value, total, unit) = if let Some(c) = c.filter(|_| !daily) {
            (
                c.covered_count,
                i64::from(c.total_count),
                if p.mode == "adaptive_v1" {
                    StudyUnit::Word
                } else if p.mode == crate::learning_tasks::skills::MODE {
                    StudyUnit::Skill
                } else if p.mastery.is_some() {
                    StudyUnit::Meaning
                } else {
                    StudyUnit::Question
                },
            )
        } else if let Some(r) = r {
            (
                r.answered_count,
                i64::from(r.target_count),
                StudyUnit::Question,
            )
        } else {
            (0, p.today_available_count, StudyUnit::Question)
        };
        Self {
            last: last.or_else(|| r.map(|r| r.started_at)),
            created: p.task.created_at,
            item: StudyTask {
                assignment_version: None,
                invalid_count: None,
                shortfall: None,
                id: p.task.id,
                name: p.task.name.clone(),
                source: if direct {
                    StudySource::Practice
                } else {
                    StudySource::Personal
                },
                kind: if daily { "daily" } else { "longterm" }.into(),
                action,
                status: p.status.clone(),
                revision: p.task.revision,
                legacy,
                run_id: r.map(|r| r.id),
                value,
                total,
                unit,
                class_names: vec![],
                end_date: p.schedule.as_ref().map(|s| s.end_date),
                next_review_day: p.mastery.as_ref().and_then(|m| m.next_review_day),
                blocked: c.is_some_and(|c| c.blocked_count > 0),
            },
        }
    }
    fn class(
        w: ClassWork,
        created: DateTime<Utc>,
        last: Option<DateTime<Utc>>,
        day: NaiveDate,
    ) -> Self {
        let daily = w.kind == "daily"
            && !matches!(
                w.status.as_str(),
                "completed" | "expired" | "partial" | "ended"
            );
        let (value, total) = if daily {
            (w.today_answered, w.today_total)
        } else {
            (w.progress.covered, w.progress.total)
        };
        let action = match w.status.as_str() {
            "ready" if w.progress.total > 0 => {
                if value > 0 || last.is_some_and(|at| !daily || business_window(at).0 == day) {
                    StudyAction::Resume
                } else {
                    StudyAction::Start
                }
            }
            "paused" | "empty" => StudyAction::Unavailable,
            _ => StudyAction::Details,
        };
        Self {
            last,
            created,
            item: StudyTask {
                assignment_version: w.assignment_version,
                invalid_count: w.invalid_count,
                shortfall: w.shortfall,
                id: w.id,
                name: w.name,
                source: StudySource::Class,
                kind: w.kind,
                status: w.status,
                action,
                revision: w.revision,
                legacy: false,
                run_id: None,
                value,
                total,
                unit: StudyUnit::Question,
                class_names: w.class_names,
                end_date: w.end_date,
                next_review_day: None,
                blocked: w.blocked,
            },
        }
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct Activity {
    pub(super) id: Uuid,
    created_at: DateTime<Utc>,
    last_at: Option<DateTime<Utc>>,
    pub(super) direct: bool,
}

// Batch eligibility depends on when the request arrived. Authentication
// may wait for a database connection while another reader starts the batch.
pub struct BoardRequest {
    auth: AuthUser,
    requested: std::time::Instant,
}

impl FromRequestParts<AppState> for BoardRequest {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let requested = std::time::Instant::now();
        let auth = AuthUser::from_request_parts(parts, state).await?;
        Ok(Self { auth, requested })
    }
}

async fn candidates(
    state: &AppState,
    request: &BoardRequest,
    headers: &HeaderMap,
    source: StudyFilter,
    view: StudyView,
    overview: bool,
) -> Result<(DateTime<Utc>, StudyToday, Vec<StudyTask>), AppError> {
    let auth = &request.auth;
    let mut tx = state
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(AppError::internal)?;
    learner(&mut tx, auth).await?;
    let at = now(&mut tx).await?;
    let day = business_window(at).0;
    let v2 = assignment_v2(headers);
    let today = sqlx::query_as(
        "SELECT count(*) total, count(*) FILTER(WHERE answered=total) completed
           FROM check_in_slots s WHERE user_id=$1 AND starts_on<=$2 AND ends_before>$2
           AND ($3 OR s.source<>'class' OR NOT EXISTS(
             SELECT FROM class_works w JOIN class_tasks t ON t.id=w.task_id
             WHERE w.id=s.task_id AND t.assignment_version=2))",
    )
    .bind(auth.subject)
    .bind(day)
    .bind(v2)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let mut entries = vec![];
    let history = view == StudyView::History;
    if source != StudyFilter::Personal
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM class_works WHERE student_id=$1)",
        )
        .bind(auth.subject)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?
    {
        let ids =
            practice::task_ids_by_history(&mut tx, auth.subject, "", day, history, v2).await?;
        let works = practice::load(
            &mut tx,
            auth.subject,
            practice::WorkScope::Filtered { ids: &ids, day },
            "",
            ids.len() as i64,
            0,
        )
        .await?;
        let meta = sqlx::query_as::<_,Activity>(
            "SELECT w.id,w.created_at,false AS direct,
               GREATEST(w.started_at,(SELECT max(a.accepted_at) FROM class_answers a WHERE a.work_id=w.id)) last_at
            FROM class_works w WHERE w.student_id=$1 AND w.id=ANY($2)",
        )
        .bind(auth.subject).bind(&ids).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
        let by_id: HashMap<_, _> = meta.into_iter().map(|m| (m.id, m)).collect();
        for work in works {
            let m = &by_id[&work.id];
            entries.push(Candidate::class(work, m.created_at, m.last_at, day));
        }
    }
    let meta = if source == StudyFilter::Class {
        vec![]
    } else {
        // Direct practice can only win the single resume slot. Order those
        // candidates like the final sort, before reading any question snapshots.
        sqlx::query_as::<_, Activity>(
            "SELECT t.id,t.created_at,t.direct_practice_key IS NOT NULL AS direct,
                    GREATEST(r.started_at,(SELECT max(a.accepted_at) FROM learning_answers a WHERE a.run_id=r.id)) last_at
             FROM learning_tasks t
             LEFT JOIN LATERAL (
                 SELECT id,started_at,state,expires_at FROM learning_runs
                 WHERE task_id=t.id AND user_id=t.user_id ORDER BY started_at DESC,id DESC LIMIT 1
             ) r ON true
             WHERE t.user_id=$1 AND t.state=$2 AND NOT EXISTS(SELECT FROM starter_plans sp WHERE sp.task_id=t.id) AND (t.direct_practice_key IS NULL OR
                 ($3 AND r.state='active' AND (r.expires_at IS NULL OR r.expires_at>$4)))
             ORDER BY last_at DESC NULLS LAST,t.end_date ASC NULLS LAST,t.created_at DESC,t.id",
        )
        .bind(auth.subject)
        .bind(if history { LearningTaskState::Archived } else { LearningTaskState::Active })
        .bind(overview)
        .bind(at)
        .fetch_all(&mut *tx).await.map_err(AppError::internal)?
    };
    let visible = if meta.is_empty() {
        vec![]
    } else {
        queries::page_rows(
            &mut tx,
            auth,
            if history {
                LearningTaskState::Archived
            } else {
                LearningTaskState::Active
            },
            1,
            u32::MAX,
            &plan_filter(headers),
            overview,
        )
        .await?
    };
    tx.commit().await.map_err(AppError::internal)?;
    if !visible.is_empty() {
        let plans =
            queries::board_plans(state, auth, visible, history, &meta, day, request.requested)
                .await?;
        let by_id: HashMap<_, _> = meta.into_iter().map(|m| (m.id, m)).collect();
        for p in plans {
            let Some(m) = by_id.get(&p.task.id) else {
                continue;
            };
            if p.business_day != day {
                return Err(conflict("学习日期已变化，请刷新"));
            }
            let entry = Candidate::personal(&p, m.direct, m.last_at);
            if !m.direct || entry.item.action == StudyAction::Resume {
                entries.push(entry);
            }
        }
    }
    if view == StudyView::Pending {
        entries.retain(|e| e.priority(day) < 5);
    }
    entries.sort_by_key(|e| {
        (
            e.priority(day),
            Reverse(e.last),
            e.item.end_date.unwrap_or(NaiveDate::MAX),
            Reverse(e.created),
            e.item.id,
        )
    });
    Ok((at, today, entries.into_iter().map(|c| c.item).collect()))
}

#[utoipa::path(get,path="/api/v1/me/study-overview",tag="learning_plans",security(("bearer_auth"=[])),responses((status=200,body=StudyOverview),(status=401),(status=403),(status=409)))]
pub async fn overview(
    State(state): State<AppState>,
    request: BoardRequest,
    headers: HeaderMap,
) -> Result<Json<StudyOverview>, AppError> {
    let (server_time, today, items) = candidates(
        &state,
        &request,
        &headers,
        StudyFilter::All,
        StudyView::Pending,
        true,
    )
    .await?;
    let (business_day, _, next_day_at) = business_window(server_time);
    let mut rows = items.into_iter();
    let featured = rows.next();
    let pending = rows
        .filter(|r| r.source != StudySource::Practice)
        .collect::<Vec<_>>();
    Ok(Json(StudyOverview {
        business_day,
        server_time,
        next_day_at,
        today,
        featured,
        upcoming_total: pending.len(),
        upcoming: pending.into_iter().take(3).collect(),
    }))
}
#[utoipa::path(get,path="/api/v1/me/study-tasks",tag="learning_plans",params(StudyQuery),security(("bearer_auth"=[])),responses((status=200,body=StudyTaskPage),(status=400),(status=401),(status=403),(status=409)))]
pub async fn tasks(
    State(state): State<AppState>,
    request: BoardRequest,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<StudyQuery>,
) -> Result<Json<StudyTaskPage>, AppError> {
    let (p, s) = page(&LearningPageQuery {
        page: q.page,
        page_size: Some(q.page_size.unwrap_or(12)),
        state: None,
    })?;
    let (_, _, rows) = candidates(
        &state,
        &request,
        &headers,
        q.source.unwrap_or_default(),
        q.view.unwrap_or_default(),
        false,
    )
    .await?;
    let pagination = page_meta(p, s, rows.len() as i64);
    Ok(Json(StudyTaskPage {
        pagination,
        items: rows
            .into_iter()
            .skip((p - 1) as usize * s as usize)
            .take(s as usize)
            .collect(),
    }))
}
#[utoipa::path(get,path="/api/v1/me/class-tasks/{id}",tag="teacher-classes",params(("id"=Uuid,Path)),security(("bearer_auth"=[])),responses((status=200,body=ClassWork),(status=401),(status=403),(status=404),(status=409)))]
pub async fn class_detail(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<ClassWork>, AppError> {
    let mut tx = state
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(AppError::internal)?;
    learner(&mut tx, &auth).await?;
    let work = practice::view(&mut tx, auth.subject, id).await?;
    if work.assignment_version == Some(2) && !assignment_v2(&headers) {
        return Err(conflict("请更新客户端后查看此作业"));
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(work))
}
