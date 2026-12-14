use super::{model::*, service};
use crate::{
    admin::{AdminAuth, authorization::require_super_admin},
    api::{ApiJson, ApiPath, ApiQuery},
    auth::extract::AuthUser,
    error::AppError,
    state::AppState,
};
use axum::{Json, extract::State, http::StatusCode};
use uuid::Uuid;

#[utoipa::path(get,path="/api/v1/admin/campuses",tag="campuses",params(ClassSearch),
    responses((status=200,body=CampusList),(status=401),(status=403),(status=422)),security(("bearer_auth"=[])))]
pub async fn admin_campuses(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<ClassSearch>,
) -> Result<Json<CampusList>, AppError> {
    require_super_admin(&state, &auth).await?;
    Ok(Json(service::campuses(&state.pool, query, false).await?))
}

#[utoipa::path(post,path="/api/v1/admin/campuses",tag="campuses",request_body=CreateCampus,
    responses((status=201,body=Campus),(status=401),(status=403),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn add_campus(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(input): ApiJson<CreateCampus>,
) -> Result<(StatusCode, Json<Campus>), AppError> {
    require_super_admin(&state, &auth).await?;
    Ok((
        StatusCode::CREATED,
        Json(service::add(&state.pool, input).await?),
    ))
}

#[utoipa::path(patch,path="/api/v1/admin/campuses/{id}",tag="campuses",request_body=UpdateCampus,params(("id"=Uuid,Path)),
    responses((status=200,body=Campus),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn edit_campus(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<UpdateCampus>,
) -> Result<Json<Campus>, AppError> {
    require_super_admin(&state, &auth).await?;
    Ok(Json(service::edit(&state.pool, id, input).await?))
}

#[utoipa::path(get,path="/api/v1/teacher/campuses",tag="teacher-classes",params(ClassSearch),
    responses((status=200,body=CampusList),(status=401),(status=403),(status=422)),security(("bearer_auth"=[])))]
pub async fn search_campuses(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ClassSearch>,
) -> Result<Json<CampusList>, AppError> {
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    service::verify(&mut conn, auth.subject).await?;
    drop(conn);
    Ok(Json(service::campuses(&state.pool, query, true).await?))
}

#[utoipa::path(get,path="/api/v1/teacher/classes",tag="teacher-classes",params(ClassSearch),
    responses((status=200,body=TeacherClassList),(status=401),(status=403),(status=422)),security(("bearer_auth"=[])))]
