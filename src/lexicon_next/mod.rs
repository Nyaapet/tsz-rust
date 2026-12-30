//! Independent language-aware drafts; no legacy identities.
use crate::cefr::{authorize_pre_a1_edit, require_pre_a1, supports_pre_a1};
pub mod assessment;
pub(crate) mod assessment_document;
mod assistant_audio;
pub mod assistant_contract;
mod assistant_draft;
pub mod assistant_tasks;
mod audio;
pub(crate) mod components;
mod definition_associations;
mod definitions;
pub mod detection;
pub mod dialect_pairs;
mod draft_projection;
pub mod entry_matches;
pub mod entry_states;
mod equivalents;
mod example_review_agent;
mod form_audio_preparation;
pub(crate) use form_audio_preparation::{can_read_prepared_form_audio, retain_prepared_form_audio};
mod forms;
pub mod generation;
mod grammar;
pub mod inbound_references;
pub mod language;
mod learning_publication;
pub use learning_publication::backfill_learning_publications;
pub mod list_model;
pub mod model;
pub(crate) mod practice;
pub(crate) mod practice_copy;
pub(crate) mod practice_reviews;
mod preview_timing;
pub mod publication_model;
pub mod publications;
pub(crate) use publications::batch_publication;
mod relation_candidates;
mod relations;
mod repository;
pub mod review_items;
pub(crate) use repository::lock_list_writers;
mod save_timing;
mod sense_groups;
mod sentence_details;
mod sentence_drafts;
pub mod sentence_model;
mod sentence_publication;
pub mod sentence_referencing_entries;
pub mod sentences;
pub(crate) mod studio;
pub mod teaching_reviews;
pub mod test_fixtures;
pub(crate) mod test_purge;
mod workspace;

