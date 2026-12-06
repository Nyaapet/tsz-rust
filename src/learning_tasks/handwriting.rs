use super::{dto::LearningRunState, repository::*};
use crate::{
    api::{ApiJson, ApiPath},
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, header},
};
use deadpool_redis::redis::Script;
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use utoipa::ToSchema;
use uuid::Uuid;

pub const KIND: &str = "handwriting_zh_to_en";
pub struct InkRecognizer {
    addr: SocketAddr,
    timeout: Duration,
}

impl InkRecognizer {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let addr = std::env::var("HANDWRITING_PADDLEOCR_ADDR");
        match addr {
            Ok(addr) => Self::configure_paddle_addr(Some(&addr)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => {
                Err(anyhow::Error::new(error).context("invalid HANDWRITING_PADDLEOCR_ADDR"))
            }
        }
    }

    fn configure_paddle_addr(setting: Option<&str>) -> anyhow::Result<Option<Self>> {
        let Some(setting) = setting.map(str::trim).filter(|addr| !addr.is_empty()) else {
            return Ok(None);
        };
        let addr: SocketAddr = setting
            .parse()
            .map_err(|_| anyhow::anyhow!("HANDWRITING_PADDLEOCR_ADDR must be a socket address"))?;
        anyhow::ensure!(
            addr.ip().is_loopback() && addr.port() != 0,
            "HANDWRITING_PADDLEOCR_ADDR must use a loopback address and nonzero port"
        );
        Ok(Some(Self {
            addr,
            timeout: Duration::from_secs(3),
        }))
    }

    async fn recognize(
        &self,
        strokes: &[Vec<InkPoint>],
    ) -> Result<HandwritingRecognition, AppError> {
        let mut request =
            serde_json::to_vec(&WorkerRequest { strokes }).map_err(AppError::internal)?;
        request.push(b'\n');

        let response = tokio::time::timeout(self.timeout, self.exchange(&request))
            .await
            .map_err(|_| service_unavailable())??;

        let result: WorkerResponse =
            serde_json::from_slice(&response).map_err(|_| service_unavailable())?;
        match result {
            WorkerResponse {
                ok: true,
                text: Some(text),
            } => Ok(HandwritingRecognition {
                text: text.trim().to_owned(),
            }),
            _ => Err(service_unavailable()),
        }
    }

    async fn exchange(&self, request: &[u8]) -> Result<Vec<u8>, AppError> {
        const MAX_RESPONSE_BYTES: usize = 4096;
        let mut connection = TcpStream::connect(self.addr)
            .await
            .map_err(|_| service_unavailable())?;
        connection
            .write_all(request)
            .await
            .map_err(|_| service_unavailable())?;

        let mut reader = BufReader::new(connection).take((MAX_RESPONSE_BYTES + 1) as u64);
        let mut response = Vec::new();
        reader
            .read_until(b'\n', &mut response)
            .await
            .map_err(|_| service_unavailable())?;
        if response.len() > MAX_RESPONSE_BYTES || !response.ends_with(b"\n") {
            return Err(service_unavailable());
        }
        Ok(response)
    }
}

#[derive(Serialize)]
struct WorkerRequest<'a> {
    strokes: &'a [Vec<InkPoint>],
}

