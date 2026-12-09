//! Super-admin-only projection of the Agent's model call ledger.
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    admin::{AdminAuth, authorization::require_super_admin},
    api::ApiQuery,
    error::{AppError, ErrorCode},
    state::AppState,
};

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct AiLedgerQuery {
    #[param(minimum = 1, maximum = 1_000_000)]
    pub page: Option<u32>,
    #[param(minimum = 1, maximum = 100)]
    pub page_size: Option<u32>,
    pub run_id: Option<Uuid>,
    pub purpose: Option<AiCallPurpose>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiCallPurpose {
    QuestionGeneration,
    Assistant,
    FormCandidates,
    ReferenceExtract,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiCallPhase {
    Generate,
    Review,
    Assistant,
    FormCandidates,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiCallOutcome {
    Response,
    Error,
    Cancelled,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCallMetrics {
    pub phase: AiCallPhase,
    pub outcome: AiCallOutcome,
    pub duration_ms: f64,
    #[schema(required = true)]
    pub cache_hit_tokens: Option<u64>,
    #[schema(required = true)]
    pub cache_miss_tokens: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiLedgerItem {
    pub call_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<AiCallPurpose>,
    #[schema(required = true)]
    pub run_id: Option<Uuid>,
    #[schema(required = true)]
    pub external_request_id: Option<Uuid>,
    pub model: String,
    pub created_at: DateTime<Utc>,
    #[schema(required = true)]
    pub input_tokens: Option<u64>,
    #[schema(required = true)]
    pub output_tokens: Option<u64>,
    #[schema(required = true)]
    pub cost: Option<String>,
    #[schema(required = true)]
    pub metrics: Option<AiCallMetrics>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiLedgerSummary {
    pub observed_calls: u64,
    pub usage_observed_calls: u64,
    pub cache_observed_calls: u64,
    #[schema(required = true)]
    pub input_tokens: Option<u64>,
    #[schema(required = true)]
    pub output_tokens: Option<u64>,
    #[schema(required = true)]
    pub cache_hit_tokens: Option<u64>,
    #[schema(required = true)]
    pub cache_miss_tokens: Option<u64>,
    #[schema(required = true)]
    pub cache_hit_rate: Option<f64>,
    #[schema(required = true)]
    pub total_duration_ms: Option<f64>,
    #[schema(required = true)]
    pub average_duration_ms: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiLedgerPage {
    pub items: Vec<AiLedgerItem>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub summary: AiLedgerSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose_filter_supported: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub enum AiCostCurrency {
    #[serde(rename = "CNY")]
    Cny,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiPricingTariff {
    Peak,
    OffPeak,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub enum AiCostTimezone {
    #[serde(rename = "Asia/Shanghai")]
    Beijing,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiModelPricing {
    pub version: String,
    pub model: String,
    pub currency: AiCostCurrency,
    pub tariff: AiPricingTariff,
    pub quoted_at: DateTime<Utc>,
    pub input_hit_per_million: String,
    pub input_miss_per_million: String,
    pub output_per_million: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCallCost {
    pub call_id: Uuid,
    #[schema(required = true)]
    pub estimated_cost_cny: Option<String>,
    #[schema(required = true)]
    pub pricing: Option<AiModelPricing>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCostTotals {
    #[schema(required = true)]
    pub estimated_cost_cny: Option<String>,
    pub total_calls: u64,
    pub priced_calls: u64,
    pub unknown_calls: u64,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCostPeriod {
    #[schema(required = true)]
    pub estimated_cost_cny: Option<String>,
    pub total_calls: u64,
    pub priced_calls: u64,
    pub unknown_calls: u64,
    #[schema(required = true)]
    pub start: Option<DateTime<Utc>>,
    pub end: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiPurposeCosts {
    pub purpose: AiCallPurpose,
    pub total: AiCostTotals,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCostOverview {
    pub generated_at: DateTime<Utc>,
    pub timezone: AiCostTimezone,
    pub currency: AiCostCurrency,
    pub pricing_version: String,
    pub pricing_valid_until: NaiveDate,
    pub total: AiCostPeriod,
    pub today: AiCostPeriod,
    pub week: AiCostPeriod,
    pub month: AiCostPeriod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_purpose: Option<Vec<AiPurposeCosts>>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCostLedgerPage {
    pub ledger: AiLedgerPage,
    pub costs: Vec<AiCallCost>,
    pub cost_summary: AiCostTotals,
}

fn extended(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-ledger-version")
        .and_then(|v| v.to_str().ok())
        == Some("2")
}

fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "AI 账本暂时不可用，请稍后重试",
    )
}

#[utoipa::path(
    get, path = "/api/v1/admin/ai-ledger", tag = "admin", security(("bearer_auth" = [])),
    params(AiLedgerQuery),
    responses(
        (status = 200, description = "超管专属 AI 调用账本；汇总覆盖全部筛选结果", body = AiLedgerPage),
        (status = 400, description = "查询参数无效"),
        (status = 401, description = "会话失效"),
        (status = 403, description = "仅超管可访问"),
        (status = 503, description = "Agent 账本不可用")
    )
)]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<AiLedgerQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    let (page, page_size) = pagination(&query)?;
    let bytes = read_agent(&state, "/v1/model-calls", Some(&query), extended(&headers)).await?;
    let mut result: AiLedgerPage = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if !extended(&headers) {
        result.purpose_filter_supported = None;
    }
    if result.page != page
        || result.page_size != page_size
        || result.items.len() > page_size as usize
    {
        return Err(unavailable());
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

fn pagination(query: &AiLedgerQuery) -> Result<(u32, u32), AppError> {
    let page = query.page.unwrap_or(1);
    let page_size = query.page_size.unwrap_or(20);
    if !(1..=1_000_000).contains(&page) || !(1..=100).contains(&page_size) {
        return Err(AppError::bad_request(
            ErrorCode::InvalidQuery,
            "分页参数无效",
        ));
    }
    Ok((page, page_size))
}

async fn read_agent(
    state: &AppState,
    path: &str,
    query: Option<&AiLedgerQuery>,
    extended: bool,
) -> Result<Vec<u8>, AppError> {
    let config = state.vocabulary_agent.as_ref().ok_or_else(unavailable)?;
    let mut url =
        reqwest::Url::parse(&format!("{}{path}", config.base_url)).map_err(|_| unavailable())?;
    if let Some(query) = query {
        let (page, page_size) = pagination(query)?;
        let mut params = url.query_pairs_mut();
        params.append_pair("page", &page.to_string());
        params.append_pair("page_size", &page_size.to_string());
        if let Some(id) = query.run_id {
            params.append_pair("run_id", &id.to_string());
        }
        if extended && let Some(purpose) = query.purpose {
            let value = serde_json::to_value(purpose).map_err(|_| unavailable())?;
            params.append_pair("purpose", value.as_str().ok_or_else(unavailable)?);
        }
    }
    let mut response = config
        .client
        .get(url)
        .header("x-tsz-ledger-version", if extended { "2" } else { "1" })
        .bearer_auth(&config.outbound_token)
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 1_000_000 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[utoipa::path(get, path="/api/v1/admin/ai-ledger/costs", tag="admin", security(("bearer_auth"=[])),
    params(AiLedgerQuery), responses((status=200,description="超管预估费用账本",body=AiCostLedgerPage),
    (status=400,description="无效查询"),(status=401,description="会话失效"),(status=403,description="仅超管可访问"),(status=503,description="费用统计不可用")))]
pub async fn costs(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<AiLedgerQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    let (page, page_size) = pagination(&query)?;
    let bytes = read_agent(&state, "/v1/model-costs", Some(&query), extended(&headers)).await?;
    let mut result: AiCostLedgerPage = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if !extended(&headers) {
        result.ledger.purpose_filter_supported = None;
    }
    if result.ledger.page != page
        || result.ledger.page_size != page_size
        || result.ledger.items.len() > page_size as usize
    {
        return Err(unavailable());
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub enum DeepSeekBalanceCurrency {
    #[serde(rename = "CNY")]
    Cny,
    #[serde(rename = "USD")]
    Usd,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct DeepSeekBalanceInfo {
    currency: DeepSeekBalanceCurrency,
    #[schema(pattern = "^-?[0-9]+(\\.[0-9]+)?$")]
    total_balance: String,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct DeepSeekBalance {
    #[schema(min_items = 1)]
    balance_infos: Vec<DeepSeekBalanceInfo>,
}

#[utoipa::path(get, path="/api/v1/admin/ai-ledger/deepseek-balance", tag="admin", security(("bearer_auth"=[])),
    responses((status=200,description="DeepSeek API 账户余额",body=DeepSeekBalance),
    (status=401,description="会话失效"),(status=403,description="仅超管可访问"),(status=503,description="余额暂不可用")))]
pub async fn deepseek_balance(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Response, AppError> {
    static DECIMAL: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^-?[0-9]+(\.[0-9]+)?$").unwrap());
    require_super_admin(&state, &auth).await?;
    let bytes = read_agent(&state, "/v1/deepseek/balance", None, false).await?;
    let result: DeepSeekBalance = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if result.balance_infos.is_empty()
        || result
            .balance_infos
            .iter()
            .any(|info| !DECIMAL.is_match(&info.total_balance))
    {
        return Err(unavailable());
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

#[utoipa::path(get, path="/api/v1/admin/ai-ledger/cost-overview", tag="admin", security(("bearer_auth"=[])),
    responses((status=200,description="累计及北京时间今日/本周/本月预估费用",body=AiCostOverview),
    (status=401,description="会话失效"),(status=403,description="仅超管可访问"),(status=503,description="费用统计不可用")))]
pub async fn cost_overview(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    require_super_admin(&state, &auth).await?;
    let bytes = read_agent(&state, "/v1/model-costs/overview", None, extended(&headers)).await?;
    let result: AiCostOverview = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}
