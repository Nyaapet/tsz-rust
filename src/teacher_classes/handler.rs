use super::{model::*, service, suggestions};
use crate::wordlists::dto::WordlistItemsQuery;
use crate::wordlists::library::{
    self,
    dto::{LibrarySelection, LibrarySelectionInput},
};

use crate::{
    api::{ApiJson, ApiPath, ApiQuery},
    auth::extract::AuthUser,
    error::AppError,
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use uuid::Uuid;

#[utoipa::path(post,path="/api/v1/teacher/classes/wordlist-selection",tag="teacher-classes",request_body=LibrarySelectionInput,
    responses((status=200,body=LibrarySelection),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn wordlist_selection(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiJson(input): ApiJson<LibrarySelectionInput>,
) -> Result<Json<LibrarySelection>, AppError> {
    let mut tx = super::common::teacher(&state, auth.subject).await?;
    let mut result = library::teaching_selection(&mut tx, auth.subject, input).await?;
    let ids: Vec<_> = result.wordlists.iter().map(|w| w.id).collect();
    result.unshareable_wordlist_ids =
        super::sources::unshareable_ids(&mut tx, auth.subject, &ids).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(result))
}

#[utoipa::path(post,path="/api/v1/teacher/classes/wordlist-matches",tag="teacher-classes",params(ClassSearch),request_body=ClassWordlistQuery,
    responses((status=200,body=TeacherClassList),(status=400),(status=401),(status=403),(status=404),(status=422)),security(("bearer_auth"=[])))]
pub async fn wordlist_matches(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ClassSearch>,
    ApiJson(input): ApiJson<ClassWordlistQuery>,
) -> Result<Json<TeacherClassList>, AppError> {
    Ok(Json(
        service::classes(
            &state.pool,
            auth.subject,
            query,
            Some(&input.wordlist_ids),
            assignment_v2(&headers),
        )
        .await?,
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/classes",tag="teacher-classes",params(ClassSearch),
    responses((status=200,body=TeacherClassList),(status=401),(status=403),(status=422)),security(("bearer_auth"=[])))]
pub async fn classes(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ClassSearch>,
) -> Result<Json<TeacherClassList>, AppError> {
    Ok(Json(
        service::classes(
            &state.pool,
            auth.subject,
            query,
            None,
            assignment_v2(&headers),
        )
        .await?,
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/name-suggestions",tag="teacher-classes",
    params(ClassNameSuggestionQuery),
    responses((status=200,body=ClassNameSuggestions),(status=400),(status=401),(status=403),(status=422),(status=429),(status=500)),
    security(("bearer_auth"=[])))]
pub async fn name_suggestions(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiQuery(query): ApiQuery<ClassNameSuggestionQuery>,
) -> Result<impl IntoResponse, AppError> {
    let result = suggestions::find(&state, auth.subject, query).await?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(result)))
}

#[utoipa::path(post,path="/api/v1/teacher/classes",tag="teacher-classes",request_body=CreateTeacherClass,
    responses((status=201,body=TeacherClass),(status=401),(status=403),(status=422)),security(("bearer_auth"=[])))]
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
    headers: HeaderMap,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<TeacherClass>, AppError> {
    Ok(Json(
        service::detail(&state.pool, auth.subject, id, assignment_v2(&headers)).await?,
    ))
}

#[utoipa::path(patch,path="/api/v1/teacher/classes/{id}",tag="teacher-classes",params(("id"=Uuid,Path)),
    request_body=UpdateClassCampus,
    responses((status=200,body=TeacherClass),(status=400),(status=401),(status=403),(status=404),(status=422)),security(("bearer_auth"=[])))]