use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath, ApiQuery},
    error::AppError,
    lexicon::normalization::normalize_headword,
    state::AppState,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::get,
};
use list_model::*;
use model::*;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    let vary = axum::middleware::map_response(async |mut response: axum::response::Response| {
        response.headers_mut().append(
            axum::http::header::VARY,
            axum::http::HeaderValue::from_static(
                "X-TSZ-Reading-Spelling-Speech, X-TSZ-Next-Form-Questions, X-TSZ-Next-Component-Usages, X-TSZ-Next-Create-Idempotency, X-TSZ-Next-Sentence-Review-Items, X-TSZ-Next-Dedicated-Forms",
            ),
        );
        response
    });
    let publication_headers = axum::middleware::map_response(
        async |mut response: axum::response::Response| {
            let headers = response.headers_mut();
            headers.insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("private, no-store"),
            );
            headers.append(
                axum::http::header::VARY,
                axum::http::HeaderValue::from_static(
                    "Authorization, X-TSZ-Next-Published-Sentence-Texts, X-TSZ-Next-Sentence-Review-Items, X-TSZ-Follow-Along-Readiness, X-TSZ-Next-Form-Audio-Preview",
                ),
            );
            response
        },
    );
    let private_headers =
        axum::middleware::map_response(async |mut response: axum::response::Response| {
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("private, no-store"),
            );
            response
        });
    Router::new()
        .nest("/recognition", crate::recognition::admin_routes())
        .route(
            "/lookup-issues",
            get(crate::dictionary::issues::list).layer(private_headers.clone()),
        )
        .route(
            "/lookup-issues/{id}",
            axum::routing::patch(crate::dictionary::issues::update).layer(private_headers.clone()),
        )
        .route(
            "/workspace/entry-states",
            get(entry_states::read).layer(publication_headers.clone()),
        )
        .route("/workspace/entries", get(workspace_list))
        .route("/workspace/entries/{id}", get(workspace_read))
        .route(
            "/workspace/entries/{id}/annotation",
            axum::routing::patch(workspace_annotation),
        )
        .route("/workspace/stats", get(workspace_stats))
        .route("/workspace/creators", get(workspace_creators))
        .route("/workspace/updaters", get(workspace_updaters))
        .route(
            "/workspace/commands",
            axum::routing::post(workspace_command),
        )
        .route(
            "/capabilities",
            get(capabilities)
                .layer(vary.clone())
                .layer(private_headers.clone()),
        )
        .route(
            "/studio",
            get(studio::read)
                .put(studio::save)
                .layer(DefaultBodyLimit::max(studio::MAX_BODY_BYTES))
                .layer(private_headers.clone()),
        )
        .route(
            "/studio/yuque",
            axum::routing::post(studio::yuque::read_yuque)
                .layer(DefaultBodyLimit::max(16 * 1024))
                .layer(private_headers.clone()),
        )
        .route(
            "/studio/chat",
            axum::routing::post(studio::chat)
                .layer(DefaultBodyLimit::max(40 * 1024 * 1024))
                .layer(private_headers.clone()),
        )
        .route(
            "/studio/threads",
            axum::routing::get(studio::parts::threads).layer(private_headers.clone()),
        )
        .route(
            "/studio/threads/{id}",
            axum::routing::get(studio::parts::thread).layer(private_headers.clone()),
        )
        .route(
            "/studio/catalog",
            axum::routing::get(studio::parts::catalog).layer(private_headers.clone()),
        )
        .route(
            "/studio/changes",
            axum::routing::post(studio::parts::changes)
                .layer(DefaultBodyLimit::max(studio::MAX_BODY_BYTES))
                .layer(private_headers.clone()),
        )
        .route(
            "/studio/estimate",
            axum::routing::post(studio::usage::estimate)
                .layer(DefaultBodyLimit::max(40 * 1024 * 1024))
                .layer(private_headers.clone()),
        )
        .route(
            "/studio/receipt",
            axum::routing::post(studio::usage::receipt).layer(private_headers.clone()),
        )
        .route("/draft-schema", get(draft_schema))
        .route(
            "/test-fixtures/dialect-pair",
            axum::routing::post(test_fixtures::create),
        )
        .route(
            "/test-resources/copy-draft",
            axum::routing::post(practice_copy::copy_draft),
        )
        .route(
            "/test-resources/multi-select-reviews",
            axum::routing::post(practice_reviews::command),
        )
        .route(
            "/test-resources/practice",
            axum::routing::post(practice::practice),
        )
        .route(
            "/test-resources/purge",
            axum::routing::post(test_purge::purge),
        )
        .route("/equivalent-catalog", get(equivalent_catalog))
        .route("/sentences", get(sentences::list).post(sentences::create))
        .route("/sentences/{id}", get(sentences::read).put(sentences::save))
        .route(
            "/sentences/by-referencing-entry",
            get(sentences::list_by_referencing_entry),
        )
        .route(
            "/sentences/by-referencing-entry/{entry_id}",
            get(sentences::list_by_referencing_entry_id),
        )
        .route(
            "/sentence-referencing-entries",
            get(sentence_referencing_entries::read),
        )
        .route("/detections", axum::routing::post(detect))
        .route("/entry-matches", axum::routing::post(match_entries))
        .route("/entries", get(list).post(create).layer(vary.clone()))
        .route("/entries/{id}", get(read).put(save).layer(vary.clone()))
        .route(
            "/entries/{id}/inbound-references",
            get(inbound_references::read),
        )
        .route(
            "/entries/{id}/generation",
            axum::routing::post(generation::advance).layer(private_headers.clone()),
        )
        .route(
            "/entries/{id}/generation/assistant",
            axum::routing::post(generation::form_assistant::ask_form_candidate)
                .layer(private_headers.clone()),
        )
        .route(
            "/entries/{id}/generation/example-assistant",
            axum::routing::post(generation::example_assistant::ask_example_candidate)
                .layer(private_headers.clone()),
        )
        .route(
            "/entries/{id}/generation/candidates",
            axum::routing::post(generation::candidates).layer(private_headers.clone()),
        )
        .route(
            "/entries/{id}/generation/dictionary-reference",
            axum::routing::post(generation::dictionary_reference),
        )
        .route(
            "/entries/{id}/assessment",
            get(assessment::read).put(assessment::decide),
        )
        .route(
            "/entries/{id}/teaching-review-receipts",
            get(teaching_reviews::list).post(teaching_reviews::record),
        )
        .route(
            "/entries/{id}/assistant-tasks",
            axum::routing::post(assistant_tasks::start).layer(publication_headers.clone()),
        )
        .route(
            "/entries/{id}/assistant-tasks/latest",
            get(assistant_tasks::latest).layer(publication_headers.clone()),
        )
        .route(
            "/entries/{id}/assistant-tasks/{task_id}/retry",
            axum::routing::post(assistant_tasks::retry).layer(publication_headers.clone()),
        )
        .route("/entries/{id}/view", get(view).layer(vary.clone()))
        .route(
            "/entries/{id}/publication",
            get(publications::read)
                .layer(vary.clone())
                .layer(publication_headers.clone()),
        )
        .route(
            "/entries/{id}/publication-preview",
            axum::routing::post(publications::preview).layer(publication_headers.clone()),
        )
        .route(
            "/entries/{id}/review-items/{review_item_id}/confirm",
            axum::routing::post(review_items::confirm).layer(publication_headers.clone()),
        )
        .route(
            "/entries/{id}/publications",
            axum::routing::post(publications::publish)
                .layer(vary)
                .layer(publication_headers),
        )
        .layer(DefaultBodyLimit::max(
            crate::lexicon::validation::MAX_STEP_CONTENT_BODY_BYTES + 512 * 1024,
        ))
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entry-matches", tag="admin-lexicon-next", security(("bearer_auth"=[])), request_body=entry_matches::NextEntryMatchInput, params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("x-tsz-next-association-match"=Option<String>,Header,description="word or phrase matches by kind with words.access, taking precedence over component matches. Creation checks require words.create."),("x-tsz-next-component-match"=Option<String>,Header,description="v1 matches only words as phrase components using words.access."),("x-tsz-next-levels"=Option<String>,Header,description="v1 returns current saved sense levels in matches."),("x-tsz-next-publications"=Option<String>,Header,description="v1 returns published status in matched entries; omitted maps published to draft."),("x-tsz-next-annotation-rule"=Option<String>,Header,description="v1 returns whether an exact headword conflict requires an annotation."),("x-tsz-next-annotation-kind"=Option<String>,Header,description="word or phrase scope for the exact headword annotation conflict.")), responses((status=200, body=entry_matches::NextEntryMatches), (status=401), (status=403), (status=422)))]
pub async fn match_entries(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<entry_matches::NextEntryMatchInput>,
) -> Result<Json<entry_matches::NextEntryMatches>, AppError> {
    let match_kind = match headers.get("x-tsz-next-association-match") {
        Some(value) if value == "word" => Some(NextEntryKind::Word),
        Some(value) if value == "phrase" => Some(NextEntryKind::Phrase),
        Some(_) => return Err(language::invalid()),
        None => headers
            .get("x-tsz-next-component-match")
            .is_some_and(|value| value == "v1")
            .then_some(NextEntryKind::Word),
    };
    permissions::load(&state, &auth)
        .await?
        .require(if match_kind.is_some() {
            "words.access"
        } else {
            "words.create"
        })?;
    let annotation_rule = match_kind.is_none()
        && headers
            .get("x-tsz-next-annotation-rule")
            .is_some_and(|value| value == "v1");
    let annotation_kind =
        headers
            .get("x-tsz-next-annotation-kind")
            .and_then(|value| match value.to_str().ok()? {
                "word" => Some(NextEntryKind::Word),
                "phrase" => Some(NextEntryKind::Phrase),
                _ => None,
            });
    let mut result = entry_matches::find(
        &state.pool,
        input,
        annotation_rule,
        annotation_kind,
        match_kind,
    )
    .await?;
    publication_statuses(&headers, &mut result.items);
    if let Some(annotation_items) = result.annotation_items.as_mut() {
        publication_statuses(&headers, annotation_items);
    }
    Ok(Json(result))
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/detections", tag="admin-lexicon-next", security(("bearer_auth"=[])), request_body=detection::NextDetectionInput, params(("x-tsz-next-dictionary-pos"=Option<String>,Header,description="v1 resolves dictionary labels against the word or phrase part-of-speech catalog.")), responses((status=200, body=detection::NextDetectionResult), (status=401), (status=403), (status=422), (status=503)))]
pub async fn detect(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<detection::NextDetectionInput>,
) -> Result<Json<detection::NextDetectionResult>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.create")?;
    let include_pos_mappings = headers
        .get("x-tsz-next-dictionary-pos")
        .is_some_and(|value| value == "v1");
    Ok(Json(
        detection::detect(&state.pool, input, include_pos_mappings).await?,
    ))
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/capabilities", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("x-tsz-next-sense-groups"=Option<String>,Header,description="v1 enables sense_groups and sense_group_id."),("x-tsz-next-sense-metadata"=Option<String>,Header,description="v1 enables level, frequency and depends_on_context on senses."),("x-tsz-next-sense-group-subtitles"=Option<String>,Header,description="v1 negotiates optional bilingual sense group subtitles. Omission hides them and preserves them by group ID on draft saves."),("x-tsz-next-dedicated-forms"=Option<String>,Header,description="v1 exposes bindings between dedicated form groups and senses."),("x-tsz-next-sentence-review-items"=Option<String>,Header,description="v1 exposes precise example review locations without changing the publication gate"),("X-TSZ-Reading-Spelling-Speech"=Option<String>,Header,description="v1 exposes per-reading spelling audio settings"),("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 requests the independent Pre-A1 editing and publication gates."),("x-tsz-next-create-idempotency"=Option<String>,Header,description="v1 negotiates idempotent entry creation"),("x-tsz-next-component-usages"=Option<String>,Header,description="v1 includes phrase component word links by sense."),("x-tsz-next-form-questions"=Option<String>,Header,description="v1 exposes concrete form question eligibility"),("x-tsz-next-generation"=Option<String>,Header,description="v1 probes the generation service; omission keeps generation false."),("x-tsz-next-generation-candidates"=Option<String>,Header,description="v1 negotiates candidate lookup and refresh."),("x-tsz-next-equivalent-suggestions"=Option<String>,Header,description="v1 negotiates equivalent metadata suggestions."),("x-tsz-next-section-candidates"=Option<String>,Header,description="v1 negotiates additional section candidate lookup and refresh."),("x-tsz-next-example-review"=Option<String>,Header,description="v1 negotiates example generation preferences and per-example questions."),("x-tsz-next-dictionary-refresh"=Option<String>,Header,description="v1 negotiates the dictionary-reference refresh endpoint."),("x-tsz-next-creation-snapshot"=Option<String>,Header,description="v1 negotiates the immutable create-step detection snapshot"),("x-tsz-next-dialect-pairs"=Option<String>,Header,description="v1: reciprocal sense pairs and atomic dialect_changes"),("x-tsz-next-relations"=Option<String>, Header, description="v1 negotiates V1 relation editing; omission hides and preserves relations on existing senses."), ("x-tsz-next-sentence-drafts"=Option<String>, Header, description="v1 negotiates inline sentence drafts: optional sentence_resources and atomic sentence_changes saved with the complete word draft. Requires sentences/details v1."),("x-tsz-next-sentence-associations"=Option<String>, Header, description="v1 negotiates normalized sentence word/phrase associations."),("x-tsz-next-grammar-form-links"=Option<String>, Header, description="v1 negotiates normalized grammar form links."),("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),("x-tsz-next-definitions"=Option<String>, Header, description="v1 negotiates definition_details: per-definition level, explicit unbound grammar, English rich content and audio. Omission returns legacy fields and preserves hidden metadata by stable ID on save.")), responses((status=200, body=NextCapabilities), (status=401), (status=403)))]
pub async fn capabilities(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
) -> Result<Json<NextCapabilities>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    let mut capability = language::capabilities();
    // A legacy catalog may still be in use by historical content. Advertise
    // its configured code rather than an unavailable second numeral option.
    let (canonical_numeral, legacy_numeral): (bool, bool) = sqlx::query_as(
        r#"SELECT EXISTS(SELECT 1 FROM catalog.parts_of_speech WHERE kind='word' AND code=$1),
                  EXISTS(SELECT 1 FROM catalog.parts_of_speech WHERE kind='word' AND code=$2)"#,
    )
    .bind(language::NUMERAL_POS)
    .bind(language::LEGACY_NUMERAL_POS)
    .fetch_one(&state.pool)
    .await
    .map_err(crate::error::AppError::internal)?;
    if legacy_numeral && !canonical_numeral {
        for lang in &mut capability.languages {
            for code in &mut lang.part_of_speech_codes {
                if code == language::NUMERAL_POS {
                    *code = language::LEGACY_NUMERAL_POS.to_owned();
                }
            }
        }
    }
    if review_items::negotiated(&headers) {
        capability.sentence_review_items = Some(review_items::required(&state));
        capability.entry_assistant_tasks = Some(assistant_tasks::enabled(&state));
    }
    if headers
        .get("x-tsz-next-create-idempotency")
        .is_some_and(|v| v == "v1")
    {
        capability.create_idempotency = Some(true);
    }
    let generation = headers
        .get("x-tsz-next-generation")
        .is_some_and(|v| v == "v1");
    let example_review = headers
        .get("x-tsz-next-example-review")
        .is_some_and(|v| v == "v1");
    let availability = if generation || example_review {
        generation::capability(&state).await
    } else {
        generation::GenerationCapability::default()
    };
    // Only opted-in editors can decode the additional flags.
    if headers.get("x-tsz-next-pre-a1").is_some_and(|v| v == "v1") {
        let (edit, publish): (bool, bool) =
            sqlx::query_as("SELECT editing,publishing FROM pre_a1_controls WHERE singleton")
                .fetch_one(&state.pool)
                .await
                .map_err(crate::error::AppError::internal)?;
        capability.pre_a1_editing = Some(edit);
        capability.pre_a1_publishing = Some(publish);
    }
    if example_review {
        capability.example_review = Some(availability.generation && availability.example_review);
    }
    if generation {
        capability.generation = availability.generation;
        if headers
            .get("x-tsz-next-dictionary-refresh")
            .is_some_and(|value| value == "v1")
        {
            capability.dictionary_refresh =
                Some(availability.generation && availability.dictionary_refresh);
        }
        if headers
            .get("x-tsz-next-generation-candidates")
            .is_some_and(|v| v == "v1")
        {
            capability.generation_candidates =
                Some(availability.generation && availability.generation_candidates);
        }
        if generation::supports_equivalent_suggestions(&headers) {
            capability.equivalent_suggestions =
                Some(availability.generation && availability.equivalent_suggestions);
        }
        if generation::supports_section_candidates(&headers) {
            capability.section_generation_candidates = Some(
                availability.generation
                    && availability.generation_candidates
                    && availability.section_generation_candidates,
            );
        }
    }
    if supports_dedicated_forms(&headers) {
        capability.dedicated_forms = Some(true);
    }
    if supports_form_questions(&headers) {
        capability.form_question_eligibility = Some(true);
    }
    if supports_creation_snapshot(&headers) {
        capability.creation_snapshot = Some(true);
    }
    if supports_sentence_drafts(&headers) {
        capability.sentence_drafts = Some(true);
    }
    if supports_pairs(&headers) {
        capability.dialect_pairs = Some(true);
    }
    if supports_relations(&headers) {
        capability.relations = Some(true);
    }
    if supports_components(&headers) {
        capability.sense_component_usages = Some(true);
    }
    if sentences::supports_details(&headers) {
        capability.sentence_details = Some(true);
    }
    if supports_sentences(&headers) {
        capability.sentences = Some(true);
    }
    if supports_definitions(&headers) {
        capability.definition_details = Some(true);
    }
    if supports_definition_associations(&headers) {
        capability.definition_associations = Some(true);
    }
    if supports_equivalent_metadata(&headers) {
        capability.equivalent_metadata = Some(true);
    }
    if supports_sense_metadata(&headers) {
        capability.sense_metadata = Some(true);
    }
    if headers
        .get("x-tsz-next-forms")
        .is_some_and(|value| value == "v1")
    {
        capability.form_editor = Some(true);
        if forms::reading_spelling_supported(&headers) {
            capability.reading_spelling_speech = Some(true);
        }
    }
    if supports_grammar(&headers) {
        capability.grammar_structures = Some(true);
        if supports_grammar_multi_sub_pos(&headers) {
            capability.grammar_multi_sub_pos = Some(true);
        }
        if supports_grammar_audio(&headers) {
            capability.grammar_audio = Some(true);
        }
        if supports_grammar_form_links(&headers) {
            capability.grammar_form_links = Some(true);
        }
    }
    if supports_sentence_associations(&headers) {
        capability.sentence_associations = Some(true);
    }
    if supports_sense_groups(&headers) {
        capability.sense_groups = Some(true);
        if supports_sense_group_subtitles(&headers) {
            capability.sense_group_subtitles = Some(true);
        }
    }
    if supports_medium_ownership(&headers) {
        capability.medium_ownership = Some(true);
    }
    Ok(Json(capability))
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/draft-schema", tag="admin-lexicon-next", security(("bearer_auth"=[])), responses((status=200, body=NextDraftSchemaCompatibility), (status=401), (status=403)))]
pub async fn draft_schema(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Json<NextDraftSchemaCompatibility>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    Ok(Json(language::draft_schema_compatibility()))
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/entries", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(NextListQuery), responses((status=200, body=NextEntryList), (status=401), (status=403), (status=422)))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<NextListQuery>,
) -> Result<Json<NextEntryList>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    Ok(Json(repository::list(&state.pool, query).await?))
}
#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries", tag="admin-lexicon-next", security(("bearer_auth"=[])), request_body=CreateNextEntry, params(("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("X-TSZ-Reading-Spelling-Speech"=Option<String>,Header,description="v1 exposes per-reading spelling audio settings"),("Idempotency-Key"=Option<Uuid>,Header,description="Optional non-nil UUID, scoped to the creating admin. Same-key retries replay revision 1; reuse with different content/scope or after permanent deletion returns 409. Send the matching idempotency_key body field for mixed-version safety."),("x-tsz-next-form-questions"=Option<String>,Header,description="v1 exposes concrete form question eligibility"),("X-TSZ-Test-Run"=Option<String>, Header, description="仅测试资源白名单账号可用的独占批次；词条会登记到该批次"),("x-tsz-next-creation-snapshot"=Option<String>,Header,description="v1 negotiates the immutable create-step detection snapshot"),("x-tsz-next-dialect-pairs"=Option<String>,Header,description="v1: reciprocal sense pairs and atomic dialect_changes"),("x-tsz-next-relations"=Option<String>, Header, description="v1 negotiates V1 relation editing; omission hides and preserves relations on existing senses."), ("x-tsz-next-sentence-drafts"=Option<String>, Header, description="v1 negotiates inline sentence drafts: optional sentence_resources and atomic sentence_changes saved with the complete word draft. Requires sentences/details v1."),("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),("x-tsz-next-definitions"=Option<String>, Header, description="v1 negotiates definition_details: per-definition level, explicit unbound grammar, English rich content and audio. Omission returns legacy fields and preserves hidden metadata by stable ID on save.")), responses((status=201, body=NextEntry), (status=401), (status=403), (status=409, description="Idempotency conflict"), (status=422)))]
pub async fn create(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiJson(mut input): ApiJson<CreateNextEntry>,
) -> Result<(StatusCode, Json<NextEntry>), AppError> {
    let (_, test_run) = crate::test_resources::scoped_write(&state, &headers, auth.subject)?;
    permissions::load(&state, &auth)
        .await?
        .require("words.create")?;
    let mut keys = headers.get_all("idempotency-key").iter();
    if let Some(raw) = keys.next() {
        let key = raw
            .to_str()
            .ok()
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or_else(language::invalid)?;
        if keys.next().is_some() || input.idempotency_key.is_some_and(|body| body != key) {
            return Err(language::invalid());
        }
        input.idempotency_key = Some(key);
    }
    if input.idempotency_key.is_some_and(|key| key.is_nil()) {
        return Err(language::invalid());
    }
    if let Some(snapshot) = &input.creation_detection
        && (!supports_creation_snapshot(&headers) || snapshot.kind != input.kind)
    {
        return Err(language::invalid());
    }
    if let Some(snapshot) = &input.creation_detection {
        let input_key = normalize_headword(&input.headword)
            .map_err(|_| language::invalid())?
            .key;
        let snapshot_key = normalize_headword(&snapshot.surface)
            .map_err(|_| language::invalid())?
            .key;
        if input_key != snapshot_key {
            return Err(language::invalid());
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(entry_for_client(
            repository::create(&state.pool, &auth, input, test_run.as_deref()).await?,
            &headers,
        )?),
    ))
}
#[utoipa::path(get, path="/api/v1/admin/lexicon-next/entries/{id}", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("x-tsz-next-sense-groups"=Option<String>,Header,description="v1 enables sense_groups and sense_group_id."),("x-tsz-next-sense-metadata"=Option<String>,Header,description="v1 enables level, frequency and depends_on_context on senses."),("x-tsz-next-sense-group-subtitles"=Option<String>,Header,description="v1 negotiates optional bilingual sense group subtitles. Omission hides them and preserves them by group ID on draft saves."),("x-tsz-next-dedicated-forms"=Option<String>,Header,description="v1 exposes bindings between dedicated form groups and senses."),("X-TSZ-Reading-Spelling-Speech"=Option<String>,Header,description="v1 exposes per-reading spelling audio settings"),("x-tsz-next-component-usages"=Option<String>,Header,description="v1 includes phrase component word links by sense."),("x-tsz-next-form-questions"=Option<String>,Header,description="v1 exposes concrete form question eligibility"),("x-tsz-next-creation-snapshot"=Option<String>,Header,description="v1 negotiates the immutable create-step detection snapshot"),("x-tsz-next-dialect-pairs"=Option<String>,Header,description="v1: reciprocal sense pairs and atomic dialect_changes"),("x-tsz-next-relations"=Option<String>, Header, description="v1 negotiates V1 relation editing; omission hides and preserves relations on existing senses."), ("x-tsz-next-sentence-drafts"=Option<String>, Header, description="v1 negotiates inline sentence drafts: optional sentence_resources and atomic sentence_changes saved with the complete word draft. Requires sentences/details v1."),("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),("x-tsz-next-definitions"=Option<String>, Header, description="v1 negotiates definition_details: per-definition level, explicit unbound grammar, English rich content and audio. Omission returns legacy fields and preserves hidden metadata by stable ID on save."), ("id"=Uuid, Path)), responses((status=200, body=NextEntry), (status=401), (status=403), (status=404),(status=422,description="Upgrade required for multiple grammar tags.")))]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
) -> Result<Json<NextEntry>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("words.access")?;
    practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let mut tx = repository::read_snapshot(&state.pool).await?;
    let mut entry = repository::get_on(&mut tx, id).await?;
    load_editor_resources(&mut tx, &mut entry, &headers, &access).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(entry_for_client(entry, &headers)?))
}

