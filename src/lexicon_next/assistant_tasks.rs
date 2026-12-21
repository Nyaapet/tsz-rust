//! Durable entry-assistant queue. The browser never advances a model run.
use super::{
    assistant_audio::{self, AudioPlan},
    assistant_contract::{
        EntryAssistantIssue, EntryAssistantLatest, EntryAssistantLocale, EntryAssistantRetry,
        EntryAssistantStage, EntryAssistantStart, EntryAssistantStatus, EntryAssistantTask,
    },
    assistant_draft::{self, Basis},
    generation, language,
    publication_model::{NextPublicationBase, NextPublicationPreview},
    repository::{self, AssistantBaseline, SaveCapabilities, SaveOptions},
    save_timing::SaveTiming,
};
use crate::{
    admin::{AdminAuth, AdminRole, permissions},
    api::{ApiJson, ApiPath},
    error::{AppError, ErrorCode},
    state::AppState,
    test_resources,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

use super::example_review_agent::PROFILE;
const MAX_ADVANCES: i32 = 32;

fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::ServiceUnavailable,
        "词条助手暂不可用，草稿已保留",
    )
}
fn conflict() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "词条或任务已变化，请刷新后重试",
    )
}
fn idempotency_conflict() -> AppError {
    AppError::conflict(
        ErrorCode::IdempotencyConflict,
        None,
        "请求标识已用于其他词条助手操作",
    )
}
fn unknown() -> AppError {
    AppError::not_found("entry assistant task not found")
}

pub(super) fn enabled(state: &AppState) -> bool {
    state.lexicon_next_entry_assistant_enabled && state.vocabulary_agent.is_some()
}

fn locale(value: EntryAssistantLocale) -> &'static str {
    match value {
        EntryAssistantLocale::BritishEnglish => "en-GB",
        EntryAssistantLocale::AmericanEnglish => "en-US",
    }
}

pub(super) async fn lock_active_session(
    tx: &mut Transaction<'_, Postgres>,
    auth: &AdminAuth,
) -> Result<(), AppError> {
    // Serialize the commit with a concurrent single-session logout.
    if let Some(session) = auth.session_id {
        sqlx::query("SELECT id FROM admin_refresh_tokens WHERE id=$1 AND admin_id=$2 FOR SHARE")
            .bind(session)
            .bind(auth.subject)
            .fetch_optional(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    let active: bool =
        sqlx::query_scalar("SELECT admin_session_is_active($1,$2,statement_timestamp())")
            .bind(auth.session_id)
            .bind(auth.subject)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    if !active {
        return Err(AppError::unauthorized(
            ErrorCode::InvalidToken,
            "发起会话已失效",
        ));
    }
    Ok(())
}

struct Access {
    revision: i64,
    lifecycle: i64,
    status: String,
}

async fn lock_editor(
    tx: &mut Transaction<'_, Postgres>,
    auth: &AdminAuth,
) -> Result<permissions::AdminAuthorization, AppError> {
    permissions::lock_session(tx, auth, "words.edit").await?;
    let access = permissions::lock(tx, auth.subject).await?;
    access.require("words.access")?;
    access.require("sentences.access")?;
    Ok(access)
}

async fn bind_entry(
    tx: &mut Transaction<'_, Postgres>,
    auth: &AdminAuth,
    entry: Uuid,
    run: Option<&str>,
) -> Result<Access, AppError> {
    let access = lock_editor(tx, auth).await?;
    repository::lock_list_writers(tx).await?;
    let (owner,revision,lifecycle,status):(Uuid,i64,i64,String)=sqlx::query_as("SELECT owner_id,revision,lifecycle_revision,status FROM lexicon_next.entries WHERE id=$1 FOR UPDATE")
        .bind(entry).fetch_optional(&mut **tx).await.map_err(AppError::internal)?.ok_or_else(||AppError::not_found("entry not found"))?;
    access.require_owned_action("words.edit", owner)?;
    let registered = test_resources::entry_run(tx, entry).await?;
    test_resources::require_same_run(run, registered.as_deref())?;
    if let Some(run) = run {
        test_resources::lock_run(tx, auth.subject, run).await?;
    }
    lock_active_session(tx, auth).await?;
    Ok(Access {
        revision,
        lifecycle,
        status,
    })
}

fn require_supported_basis(entry: &super::model::NextEntry) -> Result<(), AppError> {
    super::require_pre_a1(
        false,
        super::requires_pre_a1(&entry.draft)
            || entry
                .sentence_resources
                .iter()
                .flatten()
                .any(|s| super::sentences::has_pre_a1(&s.draft)),
    )
}
async fn basis(
    conn: &mut PgConnection,
    entry: Uuid,
    expected: i64,
    medium: &str,
    access: &Access,
) -> Result<Basis, AppError> {
    if access.revision != expected || access.status == "archived" {
        return Err(conflict());
    }
    let mut entry = repository::get_on(conn, entry).await?;
    if entry.medium_locale.as_deref() != Some(medium) {
        return Err(conflict());
    }
    let id = entry.id;
    super::sentence_drafts::lock_resources(conn, &entry.draft).await?;
    entry.sentence_resources = Some(super::sentence_drafts::resources(conn, &entry.draft).await?);
    entry.dialect_senses =
        Some(super::dialect_pairs::project(conn, id, entry.revision, false).await?);
    require_supported_basis(&entry)?;
    Ok(Basis {
        entry,
        lifecycle: access.lifecycle,
        verified_audio: Default::default(),
    })
}

macro_rules! task_view {
    // The active-task poll does not need to transfer the saved draft snapshot.
    (snapshot $suffix:literal) => { task_view!(",CASE WHEN status IN ('ready','needs_review','needs_attention') THEN basis ELSE 'null'::jsonb END AS basis,preview_token,model", $suffix) };
    ($suffix:literal) => { task_view!("", $suffix) };
    ($extra:literal, $suffix:literal) => { concat!("SELECT jsonb_build_object('task_id',id,'entry_id',entry_id,'base_revision',base_revision,'target_locale',target_locale,
    'medium_locale',medium_locale,'status',status,'stage',stage,'audio_ready',audio_ready,'audio_total',audio_total,'issues',issues) AS view", $extra,
    " FROM lexicon_next.entry_assistant_tasks", $suffix) };
}

#[derive(sqlx::FromRow)]
struct TaskSnapshot {
    view: Value,
    basis: Value,
    preview_token: Option<String>,
    model: String,
}

fn from<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value).map_err(AppError::internal)
}
fn to<T: serde::Serialize>(value: T) -> Result<Value, AppError> {
    serde_json::to_value(value).map_err(AppError::internal)
}