#[derive(Deserialize)]
struct WorkerResponse {
    ok: bool,
    text: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecognizeHandwriting {
    pub strokes: Vec<Vec<InkPoint>>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InkPoint {
    pub x: f32,
    pub y: f32,
    pub t: u32,
}

#[derive(Serialize, ToSchema)]
pub struct HandwritingRecognition {
    pub text: String,
}

fn normalize_ink(mut input: RecognizeHandwriting) -> Result<Vec<Vec<InkPoint>>, AppError> {
    let point_count: usize = input.strokes.iter().map(Vec::len).sum();
    if !(2..=4096).contains(&point_count)
        || input.strokes.len() > 128
        || !input.strokes.iter().any(|p| p.len() > 1)
    {
        return Err(invalid("请在白板上写下一个答案"));
    }
    let first = input
        .strokes
        .first()
        .and_then(|p| p.first())
        .ok_or_else(|| invalid("笔迹无效"))?
        .t;
    let mut last = None::<u32>;
    for stroke in &mut input.strokes {
        if stroke.is_empty() {
            return Err(invalid("笔迹无效"));
        }
        for point in stroke {
            if !(0.0..=8192.0).contains(&point.x) || !(0.0..=8192.0).contains(&point.y) {
                return Err(invalid("笔迹坐标无效"));
            }
            let time = point.t.saturating_sub(first).max(last.map_or(0, |v| v + 1));
            if time > i32::MAX as u32 {
                return Err(invalid("笔迹时间无效"));
            }
            point.t = time;
            last = Some(time);
        }
    }
    Ok(input.strokes)
}

fn service_unavailable() -> AppError {
    AppError::unavailable(ErrorCode::ServiceUnavailable, "暂时无法识别笔迹，请重试")
}

pub fn supported(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-learning-capabilities")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|s| s.trim() == "handwriting-v1"))
}

pub fn require_service(state: &AppState, question_type: Option<&str>) -> Result<(), AppError> {
    if question_type == Some(KIND) && state.handwriting.is_none() {
        return Err(service_unavailable());
    }
    Ok(())
}

async fn authorize(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    question_id: Uuid,
) -> Result<(), AppError> {
    let task_id = run_task(&state.pool, auth, id).await?;
    let lists = task_lists(&state.pool, auth, task_id).await?;
    let mut tx = begin(&state.pool, auth, &lists).await?;
    let task = task(&mut tx, auth, task_id).await?;
    let run = run(&mut tx, auth, id).await?;
    if !matches!(
        run.question_type.as_str(),
        KIND | "spelling_zh_to_en"
            | crate::question_bank::learning::CHOICE
            | crate::question_bank::learning::CHOICE_EN_TO_ZH
            | crate::question_bank::learning::MULTI_SELECT
            | crate::question_bank::learning::FORM_SPELLING
    ) {
        return Err(unavailable());
    }
    let qs = questions(&mut tx, id).await?;
    let q = qs
        .iter()
        .find(|q| q.id == question_id)
        .ok_or_else(unavailable)?;
    if ["choice", "multi_select", "follow_along"]
        .into_iter()
        .any(|kind| {
            q.answer_snapshot
                .get(kind)
                .is_some_and(|value| !value.is_null())
        })
    {
        return Err(unavailable());
    }
    let answered = answers(&mut tx, id).await?;
    let access = sources_for_questions(&mut tx, auth, &lists, &run, &qs).await?;
    let view = run_view(&mut tx, &run, &qs, &access).await?;
    if view.state != LearningRunState::Active
        || task.state != super::dto::LearningTaskState::Active
        || answered.contains_key(&question_id)
        || !access.can_practice(q)
        || (run.practice_mode.is_some()
            && qs
                .iter()
                .find(|item| !answered.contains_key(&item.id))
                .is_none_or(|item| item.id != question_id))
    {
        return Err(unavailable());
    }
    tx.commit().await.map_err(AppError::internal)
}

async fn reserve(state: &AppState, user: Uuid) -> Result<(), AppError> {
    let mut redis = state.redis.get().await.map_err(|_| service_unavailable())?;
    let retry_after: u64 = Script::new(
        "if tonumber(redis.call('GET', KEYS[1]) or '0') >= 30 then
           return math.max(redis.call('TTL', KEYS[1]), 1)
         end
         if redis.call('INCR', KEYS[1]) == 1 then redis.call('EXPIRE', KEYS[1], 60) end
         return 0",
    )
    .key(format!(
        "{}learning:handwriting:{user}",
        state.login_throttle_prefix
    ))
    .invoke_async(&mut redis)
    .await
    .map_err(|_| service_unavailable())?;
    if retry_after > 0 {
        return Err(AppError::rate_limited(
            ErrorCode::HandwritingRateLimited,
            "笔迹识别过于频繁，请稍后重试",
        )
        .with_retry_after(retry_after));
    }
    Ok(())
}

#[utoipa::path(post,path="/api/v1/me/learning-runs/{id}/questions/{question_id}/handwriting",tag="learning_tasks",
    security(("bearer_auth"=[])),params(("id"=Uuid,Path),("question_id"=Uuid,Path)),
    request_body=RecognizeHandwriting,
    responses((status=200,body=HandwritingRecognition),(status=400),(status=401),(status=403),(status=404),(status=409),(status=413),(status=422),(status=429),(status=503)))]
