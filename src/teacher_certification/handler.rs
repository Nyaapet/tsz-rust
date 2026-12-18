use super::{model::*, service};
use crate::api::{ApiJson, ApiPath, ApiQuery};
use crate::{
    admin::{AdminAuth, permissions},
    auth::extract::AuthUser,
    error::AppError,
    state::AppState,
};
use axum::{Json, extract::State, http::StatusCode};
use uuid::Uuid;

const NOTIFICATION_SELECT: &str = "SELECT n.id,n.application_id,n.kind,n.reason,n.created_at,n.read_at,n.wordlist_id,w.name AS wordlist_name,u.display_name AS actor_name,n.amount::text AS amount FROM user_notifications n LEFT JOIN wordlists w ON w.id=n.wordlist_id AND w.owner_user_id=n.user_id AND w.deleted_at IS NULL LEFT JOIN users u ON u.id=n.actor_user_id";

#[utoipa::path(get, path = "/api/v1/me/teacher-certification", tag = "teacher-certification",
    responses((status = 403, description = "phone_binding_required：需先绑定手机号"), (status = 200, body = TeacherCertification), (status = 401)), security(("bearer_auth" = [])))]
pub async fn mine(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<TeacherCertification>, AppError> {
    let teacher_verified = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM teacher_profiles WHERE user_id = $1 AND verified)",
    )
    .bind(auth.subject)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::internal)?;
    let application = sqlx::query_as::<_, TeacherApplication>(
        "SELECT * FROM teacher_applications WHERE user_id = $1 ORDER BY submitted_at DESC, id DESC LIMIT 1",
    ).bind(auth.subject).fetch_optional(&state.pool).await.map_err(AppError::internal)?;
    let files = match &application {
        Some(application) => application_files(&state, application.id).await?,
        None => Vec::new(),
    };
    Ok(Json(TeacherCertification {
        teacher_verified,
        application,
        files,
    }))
}

#[utoipa::path(get, path = "/api/v1/admin/teacher-applications", tag = "teacher-certification",
    params(ListQuery), responses((status = 200, body = TeacherApplicationList), (status = 401), (status = 403)), security(("bearer_auth" = [])))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Json<TeacherApplicationList>, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("teacherapply.access")?;
    let (limit, offset) = query.pagination()?;
    if query
        .status
        .as_deref()
        .is_some_and(|s| !["pending", "approved", "rejected", "revoked"].contains(&s))
    {
        return Err(service::invalid("认证状态无效"));
    }
    let items = sqlx::query_as::<_, TeacherApplication>(
        "SELECT * FROM teacher_applications WHERE ($1::text IS NULL OR status = $1) ORDER BY submitted_at DESC, id DESC LIMIT $2 OFFSET $3",
    ).bind(&query.status).bind(limit).bind(offset).fetch_all(&state.pool).await.map_err(AppError::internal)?;
    let total = sqlx::query_scalar(
        "SELECT count(*) FROM teacher_applications WHERE ($1::text IS NULL OR status = $1)",
    )
    .bind(&query.status)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::internal)?;
    Ok(Json(TeacherApplicationList { items, total }))
}

#[utoipa::path(post, path = "/api/v1/me/teacher-certification/applications", tag = "teacher-certification",
    request_body = SubmitApplication, responses((status = 403, description = "phone_binding_required：需先绑定手机号"), (status = 201, body = TeacherApplication), (status = 401), (status = 409), (status = 422)), security(("bearer_auth" = [])))]
pub async fn submit(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<SubmitApplication>,
) -> Result<(StatusCode, Json<TeacherApplication>), AppError> {
    Ok((
        StatusCode::CREATED,
        Json(service::submit(&state.pool, &auth, input).await?),
    ))
}

#[utoipa::path(post, path = "/api/v1/admin/teacher-applications/{id}/review", tag = "teacher-certification",
    params(("id" = Uuid, Path)), request_body = ReviewApplication,
    responses((status = 200, body = TeacherApplication), (status = 403), (status = 404), (status = 409), (status = 422)), security(("bearer_auth" = [])))]
pub async fn review(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ReviewApplication>,
) -> Result<Json<TeacherApplication>, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("teacherapply.review")?;
    Ok(Json(
        service::review(&state.pool, id, auth.subject, input).await?,
    ))
}

#[utoipa::path(delete, path = "/api/v1/admin/users/{id}/teacher-certification", tag = "teacher-certification",
    params(("id" = Uuid, Path)), request_body = RevokeCertification,
    responses((status = 200), (status = 403), (status = 404), (status = 409), (status = 422)), security(("bearer_auth" = [])))]
pub async fn revoke(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<RevokeCertification>,
) -> Result<Json<serde_json::Value>, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("teacherapply.revoke")?;
    service::revoke(&state.pool, id, auth.subject, &input.reason).await?;
    Ok(Json(serde_json::json!({ "teacher_verified": false })))
}

/// Set status=unread to filter before pagination. Omit status for all notifications.
#[utoipa::path(get, path = "/api/v1/me/notifications", tag = "notifications",
    params(ListQuery), responses((status = 403, description = "phone_binding_required：需先绑定手机号"), (status = 200, body = NotificationList), (status = 401), (status = 422)), security(("bearer_auth" = [])))]