async fn load_editor_resources(
    conn: &mut sqlx::PgConnection,
    entry: &mut NextEntry,
    headers: &axum::http::HeaderMap,
    access: &permissions::AdminAuthorization,
) -> Result<(), AppError> {
    if supports_pairs(headers) {
        entry.dialect_senses =
            Some(dialect_pairs::project(conn, entry.id, entry.revision, false).await?);
    }
    if !access.has("sentences.access") {
        sentences::hide_references(&mut entry.draft);
    } else if supports_sentence_drafts(headers) {
        entry.sentence_resources = Some(sentence_drafts::resources(conn, &entry.draft).await?);
    }
    Ok(())
}

#[utoipa::path(put, path="/api/v1/admin/lexicon-next/entries/{id}", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("x-tsz-next-sense-groups"=Option<String>,Header,description="v1 enables sense_groups and sense_group_id."),("x-tsz-next-sense-metadata"=Option<String>,Header,description="v1 enables level, frequency and depends_on_context on senses."),("x-tsz-next-sense-group-subtitles"=Option<String>,Header,description="v1 negotiates optional bilingual sense group subtitles. Omission hides them and preserves them by group ID on draft saves."),("x-tsz-next-dedicated-forms"=Option<String>,Header,description="v1 exposes bindings between dedicated form groups and senses."),("X-TSZ-Reading-Spelling-Speech"=Option<String>,Header,description="v1 exposes per-reading spelling audio settings"),("X-TSZ-Test-Run"=Option<String>, Header, description="专用测试管理员的独占批次"),("x-tsz-next-component-usages"=Option<String>,Header,description="v1 includes phrase component word links by sense."),("x-tsz-next-form-questions"=Option<String>,Header,description="v1 exposes concrete form question eligibility"),("x-tsz-next-creation-snapshot"=Option<String>,Header,description="v1 negotiates the immutable create-step detection snapshot"),("x-tsz-next-dialect-pairs"=Option<String>,Header,description="v1: reciprocal sense pairs and atomic dialect_changes"),("x-tsz-next-relations"=Option<String>, Header, description="v1 negotiates V1 relation editing; omission hides and preserves relations on existing senses."), ("x-tsz-next-sentence-drafts"=Option<String>, Header, description="v1 negotiates inline sentence drafts: optional sentence_resources and atomic sentence_changes saved with the complete word draft. Requires sentences/details v1."),("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),("x-tsz-next-definitions"=Option<String>, Header, description="v1 negotiates definition_details: per-definition level, explicit unbound grammar, English rich content and audio. Omission returns legacy fields and preserves hidden metadata by stable ID on save."), ("id"=Uuid, Path)), request_body=SaveNextDraft, responses((status=200, body=NextEntry), (status=401), (status=403), (status=404), (status=409, description="Draft conflict, including stable_node_id_changed and entry_archived. For revision_conflict, field expected_revision identifies a stale entry revision, and meta.code speech_recommendation_changed means voice recommendations must be resolved and audio regenerated."), (status=422)))]
pub async fn save(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<SaveNextDraft>,
) -> Result<Json<NextEntry>, AppError> {
    let mut timing = save_timing::SaveTiming::new(input.draft.senses.len());
    if !supports_dedicated_forms(&headers)
        && input
            .draft
            .senses
            .iter()
            .any(|sense| sense.form_group_ids.is_some())
    {
        return Err(language::unavailable());
    }
    if !supports_form_questions(&headers) && !input.draft.form_question_eligibility.is_empty() {
        return Err(language::unavailable());
    }
    if !input.dialect_changes.is_empty()
        && (!supports_pairs(&headers) || input.dialect_changes.len() > 1000)
    {
        return Err(language::invalid());
    }
    if !supports_components(&headers) && components::has_usages(&input.draft) {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "component usages require x-tsz-next-component-usages: v1",
        ));
    }
    if !supports_relations(&headers)
        && input
            .draft
            .senses
            .iter()
            .any(|sense| sense.relations.is_some() || sense.relation_tags.is_some())
    {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "relations require x-tsz-next-relations: v1",
        ));
    }
    if !supports_sentences(&headers)
        && input
            .draft
            .senses
            .iter()
            .any(|sense| sense.sentence_ids.is_some())
    {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "sentence references require x-tsz-next-sentences: v1",
        ));
    }
    if !supports_sentence_associations(&headers)
        && sentence_drafts::has_associations(&input.sentence_changes)
    {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "sentence associations require x-tsz-next-sentence-associations: v1",
        ));
    }
    if !supports_definition_associations(&headers)
        && input
            .draft
            .senses
            .iter()
            .flat_map(|s| &s.definitions)
            .any(|d| d.associations.is_some())
    {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "请刷新页面后再保存英文释义关联",
        ));
    }
    if !supports_definitions(&headers) && definitions::has_details(&input.draft) {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "definition details require x-tsz-next-definitions: v1",
        ));
    }
    if !supports_equivalent_metadata(&headers) && equivalents::has_metadata(&input.draft) {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "equivalent metadata requires x-tsz-next-equivalents: v1",
        ));
    }
    if !supports_sense_group_subtitles(&headers) && sense_groups::has_subtitles(&input.draft) {
        return Err(language::unavailable());
    }
    if !supports_sense_metadata(&headers)
        && input.draft.senses.iter().any(|sense| {
            sense.level.is_some() || sense.frequency.is_some() || sense.depends_on_context.is_some()
        })
    {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            if crate::api::meaning::negotiated(&headers) {
                "meaning metadata requires x-tsz-next-meaning-metadata: v1"
            } else {
                "sense metadata requires x-tsz-next-sense-metadata: v1"
            },
        ));
    }
    if input.draft.grammar_structures.is_some() && !supports_grammar(&headers) {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "grammar structures require x-tsz-next-grammar: v1",
        ));
    }
    if !supports_grammar_form_links(&headers) && grammar::has_form_links(&input.draft) {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "grammar form links require x-tsz-next-grammar-form-links: v1",
        ));
    }
    if !supports_grammar_audio(&headers) && grammar::has_audio(&input.draft) {
        return Err(AppError::unprocessable(
            crate::error::ErrorCode::CapabilityUnavailable,
            "grammar audio requires x-tsz-next-grammar-audio: v1",
        ));
    }
    permissions::load(&state, &auth)
        .await?
        .require("words.edit")?;
    let (_, run) = crate::test_resources::scoped_write(&state, &headers, auth.subject)?;
    Ok(Json(entry_for_client(
        repository::save(
            &state.pool,
            &auth,
            id,
            input,
            run.as_deref(),
            &mut timing,
            repository::SaveCapabilities {
                pre_a1: supports_pre_a1(&headers),
                sentence_drafts: supports_sentence_drafts(&headers),
                pairs: supports_pairs(&headers),
                relations: supports_relations(&headers),
                grammar_multi_sub_pos: supports_grammar_multi_sub_pos(&headers),
                grammar_audio: supports_grammar_audio(&headers),
                grammar_form_links: supports_grammar_form_links(&headers),
                sense_metadata: supports_sense_metadata(&headers),
                sense_group_subtitles: supports_sense_group_subtitles(&headers),
                equivalent_metadata: supports_equivalent_metadata(&headers),
                definition_details: supports_definitions(&headers),
                definition_associations: supports_definition_associations(&headers),
                sentences: supports_sentences(&headers),
            },
        )
        .await?,
        &headers,
    )?))
}
/// Read the saved draft in the requested target and medium locales.
///
/// Requires words.access. Only the exact header value v1 opts in. Unnegotiated
/// fields are omitted. Both sentence references and inline resources also require
/// sentences.access. A reader with words.access alone can still read the entry view.
#[utoipa::path(
    get, path = "/api/v1/admin/lexicon-next/entries/{id}/view", tag = "admin-lexicon-next",
    security(("bearer_auth" = [])),
    params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),
        ("id" = Uuid, Path), NextViewQuery,
        ("x-tsz-next-grammar" = Option<String>, Header, description = "v1 includes stored grammar_structures projected for the target locale, grammar_issues and definition grammar_structure_id bindings."),
        ("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),
        ("x-tsz-next-grammar-form-links" = Option<String>, Header, description = "v1 includes form_links on visible grammar variants. Requires x-tsz-next-grammar: v1."),
        ("x-tsz-next-grammar-audio" = Option<String>, Header, description = "v1 includes voice_profile and audio_assets on visible grammar variants. Requires x-tsz-next-grammar: v1."),
        ("x-tsz-next-sentences" = Option<String>, Header, description = "v1 includes sense sentence_ids for readers with sentences.access."),
        ("x-tsz-next-sentence-details" = Option<String>, Header, description = "v1 opts into detailed inline sentences. Requires x-tsz-next-sentences: v1, x-tsz-next-sentence-drafts: v1 and sentences.access to return sentence_resources."),
        ("x-tsz-next-sentence-drafts" = Option<String>, Header, description = "v1 includes sentence_resources for referenced sentences. Requires x-tsz-next-sentences: v1, x-tsz-next-sentence-details: v1 and sentences.access."),
        ("x-tsz-next-sentence-associations" = Option<String>, Header, description = "v1 includes associations on variants inside sentence_resources. Requires x-tsz-next-sentences: v1, x-tsz-next-sentence-details: v1, x-tsz-next-sentence-drafts: v1 and sentences.access."),
        ("x-tsz-next-component-usages" = Option<String>, Header, description = "v1 includes component_usages on phrase senses."),
        ("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),
        ("x-tsz-next-definitions" = Option<String>, Header, description = "v1 includes definition level, grammar_unbound, content, voice_profile and audio_assets. With x-tsz-next-grammar: v1 it also preserves invalid stored grammar_structure_id bindings for diagnosis."),
        ("x-tsz-next-dialect-pairs" = Option<String>, Header, description = "v1 includes the draft's reciprocal dialect_senses."),
        ("x-tsz-next-equivalents" = Option<String>, Header, description = "v1 includes equivalent metadata and the sense's no_equivalents flag for the selected medium locale, which is taken into account in missing_equivalents."),
        ("x-tsz-next-medium-ownership" = Option<String>, Header, description = "v1 requires the entry to belong to the requested medium_locale (404 on mismatch). Without v1 the requested locale selects the projection without checking ownership."),
        ("x-tsz-next-relations" = Option<String>, Header, description = "v1 includes relations on senses."),
        ("x-tsz-next-sense-group-subtitles"=Option<String>,Header,description="v1 negotiates optional bilingual sense group subtitles. Omission hides them and preserves them by group ID on draft saves."),
        ("x-tsz-next-sense-groups" = Option<String>, Header, description = "v1 includes sense_groups and sense_group_id on grouped senses."),
        ("x-tsz-next-sense-metadata" = Option<String>, Header, description = "v1 includes stored level, frequency and depends_on_context on senses.")
    ),
    responses((status = 200, body = NextEntryView), (status = 401), (status = 403), (status = 404), (status = 422, description = "capability_unavailable"))
)]
pub async fn view(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiQuery(query): ApiQuery<NextViewQuery>,
) -> Result<Json<NextEntryView>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("words.access")?;
    language::require_medium(&query.medium_locale)?;
    practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let mut tx = repository::read_snapshot(&state.pool).await?;
    let mut entry = repository::get_on(&mut tx, id).await?;
    if supports_medium_ownership(&headers)
        && entry.medium_locale.as_deref() != Some(query.medium_locale.as_str())
    {
        return Err(AppError::not_found(
            "entry belongs to another medium locale",
        ));
    }
    let parents = if supports_grammar(&headers) && entry.draft.grammar_structures.is_some() {
        grammar::catalog(&mut tx).await?
    } else {
        Default::default()
    };
    load_editor_resources(&mut tx, &mut entry, &headers, &access).await?;
    tx.commit().await.map_err(AppError::internal)?;

    // Diagnose the stored draft before projecting fields for the negotiated client.
    let grammar_issues = if supports_grammar(&headers) {
        entry
            .draft
            .grammar_structures
            .as_ref()
            .map(|_| grammar::issues(&entry.draft, &parents))
    } else {
        None
    };
    let entry = entry_for_client(entry, &headers)?;
    let mut view = language::view(&entry, query, &parents, supports_definitions(&headers))?;
    view.grammar_issues = grammar_issues;
    view.dialect_senses = entry.dialect_senses;
    view.sentence_resources = entry.sentence_resources;
    if !supports_equivalent_metadata(&headers) {
        for sense in &mut view.senses {
            sense.no_equivalents = None;
        }
    }
    Ok(Json(view))
}