async fn task(conn: &mut PgConnection, id: Uuid) -> Result<EntryAssistantTask, AppError> {
    let row = sqlx::query_scalar::<_, Value>(task_view!(" WHERE id=$1"))
        .bind(id)
        .fetch_optional(conn)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(unknown)?;
    from(row)
}

async fn task_snapshot(conn: &mut PgConnection, id: Uuid) -> Result<TaskSnapshot, AppError> {
    sqlx::query_as::<_, TaskSnapshot>(task_view!(snapshot " WHERE id=$1"))
        .bind(id)
        .fetch_optional(conn)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(unknown)
}

async fn replay(
    conn: &mut PgConnection,
    actor: Uuid,
    request: Uuid,
    payload: &Value,
) -> Result<Option<Uuid>, AppError> {
    let command:Option<(Uuid,Value)>=sqlx::query_as("SELECT task_id,payload FROM lexicon_next.entry_assistant_commands WHERE actor_id=$1 AND request_id=$2")
        .bind(actor).bind(request).fetch_optional(conn).await.map_err(AppError::internal)?;
    command
        .map(|(id, previous)| {
            if previous == *payload {
                Ok(id)
            } else {
                Err(idempotency_conflict())
            }
        })
        .transpose()
}

async fn record(
    conn: &mut PgConnection,
    actor: Uuid,
    request: Uuid,
    id: Uuid,
    payload: &Value,
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO lexicon_next.entry_assistant_commands(actor_id,request_id,task_id,payload) VALUES($1,$2,$3,$4)")
        .bind(actor).bind(request).bind(id).bind(payload).execute(conn).await.map_err(AppError::internal)?;
    Ok(())
}

async fn active(
    conn: &mut PgConnection,
    entry: Uuid,
) -> Result<Option<(Uuid, Uuid, i64, String, String)>, AppError> {
    sqlx::query_as("SELECT id,actor_id,base_revision,target_locale,model FROM lexicon_next.entry_assistant_tasks WHERE entry_id=$1 AND status IN ('queued','running')")
        .bind(entry).fetch_optional(conn).await.map_err(AppError::internal)
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/entries/{id}/assistant-tasks",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("X-TSZ-Test-Run"=Option<String>,Header)),request_body=EntryAssistantStart,responses((status=200,body=EntryAssistantTask),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub async fn start(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(entry): ApiPath<Uuid>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<EntryAssistantStart>,
) -> Result<Json<EntryAssistantTask>, AppError> {
    if !enabled(&state) {
        return Err(unavailable());
    }
    if input.request_id.is_nil() || input.base_revision < 1 {
        return Err(language::invalid());
    }
    language::require_medium(&input.medium_locale)?;
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let access = bind_entry(&mut tx, &auth, entry, run.as_deref()).await?;
    let target = locale(input.target_locale);
    let payload = json!([
        "start",
        entry,
        input.base_revision,
        target,
        input.medium_locale
    ]);
    if let Some(id) = replay(&mut tx, auth.subject, input.request_id, &payload).await? {
        let view = task_snapshot(&mut tx, id).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(Json(
            check_ready_view(&state, &auth, run.as_deref(), view).await?,
        ));
    }
    let basis = basis(
        &mut tx,
        entry,
        input.base_revision,
        &input.medium_locale,
        &access,
    )
    .await?;
    // Only release incompatible work that no worker currently owns. An existing
    // request ID was handled above and still refers to its original task.
    let stale = issue(
        entry,
        "assistant_configuration_conflict",
        "任务使用旧版配置，草稿已保留，请新建任务",
    );
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='conflict',issues=$3,lease_id=NULL,lease_until=NULL
        WHERE entry_id=$1 AND model<>$2 AND status IN ('queued','running')
        AND (lease_until IS NULL OR lease_until<=clock_timestamp())")
        .bind(entry).bind(PROFILE).bind(to([stale])?).execute(&mut *tx).await.map_err(AppError::internal)?;
    let id = if let Some((id, actor, revision, selected, profile)) = active(&mut tx, entry).await? {
        if actor != auth.subject
            || revision != input.base_revision
            || selected != target
            || profile != PROFILE
        {
            return Err(conflict());
        }
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO lexicon_next.entry_assistant_tasks(id,entry_id,actor_id,security_version,session_id,base_revision,target_locale,medium_locale,model,test_run,status,stage,basis,run_id)
          VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'queued','generate',$11,$12)")
            .bind(id).bind(entry).bind(auth.subject).bind(auth.security_version).bind(auth.session_id).bind(input.base_revision).bind(target).bind(&input.medium_locale)
            .bind(PROFILE).bind(run).bind(to(basis)?).bind(Uuid::now_v7()).execute(&mut *tx).await.map_err(AppError::internal)?;
        id
    };
    record(&mut tx, auth.subject, input.request_id, id, &payload).await?;
    let result = task(&mut tx, id).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(result))
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/entries/{id}/assistant-tasks/latest",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("X-TSZ-Test-Run"=Option<String>,Header)),responses((status=200,body=EntryAssistantLatest),(status=401),(status=403),(status=404),(status=503)))]
pub async fn latest(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(entry): ApiPath<Uuid>,
    headers: HeaderMap,
) -> Result<Json<EntryAssistantLatest>, AppError> {
    if !enabled(&state) {
        return Err(unavailable());
    }
    let (_, run) = test_resources::scoped_state(&state, &headers, auth.subject, true)?;
    let access = permissions::reload(&state, &auth).await?;
    access.require("sentences.access")?;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM lexicon_next.entries WHERE id=$1")
        .bind(entry)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("entry not found"))?;
    access.require_owned_action("words.edit", owner)?;
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    let registered = test_resources::entry_run(&mut conn, entry).await?;
    test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
    let row = sqlx::query_as::<_, TaskSnapshot>(task_view!(snapshot
        " WHERE entry_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1"
    ))
    .bind(entry)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    drop(conn);
    let task = match row {
        Some(view) => Some(check_ready_view(&state, &auth, run.as_deref(), view).await?),
        None => None,
    };
    Ok(Json(EntryAssistantLatest { task }))
}

