use super::dto::LookupFeedbackCategory;
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath, ApiQuery, PaginationMeta, page_meta},
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupIssueStatus {
    Pending,
    InProgress,
    Verification,
    Resolved,
    Rejected,
}

impl LookupIssueStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Verification => "verification",
            Self::Resolved => "resolved",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub struct LookupIssueQuery {
    pub category: Option<LookupFeedbackCategory>,
    pub status: Option<LookupIssueStatus>,
    pub assignee_id: Option<Uuid>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupIssueUpdate {
    pub expected_revision: i64,
    pub status: LookupIssueStatus,
    pub reason: String,
    pub assignee_id: Option<Uuid>,
    pub publication_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct LookupIssue {
    pub id: Uuid,
    #[schema(value_type=LookupFeedbackCategory)]
    pub category: String,
    #[schema(value_type=LookupIssueStatus)]
    pub status: String,
    pub revision: i64,
    pub term: Option<String>,
    pub headword: Option<String>,
    pub entry_id: Option<Uuid>,
    pub publication_id: Option<Uuid>,
    pub resolution_publication_id: Option<Uuid>,
    pub verified_at: Option<DateTime<Utc>>,
    pub target_id: Option<Uuid>,
    pub assignee_id: Option<Uuid>,
    pub reason: Option<String>,
    pub report_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupIssuePage {
    pub items: Vec<LookupIssue>,
    pub pagination: PaginationMeta,
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/lookup-issues", tag="admin-lexicon-next",
    security(("bearer_auth"=[])), params(LookupIssueQuery),
    responses((status=200, body=LookupIssuePage), (status=400), (status=401), (status=403)))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<LookupIssueQuery>,
) -> Result<Json<LookupIssuePage>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    let page = query.page.unwrap_or(1);
    let size = query.page_size.unwrap_or(20);
    if page == 0 || !(1..=100).contains(&size) {
        return Err(AppError::bad_request(
            ErrorCode::InvalidQuery,
            "invalid pagination",
        ));
    }
    let category = query.category.map(LookupFeedbackCategory::as_str);
    let status = query.status.map(LookupIssueStatus::as_str);
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon_next.lookup_issues i WHERE ($1::text IS NULL OR i.category=$1) AND ($2::text IS NULL OR i.status=$2) AND ($3::uuid IS NULL OR i.assignee_id=$3)")
        .bind(category).bind(status).bind(query.assignee_id).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    let items = sqlx::query_as::<_, LookupIssue>(
        "SELECT i.id,i.category,i.status,i.revision,i.term,i.headword,i.entry_id,i.publication_id,i.resolution_publication_id,i.verified_at,i.target_id,i.assignee_id,i.reason,\
         (SELECT count(DISTINCT (r.user_id,timezone('UTC',r.created_at)::date)) FROM lexicon_next.lookup_feedback_receipts r WHERE r.issue_id=i.id) AS report_count,i.created_at,i.updated_at \
         FROM lexicon_next.lookup_issues i WHERE ($1::text IS NULL OR i.category=$1) AND ($2::text IS NULL OR i.status=$2) AND ($3::uuid IS NULL OR i.assignee_id=$3) ORDER BY i.updated_at DESC,i.id LIMIT $4 OFFSET $5")
        .bind(category).bind(status).bind(query.assignee_id)
        .bind(i64::from(size)).bind(i64::from(page-1)*i64::from(size))
        .fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(LookupIssuePage {
        items,
        pagination: page_meta(page, size, total),
    }))
}

#[utoipa::path(patch, path="/api/v1/admin/lexicon-next/lookup-issues/{id}", tag="admin-lexicon-next",
    security(("bearer_auth"=[])), params(("id"=Uuid,Path)), request_body=LookupIssueUpdate,
    responses((status=200, body=LookupIssue), (status=400), (status=401), (status=403), (status=404), (status=409)))]
pub async fn update(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<LookupIssueUpdate>,
) -> Result<Json<LookupIssue>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.edit")?;
    let reason = input.reason.trim();
    if input.expected_revision < 1
        || reason.is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Err(AppError::bad_request(
            ErrorCode::InvalidQuery,
            "invalid update",
        ));
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.edit").await?;
    permissions::lock(&mut tx, auth.subject)
        .await?
        .require("words.access")?;
    let current: Option<(i64, Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT revision,entry_id,term FROM lexicon_next.lookup_issues WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let (revision, entry_id, term) = current.ok_or_else(|| AppError::not_found("问题单不存在"))?;
    if revision != input.expected_revision {
        return Err(AppError::conflict(
            ErrorCode::DictionaryFeedbackConflict,
            Some("expected_revision"),
            "问题单已更新",
        ));
    }
    if let Some(assignee_id) = input.assignee_id {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM admins WHERE id=$1 AND status='active')")
                .bind(assignee_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        if !exists {
            return Err(AppError::bad_request(
                ErrorCode::InvalidQuery,
                "处理人不存在",
            ));
        }
    }
    if matches!(input.status, LookupIssueStatus::Resolved) {
        let publication_id = input.publication_id.ok_or_else(|| {
            AppError::bad_request(ErrorCode::InvalidQuery, "解决时需要当前发布版本")
        })?;
        let visible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM lexicon_next.dictionary_publications p WHERE p.publication_id=$1 AND \
             ($2::uuid IS NULL OR p.entry_id=$2) AND ($3::text IS NULL OR \
             lexicon_next.headword_key(p.snapshot#>>'{draft,headword}')=lexicon_next.headword_key($3) OR EXISTS \
             (SELECT FROM learning_source.next_surfaces s WHERE s.publication_id=p.publication_id AND s.surface=lexicon_next.headword_key($3))))")
            .bind(publication_id).bind(entry_id).bind(term).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
        if !visible {
            return Err(AppError::bad_request(
                ErrorCode::InvalidQuery,
                "发布版本不可回查",
            ));
        }
    }
    sqlx::query("UPDATE lexicon_next.lookup_issues SET status=$2,reason=$3,assignee_id=COALESCE($4,assignee_id),\
        resolution_publication_id=CASE WHEN $2='resolved' THEN $5 ELSE NULL END,\
        verified_at=CASE WHEN $2='resolved' THEN now() ELSE NULL END,revision=revision+1,updated_at=now() WHERE id=$1")
        .bind(id).bind(input.status.as_str()).bind(reason).bind(input.assignee_id).bind(input.publication_id)
        .execute(&mut *tx).await.map_err(AppError::internal)?;
    let issue = sqlx::query_as::<_, LookupIssue>("SELECT i.id,i.category,i.status,i.revision,i.term,i.headword,i.entry_id,i.publication_id,i.resolution_publication_id,i.verified_at,i.target_id,i.assignee_id,i.reason,\
         (SELECT count(DISTINCT (r.user_id,timezone('UTC',r.created_at)::date)) FROM lexicon_next.lookup_feedback_receipts r WHERE r.issue_id=i.id) AS report_count,i.created_at,i.updated_at \
         FROM lexicon_next.lookup_issues i WHERE i.id=$1")
        .bind(id).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(issue))
}
