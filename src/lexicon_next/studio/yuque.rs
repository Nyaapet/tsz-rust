//! Anonymous public Yuque pages only. The HTML is untrusted data for the
//! editor's inert parser. Never execute scripts or fetch embedded resources.
use super::*;
use percent_encoding::percent_decode_str;
use std::time::Duration;
use tokio::sync::Semaphore;

const ORIGIN: &str = "https://www.yuque.com/";
const MAX_PAGE_BYTES: usize = 16 * 1024 * 1024;
static READS: Semaphore = Semaphore::const_new(4);

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioYuqueInput {
    /// Public HTTPS document URL. Query and fragment are never sent upstream.
    #[schema(min_length = 1, max_length = 2048)]
    url: String,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioYuqueDocument {
    #[schema(min_length = 1)]
    title: String,
    /// Untrusted published HTML. Parse inertly, never render directly.
    #[schema(min_length = 1)]
    body_html: String,
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/studio/yuque",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), request_body=NextStudioYuqueInput,
    responses((status=200,body=NextStudioYuqueDocument),
        (status=401), (status=403), (status=413,description="请求或下载的文档过大"),
        (status=422,description="链接无效、文档未公开或未发布、文档失效、页面格式不支持"),
        (status=429), (status=503)))]
pub(crate) async fn read_yuque(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(input): ApiJson<NextStudioYuqueInput>,
) -> Result<Response, AppError> {
    let path = document_path(&input.url)?;
    let permit = READS.try_acquire().map_err(|_| busy())?;
    check_rate(&state, auth.subject).await?;

    // Dedicated client with no ambient credentials. Require identity encoding
    // so compressed responses cannot evade the streamed size limit.
    let response = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(AppError::internal)?
        .get(format!("{ORIGIN}{path}/markdown"))
        .header(header::ACCEPT, "text/html")
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|_| read_failed())?;
    let page = read_page(response).await?;
    let slug = path.rsplit('/').next().unwrap_or_default().to_owned();
    let result = tokio::task::spawn_blocking(move || {
        // Keep the permit through CPU work even if the client disconnects.
        let _permit = permit;
        parse_page(&page, &slug).map(|doc| Json(doc).into_response())
    })
    .await
    .map_err(AppError::internal)??;
    let access = permissions::reload(&state, &auth).await?;
    access.require("words.access")?;
    access.require("words.edit")?;
    Ok(result)
}