async fn check_ready_view(
    state: &AppState,
    auth: &AdminAuth,
    run: Option<&str>,
    snapshot: TaskSnapshot,
) -> Result<EntryAssistantTask, AppError> {
    let TaskSnapshot {
        view,
        basis,
        preview_token,
        model: profile,
    } = snapshot;
    let mut view: EntryAssistantTask = from(view)?;
    let review_attention = matches!(view.stage, EntryAssistantStage::PublicationCheck)
        && matches!(view.status, EntryAssistantStatus::NeedsAttention)
        && view
            .issues
            .iter()
            .any(|issue| review_attention_field(&issue.field));
    if !review_attention
        && !matches!(
            view.status,
            EntryAssistantStatus::Ready | EntryAssistantStatus::NeedsReview
        )
    {
        return Ok(view);
    }
    let saved: Basis = from(basis)?;
    let mut read_confirmations = matches!(view.status, EntryAssistantStatus::NeedsReview);
    if !read_confirmations
        && (profile == PROFILE
            || !review_attention && matches!(view.status, EntryAssistantStatus::Ready))
    {
        match check(state, auth, &saved, run, true).await {
            Ok(current) if review_attention => {
                // Recovery can change the evidence without changing the task row. Do not wake the worker.
                if current.can_publish {
                    view.status = EntryAssistantStatus::Ready;
                } else if only_confirmations(&current) {
                    view.status = EntryAssistantStatus::NeedsReview;
                }
                view.issues = from(to(current.issues)?)?;
                return Ok(view);
            }
            Ok(current)
                if current.can_publish
                    && preview_token.as_deref() == Some(current.preview_token.as_str()) =>
            {
                return Ok(view);
            }
            Err(error) if review_attention && error.status_code() == StatusCode::FORBIDDEN => {
                // Editors can confirm the recovered result even if they cannot publish it.
                read_confirmations = true;
            }
            _ => {}
        }
    }
    if profile == PROFILE
        && read_confirmations
        && let Ok(issues) = super::review_items::confirmable(
            state,
            auth,
            saved.entry.id,
            saved.entry.revision,
            saved.lifecycle,
            &headers(run)?,
        )
        .await
        && !issues.is_empty()
    {
        view.status = EntryAssistantStatus::NeedsReview;
        view.issues = from(to(issues)?)?;
        return Ok(view);
    }
    view.status = EntryAssistantStatus::NeedsAttention;
    let (field, message) = if profile != PROFILE {
        (
            "assistant_configuration_conflict",
            "旧任务待确认状态已过期，请在当前草稿执行发布检查",
        )
    } else {
        (
            "assistant_readiness_stale",
            "保存内容或发布条件已变化，请重新检查任务",
        )
    };
    view.issues = vec![issue(view.entry_id, field, message)];
    Ok(view)
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/entries/{id}/assistant-tasks/{task_id}/retry",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("id"=Uuid,Path),("task_id"=Uuid,Path),("X-TSZ-Test-Run"=Option<String>,Header)),request_body=EntryAssistantRetry,responses((status=200,body=EntryAssistantTask),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub async fn retry(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath((entry, id)): ApiPath<(Uuid, Uuid)>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<EntryAssistantRetry>,
) -> Result<Json<EntryAssistantTask>, AppError> {
    if !enabled(&state) {
        return Err(unavailable());
    }
    if input.request_id.is_nil() || input.base_revision < 1 {
        return Err(language::invalid());
    }
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let access = bind_entry(&mut tx, &auth, entry, run.as_deref()).await?;
    let (
        actor,
        status,
        medium,
        prior,
        has_plan,
        stage,
        can_resume_generation,
        profile,
        config_conflict,
        input_limit,
        result_unknown,
        budget_exhausted,
    ): (
        Uuid,
        String,
        String,
        Value,
        bool,
        String,
        bool,
        String,
        bool,
        bool,
        bool,
        bool,
    ) = sqlx::query_as(
        "SELECT actor_id,status,medium_locale,basis,save_plan IS NOT NULL,stage,
        agent_request IS NOT NULL AND NOT COALESCE((agent_result->>'done')::boolean,false),model,
        issues @> '[{\"field\":\"assistant_configuration_conflict\"}]'::jsonb,
        (issues @> '[{\"field\":\"assistant_input_limit\"}]'::jsonb OR
         COALESCE((agent_result->'steps') @> '[{\"error\":\"entry_assistant_input_limit\"}]'::jsonb, false)),
        (issues @> '[{\"field\":\"assistant_usage_unknown\"}]'::jsonb OR
         COALESCE((agent_result->'steps') @> '[{\"error\":\"result_unknown\"}]'::jsonb, false)),
         (issues @> '[{\"field\":\"assistant_budget_exhausted\"}]'::jsonb OR
          COALESCE((agent_result->>'done')::boolean AND (agent_result->'steps') @> '[{\"error\":\"entry_assistant_budget_exhausted\"}]'::jsonb, false))
        FROM lexicon_next.entry_assistant_tasks WHERE entry_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(entry)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(unknown)?;
    if actor != auth.subject {
        return Err(AppError::forbidden(
            ErrorCode::Forbidden,
            "只能重试自己发起的任务",
        ));
    }
    let payload = json!(["retry", entry, id, input.base_revision]);
    if let Some(receipt) = replay(&mut tx, actor, input.request_id, &payload).await? {
        let view = task_snapshot(&mut tx, receipt).await?;
        tx.commit().await.map_err(AppError::internal)?;
        return Ok(Json(
            check_ready_view(&state, &auth, run.as_deref(), view).await?,
        ));
    }
    if profile != PROFILE || config_conflict {
        return Err(conflict());
    }
    let latest: Uuid = sqlx::query_scalar("SELECT id FROM lexicon_next.entry_assistant_tasks WHERE entry_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(entry).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    if latest != id {
        return Err(conflict());
    }
    let post_save = matches!(stage.as_str(), "audio" | "publication_check")
        || (stage == "save" && status == "needs_attention");
    if !(matches!(status.as_str(), "failed" | "conflict")
        || post_save
            && matches!(
                status.as_str(),
                "ready" | "needs_review" | "needs_attention"
            ))
        || active(&mut tx, entry).await?.is_some()
    {
        return Err(conflict());
    }
    let basis = basis(&mut tx, entry, input.base_revision, &medium, &access).await?;
    let prior: Basis = from(prior)?;
    let unchanged = prior.entry.revision == basis.entry.revision
        && prior.lifecycle == basis.lifecycle
        && prior.entry.owner_id == basis.entry.owner_id
        && revisions(&prior) == revisions(&basis);
    let resume_original = status == "failed"
        && stage == "generate"
        && unchanged
        && can_resume_generation
        && !result_unknown;
    // The saved envelope is evidence that a request may have been dispatched,
    // even when no upstream result arrived. Never replace an unresolved run.
    if stage == "generate" && (result_unknown || (can_resume_generation && !resume_original)) {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "原模型调用结果尚未确认，不能开启新的付费运行，请核对原调用回执",
        ));
    }
    // A different draft is not proof that the failed stage now fits the model budget.
    if input_limit {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "原任务因模型输入超限停止，请缩减相关内容后明确发起新任务",
        ));
    }
    if budget_exhausted {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "原任务的模型调用预算已耗尽，不能通过重试重置预算，请明确发起新任务",
        ));
    }
    if post_save {
        sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='queued',stage='audio',basis=$2,base_revision=$3,
            security_version=$4,session_id=$5,issues='[]',preview_token=NULL,save_plan=NULL,
            audio_pending=CASE WHEN $6 THEN audio_pending ELSE NULL END,
            audio_ready=CASE WHEN $6 THEN audio_ready ELSE 0 END,
            next_run_at=clock_timestamp(),lease_id=NULL,lease_until=NULL WHERE id=$1")
            .bind(id).bind(to(basis)?).bind(input.base_revision).bind(auth.security_version).bind(auth.session_id).bind(unchanged)
            .execute(&mut *tx).await.map_err(AppError::internal)?;
    } else if status == "failed" && has_plan && unchanged {
        // Same draft, same node IDs: a save-only retry needs no model call.
        sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='queued',stage='save',security_version=$2,session_id=$3,issues='[]',
            next_run_at=clock_timestamp(),lease_id=NULL,lease_until=NULL WHERE id=$1")
            .bind(id).bind(auth.security_version).bind(auth.session_id).execute(&mut *tx).await.map_err(AppError::internal)?;
    } else if resume_original {
        // An unacknowledged advance may have saved its candidates upstream.
        sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='queued',security_version=$2,session_id=$3,
            generated_calls=0,issues='[]',next_run_at=clock_timestamp(),lease_id=NULL,lease_until=NULL WHERE id=$1")
            .bind(id).bind(auth.security_version).bind(auth.session_id).execute(&mut *tx).await.map_err(AppError::internal)?;
    } else {
        sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='queued',stage='generate',base_revision=$2,basis=$3,run_id=$4,
          security_version=$5,session_id=$6,agent_request=NULL,agent_result=NULL,save_plan=NULL,generated_calls=0,issues='[]',audio_total=0,audio_ready=0,audio_pending=NULL,preview_token=NULL,
          next_run_at=clock_timestamp(),lease_id=NULL,lease_until=NULL WHERE id=$1")
            .bind(id).bind(input.base_revision).bind(to(basis)?).bind(Uuid::now_v7()).bind(auth.security_version).bind(auth.session_id)
            .execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    record(&mut tx, actor, input.request_id, id, &payload).await?;
    let result = task(&mut tx, id).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(result))
}

