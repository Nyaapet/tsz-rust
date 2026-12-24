//! Private read-only Agent calls. Only the validated numeric projection may
//! leave the gateway; never forward an upstream error body or ledger content.
use super::*;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioEstimate {
    #[schema(minimum = 0)]
    input_tokens: u64,
    #[schema(minimum = 0)]
    sent_tokens: u64,
    compressed: bool,
    #[schema(minimum = 0)]
    window_tokens: u64,
    #[schema(minimum = 0)]
    output_tokens: u64,
    #[schema(minimum = 0)]
    history_messages: u64,
    #[schema(minimum = 0)]
    recent_messages: u64,
    #[schema(minimum = 0)]
    excerpt_messages: u64,
    /// Includes image_tokens and all non-history inputs.
    #[schema(minimum = 0)]
    fixed_tokens: u64,
    #[schema(minimum = 0)]
    image_tokens: u64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioReceiptInput {
    request_id: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioReceipt {
    request_id: Uuid,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true)]
    call_id: Option<Uuid>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, minimum = 0)]
    input_tokens: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, minimum = 0)]
    output_tokens: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, minimum = 0)]
    cache_hit_tokens: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, minimum = 0)]
    cache_miss_tokens: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    #[schema(required = true, minimum = 0)]
    duration_ms: Option<u64>,
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/studio/estimate",
    tag="admin-lexicon-next",security(("bearer_auth"=[])),request_body=NextStudioChatInput,
    responses((status=200,body=NextStudioEstimate),(status=401),(status=403),(status=413),(status=422),(status=429),(status=503)))]
pub(crate) async fn estimate(
    State(state): State<AppState>,
    auth: AdminAuth,
    request: Request,
) -> Result<Json<NextStudioEstimate>, AppError> {
    let meaning_version = crate::api::meaning::negotiated(request.headers());
    let input = NextStudioChatInput::extract(request, &state).await?;
    let history = input.history.len() as u64;
    let body = prepare(input, auth.subject).await?;
    let response = dispatch(&state, "estimate", body, None, meaning_version).await?;
    if response.status() != StatusCode::OK {
        return Err(unavailable());
    }
    let plan = decode_body::<NextStudioEstimate>(response, 4096)
        .await
        .map_err(|_| unavailable())?;
    if plan.history_messages != history
        || plan.recent_messages > history
        || plan.excerpt_messages > history - plan.recent_messages
        || plan.sent_tokens > plan.input_tokens
        || (!plan.compressed && plan.sent_tokens != plan.input_tokens)
        || plan
            .window_tokens
            .checked_sub(plan.output_tokens)
            .is_none_or(|available| plan.sent_tokens > available)
        || plan.image_tokens > plan.fixed_tokens
        || plan.output_tokens == 0
        || plan.fixed_tokens > plan.sent_tokens
    {
        return Err(unavailable());
    }
    Ok(Json(plan))
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/studio/receipt",
    tag="admin-lexicon-next",security(("bearer_auth"=[])),request_body=NextStudioReceiptInput,
    responses((status=200,body=NextStudioReceipt),(status=401),(status=403),(status=404),(status=422),(status=429),(status=503)))]
pub(crate) async fn receipt(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(input): ApiJson<NextStudioReceiptInput>,
) -> Result<Json<NextStudioReceipt>, AppError> {
    if input.request_id.is_nil() {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "请核对请求编号",
        ));
    }
    let body = serde_json::to_vec(
        &serde_json::json!({"actor_id":auth.subject,"request_id":input.request_id}),
    )
    .map_err(AppError::internal)?;
    let response = dispatch(&state, "receipt", body, None, false).await?;
    match response.status() {
        StatusCode::NOT_FOUND => Err(AppError::not_found("未找到本次工作台请求的回执")),
        StatusCode::OK => {
            let receipt = decode_body::<NextStudioReceipt>(response, 4096)
                .await
                .map_err(|_| unavailable())?;
            if receipt.request_id != input.request_id {
                return Err(unavailable());
            }
            let access = permissions::reload(&state, &auth).await?;
            access.require("words.access")?;
            access.require("words.edit")?;
            Ok(Json(receipt))
        }
        _ => Err(unavailable()),
    }
}
