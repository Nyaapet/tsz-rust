//! A private workspace, independent of entry drafts. The Agent receives only
//! the explicit conversation and references, never the stored document.
mod document;
pub(crate) mod parts;
pub(crate) mod usage;
pub(crate) mod yuque;
use super::generation::{decode_body, present};
use crate::{
    admin::{AdminAuth, permissions},
    api::ApiJson,
    error::{AppError, ErrorCode, ProblemMeta},
    lexicon::assistant::AssistantHistoryRole,
    reliability::GenerationAgentDeadline,
    state::AppState,
};
use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{FromRequest, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::TryStreamExt;
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::time::{Instant, timeout_at};
use utoipa::ToSchema;
use uuid::Uuid;

const MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
// One ASCII byte can take six bytes in the outer JSON string.
pub(super) const MAX_BODY_BYTES: usize = 6 * MAX_DOCUMENT_BYTES + 1024;

#[derive(Default, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioDocument {
    #[schema(minimum = 0)]
    revision: i64,
    /// Exact JSON text, up to 32 MiB in UTF-8. Empty only on an initial GET.
    #[schema(max_length = 33554432)]
    document: String,
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/studio",
    tag="admin-lexicon-next", security(("bearer_auth"=[])),
    responses((status=200, body=NextStudioDocument), (status=401), (status=403)))]
pub(crate) async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Json<NextStudioDocument>, AppError> {
    let document = sqlx::query_as::<_, NextStudioDocument>(
        "SELECT revision, document FROM lexicon_next.studio_exports WHERE actor_id=$1",
    )
    .bind(auth.subject)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::internal)?;
    Ok(Json(document.unwrap_or_default()))
}

#[utoipa::path(put, path="/api/v1/admin/lexicon-next/studio",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), request_body=NextStudioDocument,
    responses((status=200, body=NextStudioDocument), (status=401), (status=403),
        (status=409,description="工作台已在其他页面保存"), (status=413), (status=422)))]
pub(crate) async fn save(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(mut input): ApiJson<NextStudioDocument>,
) -> Result<Json<NextStudioDocument>, AppError> {
    if input.document.len() > MAX_DOCUMENT_BYTES {
        return Err(AppError::request_error(
            ErrorCode::PayloadTooLarge,
            "工作台内容超过 32 MiB，请精简后再保存",
        ));
    }
    if input.revision < 0 || serde_json::from_str::<serde::de::IgnoredAny>(&input.document).is_err()
    {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "请核对工作台版本和 JSON 内容",
        ));
    }
    // Revision zero may create but never overwrite. A stale positive revision
    // must never recreate a missing document.
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let write = if input.revision == 0 {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO lexicon_next.studio_documents(actor_id, document, revision)
             VALUES ($1, $2, 1) ON CONFLICT (actor_id) DO NOTHING RETURNING revision",
        )
        .bind(auth.subject)
        .bind(&input.document)
    } else {
        sqlx::query_scalar(
            "UPDATE lexicon_next.studio_documents
             SET document=$2, catalog=NULL,catalog_revision=0, revision=revision+1, updated_at=clock_timestamp()
             WHERE actor_id=$1 AND revision=$3 RETURNING revision",
        )
        .bind(auth.subject)
        .bind(&input.document)
        .bind(input.revision)
    };
    input.revision = write
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(parts::conflict)?;
    sqlx::query("DELETE FROM lexicon_next.studio_threads WHERE actor_id=$1")
        .bind(auth.subject)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(input))
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum NextStudioMode {
    Chat,
    Template,
    Preview,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextStudioMessage {
    role: AssistantHistoryRole,
    #[schema(min_length = 1, max_length = 64000)]
    content: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextStudioReference {
    #[schema(min_length = 1, max_length = 160)]
    name: String,
    #[schema(min_length = 1, max_length = 12000)]
    text: String,
}

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_IMAGES_BYTES: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextStudioImage {
    #[schema(min_length = 1, max_length = 160)]
    name: String,
    /// Original inline image, up to 10 MiB after strict standard base64 decoding.
    #[schema(
        max_length = 13981039,
        pattern = "^data:image/(png|jpeg|webp);base64,[A-Za-z0-9+/]+={0,2}$"
    )]
    data_url: String,
}

