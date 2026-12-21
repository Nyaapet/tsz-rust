//! Ordered wire levels. Keep in sync with public.cefr_levels_through (integration tested).
pub(crate) const LEVELS: [&str; 7] = ["Pre-A1", "A1", "A2", "B1", "B2", "C1", "C2"];

pub(crate) fn rank(level: &str) -> Option<usize> {
    LEVELS.iter().position(|&item| item == level)
}

pub(crate) fn within_level(value: &str, ceiling: &str) -> bool {
    rank(value).zip(rank(ceiling)).is_some_and(|(v, l)| v <= l)
}

use crate::error::AppError;
pub(crate) fn require_pre_a1(negotiated: bool, has_level: bool) -> Result<(), AppError> {
    if has_level && !negotiated {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "此内容包含 Pre-A1 等级，请刷新或升级客户端后重试",
        ));
    }
    Ok(())
}

pub(crate) async fn authorize_pre_a1_edit(
    conn: &mut sqlx::PgConnection,
    negotiated: bool,
    protected: bool,
) -> Result<(), AppError> {
    if !protected {
        return Ok(());
    }
    require_pre_a1(negotiated, true)?;
    let editing = sqlx::query_scalar::<_, bool>(
        "SELECT editing FROM pre_a1_controls WHERE singleton FOR SHARE",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    if !editing {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "暂未开放 Pre-A1 编辑，请保留草稿",
        ));
    }
    sqlx::query("SET LOCAL tsz.pre_a1_editor = 'v1'")
        .execute(conn)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}

pub(crate) fn supports_pre_a1(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-pre-a1")
        .is_some_and(|value| value == "v1")
}

pub(crate) fn contains_pre_a1(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => {
            fields.get("level").is_some_and(|v| v == "Pre-A1")
                || fields.values().any(contains_pre_a1)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_pre_a1),
        _ => false,
    }
}
