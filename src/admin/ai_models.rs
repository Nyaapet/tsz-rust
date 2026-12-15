//! Super-admin access to Agent model probes and selection.
use axum::{
    Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    admin::{AdminAuth, authorization::require_super_admin},
    api::ApiJson,
    error::{AppError, ErrorCode},
    state::AppState,
};

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiModelSource {
    Direct,
    Chatgpt,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiModelSelection {
    pub source: AiModelSource,
    pub provider_id: String,
    pub model_id: String,
}

fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "模型服务暂时不可用，请稍后重试",
    )
}
fn invalid() -> AppError {
    AppError::bad_request(ErrorCode::InvalidRequestBody, "所选模型不可用，请重新选择")
}
fn no_store(value: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiProbeStatus {
    Unverified,
    Checking,
    Available,
    Unavailable,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiProbeState {
    Idle,
    Running,
    Completed,
    Interrupted,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiProbeError {
    Disabled,
    NotConfigured,
    Timeout,
    RequestFailed,
    InvalidResponse,
    Interrupted,
    RuntimeFailed,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiModelProbe {
    pub source: AiModelSource,
    pub provider_id: String,
    pub model_id: String,
    pub name: String,
    pub enabled: bool,
    pub status: AiProbeStatus,
    pub checked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub duration_ms: Option<f64>,
    pub http_status: Option<u16>,
    pub error: Option<AiProbeError>,
    pub cost: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiModelProbeReport {
    pub batch_id: Option<uuid::Uuid>,
    pub state: AiProbeState,
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
    pub models: Vec<AiModelProbe>,
}

async fn probe_request(state: &AppState, start: bool) -> Result<Response, AppError> {
    let config = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    let mut response = config
        .client
        .request(
            if start { Method::POST } else { Method::GET },
            format!("{}/v1/model-probes", config.base_url),
        )
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(&config.outbound_token)
        .send()
        .await
        .map_err(|_| unavailable())?;
    let expected = if start {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    if response.status() != expected {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 2_000_000 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    let report: AiModelProbeReport = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    Ok((
        expected,
        [(header::CACHE_CONTROL, "no-store")],
        Json(report),
    )
        .into_response())
}

#[utoipa::path(get, path="/api/v1/admin/ai-models/probes", tag="admin", security(("bearer_auth"=[])),
 responses((status=200,body=AiModelProbeReport),(status=401,description="会话失效"),(status=403,description="仅超管"),(status=503,description="探针服务不可用")))]
pub async fn probe_report(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    probe_request(&state, false).await
}

#[utoipa::path(post, path="/api/v1/admin/ai-models/probes", tag="admin", security(("bearer_auth"=[])),
 responses((status=202,body=AiModelProbeReport),(status=401,description="会话失效"),(status=403,description="仅超管"),(status=503,description="探针服务不可用")))]
pub async fn start_probes(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    probe_request(&state, true).await
}

async fn selection(state: &AppState, body: Option<AiModelSelection>) -> Result<Response, AppError> {
    let config = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    let url = format!("{}/v1/model-selection", config.base_url);
    let mut request = config
        .client
        .request(
            if body.is_some() {
                Method::PUT
            } else {
                Method::GET
            },
            url,
        )
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(&config.outbound_token);
    if let Some(body) = body {
        request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&body).map_err(|_| invalid())?);
    }
    let mut response = request.send().await.map_err(|_| unavailable())?;
    if response.status() == StatusCode::UNPROCESSABLE_ENTITY {
        return Err(invalid());
    }
    if response.status() != StatusCode::OK {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 8192 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: AiModelSelection = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    Ok(no_store(value))
}

#[utoipa::path(get, path="/api/v1/admin/ai-models/model", tag="admin", security(("bearer_auth"=[])),
    responses((status=200,body=AiModelSelection),(status=401,description="会话失效"),(status=403,description="仅超管"),(status=503,description="Agent 不可用")))]
pub async fn current_model(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    selection(&state, None).await
}

#[utoipa::path(
    put,
    path = "/api/v1/admin/ai-models/model",
    tag = "admin",
    security(("bearer_auth" = [])),
    request_body = AiModelSelection,
    responses(
        (status = 200, body = AiModelSelection),
        (status = 400, description = "JSON 语法错误或模型不可用"),
        (status = 401, description = "会话失效"),
        (status = 403, description = "仅超管"),
        (status = 413, description = "请求体过大"),
        (status = 422, description = "模型来源或请求字段无效"),
        (status = 503, description = "Agent 不可用"),
    )
)]
pub async fn select_model(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(body): ApiJson<AiModelSelection>,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    selection(&state, Some(body)).await
}
