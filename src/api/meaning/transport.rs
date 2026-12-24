use super::{
    json::UniqueJson,
    rules::{CONTRACT, Direction, Shape},
};
use crate::error::{AppError, ErrorCode};
use axum::{
    Json,
    body::{Body, HttpBody, to_bytes},
    extract::{FromRequest, MatchedPath, Request, rejection::JsonRejection},
    middleware::Next,
    response::{IntoResponse, Response},
};
use http::{HeaderMap, HeaderValue, Method, header};
use serde::de::DeserializeOwned;

pub(crate) const HEADER: &str = "x-tsz-meaning";

fn invalid() -> AppError {
    AppError::request_error(ErrorCode::InvalidRequestBody, "invalid request body")
}

pub(crate) fn negotiated(headers: &HeaderMap) -> bool {
    headers.get(HEADER).is_some_and(|value| value == "v1")
}

fn json_error(rejection: JsonRejection) -> AppError {
    let (code, message) = match rejection.status() {
        http::StatusCode::BAD_REQUEST => (ErrorCode::InvalidJson, "invalid JSON"),
        http::StatusCode::PAYLOAD_TOO_LARGE => {
            (ErrorCode::PayloadTooLarge, "request body is too large")
        }
        _ => return invalid(),
    };
    AppError::request_error(code, message)
}

/// Called from ApiJson, **after** authentication and the route-specific body
/// limit. Use Axum's extractor for the MIME, syntax and byte-count checks.
pub(crate) async fn extract<S: Send + Sync, T: DeserializeOwned>(
    request: Request,
    state: &S,
) -> Result<T, AppError> {
    let shape = request
        .extensions()
        .get::<MatchedPath>()
        .and_then(|route| CONTRACT.operation(route.as_str(), request.method()))
        .and_then(|op| op.request.as_ref());
    let Some(shape) = shape else {
        return Json::<T>::from_request(request, state)
            .await
            .map(|j| j.0)
            .map_err(json_error);
    };
    let direction = if negotiated(request.headers()) {
        Direction::Decode
    } else {
        Direction::Legacy
    };
    let Json(UniqueJson(mut value)) = Json::<UniqueJson>::from_request(request, state)
        .await
        .map_err(json_error)?;
    shape
        .project(&mut value, direction)
        .map_err(|_| invalid())?;
    serde_json::from_value(value).map_err(|_| invalid())
}

fn normalize(request: &mut Request, route: &str, current: bool) -> Result<(), AppError> {
    for (new, old) in [
        ("x-tsz-next-meaning-groups", "x-tsz-next-sense-groups"),
        (
            "x-tsz-next-meaning-group-subtitles",
            "x-tsz-next-sense-group-subtitles",
        ),
        ("x-tsz-next-meaning-metadata", "x-tsz-next-sense-metadata"),
    ] {
        let headers = request.headers_mut();
        if headers.contains_key(if current { old } else { new })
            || headers.get_all(new).iter().count() > 1
        {
            return Err(invalid());
        }
        if current && let Some(value) = headers.remove(new) {
            headers.insert(old, value);
        }
    }
    let sentences = route == "/api/v1/admin/lexicon/sentences";
    if (sentences || route == "/api/v1/admin/lexicon-next/lookup-issues")
        && matches!(*request.method(), Method::GET | Method::HEAD)
        && let Some(query) = request.uri().query()
    {
        let invalid_query =
            || AppError::bad_request(ErrorCode::InvalidQuery, "invalid query parameters");
        let mut changed = false;
        let mut parts = Vec::new();
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = percent_encoding::percent_decode_str(key).decode_utf8_lossy();
            let replacement = if sentences {
                if name == if current { "sense_id" } else { "meaning_id" } {
                    return Err(invalid_query());
                }
                (current && name == "meaning_id").then(|| format!("sense_id={value}"))
            } else if name == "category" {
                let category = percent_encoding::percent_decode_str(value).decode_utf8_lossy();
                if category
                    == if current {
                        "missing_sense"
                    } else {
                        "missing_meaning"
                    }
                {
                    return Err(invalid_query());
                }
                (current && category == "missing_meaning")
                    .then(|| "category=missing_sense".to_owned())
            } else {
                None
            };
            if let Some(replacement) = replacement {
                if changed {
                    return Err(invalid_query());
                }
                changed = true;
                parts.push(replacement);
            } else {
                parts.push(pair.to_owned());
            }
        }
        if changed {
            let mut uri = request.uri().clone().into_parts();
            uri.path_and_query = Some(
                format!("{}?{}", request.uri().path(), parts.join("&"))
                    .parse()
                    .map_err(|_| invalid_query())?,
            );
            *request.uri_mut() = http::Uri::from_parts(uri).map_err(|_| invalid_query())?;
        }
    }
    Ok(())
}

