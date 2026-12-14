use axum::{Json, extract::State, http::HeaderMap};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{language, repository};
use crate::{
    admin::{AdminAuth, permissions},
    api::ApiJson,
    error::{AppError, ErrorCode},
    state::AppState,
    test_resources,
};

#[derive(Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PracticeCommand {
    Open {
        student_id: Uuid,
        wordlist_id: Uuid,
        #[schema(min_items = 1, max_items = 100)]
        publication_ids: Vec<Uuid>,
        expires_at: DateTime<Utc>,
        name: String,
    },
    Stop {
        wordlist_id: Uuid,
    },
}

#[derive(Serialize, ToSchema)]
pub struct PracticeReceipt {
    wordlist_id: Uuid,
    student_id: Uuid,
    expires_at: DateTime<Utc>,
    stopped: bool,
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/test-resources/practice",tag="admin-lexicon-next-test-fixtures",
    security(("bearer_auth"=[])),params(("X-TSZ-Test-Run"=String,Header)),
    request_body=PracticeCommand,responses((status=200,body=PracticeReceipt),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub async fn practice(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(input): ApiJson<PracticeCommand>,
) -> Result<Json<PracticeReceipt>, AppError> {
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let batch = run
        .filter(|_| state.test_resource_purge_enabled)
        .ok_or_else(|| AppError::forbidden(ErrorCode::Forbidden, "仅限已启用回收的专用测试批次"))?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.create").await?;
    let id = match input {
        PracticeCommand::Open {
            student_id,
            wordlist_id,
            publication_ids,
            expires_at,
            name,
        } => {
            if !state
                .test_resources
                .as_ref()
                .is_some_and(|c| c.users.contains(&student_id))
            {
                return Err(AppError::forbidden(
                    ErrorCode::Forbidden,
                    "仅限专用测试学生",
                ));
            }
            let name = name.trim();
            if wordlist_id.is_nil()
                || name.is_empty()
                || name.chars().count() > 100
                || !(1..=100).contains(&publication_ids.len())
            {
                return Err(language::invalid());
            }
            sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
                .bind(student_id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            crate::wordlists::library::lock(&mut tx, student_id).await?;
            repository::lock_list_writers(&mut tx).await?;
            // Even a pre-existing projection must have copy provenance.
            // bind_list checks the complete ordered release set under this lock.
            let copies: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM private_practice.copies c
                 JOIN lexicon_next.publications p ON p.entry_id=c.entry_id
                 WHERE c.run_id=$1 AND p.id=ANY($2)",
            )
            .bind(&batch)
            .bind(&publication_ids)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            if copies as usize != publication_ids.len() {
                return Err(test_resources::scope_conflict());
            }
            sqlx::query("SELECT private_practice.bind_list($1,$2,$3,$4,$5,$6,$7)")
                .bind(&batch)
                .bind(auth.subject)
                .bind(student_id)
                .bind(wordlist_id)
                .bind(publication_ids)
                .bind(expires_at)
                .bind(name)
                .execute(&mut *tx)
                .await
                .map_err(|error| {
                    if error.as_database_error().is_some_and(|db| {
                        db.is_unique_violation() || db.code().as_deref() == Some("P0001")
                    }) {
                        AppError::conflict(
                            ErrorCode::RevisionConflict,
                            None,
                            "请核对批次、完整发布清单、学生和截止时间",
                        )
                    } else {
                        AppError::internal(error)
                    }
                })?;
            wordlist_id
        }
        PracticeCommand::Stop { wordlist_id } => {
            // A revoked learner must not prevent their original operator from closing the run.
            sqlx::query("UPDATE private_practice.grants g SET stopped_at=coalesce(stopped_at,clock_timestamp())
                FROM lexicon_next.test_resource_runs r WHERE r.run_id=g.run_id AND g.run_id=$1 AND r.actor_id=$2 AND g.wordlist_id=$3")
                .bind(&batch).bind(auth.subject).bind(wordlist_id).execute(&mut *tx).await.map_err(AppError::internal)?;
            wordlist_id
        }
    };
    let (student_id, expires_at, stopped): (Uuid, DateTime<Utc>, bool) = sqlx::query_as(
        "SELECT student_id,expires_at,stopped_at IS NOT NULL OR expires_at<=clock_timestamp()
        FROM private_practice.grants g JOIN lexicon_next.test_resource_runs r USING(run_id)
        WHERE g.run_id=$1 AND r.actor_id=$2 AND g.wordlist_id=$3",
    )
    .bind(&batch)
    .bind(auth.subject)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("未找到该测试词表"))?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(PracticeReceipt {
        wordlist_id: id,
        student_id,
        expires_at,
        stopped,
    }))
}