#[derive(sqlx::FromRow)]
struct Claim {
    id: Uuid,
    entry_id: Uuid,
    actor_id: Uuid,
    security_version: i64,
    session_id: Option<Uuid>,
    target_locale: String,
    medium_locale: String,
    model: String,
    test_run: Option<String>,
    basis: Value,
    run_id: Uuid,
    generated_calls: i32,
    agent_request: Option<Value>,
    save_plan: Option<Value>,
    stage: String,
    audio_pending: Option<Value>,
    issues: Value,
    lease_id: Uuid,
    queue_ms: i64,
    age_ms: i64,
}

#[derive(Clone, Copy, Debug)]
enum Lane {
    General,
    SaveOnly,
}

async fn claim(state: &AppState, lane: Lane) -> Result<Option<Claim>, AppError> {
    sqlx::query_as(
        "WITH due AS (
            SELECT id, greatest(next_run_at, lease_until) AS eligible_at
            FROM lexicon_next.entry_assistant_tasks
            WHERE status IN ('queued','running') AND next_run_at<=clock_timestamp()
              AND (lease_until IS NULL OR lease_until<=clock_timestamp())
              AND (NOT $2 OR (stage='save' AND save_plan IS NOT NULL))
            ORDER BY next_run_at,id LIMIT 1 FOR UPDATE SKIP LOCKED
         )
         UPDATE lexicon_next.entry_assistant_tasks AS t
         SET status='running',lease_id=$1,lease_until=clock_timestamp()+interval '90 seconds'
         FROM due WHERE t.id=due.id
         RETURNING t.*,
            (extract(epoch FROM clock_timestamp()-due.eligible_at)*1000)::bigint AS queue_ms,
            (extract(epoch FROM clock_timestamp()-t.created_at)*1000)::bigint AS age_ms",
    )
    .bind(Uuid::now_v7())
    .bind(matches!(lane, Lane::SaveOnly))
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::internal)
}

async fn owner_is_current(
    state: &AppState,
    auth: &AdminAuth,
    job: &Claim,
    saved: &Basis,
) -> Result<(), AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    current_basis(&mut tx, auth, job, saved).await?;
    tx.commit().await.map_err(AppError::internal)
}

