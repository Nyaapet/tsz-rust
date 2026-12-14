use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    admin::{AdminAuth, permissions},
    api::ApiQuery,
    error::{AppError, ErrorCode},
    state::AppState,
};

const MAX_SENTENCES: usize = 100;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ReferencingEntriesQuery {
    /// Comma-separated IDs of one to 100 newer lexicon sentences.
    pub sentence_ids: String,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct NextSentenceReferencingEntry {
    pub sentence_id: Uuid,
    pub entry_id: Uuid,
    pub headword: String,
    #[schema(value_type = super::model::NextEntryKind)]
    pub kind: String,
    pub medium_locale: String,
}

#[derive(Serialize, ToSchema)]
pub struct NextSentenceReferencingEntries {
    pub items: Vec<NextSentenceReferencingEntry>,
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/lexicon-next/sentence-referencing-entries",
    tag = "admin-lexicon-next",
    security(("bearer_auth" = [])),
    params(ReferencingEntriesQuery),
    responses(
        (status = 200, body = NextSentenceReferencingEntries),
        (status = 400),
        (status = 401),
        (status = 403)
    )
)]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiQuery(query): ApiQuery<ReferencingEntriesQuery>,
) -> Result<Json<NextSentenceReferencingEntries>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("sentences.access")?;
    access.require("words.access")?;
    let invalid_ids = || {
        AppError::validation(
            ErrorCode::InvalidQuery,
            "sentence_ids",
            "expected one to 100 comma-separated sentence IDs",
        )
    };
    let ids = query
        .sentence_ids
        .split(',')
        .take(MAX_SENTENCES + 1)
        .map(Uuid::parse_str)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid_ids())?;
    if ids.len() > MAX_SENTENCES || ids.iter().any(Uuid::is_nil) {
        return Err(invalid_ids());
    }

    super::practice_copy::require_scope(&state, &headers, auth.subject, &ids).await?;
    let items = sqlx::query_as(
        "SELECT DISTINCT r.sentence_id, e.id AS entry_id, e.headword, e.kind, e.medium_locale
         FROM lexicon_next.sentence_references r
         JOIN lexicon_next.entries e ON e.id = r.entry_id
         WHERE r.sentence_id = ANY($1)
         ORDER BY r.sentence_id, e.headword, e.id",
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::internal)?;
    Ok(Json(NextSentenceReferencingEntries { items }))
}