impl NextStudioImage {
    fn validated_size(&self) -> Option<usize> {
        if self.name.trim().is_empty() || self.name.chars().count() > 160 {
            return None;
        }
        let (prefix, encoded) = self.data_url.split_once(',')?;
        let format = match prefix {
            "data:image/png;base64" => ImageFormat::Png,
            "data:image/jpeg;base64" => ImageFormat::Jpeg,
            "data:image/webp;base64" => ImageFormat::WebP,
            _ => return None,
        };
        if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
            return None;
        }
        // Check magic bytes without decompressing pixels or changing the original file.
        let bytes = STANDARD.decode(encoded).ok()?;
        (bytes.len() <= MAX_IMAGE_BYTES && image::guess_format(&bytes).ok() == Some(format))
            .then_some(bytes.len())
    }
}

const ANSWER_CHARS: usize = 32000;

fn requirements_schema() -> utoipa::openapi::schema::Array {
    use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Type};
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .min_length(Some(1))
                .max_length(Some(4000)),
        )
        .max_items(Some(4096))
        .description(Some(
            "Editor requirements retained beyond recent history, up to 1,048,576 characters combined.",
        ))
        .build()
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
enum NextStudioModel {
    DeepseekFlash,
    DeepseekV4Pro,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum NextStudioReasoningEffort {
    None,
    Low,
    High,
    Max,
}

// Serde unit enums also accept externally tagged objects. The two optional
// model controls must be strings when present, before any paid dispatch.
fn model_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    let value = String::deserialize(deserializer)?;
    T::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(value)).map(Some)
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioChatInput {
    request_id: Uuid,
    #[schema(min_length = 1, max_length = 4000)]
    question: String,
    #[schema(max_items = 8192)]
    history: Vec<NextStudioMessage>,
    #[schema(max_length = 4000)]
    instructions: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(schema_with = requirements_schema)]
    requirements: Option<Vec<String>>,
    /// Verbatim prefix. Each new response has an independent 32,000-character limit in all modes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(nullable = false, min_length = 1, max_length = 32000)]
    continuation: Option<String>,
    /// Request a six-level structured preview. True is only valid in preview mode.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(nullable = false)]
    graded: Option<bool>,
    /// Opt in to an initial context usage event. Omitted or false retains the original stream.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(nullable = false)]
    context_report: Option<bool>,
    /// Defaults to deepseek-flash. Only Flash accepts images.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "model_option"
    )]
    #[schema(nullable = false)]
    model: Option<NextStudioModel>,
    /// Defaults to none, preserving non-thinking generation for older clients.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "model_option"
    )]
    #[schema(nullable = false)]
    reasoning_effort: Option<NextStudioReasoningEffort>,
    /// Combined reference text may contain up to 24,000 characters.
    #[schema(max_items = 8)]
    references: Vec<NextStudioReference>,
    /// Current request only. Up to 16 MiB combined after decoding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(max_items = 8)]
    images: Vec<NextStudioImage>,
    mode: NextStudioMode,
}

impl NextStudioChatInput {
    async fn extract(request: Request, state: &AppState) -> Result<Self, AppError> {
        // Count actual bytes, including on chunked requests. Only the data URLs
        // may use the extra allowance, even when Content-Length is absent.
        let size = Arc::new(AtomicUsize::new(0));
        let count = size.clone();
        let request = request.map(|body| {
            Body::from_stream(body.into_data_stream().inspect_ok(move |chunk| {
                count.fetch_add(chunk.len(), Ordering::Relaxed);
            }))
        });
        let ApiJson(input) = ApiJson::<Self>::from_request(request, state).await?;
        let image_bytes: usize = input.images.iter().map(|image| image.data_url.len()).sum();
        if size.load(Ordering::Relaxed).saturating_sub(image_bytes) > 16 * 1024 * 1024 {
            return Err(AppError::request_error(
                ErrorCode::PayloadTooLarge,
                "对话文字超过 16 MiB，请精简后再发送",
            ));
        }
        Ok(input)
    }

    fn agent_body(self, actor_id: Uuid) -> Result<Vec<u8>, AppError> {
        #[derive(Serialize)]
        struct AgentChat {
            actor_id: Uuid,
            #[serde(flatten)]
            input: NextStudioChatInput,
        }
        if self.images.len() > 8
            || self
                .images
                .iter()
                .map(NextStudioImage::validated_size)
                .sum::<Option<usize>>()
                .is_none_or(|bytes| bytes > MAX_IMAGES_BYTES)
        {
            return Err(AppError::unprocessable(
                ErrorCode::InvalidRequestBody,
                "请上传 PNG、JPEG 或 WebP 图片，最多 8 张，单张不超过 10 MiB，合计不超过 16 MiB",
            ));
        }
        serde_json::to_vec(&AgentChat {
            actor_id,
            input: self,
        })
        .map_err(AppError::internal)
    }