async fn current_basis(
    tx: &mut Transaction<'_, Postgres>,
    auth: &AdminAuth,
    job: &Claim,
    saved: &Basis,
) -> Result<Basis, AppError> {
    let access = bind_entry(tx, auth, job.entry_id, job.test_run.as_deref()).await?;
    if access.lifecycle != saved.lifecycle {
        return Err(conflict());
    }
    let current = basis(
        tx,
        job.entry_id,
        saved.entry.revision,
        &job.medium_locale,
        &access,
    )
    .await?;
    if revisions(&current) != revisions(saved) {
        return Err(conflict());
    }
    Ok(current)
}

fn audio_total(basis: &Basis) -> i32 {
    basis
        .entry
        .sentence_resources
        .iter()
        .flatten()
        .map(|sentence| sentence.draft.variants.len())
        .sum::<usize>() as i32
}

fn headers(run: Option<&str>) -> Result<HeaderMap, AppError> {
    let mut headers = HeaderMap::new();
    for name in ["x-tsz-next-grammar", "x-tsz-next-grammar-multi-sub-pos"] {
        headers.insert(name, axum::http::HeaderValue::from_static("v1"));
    }
    headers.insert(
        super::review_items::HEADER,
        "v1".parse().expect("version is a constant"),
    );
    if let Some(run) = run {
        headers.insert(
            test_resources::HEADER,
            run.parse().map_err(AppError::internal)?,
        );
    }
    Ok(headers)
}

async fn audio_step(
    state: &AppState,
    auth: &AdminAuth,
    job: &Claim,
    saved: &Basis,
) -> Result<(), AppError> {
    owner_is_current(state, auth, job, saved).await?;
    let (scoped, run) = test_resources::scoped_state(
        state,
        &headers(job.test_run.as_deref())?,
        auth.subject,
        true,
    )?;
    let verified = job.audio_pending.is_none().then_some(&saved.verified_audio);
    let inventory =
        assistant_audio::inventory(&scoped, &saved.entry, &job.medium_locale, verified).await?;
    let Some(target) = inventory.first_missing else {
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        current_basis(&mut tx, auth, job, saved).await?;
        sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET stage='publication_check',basis=basis-'verified_audio',audio_ready=$3,audio_total=$4,audio_pending=NULL,
          issues='[]',lease_id=NULL,lease_until=NULL,next_run_at=clock_timestamp()
          WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
          .bind(job.id).bind(job.lease_id).bind(inventory.ready).bind(inventory.total).execute(&mut *tx).await.map_err(AppError::internal)?;
        return tx.commit().await.map_err(AppError::internal);
    };
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let current = current_basis(&mut tx, auth, job, saved).await?;
    let access = permissions::lock(&mut tx, auth.subject).await?;
    let owner = current
        .entry
        .sentence_resources
        .iter()
        .flatten()
        .find(|sentence| sentence.id == target.sentence())
        .ok_or_else(conflict)?
        .owner_id;
    access.require_owned_action("sentences.edit", owner)?;
    access.require("speech.generate")?;
    let sentence_run = test_resources::sentence_run(&mut tx, target.sentence()).await?;
    test_resources::require_same_run(run.as_deref(), sentence_run.as_deref())?;
    let prior: Option<AudioPlan> = job.audio_pending.clone().map(from).transpose()?;
    let plan = if let Some(plan) = prior.filter(|plan| plan.matches(&target)) {
        plan
    } else {
        assistant_audio::plan(&mut tx, &current.entry, target).await?
    };
    let leased=sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET audio_ready=$3,audio_total=$4,audio_pending=$5,
        lease_until=clock_timestamp()+interval '90 seconds' WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
        .bind(job.id).bind(job.lease_id).bind(inventory.ready).bind(inventory.total).bind(to(&plan)?)
        .execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
    if leased == 0 {
        return Ok(());
    }
    tx.commit().await.map_err(AppError::internal)?;

    let asset = plan.generate(&scoped, auth, run.as_deref()).await?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let mut current = current_basis(&mut tx, auth, job, saved).await?;
    permissions::lock(&mut tx, auth.subject)
        .await?
        .require("speech.generate")?;
    let change = plan.change(&current.entry, &job.medium_locale, asset)?;
    super::sentence_drafts::save_changes(
        &mut tx,
        auth,
        &current.entry,
        &current.entry.draft,
        vec![change],
        run.as_deref(),
        false,
    )
    .await?;
    current.entry.sentence_resources =
        Some(super::sentence_drafts::resources(&mut tx, &current.entry.draft).await?);
    current.verified_audio = inventory.verified;
    let updated=sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET basis=$3,audio_ready=$4,audio_total=$5,audio_pending=NULL,
        lease_id=NULL,lease_until=NULL,next_run_at=clock_timestamp() WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
        .bind(job.id).bind(job.lease_id).bind(to(&current)?).bind(inventory.ready+1).bind(inventory.total)
        .execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
    if updated == 0 {
        return Ok(());
    }
    tx.commit().await.map_err(AppError::internal)
}

async fn check(
    state: &AppState,
    auth: &AdminAuth,
    saved: &Basis,
    run: Option<&str>,
    poll_only: bool,
) -> Result<NextPublicationPreview, AppError> {
    super::publications::preview_entry(
        state.clone(),
        auth.clone(),
        saved.entry.id,
        headers(run)?,
        NextPublicationBase {
            poll_only,
            base_revision: saved.entry.revision,
            base_lifecycle_revision: saved.lifecycle,
        },
        None,
    )
    .await
}

fn review_attention_field(field: &str) -> bool {
    matches!(
        field,
        "sentence_review_unknown"
            | "sentence_review_failed"
            | "sentence_review_input_limit"
            | "sentence_review_recoverable"
            | "sentence_review_status_unavailable"
    )
}

fn only_confirmations(preview: &NextPublicationPreview) -> bool {
    !preview.issues.is_empty()
        && preview
            .issues
            .iter()
            .all(|issue| issue.review_item_id.is_some() && issue.content_version.is_some())
}