fn supports_sentence_drafts(headers: &axum::http::HeaderMap) -> bool {
    supports_sentences(headers)
        && sentences::supports_details(headers)
        && headers
            .get("x-tsz-next-sentence-drafts")
            .is_some_and(|value| value == "v1")
}

fn supports_definitions(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-definitions")
        .is_some_and(|value| value == "v1")
}

fn supports_definition_associations(headers: &axum::http::HeaderMap) -> bool {
    supports_definitions(headers)
        && headers
            .get("x-tsz-next-definition-associations")
            .is_some_and(|value| value == "v1")
}

fn supports_grammar_multi_sub_pos(headers: &axum::http::HeaderMap) -> bool {
    supports_grammar(headers)
        && headers
            .get("x-tsz-next-grammar-multi-sub-pos")
            .is_some_and(|v| v == "v1")
}

fn supports_grammar_audio(headers: &axum::http::HeaderMap) -> bool {
    supports_grammar(headers)
        && headers
            .get("x-tsz-next-grammar-audio")
            .is_some_and(|value| value == "v1")
}

fn supports_grammar_form_links(headers: &axum::http::HeaderMap) -> bool {
    supports_grammar(headers)
        && headers
            .get("x-tsz-next-grammar-form-links")
            .is_some_and(|value| value == "v1")
}