async fn output(response: Response, shape: &Shape) -> Result<Response, AppError> {
    // Only the one-shot JSON bodies returned by Json and ProblemDetails can
    // reach here. Never buffer event streams, audio, or uploaded documents.
    let (mut parts, body) = response.into_parts();
    let len = body
        .size_hint()
        .exact()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| AppError::internal(anyhow::anyhow!("unbounded JSON response")))?;
    if len == 0 {
        return Ok(Response::from_parts(parts, body));
    }
    let bytes = to_bytes(body, len).await.map_err(AppError::internal)?;
    let mut value = serde_json::from_slice(&bytes).map_err(AppError::internal)?;
    shape
        .project(&mut value, Direction::Encode)
        .map_err(|_| AppError::internal(anyhow::anyhow!("conflicting DTO fields")))?;
    parts.headers.remove(header::CONTENT_LENGTH);
    Ok(Response::from_parts(
        parts,
        Body::from(serde_json::to_vec(&value).map_err(AppError::internal)?),
    ))
}

pub(crate) async fn negotiate(mut request: Request, next: Next) -> Response {
    let Some(path) = request
        .extensions()
        .get::<MatchedPath>()
        .cloned()
        .filter(|p| p.as_str().starts_with("/api/v1/"))
    else {
        return next.run(request).await;
    };
    let current = negotiated(request.headers());
    let method = request.method().clone();
    let mut response = if request.headers().get_all(HEADER).iter().count() != usize::from(current) {
        invalid().into_response()
    } else if let Err(error) = normalize(&mut request, path.as_str(), current) {
        error.into_response()
    } else {
        next.run(request).await
    };
    if current {
        let shape = match response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(';').next())
        {
            Some("application/problem+json") => Some(&CONTRACT.problem),
            Some("application/json") => CONTRACT
                .operation(path.as_str(), &method)
                .and_then(|op| op.responses.get(response.status().as_str())),
            _ => None,
        };
        if let Some(shape) = shape {
            response = output(response, shape)
                .await
                .unwrap_or_else(IntoResponse::into_response);
        }
        response
            .headers_mut()
            .insert(HEADER, HeaderValue::from_static("v1"));
    }
    let vary = match (path.as_str(), current) {
        (
            "/api/v1/admin/lexicon-next/capabilities"
            | "/api/v1/admin/lexicon-next/entries"
            | "/api/v1/admin/lexicon-next/entries/{id}"
            | "/api/v1/admin/lexicon-next/entries/{id}/view"
            | "/api/v1/admin/lexicon-next/entries/{id}/publication"
            | "/api/v1/admin/lexicon-next/entries/{id}/publications",
            v1,
        ) => {
            if v1 {
                "X-TSZ-Meaning, X-TSZ-Next-Meaning-Groups, X-TSZ-Next-Meaning-Group-Subtitles, X-TSZ-Next-Meaning-Metadata"
            } else {
                "X-TSZ-Meaning, X-TSZ-Next-Sense-Groups, X-TSZ-Next-Sense-Group-Subtitles, X-TSZ-Next-Sense-Metadata"
            }
        }
        _ => "X-TSZ-Meaning",
    };
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static(vary));
    response
}
