//! Compatibility endpoint for Admin versions that still display an assessment status.
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath},
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextAssessmentState {
    #[schema(required)]
    pub publication_id: Option<Uuid>,
    pub lifecycle_revision: i64,
    pub version: i64,
    pub approved: bool,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewNextPublication {
    pub publication_id: Uuid,
    pub lifecycle_revision: i64,
    pub expected_version: i64,
    pub approved: bool,
}

async fn status(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<NextAssessmentState, AppError> {
    let row: Option<(Option<Uuid>, i64, i64, bool)> = sqlx::query_as(
        "SELECT p.id, e.lifecycle_revision, coalesce(r.version, 0), coalesce(s.teaching_eligible, false)
         FROM lexicon_next.entries e
         LEFT JOIN LATERAL (SELECT id FROM lexicon_next.publications WHERE entry_id=e.id ORDER BY lifecycle_revision DESC LIMIT 1) p ON true
         LEFT JOIN LATERAL (SELECT version FROM learning_source.reviews WHERE entry_id=e.id ORDER BY version DESC LIMIT 1) r ON true
         LEFT JOIN learning_source.next_entries s ON s.id=e.id
         WHERE e.id=$1 AND NOT EXISTS(SELECT FROM private_practice.copies c WHERE c.entry_id=e.id)",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let (publication_id, lifecycle_revision, version, approved) =
        row.ok_or_else(|| AppError::not_found("词条不存在"))?;
    Ok(NextAssessmentState {
        publication_id,
        lifecycle_revision,
        version,
        approved,
    })
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/entries/{id}/assessment",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),responses((status=200,body=NextAssessmentState),(status=403),(status=404)))]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<NextAssessmentState>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    Ok(Json(status(&mut tx, id).await?))
}

#[utoipa::path(put,path="/api/v1/admin/lexicon-next/entries/{id}/assessment",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=ReviewNextPublication,responses((status=200,body=NextAssessmentState),(status=403),(status=404),(status=409),(status=422)))]
pub async fn decide(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ReviewNextPublication>,
) -> Result<Json<NextAssessmentState>, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.review_assessment").await?;
    super::repository::lock_list_writers(&mut tx).await?;
    let current = status(&mut tx, id).await?;
    // An older client may replay an approval, but publication owns eligibility.
    if current.approved
        && input.approved
        && current.publication_id == Some(input.publication_id)
        && current.lifecycle_revision == input.lifecycle_revision
        && current.version == input.expected_version
    {
        super::learning_publication::project_current(&mut tx, id).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(Json(current));
    }
    Err(AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "题源资格随词条发布状态更新，请刷新页面",
    ))
}