pub async fn recognize(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, question_id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<RecognizeHandwriting>,
) -> Result<(HeaderMap, Json<HandwritingRecognition>), AppError> {
    authorize(&state, &auth, id, question_id).await?;
    let recognizer = state.handwriting.as_ref().ok_or_else(service_unavailable)?;
    let strokes = normalize_ink(input)?;
    reserve(&state, auth.subject).await?;
    let result = recognizer.recognize(&strokes).await?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    Ok((headers, Json(result)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ink_accepts_multiple_pen_strokes_and_normalizes_order() {
        let ink: RecognizeHandwriting = serde_json::from_value(serde_json::json!({
            "strokes": [
                [{"x":1,"y":2,"t":100}, {"x":1,"y":20,"t":100}],
                [{"x":1,"y":1,"t":120}]
            ]
        }))
        .unwrap();
        let output = normalize_ink(ink).unwrap();
        assert_eq!(output[0][0].t, 0);
        assert_eq!(output[0][1].t, 1);
        assert_eq!(output[1][0].t, 20);
    }

    #[tokio::test]
    async fn paddleocr_sends_only_normalized_ink_and_preserves_a_misspelling() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker =
            InkRecognizer::configure_paddle_addr(Some(&listener.local_addr().unwrap().to_string()))
                .unwrap()
                .unwrap();
        let server = tokio::spawn(async move {
            let (connection, _) = listener.accept().await.unwrap();
            let mut connection = BufReader::new(connection);
            let mut request = String::new();
            connection.read_line(&mut request).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request).unwrap(),
                serde_json::json!({"strokes": [[
                    {"x": 10.0, "y": 10.0, "t": 0}, {"x": 15.0, "y": 25.0, "t": 42}
                ]]}),
            );
            connection
                .write_all(b"{\"ok\":true,\"text\":\" nunber \"}\n")
                .await
                .unwrap();
        });
        let strokes = normalize_ink(
            serde_json::from_value(serde_json::json!({"strokes": [[
                {"x": 10, "y": 10, "t": 100}, {"x": 15, "y": 25, "t": 142}
            ]]}))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(worker.recognize(&strokes).await.unwrap().text, "nunber");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn paddleocr_distinguishes_empty_output_from_unavailability() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker = InkRecognizer {
            addr: listener.local_addr().unwrap(),
            timeout: Duration::from_millis(250),
        };
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            first
                .write_all(b"{\"ok\":true,\"text\":\"\"}\n")
                .await
                .unwrap();
            let (_second, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let strokes = vec![vec![
            InkPoint {
                x: 10.0,
                y: 10.0,
                t: 0,
            },
            InkPoint {
                x: 15.0,
                y: 25.0,
                t: 42,
            },
        ]];

        assert_eq!(worker.recognize(&strokes).await.unwrap().text, "");
        let Err(error) = worker.recognize(&strokes).await else {
            panic!("an unresponsive worker must return service unavailable");
        };
        assert_eq!(
            error.status_code(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        server.abort();
    }

    #[test]
    fn paddleocr_config_accepts_only_explicit_loopback_worker_addresses() {
        for setting in [None, Some(""), Some("  ")] {
            assert!(
                InkRecognizer::configure_paddle_addr(setting)
                    .unwrap()
                    .is_none()
            );
        }
        for setting in ["0.0.0.0:18767", "127.0.0.1:0", "http://127.0.0.1:18767"] {
            assert!(InkRecognizer::configure_paddle_addr(Some(setting)).is_err());
        }
        for setting in [" 127.0.0.1:18767 ", "[::1]:18767"] {
            assert!(
                InkRecognizer::configure_paddle_addr(Some(setting))
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn raw_answers_and_invalid_points_are_rejected_as_input() {
        let invalid_answer = serde_json::json!({"strokes": [], "answer": "apple"});
        assert!(serde_json::from_value::<RecognizeHandwriting>(invalid_answer).is_err());
        let invalid_point: RecognizeHandwriting = serde_json::from_value(serde_json::json!({
            "strokes": [[{"x":1,"y":2,"t":100}, {"x":-1,"y":20,"t":100}]]
        }))
        .unwrap();
        assert!(normalize_ink(invalid_point).is_err());
    }
}
