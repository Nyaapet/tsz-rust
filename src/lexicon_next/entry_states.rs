//! Small, snapshot-consistent reads for list feedback and editor refreshes.
use super::list_model::NextWorkspaceStatus;
use crate::{
    admin::{AdminAuth, permissions},
    api::ApiQuery,
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct EntryStatesQuery {
    /// One to 50 distinct, comma-separated entry UUIDs, in response order.
    pub entry_ids: String,
    /// Only for one entry. Requires sentences.access. Returns current draft sentence revisions.
    pub include_sentences: Option<bool>,
}

#[derive(Serialize, Deserialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct NextResourceRevision {
    id: Uuid,
    revision: i64,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct NextEntryState {
    entry_id: Uuid,
    #[schema(value_type=NextWorkspaceStatus)]
    status: String,
    revision: i64,
    lifecycle_revision: i64,
    medium_locale: String,
    has_unpublished_changes: bool,
    #[schema(required)]
    #[sqlx(json(nullable))]
    current: Option<NextResourceRevision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    #[sqlx(skip)]
    sentence_revisions: Option<Vec<NextResourceRevision>>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEntryStates {
    items: Vec<NextEntryState>,
}

#[utoipa::path(
    get, path = "/api/v1/admin/lexicon-next/workspace/entry-states",
    tag="admin-lexicon-next",security(("bearer_auth"=[])),params(EntryStatesQuery),
    responses(
        (status=200,body=NextEntryStates,description="Requires words.access. Missing entries are omitted. No draft or publication content."),
        (status=400),(status=401),(status=403)
    )
)]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiQuery(query): ApiQuery<EntryStatesQuery>,
) -> Result<Json<NextEntryStates>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("words.access")?;
    let sentences = query.include_sentences.unwrap_or(false);
    if sentences {
        access.require("sentences.access")?;
    }
    let invalid = || {
        AppError::validation(
            ErrorCode::InvalidQuery,
            "entry_ids",
            "expected 1 to 50 distinct entry IDs, or one ID with include_sentences",
        )
    };
    let mut ids = Vec::new();
    let limit = if sentences { 1 } else { 50 };
    for raw in query.entry_ids.split(',') {
        let id = Uuid::parse_str(raw).map_err(|_| invalid())?;
        if id.is_nil() || ids.len() >= limit || ids.contains(&id) {
            return Err(invalid());
        }
        ids.push(id);
    }
    super::practice_copy::require_scope(&state, &headers, auth.subject, &ids).await?;
    let mut tx = super::repository::read_snapshot(&state.pool).await?;
    // Match publication::read even for archived entries. A shared sentence
    // edit does not advance the entry revision. Never expose frozen IDs here.
    let mut items: Vec<NextEntryState> = sqlx::query_as(
        "SELECT e.id AS entry_id,e.status,e.revision,e.lifecycle_revision,e.medium_locale,
           CASE WHEN p.id IS NOT NULL THEN jsonb_build_object('id',p.id,'revision',p.revision) END AS current,
           CASE WHEN p.revision IS DISTINCT FROM e.revision THEN true ELSE EXISTS (
               SELECT FROM jsonb_to_recordset(p.snapshot->'sentence_resources') AS f(id uuid,revision bigint)
               LEFT JOIN lexicon_next.sentences s ON s.id=f.id
               WHERE s.revision IS DISTINCT FROM f.revision
           ) END AS has_unpublished_changes
         FROM unnest($1::uuid[]) WITH ORDINALITY AS wanted(id,ord)
         JOIN lexicon_next.entries e ON e.id=wanted.id
         JOIN lexicon_next.draft_revisions d ON d.entry_id=e.id AND d.revision=e.revision
         LEFT JOIN LATERAL (
             SELECT id,revision,snapshot FROM lexicon_next.publications
             WHERE entry_id=e.id ORDER BY lifecycle_revision DESC LIMIT 1
         ) p ON true ORDER BY wanted.ord",
    ).bind(&ids).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    if sentences && let Some(item) = items.first_mut() {
        item.sentence_revisions = Some(sqlx::query_as(
            "SELECT s.id,s.revision FROM lexicon_next.sentences s
             WHERE s.id IN (SELECT sentence_id FROM lexicon_next.sentence_references WHERE entry_id=$1)
             ORDER BY s.id",
        ).bind(item.entry_id).fetch_all(&mut *tx).await.map_err(AppError::internal)?);
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(NextEntryStates { items }))
}
