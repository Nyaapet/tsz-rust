use std::collections::{HashMap, HashSet};

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json as DbJson;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::{language, model::NextDraft};
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiPath, ApiQuery},
    error::AppError,
    lexicon::dto::SentenceSourceRangeV1,
    state::AppState,
};

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub struct NextInboundReferenceQuery {
    #[param(minimum = 1, default = 1)]
    page: Option<u32>,
    #[param(minimum = 1, maximum = 100, default = 20)]
    page_size: Option<u32>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum NextInboundReferenceKind {
    Sentence,
    GrammarForm,
    Relation,
    PhraseComponent,
    DialectPair,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextInboundReference {
    kind: NextInboundReferenceKind,
    source_id: Uuid,
    source_node_id: Uuid,
    link_id: Uuid,
    source_archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    source_medium_locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    source_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    relation_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    source_text: Option<String>,
    source_segments: Vec<SentenceSourceRangeV1>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    target_sense_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    target_form_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    target_variant_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    target_publication_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    target_sense_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    target_form_label: Option<String>,
    in_draft: bool,
    in_publication: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextInboundReferences {
    entry_id: Uuid,
    /// False when the caller cannot view sentence references. The total counts visible items only.
    sentence_references_visible: bool,
    total: i64,
    items: Vec<NextInboundReference>,
}

#[derive(Default)]
struct TargetLabels {
    senses: HashMap<Uuid, String>,
    variants: HashMap<Uuid, String>,
}

impl TargetLabels {
    fn from_draft(mut document: Value, medium_locale: &str) -> Result<Self, AppError> {
        super::model::strip_legacy_creation_detection(&mut document);
        let draft: NextDraft = serde_json::from_value(document).map_err(AppError::internal)?;
        let mut labels = Self::default();
        for sense in draft.senses {
            let label = sense
                .definitions
                .into_iter()
                .map(|item| (item.locale, item.text))
                .chain(
                    sense
                        .equivalents
                        .into_iter()
                        .map(|item| (item.locale, item.text)),
                )
                .find(|(locale, text)| locale == medium_locale && !text.trim().is_empty())
                .map(|(_, text)| text);
            if let Some(label) = label {
                labels.senses.insert(sense.id, label);
            }
        }
        if let Some(editor) = draft.form_editor {
            let forms = editor.resolve().map_err(|error| error.into_app_error())?;
            for form in forms.pos.iter().flat_map(|pos| &pos.forms) {
                for variant in form.regional_variants.variants() {
                    if !variant.spelling.trim().is_empty() {
                        labels.variants.insert(variant.id, variant.spelling.clone());
                    }
                }
            }
        }
        Ok(labels)
    }

    fn describe(&self, reference: &mut NextInboundReference) {
        reference.target_sense_label = reference
            .target_sense_id
            .and_then(|id| self.senses.get(&id).cloned());
        reference.target_form_label = reference
            .target_variant_id
            .and_then(|id| self.variants.get(&id).cloned());
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/lexicon-next/entries/{id}/inbound-references",
    tag = "admin-lexicon-next",
    security(("bearer_auth" = [])),
    params(("id" = Uuid, Path), NextInboundReferenceQuery),
    responses(
        (status = 200, description = "新版词条的入站引用，按当前草稿和生效发布版本反查。需要 words.access，例句明细和计数另需 sentences.access。", body = NextInboundReferences),
        (status = 400), (status = 401), (status = 403), (status = 404), (status = 422), (status = 500)
    )
)]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiQuery(query): ApiQuery<NextInboundReferenceQuery>,
) -> Result<Json<NextInboundReferences>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("words.access")?;
    super::practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let sentence_references_visible = access.has("sentences.access");
    let page = query.page.unwrap_or(1);
    let size = query.page_size.unwrap_or(20);
    if page == 0 || !(1..=100).contains(&size) {
        return Err(language::invalid());
    }

    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    // JSON set-returning functions overestimate cardinality enough to trigger expensive JIT compilation.
    sqlx::query("SET LOCAL jit = off")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let (medium_locale, draft): (String, Value) = sqlx::query_as(
        "SELECT e.medium_locale, r.document FROM lexicon_next.entries e
         JOIN lexicon_next.draft_revisions r ON r.entry_id = e.id AND r.revision = e.revision
         WHERE e.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("lexicon-next entry not found"))?;
    let (total, DbJson(mut items)) = sqlx::query_as::<_, (i64, DbJson<Vec<NextInboundReference>>)>(
        include_str!("inbound_references.sql"),
    )
    .bind(id)
    .bind(sentence_references_visible)
    .bind(i64::from(size))
    .bind(i64::from(size) * i64::from(page - 1))
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;

    let pinned_ids: HashSet<_> = items
        .iter()
        .filter_map(|item| item.target_publication_id)
        .collect();
    let pinned = if pinned_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (Uuid, Value)>(
            "SELECT id, snapshot->'draft' FROM lexicon_next.publications
             WHERE entry_id = $1 AND id = ANY($2)",
        )
        .bind(id)
        .bind(pinned_ids.into_iter().collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|(id, document)| Ok((id, TargetLabels::from_draft(document, &medium_locale)?)))
        .collect::<Result<HashMap<_, _>, AppError>>()?
    };
    tx.commit().await.map_err(AppError::internal)?;
    if !items.is_empty() {
        let draft_labels = TargetLabels::from_draft(draft, &medium_locale)?;
        for item in &mut items {
            match item.target_publication_id {
                Some(id) => {
                    if let Some(labels) = pinned.get(&id) {
                        labels.describe(item);
                    }
                }
                None => draft_labels.describe(item),
            }
        }
    }
    Ok(Json(NextInboundReferences {
        entry_id: id,
        sentence_references_visible,
        total,
        items,
    }))
}