fn supports_sentence_associations(headers: &axum::http::HeaderMap) -> bool {
    supports_sentences(headers)
        && headers
            .get("x-tsz-next-sentence-associations")
            .is_some_and(|value| value == "v1")
}

fn supports_grammar(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-grammar")
        .is_some_and(|value| value == "v1")
}

fn supports_medium_ownership(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-medium-ownership")
        .is_some_and(|value| value == "v1")
}

fn supports_sense_group_subtitles(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-sense-group-subtitles")
        .is_some_and(|value| value == "v1")
}

fn supports_sense_groups(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-sense-groups")
        .is_some_and(|value| value == "v1")
}

fn supports_form_questions(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-form-questions")
        .is_some_and(|v| v == "v1")
}

fn supports_sense_metadata(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-sense-metadata")
        .is_some_and(|value| value == "v1")
}

fn requires_pre_a1(draft: &NextDraft) -> bool {
    draft.senses.iter().any(|sense| {
        sense.level.as_deref() == Some("Pre-A1")
            || sense
                .definitions
                .iter()
                .any(|d| d.level.as_deref() == Some("Pre-A1"))
    })
}

fn supports_pairs(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-dialect-pairs")
        .is_some_and(|v| v == "v1")
}

fn supports_components(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-component-usages")
        .is_some_and(|value| value == "v1")
}

