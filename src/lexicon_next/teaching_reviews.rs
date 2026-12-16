use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath},
    error::{AppError, ErrorCode},
    state::AppState,
    test_resources,
};
use axum::{Json, extract::State, http::HeaderMap};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordTeachingReview {
    #[doc = "操作者用于安全重试的唯一请求标识"]
    pub request_id: Uuid,
    pub publication_id: Uuid,
    #[schema(minimum = 1)]
    pub publication_revision: i64,
    #[schema(minimum = 1)]
    pub lifecycle_revision: i64,
    #[doc = "回执中的教研人员，来源未注明时保留为空"]
    #[schema(min_length = 1, max_length = 200)]
    pub reviewer: Option<String>,
    #[doc = "回执中的决定时间，未注明时保留为空"]
    pub reviewed_at: Option<DateTime<Utc>>,
    #[schema(min_length = 1, max_length = 2000)]
    pub decision: String,
    #[doc = "人工核验的原始回执定位，需能核对该词、版本和决定"]
    #[schema(min_length = 1, max_length = 2048)]
    pub source_reference: String,
    #[schema(max_length = 200)]
    pub batch_reference: Option<String>,
    #[schema(max_length = 5000)]
    pub note: Option<String>,
}

#[derive(Serialize, sqlx::FromRow, ToSchema)]
pub struct TeachingReviewReceipt {
    pub id: Uuid,
    pub entry_id: Uuid,
    pub publication_id: Uuid,
    pub publication_revision: i64,
    pub lifecycle_revision: i64,
    pub reviewer: Option<String>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub decision: String,
    pub source_reference: String,
    pub batch_reference: Option<String>,
    pub note: Option<String>,
    pub recorded_by_admin_id: Uuid,
    pub request_id: Uuid,
    pub recorded_at: DateTime<Utc>,
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && !value.contains('\0') && value.chars().count() <= max
}

fn normalize_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn validate(input: &RecordTeachingReview) -> Result<(), AppError> {
    if input.request_id.is_nil()
        || input.publication_id.is_nil()
        || input.publication_revision < 1
        || input.lifecycle_revision < 1
        || input
            .reviewer
            .as_deref()
            .is_some_and(|value| !valid_text(value, 200))
        || !valid_text(&input.decision, 2000)
        || !valid_text(&input.source_reference, 2048)
        || input
            .batch_reference
            .as_deref()
            .is_some_and(|value| !valid_text(value, 200))
        || input
            .note
            .as_deref()
            .is_some_and(|value| !valid_text(value, 5000))
    {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "教学复核回执字段无效",
        ));
    }
    Ok(())
}

fn conflict(code: ErrorCode, message: &'static str) -> AppError {
    AppError::conflict(code, None, message)
}