pub async fn classes(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ClassSearch>,
) -> Result<Json<TeacherClassList>, AppError> {
    Ok(Json(
        service::classes(&state.pool, auth.subject, query).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/teacher/classes",tag="teacher-classes",request_body=CreateTeacherClass,
    responses((status=201,body=TeacherClass),(status=401),(status=403),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn create_class(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<CreateTeacherClass>,
) -> Result<(StatusCode, Json<TeacherClass>), AppError> {
    Ok((
        StatusCode::CREATED,
        Json(service::create(&state.pool, auth.subject, input).await?),
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}",tag="teacher-classes",params(("id"=Uuid,Path)),
    responses((status=200,body=TeacherClass),(status=401),(status=403),(status=404)),security(("bearer_auth"=[])))]
pub async fn class_detail(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<TeacherClass>, AppError> {
    Ok(Json(service::detail(&state.pool, auth.subject, id).await?))
}

#[utoipa::path(get,path="/api/v1/me/classes/lookup",tag="teacher-classes",
 params(CodeQuery),
 responses((status=200,body=JoinInfo),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422),(status=429)),security(("bearer_auth"=[])))]
pub async fn lookup(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<CodeQuery>,
) -> Result<Json<JoinInfo>, AppError> {
    Ok(Json(
        super::join::lookup(&state, auth.subject, query).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/me/classes/applications",tag="teacher-classes",
 request_body=ClassCodeInput,
 responses((status=200,body=JoinInfo),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422),(status=429)),security(("bearer_auth"=[])))]
pub async fn apply(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<ClassCodeInput>,
) -> Result<Json<JoinInfo>, AppError> {
    Ok(Json(super::join::apply(&state, auth.subject, input).await?))
}

#[utoipa::path(get,path="/api/v1/me/classes",tag="teacher-classes",

 responses((status=200,body=JoinList),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn mine(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<JoinList>, AppError> {
    Ok(Json(super::join::mine(&state, auth.subject).await?))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/applications",tag="teacher-classes",
 params(("id"=Uuid,Path),ClassSearch),
 responses((status=200,body=ClassRequests),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn applications(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ClassSearch>,
) -> Result<Json<ClassRequests>, AppError> {
    Ok(Json(
        super::join::applications(&state, auth.subject, id, query).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/teacher/classes/{id}/applications/{request_id}",tag="teacher-classes",
 params(("id"=Uuid,Path),("request_id"=Uuid,Path)), request_body=ClassDecision,
 responses((status=204),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn review(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, request_id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(input): ApiJson<ClassDecision>,
) -> Result<StatusCode, AppError> {
    super::join::review(&state, auth.subject, id, request_id, input).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/members",tag="teacher-classes",
 params(("id"=Uuid,Path),MemberQuery),
 responses((status=200,body=ClassMembers),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn members(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<MemberQuery>,
) -> Result<Json<ClassMembers>, AppError> {
    Ok(Json(
        super::reports::members(&state, auth.subject, id, query).await?,
    ))
}

#[utoipa::path(delete,path="/api/v1/teacher/classes/{id}/members/{member_id}",tag="teacher-classes",
 params(("id"=Uuid,Path),("member_id"=Uuid,Path)),
 responses((status=204),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn remove(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, member_id)): ApiPath<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    super::join::remove(&state, auth.subject, id, member_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/members/{member_id}",tag="teacher-classes",
 params(("id"=Uuid,Path),("member_id"=Uuid,Path),StudyQuery),
 responses((status=200,body=ClassStudy),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn study(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, member_id)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(query): ApiQuery<StudyQuery>,
) -> Result<Json<ClassStudy>, AppError> {
    Ok(Json(
        super::reports::study(&state, auth.subject, id, member_id, query).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/wordlists",tag="teacher-classes",
 params(("id"=Uuid,Path)),
 responses((status=200,body=ClassSources),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn sources(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<ClassSources>, AppError> {
    Ok(Json(
        super::sources::sources(&state, auth.subject, id).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/wordlists/{wordlist_id}",tag="teacher-classes",
 params(("id"=Uuid,Path),("wordlist_id"=Uuid,Path)),
 responses((status=200,body=ClassStudyList),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn source(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, wordlist_id)): ApiPath<(Uuid, Uuid)>,
) -> Result<Json<ClassStudyList>, AppError> {
    Ok(Json(
        super::reports::source(&state, auth.subject, id, wordlist_id).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/teacher/classes/{id}/wordlists/preview",tag="teacher-classes",
 params(("id"=Uuid,Path)), request_body=SourceEdit,
 responses((status=200,body=SourcePreview),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn preview_sources(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<SourceEdit>,
) -> Result<Json<SourcePreview>, AppError> {
    Ok(Json(
        super::publish::preview_sources(&state, auth.subject, id, input).await?,
    ))
}

#[utoipa::path(put,path="/api/v1/teacher/classes/{id}/wordlists",tag="teacher-classes",
 params(("id"=Uuid,Path)), request_body=ConfirmSources,
 responses((status=204),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn save_sources(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ConfirmSources>,
) -> Result<StatusCode, AppError> {
    super::publish::save_sources(&state, auth.subject, id, input).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get,path="/api/v1/teacher/tasks",tag="teacher-classes",
 params(TaskQuery),
 responses((status=200,body=ClassTasks),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<TaskQuery>,
) -> Result<Json<ClassTasks>, AppError> {
    Ok(Json(
        super::reports::tasks(&state, auth.subject, query).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/tasks/{id}",tag="teacher-classes",
 params(("id"=Uuid,Path),ClassFilter),
 responses((status=200,body=ClassTaskDetail),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn task(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ClassFilter>,
) -> Result<Json<ClassTaskDetail>, AppError> {
    Ok(Json(
        super::reports::task(&state, auth.subject, id, query).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/teacher/tasks/preview",tag="teacher-classes",
 request_body=TaskDraft,
 responses((status=200,body=TaskPreview),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn preview_task(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<TaskDraft>,
) -> Result<Json<TaskPreview>, AppError> {
    Ok(Json(
        super::publish::preview_task(&state, auth.subject, input).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/teacher/tasks",tag="teacher-classes",
 request_body=PublishTask,
 responses((status=201,body=ClassTask),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn publish(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<PublishTask>,
) -> Result<(StatusCode, Json<ClassTask>), AppError> {
    Ok((
        StatusCode::CREATED,
        Json(super::publish::publish(&state, auth.subject, input).await?),
    ))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks",tag="teacher-classes",params(ClassSearch),

 responses((status=200,body=ClassWorks),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn work(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ClassSearch>,
) -> Result<Json<ClassWorks>, AppError> {
    Ok(Json(super::practice::work(&state, &auth, query).await?))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks/{id}/next",tag="teacher-classes",
 params(("id"=Uuid,Path)),
 responses((status=200,body=ClassTurn),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn next(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<ClassTurn>, AppError> {
    Ok(Json(super::practice::next(&state, &auth, id).await?))
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{id}/answers",tag="teacher-classes",
 params(("id"=Uuid,Path)), request_body=ClassResponse,
 responses((status=200,body=ClassAnswer),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn answer(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<ClassResponse>,
) -> Result<Json<ClassAnswer>, AppError> {
    Ok(Json(
        super::practice::answer(&state, &auth, id, input).await?,
    ))
}
