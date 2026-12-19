use super::*;
use crate::{
    admin::{AdminAuth, authorization::require_super_admin},
    api::{ApiJson, ApiPath},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use control::Command;

async fn operator(state: &AppState, auth: &AdminAuth, headers: &HeaderMap) -> Result<Uuid> {
    require_super_admin(state, auth).await?;
    let (_, scope) = crate::test_resources::scoped_write(state, headers, auth.subject)?;
    if scope.is_some() {
        return Err(AppError::forbidden(
            ErrorCode::Forbidden,
            "测试批次不能用于正式补音",
        ));
    }
    Ok(auth.subject)
}

async fn batches(state: &AppState, actor: Uuid, id: Option<Uuid>) -> Result<Vec<DictationBatch>> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let mut rows: Vec<DictationBatch> = sqlx::query_as(
        "SELECT b.*,s.*
         FROM (
             SELECT * FROM dictation_batches
             WHERE actor_id=$1 AND ($2::uuid IS NULL OR id=$2)
             ORDER BY created_at DESC LIMIT 100
         ) b CROSS JOIN LATERAL (
             SELECT count(*) total, count(DISTINCT entry_id) entry_count,
                    count(DISTINCT candidate->>'sentence_id') sentence_count,
                    count(sha256) generated, count(*) FILTER(WHERE accepted) accepted,
                    count(DISTINCT publication_id) published,
                    count(*) FILTER (WHERE EXISTS (
                        SELECT FROM learning_dictation_materials m
                        JOIN learning_source.next_entries n ON n.current_publication_id=m.publication_id
                        WHERE m.publication_id=dictation_batch_items.publication_id
                          AND n.id=dictation_batch_items.entry_id AND m.asset_id=dictation_batch_items.asset_id
                          AND m.sense_id=(candidate->>'sense_id')::uuid
                          AND m.sentence_id=(candidate->>'sentence_id')::uuid
                          AND m.accent=candidate->>'accent' AND m.enabled
                    )) imported
             FROM dictation_batch_items WHERE batch_id=b.id
         ) s
         ORDER BY b.created_at DESC",
    )
    .bind(actor)
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some(id) = id {
        let item = rows.first_mut().ok_or_else(missing)?;
        item.items = sqlx::query_as(
            "SELECT *,pin#>>'{voice,voice_id}' AS voice
             FROM dictation_batch_items
             WHERE batch_id=$1
             ORDER BY position",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(rows)
}
async fn detail(state: &AppState, actor: Uuid, id: Uuid) -> Result<Json<DictationBatch>> {
    batches(state, actor, Some(id))
        .await?
        .pop()
        .map(Json)
        .ok_or_else(missing)
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches",tag="admin-dictation-batches",security(("bearer_auth"=[])),request_body=CreateDictationBatch,
responses((status=201,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn create(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(input): ApiJson<CreateDictationBatch>,
) -> Result<(StatusCode, Json<DictationBatch>)> {
    let actor = operator(&state, &auth, &headers).await?;
    let id = control::create(&state, &auth, input).await?;
    Ok((StatusCode::CREATED, detail(&state, actor, id).await?))
}

#[utoipa::path(get,path="/api/v1/admin/dictation-batches",tag="admin-dictation-batches",security(("bearer_auth"=[])),
responses((status=200,body=Vec<DictationBatch>),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
) -> Result<Json<Vec<DictationBatch>>> {
    let actor = operator(&state, &auth, &headers).await?;
    Ok(Json(batches(&state, actor, None).await?))
}

#[utoipa::path(get,path="/api/v1/admin/dictation-batches/{id}",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn get(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches/{id}/preflight",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn preflight(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    control::command(&state, &auth, id, Command::Preflight).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches/{id}/approve",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=ApproveDictationBatch,
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn approve(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ApproveDictationBatch>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    control::command(&state, &auth, id, Command::Approve(input)).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches/{id}/pause",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn pause(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    control::command(&state, &auth, id, Command::Pause).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches/{id}/resume",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn resume(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    control::command(&state, &auth, id, Command::Resume).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches/{id}/revoke",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn revoke(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    control::command(&state, &auth, id, Command::Revoke).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(post,path="/api/v1/admin/dictation-batches/{id}/review",tag="admin-dictation-batches",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=ReviewDictationBatch,
responses((status=200,body=DictationBatch),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413)))]
pub async fn review(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ReviewDictationBatch>,
) -> Result<Json<DictationBatch>> {
    let actor = operator(&state, &auth, &headers).await?;
    control::command(&state, &auth, id, Command::Review(input)).await?;
    detail(&state, actor, id).await
}

#[utoipa::path(get,path="/api/v1/admin/dictation-bulk-approval",tag="admin-dictation-batches",security(("bearer_auth"=[])),
responses((status=200,body=DictationBulkPlan),(status=401),(status=403),(status=404),(status=409)))]
pub async fn bulk_plan(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
) -> Result<Json<DictationBulkPlan>> {
    operator(&state, &auth, &headers).await?;
    Ok(Json(bulk::plan(&state, &auth, None).await?))
}

#[utoipa::path(post,path="/api/v1/admin/dictation-bulk-approval",tag="admin-dictation-batches",security(("bearer_auth"=[])),request_body=ApproveDictationBatch,
responses((status=200,body=DictationBulkPlan),(status=400),(status=401),(status=403),(status=404),(status=409)))]
pub async fn bulk_approve(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(input): ApiJson<ApproveDictationBatch>,
) -> Result<Json<DictationBulkPlan>> {
    operator(&state, &auth, &headers).await?;
    Ok(Json(bulk::plan(&state, &auth, Some(input)).await?))
}