fn document_path(url: &str) -> Result<&str, AppError> {
    // Match the original path before a URL parser can collapse dot segments.
    let path = url
        .strip_prefix(ORIGIN)
        .and_then(|rest| rest.split(['?', '#']).next());
    path.filter(|path| {
        url.chars().count() <= 2048
            && !url.contains(char::is_control)
            && path.split('/').count() == 3
            && path.split('/').all(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    })
    .ok_or_else(|| invalid_document("yuque_invalid_url", "请粘贴 www.yuque.com 上的公开文档链接"))
}

async fn check_rate(state: &AppState, actor: Uuid) -> Result<(), AppError> {
    let mut conn = state.redis.get().await.map_err(|_| read_failed())?;
    let count: u32 = redis::Script::new(
        "local count = redis.call('INCR', KEYS[1])
         if count == 1 then redis.call('EXPIRE', KEYS[1], 60) end
         return count",
    )
    .key(format!(
        "{}:studio:yuque:{actor}",
        state.login_throttle_prefix
    ))
    .invoke_async(&mut conn)
    .await
    .map_err(|_| read_failed())?;
    if count > 12 {
        return Err(busy().with_retry_after(60));
    }
    Ok(())
}

async fn read_page(mut response: reqwest::Response) -> Result<String, AppError> {
    match response.status() {
        StatusCode::OK => (),
        StatusCode::TOO_MANY_REQUESTS => return Err(busy()),
        StatusCode::NOT_FOUND | StatusCode::GONE => return Err(not_found()),
        status
            if status.is_redirection()
                || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) =>
        {
            return Err(not_public());
        }
        _ => return Err(read_failed()),
    }
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
        || response
            .headers()
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|value| value != "identity")
    {
        return Err(unsupported());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| read_failed())? {
        if bytes.len() + chunk.len() > MAX_PAGE_BYTES {
            return Err(AppError::request_error(
                ErrorCode::PayloadTooLarge,
                "语雀页面超过 16 MiB，请拆分文档后重试",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| unsupported())
}

#[derive(Deserialize)]
struct AppData {
    doc: Option<Doc>,
}

#[derive(Deserialize)]
struct Doc {
    slug: String,
    public: i32,
    status: i32,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
    abilities: Abilities,
    title: String,
    #[serde(rename = "_cachedContent")]
    cached_content: Option<PublishedContent>,
}

#[derive(Deserialize)]
struct Abilities {
    read: bool,
}

#[derive(Deserialize)]
struct PublishedContent {
    body: String,
}

fn parse_page(page: &str, slug: &str) -> Result<NextStudioYuqueDocument, AppError> {
    let encoded = page
        .split_once(r#"window.appData = JSON.parse(decodeURIComponent(""#)
        .and_then(|(_, rest)| rest.split_once(r#""));"#))
        .map(|(data, _)| data)
        .ok_or_else(unsupported)?;
    let data = percent_decode_str(encoded)
        .decode_utf8()
        .map_err(|_| unsupported())?;
    let app: AppData = serde_json::from_str(&data).map_err(|_| unsupported())?;
    let doc = app.doc.ok_or_else(not_public)?;
    if doc.slug != slug {
        return Err(not_found());
    }
    if doc.public != 1 || doc.status != 1 || doc.published_at.is_none() || !doc.abilities.read {
        return Err(not_public());
    }
    let content = doc.cached_content.ok_or_else(unsupported)?;
    if doc.title.trim().is_empty() || content.body.trim().is_empty() {
        return Err(unsupported());
    }
    Ok(NextStudioYuqueDocument {
        title: doc.title,
        body_html: content.body,
    })
}

fn invalid_document(code: &str, message: &str) -> AppError {
    AppError::unprocessable(ErrorCode::InvalidRequestBody, message).with_meta(ProblemMeta {
        code: Some(code.into()),
        ..Default::default()
    })
}

fn not_found() -> AppError {
    invalid_document("yuque_not_found", "找不到对应的语雀文档，请核对链接")
}

fn not_public() -> AppError {
    invalid_document(
        "yuque_not_public",
        "无法匿名读取该文档，请确认已发布并允许公开访问",
    )
}

fn unsupported() -> AppError {
    invalid_document(
        "yuque_format",
        "无法识别语雀页面格式或正文为空，请检查原文后重试",
    )
}

fn busy() -> AppError {
    AppError::rate_limited(
        ErrorCode::LexiconAssistantRateLimited,
        "语雀读取请求过多，请稍后重试",
    )
}

fn read_failed() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "语雀读取暂时不可用，请稍后重试",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    use serde_json::{Value, json};

    #[test]
    fn canonical_url_drops_secrets_and_rejects_non_document_paths() {
        let url = "https://www.yuque.com/user-X/book_2/abc?singleDoc=secret#heading";
        let path = document_path(url).unwrap();
        assert_eq!(path, "user-X/book_2/abc");
        for invalid in [
            "http://www.yuque.com/a/b/c",
            "https://yuque.com/a/b/c",
            "https://www.yuque.com.evil.test/a/b/c",
            "https://www.yuque.com@evil.test/a/b/c",
            "https://user@www.yuque.com/a/b/c",
            "https://www.yuque.com:443/a/b/c",
            "https://www.yuque.com/a//c",
            "https://www.yuque.com/a/b/c/markdown",
            "https://www.yuque.com/a/../b/c",
            "https://www.yuque.com/a/%2e%2e/c",
            "https://www.yuque.com/a/b/c%2f",
            "https://www.yuque.com/a/b/c\n",
        ] {
            assert!(document_path(invalid).is_err(), "{invalid}");
        }
        assert!(document_path(&format!("{url}{}", "a".repeat(2048))).is_err());
    }

    fn public_doc() -> Value {
        json!({
            "public":1, "status":1, "published_at":"2026-12-17T14:50:09.000Z",
            "abilities":{"read":true}, "slug":"article", "title":"测试",
            "_cachedContent":{"body":"<p>已发布+</p>"},
            "body_draft":"private draft"
        })
    }

    fn page(doc: Value) -> String {
        let data = json!({"doc":doc,"account":{"secret":"secret"}}).to_string();
        let encoded = utf8_percent_encode(&data, NON_ALPHANUMERIC);
        format!(r#"<script>window.appData = JSON.parse(decodeURIComponent("{encoded}"));</script>"#)
    }

    #[test]
    fn returns_only_published_title_and_body_from_the_requested_doc() {
        let doc = parse_page(&page(public_doc()), "article").unwrap();
        assert_eq!(
            serde_json::to_value(doc).unwrap(),
            json!({"title":"测试","body_html":"<p>已发布+</p>"})
        );
        for (field, value) in [
            ("public", json!(0)),
            ("public", json!("1")),
            ("status", json!(0)),
            ("published_at", Value::Null),
            ("abilities", json!({"read":false})),
            ("slug", json!("other")),
            ("title", json!(" ")),
            ("_cachedContent", json!({"body":""})),
            ("_cachedContent", Value::Null),
        ] {
            let mut doc = public_doc();
            doc[field] = value;
            assert!(parse_page(&page(doc), "article").is_err(), "{field}");
        }
        assert!(parse_page("<script>window.appData = run();</script>", "article").is_err());
        assert!(parse_page(&page(public_doc()).replace("%7B", "%GG"), "article").is_err());
    }

    #[tokio::test]
    async fn redirects_private_pages_and_throttling_have_distinct_recoveries() {
        for (upstream, expected, reason) in [
            (302, 422, "yuque_not_public"),
            (403, 422, "yuque_not_public"),
            (404, 422, "yuque_not_found"),
            (429, 429, "lexicon_assistant_rate_limited"),
            (500, 503, "service_unavailable"),
            (200, 422, "yuque_format"),
        ] {
            let response = http::Response::builder()
                .status(upstream)
                .body("upstream secret")
                .unwrap();
            let error = read_page(response.into()).await.unwrap_err();
            assert_eq!(error.status_code().as_u16(), expected);
            let bytes = axum::body::to_bytes(error.into_response().into_body(), 4096)
                .await
                .unwrap();
            let problem: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                problem["meta"].get("code").unwrap_or(&problem["code"]),
                reason
            );
            assert!(!problem.to_string().contains("upstream secret"));
        }
    }

    #[tokio::test]
    async fn rejects_oversized_stream_without_trusting_content_length() {
        let large = reqwest::Body::wrap_stream(futures_util::stream::iter([
            Ok::<_, std::io::Error>(vec![b'x'; 16 * 1024 * 1024]),
            Ok(vec![b'x']),
        ]));
        let response = http::Response::builder()
            .header("content-type", "text/html")
            .body(large)
            .unwrap();
        assert_eq!(
            read_page(response.into()).await.unwrap_err().status_code(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}