    fn valid(&self) -> bool {
        let text = |s: &str, limit| !s.trim().is_empty() && s.chars().count() <= limit;
        !self.request_id.is_nil()
            && text(&self.question, 4000)
            && self.instructions.chars().count() <= 4000
            && self.requirements.as_ref().is_none_or(|items| {
                items.len() <= 4096
                    && items.iter().all(|item| text(item, 4000))
                    && items.iter().map(|item| item.chars().count()).sum::<usize>() <= 1_048_576
            })
            && self
                .continuation
                .as_ref()
                .is_none_or(|prefix| text(prefix, ANSWER_CHARS))
            && (self.graded != Some(true) || matches!(self.mode, NextStudioMode::Preview))
            && self.history.len() <= 8192
            && self.history.iter().all(|item| text(&item.content, 64000))
            && self.references.len() <= 8
            && self
                .references
                .iter()
                .all(|item| text(&item.name, 160) && text(&item.text, 12000))
            && self
                .references
                .iter()
                .map(|item| item.text.chars().count())
                .sum::<usize>()
                <= 24000
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum NextStudioEvent {
    Context {
        #[schema(minimum = 0)]
        input_tokens: u64,
        #[schema(minimum = 0, maximum = 1040384)]
        sent_tokens: u64,
        compressed: bool,
    },
    Delta {
        text: String,
    },
    // An internally tagged unit variant would silently ignore extra fields.
    Done {},
    Error {
        code: String,
    },
}

fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "工作台对话暂不可用，请勿重复提交",
    )
}

fn invalid() -> AppError {
    AppError::unprocessable(
        ErrorCode::InvalidRequestBody,
        "请核对提问并精简历史记录和参考资料",
    )
}

async fn prepare(input: NextStudioChatInput, actor: Uuid) -> Result<Vec<u8>, AppError> {
    if !input.images.is_empty() && matches!(input.model, Some(NextStudioModel::DeepseekV4Pro)) {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "DeepSeek V4 Pro 不支持图片，请切换至 Flash 或移除图片",
        ));
    }
    if !input.valid() {
        return Err(invalid());
    }
    tokio::task::spawn_blocking(move || input.agent_body(actor))
        .await
        .map_err(AppError::internal)?
}

async fn dispatch(
    state: &AppState,
    operation: &str,
    body: Vec<u8>,
    deadline: Option<Instant>,
    meaning_version: bool,
) -> Result<reqwest::Response, AppError> {
    let config = state.vocabulary_agent.as_deref().ok_or_else(unavailable)?;
    let mut request = config
        .client
        .post(format!("{}/v2/lexicon/studio/{operation}", config.base_url))
        .bearer_auth(&config.outbound_token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    if meaning_version {
        request = request.header(crate::api::meaning::HEADER, "v1");
    }
    if let Some(deadline) = deadline {
        request = request.timeout(
            deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(unavailable)?,
        );
    }
    let response = request.send().await.map_err(|_| unavailable())?;
    match response.status() {
        StatusCode::TOO_MANY_REQUESTS => Err(AppError::rate_limited(
            ErrorCode::LexiconAssistantRateLimited,
            "提问过于频繁，请稍后再试",
        )),
        StatusCode::UNPROCESSABLE_ENTITY => {
            #[derive(Deserialize)]
            struct AgentProblem {
                code: String,
            }
            if decode_body::<AgentProblem>(response, 4096)
                .await
                .is_ok_and(|p| p.code == "context_limit")
            {
                return Err(AppError::unprocessable(
                    ErrorCode::InvalidRequestBody,
                    "对话内容超过模型输入上限，请精简要求、历史记录或参考资料",
                )
                .with_meta(ProblemMeta {
                    code: Some("context_limit".into()),
                    ..Default::default()
                }));
            }
            Err(invalid())
        }

        _ => Ok(response),
    }
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/studio/chat",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), request_body=NextStudioChatInput,
    responses((status=200,body=NextStudioEvent,content_type="application/x-ndjson",
        description="每行一个事件。仅以 done 结束的完整回答可采纳，中断后不要自动重发。"),
        (status=401), (status=403), (status=409), (status=413), (status=422), (status=429), (status=503)))]