fn supports_relations(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-relations")
        .is_some_and(|value| value == "v1")
}

fn supports_dedicated_forms(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-dedicated-forms")
        .is_some_and(|value| value == "v1")
}

fn entry_for_client(
    mut entry: NextEntry,
    headers: &axum::http::HeaderMap,
) -> Result<NextEntry, AppError> {
    grammar::project(&mut entry.draft, supports_grammar_multi_sub_pos(headers))?;
    if !supports_dedicated_forms(headers) {
        forms::hide_dedicated_bindings(&mut entry.draft);
    }
    if !forms::reading_spelling_supported(headers) {
        forms::hide_reading_spelling(&mut entry.draft);
    }
    if !supports_form_questions(headers) {
        entry.draft.form_question_eligibility.clear();
    }
    if !supports_creation_snapshot(headers) {
        entry.creation_detection = None;
    }
    if !supports_sentence_drafts(headers) {
        entry.sentence_resources = None;
    }
    if !supports_components(headers) {
        components::strip(&mut entry.draft);
    }
    if !supports_relations(headers) {
        for sense in &mut entry.draft.senses {
            sense.relations = None;
            sense.relation_tags = None;
        }
    }
    if !supports_sentences(headers) {
        sentences::hide_references(&mut entry.draft);
    }
    if !supports_sentence_associations(headers) {
        for sentence in entry.sentence_resources.iter_mut().flatten() {
            for variant in &mut sentence.draft.variants {
                variant.associations = None;
            }
        }
    }
    if !supports_definition_associations(headers) {
        definitions::hide_associations(&mut entry.draft);
    }
    if !supports_definitions(headers) {
        for row in entry
            .draft
            .senses
            .iter_mut()
            .flat_map(|s| &mut s.definitions)
        {
            definitions::strip(row);
        }
    }
    if !supports_equivalent_metadata(headers) {
        equivalents::strip(&mut entry.draft);
    }
    if !supports_sense_metadata(headers) {
        for sense in &mut entry.draft.senses {
            sense.level = None;
            sense.frequency = None;
            sense.depends_on_context = None;
        }
    }
    if !supports_pre_a1(headers) {
        require_pre_a1(
            false,
            entry
                .sentence_resources
                .iter()
                .flatten()
                .any(|s| sentences::has_pre_a1(&s.draft)),
        )?;
        for sense in &mut entry.draft.senses {
            if sense.level.as_deref() == Some("Pre-A1") {
                sense.level = None;
            }
            for definition in &mut sense.definitions {
                if definition.level.as_deref() == Some("Pre-A1") {
                    definition.level = None;
                }
            }
        }
    }
    if !supports_grammar(headers) {
        entry.draft.grammar_structures = None;
        for sense in &mut entry.draft.senses {
            sense.sub_pos = None;
            for definition in &mut sense.definitions {
                definition.grammar_structure_id = None;
            }
        }
    }
    if !supports_grammar_form_links(headers) {
        for variant in entry
            .draft
            .grammar_structures
            .iter_mut()
            .flatten()
            .flat_map(|grammar| &mut grammar.variants)
        {
            variant.form_links = None;
        }
    }
    if !supports_grammar_audio(headers) {
        grammar::strip_audio(entry.draft.grammar_structures.as_mut());
    }
    if !supports_medium_ownership(headers) {
        entry.medium_locale = None;
    }
    if !supports_sense_groups(headers) {
        entry.draft.sense_groups = None;
        for sense in &mut entry.draft.senses {
            sense.sense_group_id = None;
        }
    } else if !supports_sense_group_subtitles(headers) {
        sense_groups::strip_subtitles(&mut entry.draft);
    }
    Ok(entry)
}