/// An in-flight synthesis has no publishable result. Fence the current
/// editor and versions without serializing this wait with unrelated saves.
async fn wait_for_form_audio(
    state: &AppState,
    auth: &AdminAuth,
    job: &Claim,
    saved: &Basis,
) -> Result<bool, AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let access = lock_editor(&mut tx, auth).await?;
    // Without the list lock, follow the purge path's run-before-entry order.
    let run = test_resources::entry_run(&mut tx, job.entry_id).await?;
    test_resources::require_same_run(job.test_run.as_deref(), run.as_deref())?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_registered_run(&mut tx, auth.subject, run).await?;
    }
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_id FROM lexicon_next.entries
         WHERE id=$1 AND revision=$2 AND lifecycle_revision=$3
           AND medium_locale=$4 AND status<>'archived' FOR SHARE",
    )
    .bind(job.entry_id)
    .bind(saved.entry.revision)
    .bind(saved.lifecycle)
    .bind(&job.medium_locale)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let owner = owner.ok_or_else(conflict)?;
    access.require_owned_action("words.edit", owner)?;
    access.require_owned_action("words.publish", owner)?;
    lock_active_session(&mut tx, auth).await?;
    let expected = revisions(saved);
    if !expected.is_empty() {
        let current: Vec<(Uuid, i64, Uuid)> = sqlx::query_as(
            "SELECT id,revision,owner_id FROM lexicon_next.sentences WHERE id=ANY($1) ORDER BY id FOR SHARE",
        )
        .bind(expected.keys().copied().collect::<Vec<_>>())
        .fetch_all(&mut *tx).await.map_err(AppError::internal)?;
        if current.len() != expected.len() {
            return Err(conflict());
        }
        for (id, revision, owner) in current {
            if expected.get(&id) != Some(&revision) {
                return Err(conflict());
            }
            access.require_owned_action("sentences.publish", owner)?;
        }
    }
    let Some((node, message)) = super::form_audio_preparation::running_progress(
        &mut tx,
        job.entry_id,
        saved.entry.revision,
        saved.lifecycle,
    )
    .await?
    else {
        tx.rollback().await.map_err(AppError::internal)?;
        return Ok(false);
    };
    let progress = issue(node, "form_audio_preparing", &message);
    sqlx::query(
        "UPDATE lexicon_next.entry_assistant_tasks
         SET issues=$3,preview_token=NULL,lease_id=NULL,lease_until=NULL,
             next_run_at=clock_timestamp()+interval '1 second'
         WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()",
    )
    .bind(job.id)
    .bind(job.lease_id)
    .bind(to([progress])?)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(true)
}