async fn receipt(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<TeachingReviewReceipt, AppError> {
    sqlx::query_as("SELECT id,entry_id,publication_id,publication_revision,lifecycle_revision,reviewer,reviewed_at,decision,source_reference,batch_reference,note,recorded_by_admin_id,request_id,recorded_at FROM lexicon_next.teaching_review_receipts WHERE id=$1")
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/entries/{id}/teaching-review-receipts", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("id"=Uuid,Path)), responses((status=200,body=Vec<TeachingReviewReceipt>),(status=400),(status=401),(status=403),(status=404)))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<Vec<TeachingReviewReceipt>>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("words.access")?;
    access.require("words.review_assessment")?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM lexicon_next.entries e WHERE e.id=$1 AND NOT EXISTS(SELECT 1 FROM private_practice.copies c WHERE c.entry_id=e.id))")
        .bind(id).fetch_one(&state.pool).await.map_err(AppError::internal)?;
    if !exists {
        return Err(AppError::not_found("词条不存在"));
    }
    let rows = sqlx::query_as("SELECT id,entry_id,publication_id,publication_revision,lifecycle_revision,reviewer,reviewed_at,decision,source_reference,batch_reference,note,recorded_by_admin_id,request_id,recorded_at FROM lexicon_next.teaching_review_receipts WHERE entry_id=$1 ORDER BY recorded_at,id")
        .bind(id).fetch_all(&state.pool).await.map_err(AppError::internal)?;
    Ok(Json(rows))
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/teaching-review-receipts", tag="admin-lexicon-next", description="录入由操作者预先核验的逐词教研决定。接口保存回执定位，不能验证外部来源的真实性，也不改变题源资格。", security(("bearer_auth"=[])), params(("id"=Uuid,Path),("X-TSZ-Test-Run"=Option<String>,Header)), request_body=RecordTeachingReview, responses((status=200,body=TeachingReviewReceipt),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub async fn record(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<RecordTeachingReview>,
) -> Result<Json<TeachingReviewReceipt>, AppError> {
    input.reviewer = normalize_optional_text(input.reviewer);
    input.decision = input.decision.trim().to_owned();
    input.source_reference = input.source_reference.trim().to_owned();
    input.batch_reference = normalize_optional_text(input.batch_reference);
    input.note = normalize_optional_text(input.note);
    validate(&input)?;
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let request = serde_json::json!({"entry_id":id,"receipt":input});
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.review_assessment").await?;
    permissions::lock(&mut tx, auth.subject)
        .await?
        .require("words.access")?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_registered_run(&mut tx, auth.subject, run).await?;
    }
    let registered = test_resources::entry_run(&mut tx, id).await?;
    test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
    let key = format!(
        "lexicon.teaching_review:{}:{}",
        auth.subject, input.request_id
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let previous: Option<(Uuid, serde_json::Value)> = sqlx::query_as("SELECT id,request FROM lexicon_next.teaching_review_receipts WHERE recorded_by_admin_id=$1 AND request_id=$2")
        .bind(auth.subject).bind(input.request_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    if let Some((receipt_id, previous_request)) = previous {
        if previous_request != request {
            return Err(conflict(
                ErrorCode::IdempotencyConflict,
                "请求标识已用于其他回执",
            ));
        }
        let saved = receipt(&mut tx, receipt_id).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(Json(saved));
    }
    sqlx::query_scalar::<_, Uuid>(
        "SELECT e.id FROM lexicon_next.entries e WHERE e.id=$1 FOR UPDATE OF e",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("词条不存在"))?;
    let current: Option<(String,i64,Option<Uuid>,Option<i64>)> = sqlx::query_as("SELECT e.status,e.lifecycle_revision,p.id,p.revision FROM lexicon_next.entries e LEFT JOIN LATERAL (SELECT id,revision FROM lexicon_next.publications WHERE entry_id=e.id ORDER BY lifecycle_revision DESC LIMIT 1) p ON true WHERE e.id=$1 AND NOT EXISTS(SELECT 1 FROM private_practice.copies c WHERE c.entry_id=e.id)")
        .bind(id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    let (status, lifecycle, publication, revision) =
        current.ok_or_else(|| AppError::not_found("词条不存在"))?;
    if status != "published"
        || lifecycle != input.lifecycle_revision
        || publication != Some(input.publication_id)
        || revision != Some(input.publication_revision)
    {
        return Err(conflict(
            ErrorCode::RevisionConflict,
            "当前发布版本或生命周期已变化",
        ));
    }
    let duplicate: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM lexicon_next.teaching_review_receipts WHERE entry_id=$1 AND publication_id=$2 AND lifecycle_revision=$3 AND source_reference=$4)")
        .bind(id).bind(input.publication_id).bind(input.lifecycle_revision).bind(&input.source_reference).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    if duplicate {
        return Err(conflict(
            ErrorCode::IdempotencyConflict,
            "该词条已录入此回执定位",
        ));
    }
    let receipt_id = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon_next.teaching_review_receipts(id,entry_id,publication_id,publication_revision,lifecycle_revision,reviewer,reviewed_at,decision,source_reference,source_digest,batch_reference,note,recorded_by_admin_id,request_id,request) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,sha256(convert_to($9,'UTF8')),$10,$11,$12,$13,$14)")
        .bind(receipt_id).bind(id).bind(input.publication_id).bind(input.publication_revision).bind(input.lifecycle_revision)
        .bind(&input.reviewer).bind(input.reviewed_at).bind(&input.decision).bind(&input.source_reference)
        .bind(&input.batch_reference).bind(&input.note).bind(auth.subject).bind(input.request_id).bind(request)
        .execute(&mut *tx).await.map_err(AppError::internal)?;
    permissions::service::audit(&mut tx, auth.subject, input.request_id, "lexicon.teaching_review.record", "teaching_review_receipt", receipt_id, serde_json::json!({"entry_id":id,"publication_id":input.publication_id,"publication_revision":input.publication_revision,"lifecycle_revision":input.lifecycle_revision})).await?;
    let saved = receipt(&mut tx, receipt_id).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(saved))
}