pub async fn notifications(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<axum::response::Response, AppError> {
    let (limit, offset) = query.pagination()?;
    let unread = match query.status.as_deref() {
        None | Some("all") => false,
        Some("unread") => true,
        _ => return Err(service::invalid("通知状态无效")),
    };
    // A concurrent read in another tab must not change the page after counting.
    let mut snapshot = state
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(AppError::internal)?;
    let (total, unread_count, read_before) =
        sqlx::query_as::<_, (i64, i64, chrono::DateTime<chrono::Utc>)>(
            "SELECT count(*), count(*) FILTER (WHERE read_at IS NULL), COALESCE(max(created_at), 'epoch'::timestamptz)
             FROM user_notifications WHERE user_id = $1",
        )
        .bind(auth.subject)
        .fetch_one(&mut *snapshot)
        .await
        .map_err(AppError::internal)?;
    let mut items = sqlx::query_as::<_, UserNotification>(sqlx::AssertSqlSafe(format!(
        "{NOTIFICATION_SELECT} WHERE n.user_id=$1 AND n.created_at <= $2 AND (NOT $3 OR n.read_at IS NULL)
         ORDER BY n.created_at DESC,n.id DESC LIMIT $4 OFFSET $5"
    )))
    .bind(auth.subject)
    .bind(read_before)
    .bind(unread)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut *snapshot)
    .await
    .map_err(AppError::internal)?;
    snapshot.commit().await.map_err(AppError::internal)?;
    for item in &mut items {
        item.localize();
    }
    Ok(notification_response(NotificationList {
        read_before,
        items,
        total: if unread { unread_count } else { total },
        unread_count,
    }))
}

async fn application_files(
    state: &AppState,
    application: Uuid,
) -> Result<Vec<super::files::CertificationFile>, AppError> {
    sqlx::query_as("SELECT f.* FROM teacher_certification_files f JOIN teacher_application_files a ON a.file_id = f.id WHERE a.application_id = $1 ORDER BY a.position")
        .bind(application).fetch_all(&state.pool).await.map_err(AppError::internal)
}

async fn detail(
    state: &AppState,
    id: Uuid,
    owner: Option<Uuid>,
) -> Result<Json<TeacherApplicationDetail>, AppError> {
    let application = sqlx::query_as::<_, TeacherApplication>(
        "SELECT * FROM teacher_applications WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("申请不存在"))?;
    let files = application_files(state, id).await?;
    Ok(Json(TeacherApplicationDetail { application, files }))
}

#[utoipa::path(get, path = "/api/v1/me/teacher-certification/applications/{id}", tag = "teacher-certification",
    params(("id" = Uuid, Path)), responses((status = 403, description = "phone_binding_required：需先绑定手机号"), (status = 200, body = TeacherApplicationDetail), (status = 401), (status = 404)), security(("bearer_auth" = [])))]
pub async fn own_detail(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<TeacherApplicationDetail>, AppError> {
    detail(&state, id, Some(auth.subject)).await
}

#[utoipa::path(get, path = "/api/v1/admin/teacher-applications/{id}", tag = "teacher-certification",
    params(("id" = Uuid, Path)), responses((status = 200, body = TeacherApplicationDetail), (status = 403), (status = 404)), security(("bearer_auth" = [])))]
pub async fn admin_detail(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<TeacherApplicationDetail>, AppError> {
    let authorization = permissions::load(&state, &auth).await?;
    authorization.require("teacherapply.access")?;
    let Json(mut response) = detail(&state, id, None).await?;
    response.files.retain(|file| {
        super::files::material_permission(&file.kind).is_some_and(|key| authorization.has(key))
    });
    Ok(Json(response))
}

#[utoipa::path(patch, path = "/api/v1/me/notifications/read-all", tag = "notifications",
    request_body = ReadAllNotifications,
    responses((status = 200, body = ReadNotificationsResult), (status = 401), (status = 403, description = "phone_binding_required：需先绑定手机号"), (status = 422)), security(("bearer_auth" = [])))]
pub async fn read_all_notifications(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<ReadAllNotifications>,
) -> Result<Json<ReadNotificationsResult>, AppError> {
    let updated = sqlx::query(
        "UPDATE user_notifications SET read_at = now()
         WHERE user_id = $1 AND read_at IS NULL AND created_at <= $2",
    )
    .bind(auth.subject)
    .bind(input.read_before)
    .execute(&state.pool)
    .await
    .map_err(AppError::internal)?
    .rows_affected();
    Ok(Json(ReadNotificationsResult { updated }))
}

#[utoipa::path(patch, path = "/api/v1/me/notifications/{id}/read", tag = "notifications",
    params(("id" = Uuid, Path)), responses((status = 403, description = "phone_binding_required：需先绑定手机号"), (status = 200, body = UserNotification), (status = 401), (status = 404)), security(("bearer_auth" = [])))]
pub async fn read_notification(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<axum::response::Response, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let updated = sqlx::query("UPDATE user_notifications SET read_at = COALESCE(read_at, now()) WHERE id = $1 AND user_id = $2")
        .bind(id).bind(auth.subject).execute(&mut *tx).await.map_err(AppError::internal)?;
    if updated.rows_affected() == 0 {
        return Err(AppError::not_found("通知不存在"));
    }
    let mut notification = sqlx::query_as::<_, UserNotification>(sqlx::AssertSqlSafe(format!(
        "{NOTIFICATION_SELECT} WHERE n.id=$1 AND n.user_id=$2"
    )))
    .bind(id)
    .bind(auth.subject)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    notification.localize();
    Ok(notification_response(notification))
}

fn notification_response(value: impl serde::Serialize) -> axum::response::Response {
    use axum::response::IntoResponse;
    let mut response = Json(value).into_response();
    if let Some(locale) = crate::i18n::output::current_locale() {
        crate::i18n::output::localized_headers(locale, response.headers_mut());
    }
    response
}