async fn publication_step(
    state: &AppState,
    auth: &AdminAuth,
    job: &Claim,
    saved: &Basis,
) -> Result<(), AppError> {
    let previous = job.issues.as_array().map(Vec::as_slice).unwrap_or_default();
    let poll = previous
        .iter()
        .any(|issue| issue["field"] == "form_audio_preparing");
    if poll && previous.len() == 1 && wait_for_form_audio(state, auth, job, saved).await? {
        return Ok(());
    }
    owner_is_current(state, auth, job, saved).await?;
    let preview = check(state, auth, saved, job.test_run.as_deref(), poll).await?;
    let status = if preview.can_publish && preview.issues.is_empty() {
        "ready"
    } else if preview
        .issues
        .iter()
        .any(|issue| issue.field == "sentence_review_queued")
    {
        "running"
    } else if preview
        .issues
        .iter()
        .any(|issue| review_attention_field(&issue.field))
    {
        "needs_attention"
    } else if preview.issues.iter().any(|issue| {
        matches!(
            issue.field.as_str(),
            "sentence_review_pending" | "form_audio_preparing"
        )
    }) {
        "running"
    } else if only_confirmations(&preview) {
        "needs_review"
    } else {
        "needs_attention"
    };
    let mut issues: Vec<EntryAssistantIssue> = from(to(&preview.issues)?)?;
    for issue in &mut issues {
        // Audio issues from the precheck use a sentence-variant node ID.
        if issue.field == "audio_assets" && issue.variant_id.is_none() {
            *issue =
                assistant_audio::issue(&saved.entry, issue.node_id, &issue.field, &issue.message);
        }
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    current_basis(&mut tx, auth, job, saved).await?;
    permissions::lock(&mut tx, auth.subject)
        .await?
        .require_owned_action("words.publish", saved.entry.owner_id)?;
    let age_ms: Option<i64> = sqlx::query_scalar(
        "UPDATE lexicon_next.entry_assistant_tasks SET status=$3,issues=$4,preview_token=$5,
         lease_id=NULL,lease_until=NULL,next_run_at=clock_timestamp()+interval '1 second'
         WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()
         RETURNING (extract(epoch FROM clock_timestamp()-created_at)*1000)::bigint",
    )
    .bind(job.id)
    .bind(job.lease_id)
    .bind(status)
    .bind(to(&issues)?)
    .bind((status == "ready").then_some(preview.preview_token))
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    if let Some(age_ms) = age_ms
        && status != "running"
    {
        tracing::info!(
            event = "lexicon_next_assistant_check",
            status,
            age_ms,
            unknown_items = issues
                .iter()
                .filter(|issue| issue.field == "sentence_review_unknown")
                .count(),
            advances = job.generated_calls,
        );
    }
    Ok(())
}

fn revisions(basis: &Basis) -> std::collections::BTreeMap<Uuid, i64> {
    basis
        .entry
        .sentence_resources
        .iter()
        .flatten()
        .map(|row| (row.id, row.revision))
        .collect()
}

fn issue(entry: Uuid, field: &str, message: &str) -> EntryAssistantIssue {
    EntryAssistantIssue {
        node_id: entry,
        field: field.into(),
        message: message.into(),
        sense_id: None,
        sentence_id: None,
        variant_id: None,
        target_locale: None,
        translation_id: None,
        review_item_id: None,
        content_version: None,
    }
}

async fn work(state: &AppState, job: &Claim) -> Result<(), AppError> {
    if job.model != PROFILE {
        return Err(AppError::conflict(
            ErrorCode::IdempotencyConflict,
            None,
            "旧模型配置已停止",
        ));
    }
    let auth = AdminAuth {
        subject: job.actor_id,
        security_version: job.security_version,
        session_id: job.session_id,
        role: AdminRole::Admin,
        active_admin: Arc::default(),
        authorization: Arc::default(),
    };
    let saved: Basis = from(job.basis.clone())?;
    require_supported_basis(&saved.entry)?;
    if job.stage == "audio" {
        return audio_step(state, &auth, job, &saved).await;
    }
    if job.stage == "publication_check" {
        return publication_step(state, &auth, job, &saved).await;
    }
    if let Some(plan) = &job.save_plan {
        let plan: super::model::SaveNextDraft = from(plan.clone())?;
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        let has_changes = plan.dialect_changes.len() + plan.sentence_changes.len() > 0
            || to(&plan.draft)? != to(&saved.entry.draft)?;
        let current = if has_changes {
            let baseline = AssistantBaseline {
                lifecycle: saved.lifecycle,
                sentences: revisions(&saved),
            };
            let mut timing = SaveTiming::new(plan.draft.senses.len());
            let entry = repository::save_in_tx(
                &mut tx,
                &auth,
                job.entry_id,
                plan,
                job.test_run.as_deref(),
                &mut timing,
                SaveOptions {
                    assistant: Some(&baseline),
                    capabilities: SaveCapabilities {
                        pre_a1: false,
                        sentences: true,
                        sentence_drafts: true,
                        relations: true,
                        pairs: true,
                        grammar_audio: true,
                        grammar_multi_sub_pos: true,
                        grammar_form_links: true,
                        sense_metadata: true,
                        sense_group_subtitles: true,
                        equivalent_metadata: true,
                        definition_details: true,
                        definition_associations: true,
                    },
                },
            )
            .await?;
            Basis {
                entry,
                lifecycle: saved.lifecycle,
                verified_audio: Default::default(),
            }
        } else {
            current_basis(&mut tx, &auth, job, &saved).await?
        };
        let revision = current.entry.revision;
        let total = audio_total(&current);
        // Fence the atomic write: if the lease expired or another worker owns it,
        // rolling back also rolls back every generated word and sentence change.
        let count=sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status='queued',stage='audio',base_revision=$3,audio_total=$4,basis=$5,save_plan=NULL,issues='[]',lease_until=NULL,lease_id=NULL,next_run_at=clock_timestamp()
           WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
            .bind(job.id).bind(job.lease_id).bind(revision).bind(total).bind(to(current)?)
            .execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
        if count == 0 {
            return Ok(());
        }
        return tx.commit().await.map_err(AppError::internal);
    }
    if job.stage != "generate" || job.generated_calls >= MAX_ADVANCES {
        return Err(unavailable());
    }
    owner_is_current(state, &auth, job, &saved).await?;
    let input = assistant_draft::input(
        &saved,
        job.actor_id,
        job.run_id,
        &job.target_locale,
        &job.medium_locale,
    )?;
    let wire: Value = if let Some(wire) = &job.agent_request {
        wire.clone()
    } else {
        let request = generation::assistant_request(state, &auth, job.entry_id, &input).await?;
        let mut wire: Value = serde_json::from_str(&request).map_err(AppError::internal)?;
        let hints = assistant_draft::example_sense_hints(
            &saved,
            job.actor_id,
            &job.target_locale,
            &job.medium_locale,
        );
        if !hints.is_empty() {
            wire["scope"]["example_sense_hints"] = json!(hints);
        }
        wire
    };
    // Persist the exact upstream envelope before any external call, and renew the
    // lease for more than the bounded upstream request timeout.
    let count=sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET agent_request=$3,generated_calls=generated_calls+1,lease_until=clock_timestamp()+interval '90 seconds'
      WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
        .bind(job.id).bind(job.lease_id).bind(&wire).execute(&state.pool).await.map_err(AppError::internal)?.rows_affected();
    if count == 0 {
        return Ok(());
    }
    let result = generation::advance_assistant(
        state,
        job.entry_id,
        &input,
        &wire.to_string(),
        &job.medium_locale,
    )
    .await?;
    let mut seen = std::collections::HashSet::new();
    if result.steps.is_empty()
        || !result.steps.iter().all(|step| {
            input.sections.contains(&step.section)
                && seen.insert(step.section)
                && matches!(
                    step.state.as_str(),
                    "pending" | "running" | "completed" | "failed"
                )
        })
    {
        return Err(unavailable());
    }
    if result.done
        && (seen.len() != input.sections.len()
            || result
                .steps
                .iter()
                .any(|step| matches!(step.state.as_str(), "pending" | "running")))
    {
        return Err(unavailable());
    }
    let failed = result.done && result.steps.iter().any(|step| step.state == "failed");
    let plan = if result.done && !failed {
        Some(to(assistant_draft::fill(
            &saved,
            job.actor_id,
            &job.target_locale,
            &job.medium_locale,
            &wire,
            &result,
        )?)?)
    } else {
        None
    };
    let issues = if failed {
        if result
            .steps
            .iter()
            .any(|step| step.error == "result_unknown")
        {
            vec![issue(
                job.entry_id,
                "assistant_usage_unknown",
                "模型调用结果待结算，未重新付费生成",
            )]
        } else if result
            .steps
            .iter()
            .any(|step| step.error == "entry_assistant_input_limit")
        {
            vec![issue(
                job.entry_id,
                "assistant_input_limit",
                "生成所需的词义或例句超过输入上限，请缩减本词条的上下文后重新开始",
            )]
        } else if result
            .steps
            .iter()
            .any(|step| step.error == "entry_assistant_budget_exhausted")
        {
            vec![issue(
                job.entry_id,
                "assistant_budget_exhausted",
                "原任务的模型调用预算已耗尽，草稿已保留",
            )]
        } else {
            vec![issue(
                job.entry_id,
                "assistant_generation_failed",
                "部分生成步骤失败，未写入草稿",
            )]
        }
    } else {
        vec![]
    };
    let written = sqlx::query(
        "UPDATE lexicon_next.entry_assistant_tasks SET agent_result=$3,save_plan=$4,status=$5,stage=$6,
         issues=$7,lease_until=NULL,lease_id=NULL,next_run_at=clock_timestamp()+interval '1 second'
         WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()",
    )
    .bind(job.id).bind(job.lease_id).bind(to(&result)?).bind(&plan)
    .bind(if failed {"failed"} else {"running"})
    .bind(if plan.is_some(){"save"}else{"generate"}).bind(to(&issues)?)
    .execute(&state.pool).await.map_err(AppError::internal)?;
    if written.rows_affected() == 1
        && let Some(problem) = issues.first()
    {
        tracing::info!(
            event = "lexicon_next_assistant_generation_failed",
            reason = problem.field.as_str()
        );
    }
    Ok(())
}

/// Process one persisted step. The service worker drives this independently
/// of HTTP clients; tests can drive it with an isolated database and Agent.
#[doc(hidden)]
pub async fn run_once(state: &AppState) -> Result<bool, AppError> {
    run_step(state, Lane::General).await
}

async fn run_step(state: &AppState, lane: Lane) -> Result<bool, AppError> {
    if !enabled(state) {
        return Ok(false);
    }
    let Some(job) = claim(state, lane).await? else {
        return Ok(false);
    };
    let started = std::time::Instant::now();
    let result = work(state, &job).await;
    tracing::info!(
        event = "lexicon_next_assistant_step",
        ?lane,
        stage = job.stage.as_str(),
        queue_ms = job.queue_ms,
        task_age_ms = job.age_ms,
        elapsed_ms = started.elapsed().as_millis() as u64,
        error = ?result.as_ref().err().map(AppError::code),
    );
    if let Err(error) = result {
        if job.stage == "audio" && error.code() == ErrorCode::SpeechPreviewInProgress {
            sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET lease_id=NULL,lease_until=NULL,next_run_at=clock_timestamp()+interval '2 seconds'
                WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
                .bind(job.id).bind(job.lease_id).execute(&state.pool).await.map_err(AppError::internal)?;
            return Ok(true);
        }
        let agent_scope_changed = job.model != PROFILE
            || (job.stage == "generate" && error.code() == ErrorCode::IdempotencyConflict);
        let stale = agent_scope_changed
            || matches!(
                error.code(),
                ErrorCode::RevisionConflict | ErrorCode::EntryArchived
            );
        let (field, message) = if agent_scope_changed {
            (
                "assistant_configuration_conflict",
                "生成服务配置或任务范围已变化，草稿已保留，请新建任务",
            )
        } else if stale {
            (
                "assistant_conflict",
                "词条或例句已变化，保留人工修改，请按当前版本重试",
            )
        } else if matches!(
            error.status_code(),
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
        ) {
            (
                "assistant_permission_changed",
                "发起会话或配音、发布权限已变化，草稿已保留",
            )
        } else if job.stage == "audio" {
            (
                "assistant_audio_failed",
                "例句配音未完成，已成功的录音和草稿已保留",
            )
        } else if job.stage == "publication_check" {
            (
                "assistant_publication_check_failed",
                "发布检查未完成，请重试",
            )
        } else if job.save_plan.is_some() {
            ("assistant_save_failed", "草稿写入失败，原内容已保留")
        } else {
            (
                "assistant_generation_failed",
                "生成服务未完成请求，草稿已保留",
            )
        };
        let mut problem = issue(job.entry_id, field, message);
        if job.stage == "audio" {
            let pending:Option<Value>=sqlx::query_scalar::<_,Option<Value>>("SELECT audio_pending FROM lexicon_next.entry_assistant_tasks WHERE id=$1 AND lease_id=$2")
                .bind(job.id).bind(job.lease_id).fetch_optional(&state.pool).await.map_err(AppError::internal)?.flatten();
            if let Some(plan) = pending.map(from::<AudioPlan>).transpose()? {
                let saved: Basis = from(job.basis.clone())?;
                problem = assistant_audio::issue(&saved.entry, plan.variant, field, message);
            }
        }
        sqlx::query("UPDATE lexicon_next.entry_assistant_tasks SET status=$3,issues=$4,lease_id=NULL,lease_until=NULL WHERE id=$1 AND lease_id=$2 AND lease_until>clock_timestamp()")
            .bind(job.id).bind(job.lease_id).bind(if stale {"conflict"} else {"failed"}).bind(to([problem])?)
            .execute(&state.pool).await.map_err(AppError::internal)?;
    }
    Ok(true)
}

pub(super) async fn wake_after_confirmation(
    conn: &mut PgConnection,
    entry: Uuid,
    revision: i64,
) -> Result<(), AppError> {
    // If a precheck is between reading the review and writing its status,
    // invalidate its lease so an obsolete needs_review cannot win the race.
    sqlx::query("UPDATE lexicon_next.entry_assistant_tasks AS task SET status='queued',next_run_at=clock_timestamp(),issues='[]',lease_id=NULL,lease_until=NULL
      WHERE task.id=(SELECT id FROM lexicon_next.entry_assistant_tasks WHERE entry_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1)
      AND task.status IN ('needs_review','running','queued') AND task.stage='publication_check' AND task.base_revision=$2
      AND NOT EXISTS (SELECT 1 FROM lexicon_next.entry_assistant_tasks other WHERE other.entry_id=$1 AND other.id<>task.id AND other.status IN ('queued','running'))")
        .bind(entry).bind(revision).execute(conn).await.map_err(AppError::internal)?;
    Ok(())
}

pub(crate) fn run_worker(state: AppState, workers: &mut crate::deployment_workers::Workers) {
    if !enabled(&state) {
        return;
    }
    workers.spawn("lexicon-entry-assistant", move |stop| {
        run_until_stopped(state, stop)
    });
}

/// Keep exactly one lane capable of dispatching external work. A second
/// lane can only commit already persisted save plans. Both drain on stop.
#[doc(hidden)]
pub async fn run_until_stopped(state: AppState, stop: tokio::sync::watch::Receiver<bool>) {
    tokio::join!(
        run_lane(&state, stop.clone(), Lane::General),
        run_lane(&state, stop, Lane::SaveOnly),
    );
}

async fn run_lane(state: &AppState, mut stop: tokio::sync::watch::Receiver<bool>, lane: Lane) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while crate::deployment_workers::next(&mut stop, tick.tick()).await {
        if run_step(state, lane).await.is_err() {
            tracing::warn!(event = "entry_assistant_worker_step_failed", ?lane);
        }
    }
}