fn supports_creation_snapshot(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-creation-snapshot")
        .is_some_and(|value| value == "v1")
}

fn supports_sentences(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-sentences")
        .is_some_and(|value| value == "v1")
}

#[cfg(test)]
mod tests;

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/workspace/entries",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),NextWorkspaceQuery,("x-tsz-next-name-variants"=Option<String>,Header,description="v1 returns workspace list display names; omission preserves old strict responses."),("x-tsz-next-levels"=Option<String>,Header,description="v1 returns current saved sense levels; omission preserves old strict responses."),("x-tsz-next-publications"=Option<String>,Header,description="v1 returns published status; omitted maps published to draft for old strict clients.")),responses((status=200,body=NextWorkspaceList),(status=401),(status=403),(status=422)))]
pub async fn workspace_list(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiQuery(query): ApiQuery<NextWorkspaceQuery>,
) -> Result<Json<NextWorkspaceList>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    let include_name_variants = headers
        .get("x-tsz-next-name-variants")
        .is_some_and(|value| value == "v1");
    let mut result = workspace::list(&state.pool, query, include_name_variants).await?;
    publication_statuses(&headers, &mut result.items);
    Ok(Json(result))
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/workspace/entries/{id}",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("id"=Uuid,Path),("x-tsz-next-levels"=Option<String>,Header,description="v1 returns current saved sense levels."),("x-tsz-next-publications"=Option<String>,Header,description="v1 returns published status; omitted maps published to draft for old strict clients.")),responses((status=422,description="capability_unavailable"),(status=200,body=NextWorkspaceEntry),(status=401),(status=403),(status=404)))]
pub async fn workspace_read(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<NextWorkspaceEntry>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let mut result = workspace::get(&state.pool, id).await?;
    publication_statuses(&headers, std::slice::from_mut(&mut result));
    Ok(Json(result))
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/workspace/stats",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(NextWorkspaceQuery),responses((status=200,body=NextWorkspaceStats),(status=401),(status=403),(status=422)))]
pub async fn workspace_stats(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<NextWorkspaceQuery>,
) -> Result<Json<NextWorkspaceStats>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    Ok(Json(workspace::stats(&state.pool, query).await?))
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/workspace/creators",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(NextWorkspaceQuery),responses((status=200,body=Vec<NextWorkspaceCreator>),(status=401),(status=403),(status=422)))]
pub async fn workspace_creators(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<NextWorkspaceQuery>,
) -> Result<Json<Vec<NextWorkspaceCreator>>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    Ok(Json(workspace::creators(&state.pool, query).await?))
}
#[utoipa::path(get,path="/api/v1/admin/lexicon-next/workspace/updaters",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(NextWorkspaceQuery),responses((status=200,body=Vec<NextWorkspaceCreator>),(status=401),(status=403),(status=422)))]
pub async fn workspace_updaters(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<NextWorkspaceQuery>,
) -> Result<Json<Vec<NextWorkspaceCreator>>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    Ok(Json(workspace::updaters(&state.pool, query).await?))
}
#[utoipa::path(patch,path="/api/v1/admin/lexicon-next/workspace/entries/{id}/annotation",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=NextAnnotationInput,responses((status=200,body=NextAnnotationResult),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub async fn workspace_annotation(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<NextAnnotationInput>,
) -> Result<Json<NextAnnotationResult>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.edit")?;
    if practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await? {
        return Err(crate::test_resources::scope_conflict());
    }
    Ok(Json(
        workspace::annotation(&state.pool, &auth, id, input).await?,
    ))
}
#[utoipa::path(post,path="/api/v1/admin/lexicon-next/workspace/commands",tag="admin-lexicon-next",security(("bearer_auth"=[])),request_body=NextListCommand,responses((status=200,body=NextListCommandResult),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub async fn workspace_command(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<NextListCommand>,
) -> Result<Json<NextListCommandResult>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    let ids: Vec<_> = input.items.iter().map(|item| item.entry_id).collect();
    practice_copy::require_scope(&state, &headers, auth.subject, &ids).await?;
    Ok(Json(workspace::command(&state.pool, &auth, input).await?))
}