pub async fn update_class_campus(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<UpdateClassCampus>,
) -> Result<Json<TeacherClass>, AppError> {
    Ok(Json(
        service::update_campus(
            &state.pool,
            auth.subject,
            id,
            input,
            assignment_v2(&headers),
        )
        .await?,
    ))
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
    headers: HeaderMap,
    ApiPath((id, member_id)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(query): ApiQuery<StudyQuery>,
) -> Result<Json<ClassStudy>, AppError> {
    let mut study = super::reports::study(
        &state,
        auth.subject,
        id,
        member_id,
        query,
        assignment_v2(&headers),
    )
    .await?;
    if !question_types_capable(&headers) {
        for unit in study.wordlists.iter_mut().flat_map(|list| &mut list.units) {
            unit.graded = None;
        }
    }
    Ok(Json(study))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/wordlists",tag="teacher-classes",
 params(("id"=Uuid,Path),("X-TSZ-Class-Reader"=Option<String>,Header,description="v1 includes interaction eligibility")),
 responses((status=200,body=ClassSources),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn sources(
    headers: HeaderMap,
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<ClassSources>, AppError> {
    Ok(Json(
        super::sources::sources(
            &state,
            auth.subject,
            id,
            headers.get("x-tsz-class-reader").is_some_and(|v| v == "v1"),
        )
        .await?,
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
 params(("id"=Uuid,Path),("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 includes missing_starter_students")), request_body=SourceEdit,
 responses((status=200,body=SourcePreview),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn preview_sources(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<SourceEdit>,
) -> Result<Json<SourcePreview>, AppError> {
    let mut preview = super::publish::preview_sources(&state, auth.subject, id, input).await?;
    if !headers.get("x-tsz-next-pre-a1").is_some_and(|v| v == "v1") {
        preview.missing_starter_students = None;
    }
    Ok(Json(preview))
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

pub(crate) fn assignment_v2(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-class-task-types")
        .is_some_and(|v| v == "v2")
}
pub(super) fn question_types_capable(headers: &HeaderMap) -> bool {
    headers
        .get("x-tsz-class-task-types")
        .is_some_and(|v| v == "v1" || v == "v2")
}

#[utoipa::path(get,path="/api/v1/teacher/task-question-types",tag="teacher-classes",
 responses((status=200,body=AssignmentCapabilities),(status=401),(status=403)),security(("bearer_auth"=[])))]
pub async fn task_question_types(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Json<AssignmentCapabilities>, AppError> {
    use crate::learning_tasks::plans::dto::PracticeQuestionType::*;
    let mut tx = super::common::teacher(&state, auth.subject).await?;
    if assignment_v2(&headers) {
        return Ok(Json(AssignmentCapabilities::Current(
            super::publish::assignment::capabilities(&state, &mut tx).await?,
        )));
    }
    Ok(Json(AssignmentCapabilities::Legacy(
        ClassTaskQuestionTypes {
            question_types: [
                SingleChoice,
                MultiSelect,
                Spelling,
                FollowAlong,
                Translation,
            ]
            .into_iter()
            .filter(|kind| super::publish::type_available(&state, *kind))
            .collect(),
        },
    )))
}

#[utoipa::path(get,path="/api/v1/teacher/tasks",tag="teacher-classes",
 params(TaskQuery),
 responses((status=200,body=ClassTasks),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<TaskQuery>,
) -> Result<Json<ClassTasks>, AppError> {
    let mut tasks =
        super::reports::tasks(&state, auth.subject, query, assignment_v2(&headers)).await?;
    if !question_types_capable(&headers) {
        for task in &mut tasks.items {
            task.question_types = None;
        }
    }
    Ok(Json(tasks))
}

#[utoipa::path(get,path="/api/v1/teacher/tasks/{id}",tag="teacher-classes",
 params(("id"=Uuid,Path),ClassFilter),
 responses((status=200,body=ClassTaskDetail),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn task(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ClassFilter>,
) -> Result<Json<ClassTaskDetail>, AppError> {
    let mut detail =
        super::reports::task(&state, auth.subject, id, query, assignment_v2(&headers)).await?;
    if !question_types_capable(&headers) {
        detail.task.question_types = None;
    }
    Ok(Json(detail))
}

#[utoipa::path(post,path="/api/v1/teacher/tasks/preview",tag="teacher-classes",
 request_body=AssignmentPreviewRequest,
 responses((status=200,body=AssignmentPreviewResponse),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn preview_task(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiJson(input): ApiJson<AssignmentPreviewRequest>,
) -> Result<Json<AssignmentPreviewResponse>, AppError> {
    Ok(Json(match input {
        AssignmentPreviewRequest::Current(d) if assignment_v2(&headers) => {
            AssignmentPreviewResponse::Current(Box::new(
                super::publish::assignment::preview(&state, auth.subject, d).await?,
            ))
        }
        AssignmentPreviewRequest::Legacy(d) if !assignment_v2(&headers) => {
            AssignmentPreviewResponse::Legacy(
                super::publish::preview_task(&state, auth.subject, d).await?,
            )
        }
        _ => return Err(super::common::invalid("请使用匹配的任务版本")),
    }))
}

#[utoipa::path(post,path="/api/v1/teacher/tasks/preview/members",tag="teacher-classes",
 request_body=TaskPreviewMembersInput,
 responses((status=200,body=TaskPreviewMembers),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn preview_members(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiJson(input): ApiJson<TaskPreviewMembersInput>,
) -> Result<Json<TaskPreviewMembers>, AppError> {
    if !assignment_v2(&headers) {
        return Err(super::common::changed());
    }
    Ok(Json(
        super::publish::assignment::members(&state, auth.subject, input).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/teacher/tasks",tag="teacher-classes",
 request_body=PublicationRequest,
 responses((status=201,body=ClassTask),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn publish(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiJson(input): ApiJson<PublicationRequest>,
) -> Result<(StatusCode, Json<ClassTask>), AppError> {
    Ok((
        StatusCode::CREATED,
        Json(match input {
            PublicationRequest::Current(d) if assignment_v2(&headers) => {
                super::publish::assignment::publish(&state, auth.subject, d).await?
            }
            PublicationRequest::Legacy(d) if !assignment_v2(&headers) => {
                super::publish::publish(&state, auth.subject, d).await?
            }
            _ => return Err(super::common::invalid("请使用匹配的任务版本")),
        }),
    ))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks",tag="teacher-classes",params(ClassWorkQuery),

 responses((status=200,body=ClassWorks),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn work(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<ClassWorkQuery>,
) -> Result<Json<ClassWorks>, AppError> {
    Ok(Json(
        super::practice::work(&state, &auth, query, assignment_v2(&headers)).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/class-tasks/{id}/next",tag="teacher-classes",
 params(("id"=Uuid,Path)),
 responses((status=200,body=ClassTurn),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn next(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<ClassTurn>, AppError> {
    Ok(Json(
        super::practice::next(
            &state,
            &auth,
            id,
            question_types_capable(&headers),
            assignment_v2(&headers),
        )
        .await?,
    ))
}

#[utoipa::path(post,path="/api/v1/me/class-tasks/{id}/answers",tag="teacher-classes",
 params(("id"=Uuid,Path)), request_body=ClassResponse,
 responses((status=200,body=ClassAnswer),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn answer(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<ClassResponse>,
) -> Result<Json<ClassAnswer>, AppError> {
    Ok(Json(
        super::practice::answer(&state, &auth, id, input, assignment_v2(&headers)).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/joined",tag="teacher-classes",
 responses((status=200,body=StudentClasses),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn joined_classes(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
) -> Result<Json<StudentClasses>, AppError> {
    Ok(Json(
        super::student::joined_classes(&state, &auth, assignment_v2(&headers)).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}",tag="teacher-classes",
 params(("class_id"=Uuid,Path)),
 responses((status=200,body=StudentClass),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_class(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiPath(class_id): ApiPath<Uuid>,
) -> Result<Json<StudentClass>, AppError> {
    Ok(Json(
        super::student::student_class(&state, &auth, class_id, assignment_v2(&headers)).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}/tasks",tag="teacher-classes",
 params(("class_id"=Uuid,Path),ClassSearch),
 responses((status=200,body=StudentClassTasks),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_class_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiPath(class_id): ApiPath<Uuid>,
    ApiQuery(input): ApiQuery<ClassSearch>,
) -> Result<Json<StudentClassTasks>, AppError> {
    Ok(Json(
        super::student::student_class_tasks(
            &state,
            &auth,
            class_id,
            input,
            assignment_v2(&headers),
        )
        .await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}/tasks/{task_id}",tag="teacher-classes",
 params(("class_id"=Uuid,Path),("task_id"=Uuid,Path)),
 responses((status=200,body=StudentClassTask),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_class_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiPath((class_id, task_id)): ApiPath<(Uuid, Uuid)>,
) -> Result<Json<StudentClassTask>, AppError> {
    Ok(Json(
        super::student::student_class_task(
            &state,
            &auth,
            class_id,
            task_id,
            assignment_v2(&headers),
        )
        .await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}/wordlists",tag="teacher-classes",
 params(("class_id"=Uuid,Path),ClassSearch),
 responses((status=200,body=StudentClassSources),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_class_sources(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(class_id): ApiPath<Uuid>,
    ApiQuery(input): ApiQuery<ClassSearch>,
) -> Result<Json<StudentClassSources>, AppError> {
    Ok(Json(
        super::student::student_class_sources(&state, &auth, class_id, input).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}/wordlists/{wordlist_id}",tag="teacher-classes",
 params(("class_id"=Uuid,Path),("wordlist_id"=Uuid,Path)),
 responses((status=200,body=StudentClassReading),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_class_reading(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((class_id, wordlist_id)): ApiPath<(Uuid, Uuid)>,
) -> Result<Json<StudentClassReading>, AppError> {
    Ok(Json(
        super::student::student_class_reading(&state, &auth, class_id, wordlist_id).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}/members",tag="teacher-classes",
 params(("class_id"=Uuid,Path),ClassSearch,("sort"=Option<String>,Query,pattern="^(progress|accuracy)$")),
 responses((status=200,body=StudentClassMembers),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_class_members(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(class_id): ApiPath<Uuid>,
    ApiQuery(input): ApiQuery<MemberQuery>,
) -> Result<Json<StudentClassMembers>, AppError> {
    Ok(Json(
        super::student::student_class_members(&state, &auth, class_id, input).await?,
    ))
}

#[utoipa::path(post,path="/api/v1/me/classes/{class_id}/leave",tag="teacher-classes",
 params(("class_id"=Uuid,Path)),
 request_body=LeaveStudentClass,
 responses((status=204),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn leave_class(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(class_id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<LeaveStudentClass>,
) -> Result<StatusCode, AppError> {
    super::join::leave(&state, auth.subject, class_id, input.membership_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post,path="/api/v1/teacher/tasks/{id}/end",tag="teacher-classes",
 params(("id"=Uuid,Path)), request_body=EndClassTask,
 responses((status=200,body=ClassTask),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn end_task(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<EndClassTask>,
) -> Result<Json<ClassTask>, AppError> {
    Ok(Json(
        super::reports::end(&state, auth.subject, id, input, assignment_v2(&headers)).await?,
    ))
}

#[utoipa::path(get,path="/api/v1/teacher/classes/{id}/wordlists/{wordlist_id}/items",tag="teacher-classes",
 params(("id"=Uuid,Path),("wordlist_id"=Uuid,Path),WordlistItemsQuery),
 responses((status=200,body=crate::wordlists::dto::WordlistItems),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn source_items(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, list)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(query): ApiQuery<WordlistItemsQuery>,
) -> Result<impl IntoResponse, AppError> {
    let mut tx = super::common::teacher(&state, auth.subject).await?;
    super::common::owned(&mut tx, auth.subject, id, false).await?;
    let page = super::reading::items(&mut tx, id, list, query).await?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(page)))
}

#[utoipa::path(get,path="/api/v1/me/classes/{class_id}/wordlists/{wordlist_id}/items",tag="teacher-classes",
 params(("class_id"=Uuid,Path),("wordlist_id"=Uuid,Path),WordlistItemsQuery),
 responses((status=200,body=crate::wordlists::dto::WordlistItems),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)),security(("bearer_auth"=[])))]
pub async fn student_source_items(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, list)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(query): ApiQuery<WordlistItemsQuery>,
) -> Result<impl IntoResponse, AppError> {
    let (mut tx, class) = super::student::active(&state, &auth, id).await?;
    super::student::sources(&mut tx, &class, Some(list), "")
        .await?
        .pop()
        .filter(|s| s.available)
        .ok_or_else(super::common::missing)?;
    let page = super::reading::items(&mut tx, id, list, query).await?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(page)))
}