pub(crate) async fn chat(
    State(state): State<AppState>,
    Extension(deadline): Extension<GenerationAgentDeadline>,
    auth: AdminAuth,
    request: Request,
) -> Result<Response, AppError> {
    let meaning_version = crate::api::meaning::negotiated(request.headers());
    let input = NextStudioChatInput::extract(request, &state).await?;
    let allow_context = input.context_report.unwrap_or_default();
    let body = prepare(input, auth.subject).await?;
    let response = dispatch(&state, "chat", body, Some(deadline.0), meaning_version).await?;
    match response.status() {
        StatusCode::OK
            if response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/x-ndjson")) => {}
        StatusCode::CONFLICT => {
            return Err(AppError::conflict(
                ErrorCode::IdempotencyConflict,
                None,
                "这次提问已受理，请勿重复提交",
            ));
        }
        _ => return Err(unavailable()),
    }
    let stream = StudioStream {
        response,
        pending: Bytes::new(),
        remaining_bytes: 1024 * 1024,
        remaining_chars: ANSWER_CHARS,
        allow_context,
        has_text: false,
        state,
        auth,
        deadline: deadline.0,
    };
    // Poll upstream only when the browser reads. Dropping the body on cancellation
    // drops the upstream request as well; there is no detached model call or retry.
    let events = futures_util::stream::unfold(Some(stream), |stream| async move {
        let mut stream = stream?;
        let event = match timeout_at(stream.deadline, stream.next_event()).await {
            Ok(event) if Instant::now() < stream.deadline => {
                event.unwrap_or_else(|| NextStudioEvent::Error {
                    code: "result_unknown".into(),
                })
            }
            _ => NextStudioEvent::Error {
                code: "generation_timeout".into(),
            },
        };
        let next = matches!(
            event,
            NextStudioEvent::Context { .. } | NextStudioEvent::Delta { .. }
        )
        .then_some(stream);
        let mut line = serde_json::to_vec(&event).expect("studio event serializes");
        line.push(b'\n');
        Some((Ok::<_, Infallible>(line), next))
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Body::from_stream(events),
    )
        .into_response())
}

struct StudioStream {
    response: reqwest::Response,
    pending: Bytes,
    remaining_bytes: usize,
    remaining_chars: usize,
    allow_context: bool,
    has_text: bool,
    state: AppState,
    auth: AdminAuth,
    deadline: Instant,
}

impl StudioStream {
    async fn next_event(&mut self) -> Option<NextStudioEvent> {
        let mut line = Vec::new();
        loop {
            if self.pending.is_empty() {
                self.pending = self.response.chunk().await.ok()??;
                self.remaining_bytes = self.remaining_bytes.checked_sub(self.pending.len())?;
            }
            if let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
                line.extend_from_slice(&self.pending.split_to(end + 1));
                break;
            }
            line.extend_from_slice(&self.pending);
            self.pending = Bytes::new();
        }
        let event: NextStudioEvent = serde_json::from_slice(&line).ok()?;
        // Consume the opt-in on the first line, even if the Agent starts with text.
        let allow_context = std::mem::take(&mut self.allow_context);
        match &event {
            NextStudioEvent::Context {
                input_tokens,
                sent_tokens,
                compressed,
            } => {
                if !allow_context
                    || *sent_tokens > 1_048_576 - 8192
                    || sent_tokens > input_tokens
                    || (!compressed && sent_tokens != input_tokens)
                {
                    return None;
                }
            }
            NextStudioEvent::Delta { text } => {
                if text.is_empty() {
                    return None;
                }
                let count = text.chars().count();
                if count > self.remaining_chars {
                    return Some(NextStudioEvent::Error {
                        code: "answer_too_long".into(),
                    });
                }
                self.remaining_chars -= count;
                self.has_text |= !text.trim().is_empty();
            }
            NextStudioEvent::Done {} => {
                // Do not certify a partial, empty or malformed stream, or one whose
                // editor lost access while the provider was running.
                if !self.has_text
                    || !self.pending.is_empty()
                    || self.response.chunk().await.ok()?.is_some()
                {
                    return None;
                }
                let access = permissions::reload(&self.state, &self.auth).await.ok()?;
                access.require("words.access").ok()?;
                access.require("words.edit").ok()?;
            }
            NextStudioEvent::Error { code }
                if !matches!(
                    code.as_str(),
                    "model_incomplete"
                        | "provider_error"
                        | "invalid_output"
                        | "result_unknown"
                        | "output_limit"
                        | "answer_too_long"
                        | "generation_timeout"
                        | "context_limit"
                ) =>
            {
                return None;
            }
            NextStudioEvent::Error { .. } => (),
        }
        Some(event)
    }
}