fn supports_equivalent_metadata(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-next-equivalents")
        .is_some_and(|value| value == "v1")
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NextEquivalentCatalog {
    pub registers: Vec<crate::catalog::taxonomies::model::LexiconTaxonomy>,
    pub domains: Vec<crate::catalog::taxonomies::model::LexiconTaxonomy>,
    pub tags: Vec<crate::catalog::taxonomies::model::LexiconTaxonomy>,
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/equivalent-catalog", tag="admin-lexicon-next", security(("bearer_auth"=[])), responses((status=200, body=NextEquivalentCatalog), (status=401), (status=403)))]
pub async fn equivalent_catalog(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Json<NextEquivalentCatalog>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("words.access")?;
    load_equivalent_catalog(&state.pool, None).await.map(Json)
}

async fn load_equivalent_catalog(
    pool: &sqlx::PgPool,
    per_kind_limit: Option<i64>,
) -> Result<NextEquivalentCatalog, AppError> {
    // All complete directories are read in one statement/snapshot; no first-page truncation.
    let rows = sqlx::query_as::<_, EquivalentCatalogRow>(
        "SELECT item.* FROM (VALUES ('registers'), ('domains'), ('tags')) AS kinds(kind) CROSS JOIN LATERAL (SELECT * FROM catalog.lexicon_taxonomies AS tax WHERE tax.kind = kinds.kind ORDER BY sort_order,created_at,id LIMIT $1) AS item ORDER BY item.kind,item.sort_order,item.created_at,item.id"
    ).bind(per_kind_limit).fetch_all(pool).await.map_err(AppError::internal)?;
    let mut result = NextEquivalentCatalog {
        registers: vec![],
        domains: vec![],
        tags: vec![],
    };
    for row in rows {
        if row.kind == "registers" {
            result.registers.push(row.item);
        } else if row.kind == "domains" {
            result.domains.push(row.item);
        } else if row.kind == "tags" {
            result.tags.push(row.item);
        }
    }
    Ok(result)
}

#[derive(sqlx::FromRow)]
struct EquivalentCatalogRow {
    kind: String,
    #[sqlx(flatten)]
    item: crate::catalog::taxonomies::model::LexiconTaxonomy,
}

fn publication_statuses(headers: &axum::http::HeaderMap, items: &mut [NextWorkspaceEntry]) {
    for entry in items.iter_mut() {
        if !headers.get("x-tsz-next-levels").is_some_and(|v| v == "v1") {
            entry.levels = None;
        } else if !supports_pre_a1(headers)
            && let Some(levels) = &mut entry.levels
        {
            levels.retain(|level| level != "Pre-A1");
        }
    }
    if !headers
        .get("x-tsz-next-publications")
        .is_some_and(|v| v == "v1")
    {
        for entry in items {
            if entry.status == "published" {
                entry.status = "draft".into();
            }
        }
    }
}
