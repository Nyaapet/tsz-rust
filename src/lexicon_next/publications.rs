//! Single-entry publication. See tsz/docs/features/lexicon-next-publishing/README.md.
pub(crate) mod batch_publication;

use super::{
    form_audio_preparation::{self, Job, Status},
    language,
    model::*,
    preview_timing::{PreviewTiming, Stage},
    publication_model::*,
    review_items::{self, Check},
    sentence_publication::{self, RecordingObject},
};
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath},
    dictionary::service::DictionaryPublication,
    error::{AppError, ErrorCode},
    follow_along::{
        dto::FollowAlongLocale,
        source::{base_audio, base_variants},
    },
    lexicon::dto::WordEntryKindV3,
    speech::{locale::AccentGroup, publication_audio::next_forms},
    state::AppState,
};
use axum::{Json, extract::State};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

fn conflict(message: &str) -> AppError {
    AppError::conflict(ErrorCode::RevisionConflict, None, message)
}
fn issue(id: Uuid, field: &str, message: &str) -> NextPublicationIssue {
    NextPublicationIssue::new(id, field, message)
}
const SELECT_PUBLICATION: &str = "SELECT id,entry_id,revision,lifecycle_revision,published_by_admin_id,published_at,snapshot FROM lexicon_next.publications WHERE entry_id=$1 ORDER BY lifecycle_revision DESC LIMIT 1";
fn decode(
    row: sqlx::postgres::PgRow,
    headers: &axum::http::HeaderMap,
) -> Result<NextPublication, AppError> {
    let mut snapshot: serde_json::Value = row.get("snapshot");
    if let Some(draft) = snapshot.get_mut("draft") {
        super::model::strip_legacy_creation_detection(draft);
        if !super::supports_form_questions(headers)
            && let Some(fields) = draft.as_object_mut()
        {
            fields.remove("form_question_eligibility");
        }
    }
    let mut snapshot: NextPublicationSnapshot =
        serde_json::from_value(snapshot).map_err(AppError::internal)?;
    super::require_pre_a1(
        super::supports_pre_a1(headers),
        super::requires_pre_a1(&snapshot.draft)
            || snapshot
                .sentence_resources
                .iter()
                .any(|s| super::sentences::has_pre_a1(&s.draft)),
    )?;
    super::grammar::project(
        &mut snapshot.draft,
        super::supports_grammar_multi_sub_pos(headers),
    )?;
    if !super::supports_dedicated_forms(headers) {
        super::forms::hide_dedicated_bindings(&mut snapshot.draft);
    }
    if !super::supports_components(headers) {
        super::components::strip(&mut snapshot.draft);
    }
    if !super::forms::reading_spelling_supported(headers) {
        super::forms::hide_reading_spelling(&mut snapshot.draft);
    }
    Ok(NextPublication {
        id: row.get("id"),
        entry_id: row.get("entry_id"),
        revision: row.get("revision"),
        lifecycle_revision: row.get("lifecycle_revision"),
        published_by_admin_id: row.get("published_by_admin_id"),
        published_at: row.get("published_at"),
        snapshot,
        sentence_texts: None,
    })
}

// Project the HTTP response only, after internal version checks. The stored snapshot stays complete.
fn for_reader(
    mut publication: NextPublication,
    can_read_resources: bool,
    headers: &axum::http::HeaderMap,
) -> NextPublication {
    if !super::supports_definition_associations(headers) {
        super::definitions::hide_associations(&mut publication.snapshot.draft);
    }
    if !super::supports_sense_group_subtitles(headers) {
        super::sense_groups::strip_subtitles(&mut publication.snapshot.draft);
    }
    if can_read_resources {
        return publication;
    }
    let resources = std::mem::take(&mut publication.snapshot.sentence_resources);
    if headers
        .get("x-tsz-next-published-sentence-texts")
        .is_some_and(|v| v == "v1")
    {
        let indices: BTreeMap<_, _> = resources
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id, i))
            .collect();
        let by_sense = publication
            .snapshot
            .draft
            .senses
            .iter()
            .filter_map(|sense| {
                let positions: Vec<_> = sense
                    .sentence_ids
                    .as_ref()?
                    .iter()
                    .filter_map(|id| indices.get(id).copied())
                    .collect();
                (!positions.is_empty()).then_some(NextPublishedSenseExamples {
                    sense_id: sense.id,
                    example_indices: positions,
                })
            })
            .collect();
        let examples = resources
            .into_iter()
            .map(|s| {
                s.draft
                    .variants
                    .into_iter()
                    .map(|v| NextPublishedSentenceVariant {
                        locale: v.locale,
                        text: v.content.text().to_owned(),
                        translations: v
                            .translations
                            .into_iter()
                            .map(|t| NextPublishedTranslationText {
                                locale: t.locale,
                                text: t.content.text().to_owned(),
                            })
                            .collect(),
                    })
                    .collect()
            })
            .collect();
        publication.sentence_texts = Some(NextPublishedSentenceTexts { by_sense, examples });
    }
    super::sentences::hide_references(&mut publication.snapshot.draft);
    publication
}

#[utoipa::path(get, path="/api/v1/admin/lexicon-next/entries/{id}/publication", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),("x-tsz-next-definitions"=Option<String>,Header,description="v1 enables negotiation of additional definition fields."),("x-tsz-next-sense-group-subtitles"=Option<String>,Header,description="v1 negotiates optional bilingual sense group subtitles. Omission hides them and preserves them by group ID on draft saves."),("x-tsz-next-dedicated-forms"=Option<String>,Header,description="v1 exposes bindings between dedicated form groups and senses."),("X-TSZ-Reading-Spelling-Speech"=Option<String>,Header,description="v1 exposes per-reading spelling audio settings"),("x-tsz-next-published-sentence-texts"=Option<String>,Header,description="v1 returns frozen plain text and translations for word readers without sentences.access. Full sentence resources always require sentences.access."),("x-tsz-next-component-usages"=Option<String>,Header,description="v1 includes phrase component word links by sense."),("x-tsz-next-form-questions"=Option<String>,Header,description="v1 exposes concrete form question eligibility"),("id"=Uuid, Path),("x-tsz-next-dialect-pairs"=Option<String>, Header, description="v1: only reciprocal currently published peers are navigable")), responses((status=200, body=NextPublicationState), (status=401), (status=403), (status=404),(status=422,description="Upgrade required for multiple grammar tags.")))]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
) -> Result<Json<NextPublicationState>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("words.access")?;
    super::practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let row: (String, i64, i64) = sqlx::query_as(
        "SELECT status,revision,lifecycle_revision FROM lexicon_next.entries WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("entry not found"))?;
    let current = sqlx::query(SELECT_PUBLICATION)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .map(|row| decode(row, &headers))
        .transpose()?;
    let mut changed = current.as_ref().is_none_or(|p| p.revision != row.1);
    if let Some(publication) = &current
        && !changed
        && !publication.snapshot.sentence_resources.is_empty()
    {
        let (ids, revisions): (Vec<_>, Vec<_>) = publication
            .snapshot
            .sentence_resources
            .iter()
            .map(|sentence| (sentence.id, sentence.revision))
            .unzip();
        changed = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM unnest($1::uuid[], $2::bigint[]) AS frozen(id, revision)
                 LEFT JOIN lexicon_next.sentences s ON s.id=frozen.id
                 WHERE s.revision IS DISTINCT FROM frozen.revision
             )",
        )
        .bind(ids)
        .bind(revisions)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    }
    let dialect_senses = if super::supports_pairs(&headers) && row.0 == "published" {
        match &current {
            Some(p) => Some(super::dialect_pairs::project(&mut tx, id, p.revision, true).await?),
            None => None,
        }
    } else {
        None
    };
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(NextPublicationState {
        dialect_senses,
        entry_id: id,
        status: match row.0.as_str() {
            "published" => super::list_model::NextWorkspaceStatus::Published,
            "archived" => super::list_model::NextWorkspaceStatus::Archived,
            _ => super::list_model::NextWorkspaceStatus::Draft,
        },
        lifecycle_revision: row.2,
        has_unpublished_changes: changed,
        current: current.map(|p| for_reader(p, access.has("sentences.access"), &headers)),
    }))
}

struct Prepared {
    audio: Status,
    preview: NextPublicationPreview,
    snapshot: NextPublicationSnapshot,
    assets: BTreeMap<Uuid, Uuid>,
    recording_objects: Vec<RecordingObject>,
    pending_reviews: Vec<Check>,
    settled_reviews: Vec<Check>,
    taxonomies: BTreeSet<Uuid>,
}

async fn lock_publisher(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth: &AdminAuth,
    mut timing: Option<&mut PreviewTiming>,
) -> Result<permissions::AdminAuthorization, AppError> {
    permissions::lock_session(tx, auth, "words.publish").await?;
    let access = permissions::lock(tx, auth.subject).await?;
    if let Some(timer) = timing.as_deref_mut() {
        timer.enter(Stage::ListLock);
    }
    super::repository::lock_list_writers(tx).await?;
    if let Some(timer) = timing {
        timer.enter(Stage::HoldingLock);
    }
    Ok(access)
}

async fn lock_entry(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &permissions::AdminAuthorization,
    id: Uuid,
) -> Result<(i64, i64), AppError> {
    let (owner, revision, lifecycle, status): (Uuid, i64, i64, String) = sqlx::query_as("SELECT owner_id,revision,lifecycle_revision,status FROM lexicon_next.entries WHERE id=$1 FOR UPDATE").bind(id).fetch_optional(&mut **tx).await.map_err(AppError::internal)?.ok_or_else(|| AppError::not_found("entry not found"))?;
    access.require_owned_action("words.publish", owner)?;
    if status == "archived" {
        return Err(AppError::conflict(
            ErrorCode::EntryArchived,
            None,
            "归档词条不能发布，请先恢复",
        ));
    }
    Ok((revision, lifecycle))
}

async fn locked_sentences(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &permissions::AdminAuthorization,
    entry: &NextEntry,
) -> Result<Vec<super::sentence_model::NextSentence>, AppError> {
    if entry
        .draft
        .senses
        .iter()
        .any(|sense| sense.sentence_ids.iter().flatten().next().is_some())
    {
        access.require("sentences.access")?;
    }
    // Same order as sentence saves; the frozen content remains stable through commit.
    super::sentence_drafts::lock_resources(tx, &entry.draft).await?;
    let sentence_resources = super::sentence_drafts::resources(tx, &entry.draft).await?;
    for sentence in &sentence_resources {
        access.require_owned_action("sentences.publish", sentence.owner_id)?;
    }
    Ok(sentence_resources)
}

// Use the dictionary's frozen playback choices. Never expose unrelated sentence
// or definition tracks, or synthesize or write anything for an inspection.
fn form_clips(entry: &crate::dictionary::dto::DictionaryEntry) -> Vec<NextPreparedFormAudio> {
    let mut targets = BTreeSet::new();
    for form in entry
        .content
        .pos
        .iter()
        .flat_map(|pos| pos.forms.iter().flatten())
    {
        for variant in &form.variants {
            targets.insert(variant.id);
            targets.extend(variant.pronunciations.iter().map(|p| p.id));
        }
    }
    let mut seen = BTreeSet::new();
    entry
        .audio
        .iter()
        .filter_map(|track| {
            if !targets.contains(&track.target_id) {
                return None;
            }
            let locale = match track.accent_group {
                AccentGroup::Uk => FollowAlongLocale::EnGb,
                AccentGroup::Us => FollowAlongLocale::EnUs,
                AccentGroup::Other => return None,
            };
            seen.insert((track.target_id, locale.as_str()))
                .then_some(NextPreparedFormAudio {
                    target_id: track.target_id,
                    locale,
                    asset_id: track.asset_id,
                })
        })
        .collect()
}

async fn preview_playback(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    publication: DictionaryPublication,
    audio: &Status,
    include_clips: bool,
) -> Result<
    (
        Vec<NextFollowAlongReadiness>,
        Option<Vec<NextPreparedFormAudio>>,
    ),
    AppError,
> {
    let editor = publication
        .snapshot
        .draft
        .form_editor
        .clone()
        .ok_or_else(language::invalid)?;
    let configured = next_forms::configured_readings(&editor);
    let entry = publication.project_preview(tx).await?;
    let rows = [
        (FollowAlongLocale::EnGb, AccentGroup::Uk),
        (FollowAlongLocale::EnUs, AccentGroup::Us),
    ]
    .into_iter()
    .map(|(locale, accent)| {
        if let Some((_, form, variant, audio)) = base_audio(&entry, locale) {
            return NextFollowAlongReadiness {
                locale,
                state: NextFollowAlongState::Ready,
                form_id: Some(form.id),
                pronunciation_id: variant
                    .pronunciations
                    .iter()
                    .find(|reading| reading.id == audio.target_id)
                    .or_else(|| variant.pronunciations.first())
                    .map(|reading| reading.id),
                message: None,
            };
        }
        let mut candidates = base_variants(&entry.content, locale);
        let first = candidates.next();
        let selected = first
            .into_iter()
            .chain(candidates)
            .find_map(|(_, form, variant)| {
                let binding = editor
                    .pos
                    .iter()
                    .flat_map(|pos| &pos.forms)
                    .find(|binding| binding.id == form.id)?;
                let (_, binding) = binding
                    .regional_bindings
                    .variants()
                    .into_iter()
                    .find(|(_, binding)| binding.id == variant.id)?;
                binding
                    .pronunciations
                    .iter()
                    .find(|reading| configured.contains(&(reading.content_slot_id, accent)))
                    .map(|reading| (form.id, reading.id))
            });
        let (state, message) = if selected.is_some() {
            match audio {
                Status::Missing(_) => (NextFollowAlongState::NotPrepared, None),
                Status::Running { .. } => (NextFollowAlongState::Preparing, None),
                Status::Failed { message, .. } => {
                    (NextFollowAlongState::Unavailable, Some(message.clone()))
                }
                _ => (NextFollowAlongState::Unavailable, None),
            }
        } else if first.is_some() {
            (NextFollowAlongState::MissingSource, None)
        } else {
            (NextFollowAlongState::Unavailable, None)
        };
        NextFollowAlongReadiness {
            locale,
            state,
            message,
            form_id: selected
                .map(|(form, _)| form)
                .or_else(|| first.map(|(_, form, _)| form.id)),
            pronunciation_id: selected.map(|(_, reading)| reading).or_else(|| {
                first.and_then(|(_, _, variant)| variant.pronunciations.first().map(|row| row.id))
            }),
        }
    })
    .collect();
    let clips = include_clips
        .then(|| form_clips(&entry))
        .filter(|tracks| !tracks.is_empty());
    Ok((rows, clips))
}

async fn prepare(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &permissions::AdminAuthorization,
    id: Uuid,
    base: &NextPublicationBase,
    state: &AppState,
    headers: &axum::http::HeaderMap,
    preview: bool,
) -> Result<Prepared, AppError> {
    let require_sentence_publication =
        state.lexicon_next_sentence_publication_required || review_items::required(state);
    let (revision, lifecycle) = lock_entry(tx, access, id).await?;
    if revision != base.base_revision || lifecycle != base.base_lifecycle_revision {
        return Err(conflict("词条版本已变化，请重新加载并检查发布"));
    }
    // Writers hold the list lock, so the document cannot change between this read and commit.
    let mut entry = super::repository::get_on(tx, id).await?;
    super::grammar::require_compatible(
        &entry.draft,
        super::supports_grammar_multi_sub_pos(headers),
    )?;
    language::validate(&entry.target_language, &entry.draft)?;
    let mut checked = entry.draft.clone();
    super::equivalents::prepare(tx, &mut checked, &entry.draft, true).await?;
    let parents = sqlx::query_as::<_, (String, String)>("SELECT s.code,p.code::text FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id ORDER BY p.id,s.id FOR SHARE OF p,s")
        .fetch_all(&mut **tx).await.map_err(AppError::internal)?
        .into_iter().collect();
    let mut issues = completeness(
        id,
        &entry.draft,
        entry.medium_locale.as_deref().unwrap_or("zh-Hans"),
    );
    if let Some(editor) = &entry.draft.form_editor {
        let resolved = editor
            .clone()
            .resolve()
            .map_err(|error| error.into_app_error())?;
        issues.extend(
            super::forms::dedicated_binding_issues(
                &resolved,
                &entry.draft.senses,
                crate::lexicon::dto::StepSaveIntent::Complete,
            )
            .into_iter()
            .map(|v| {
                let message = if v.field == "scope" {
                    "专用词形组至少需要绑定一个词义"
                } else {
                    "请为词义设置专用词形或保留同词性的通用词形组"
                };
                issue(v.node_id, &v.field, message)
            }),
        );
        issues.extend(
            crate::lexicon::v3_contract::validate_next_publication_forms(&resolved)
                .into_iter()
                .map(|v| {
                    let label = match v.field.as_str() {
                        "pos" => "基本词性",
                        "form_groups" => "词形变化组",
                        "members" => "变化组成员",
                        "spelling" => "词形拼写",
                        "pronunciations" => "读音",
                        "dict_phonetic" => "字典音标",
                        "actual_pron" => "实际发音",
                        _ => "词形内容",
                    };
                    issue(v.node_id, &v.field, &format!("请补齐{label}"))
                }),
        );
    }
    for sense in &entry.draft.senses {
        if !super::grammar::valid_subcategory(
            sense.part_of_speech.as_deref().unwrap_or(""),
            sense.sub_pos.as_deref().unwrap_or(""),
            &parents,
        ) {
            issues.push(issue(sense.id, "sub_pos", "请选择词义的有效细分词性"));
        }
    }
    issues.extend(
        super::grammar::issues(&entry.draft, &parents)
            .into_iter()
            .map(|v| issue(v.node_id, &v.field, &v.message)),
    );
    let sentence_resources = locked_sentences(tx, access, &entry).await?;
    if super::requires_pre_a1(&entry.draft)
        || sentence_resources
            .iter()
            .any(|s| super::sentences::has_pre_a1(&s.draft))
    {
        super::require_pre_a1(super::supports_pre_a1(headers), true)?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT publishing FROM pre_a1_controls WHERE singleton FOR SHARE",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?
        {
            return Err(language::unavailable());
        }
    }
    for variant in entry
        .draft
        .grammar_structures
        .iter()
        .flatten()
        .flat_map(|g| &g.variants)
    {
        if variant.form_links.iter().flatten().any(|link| {
            !matches!(
                link.target_source,
                Some(crate::lexicon::dto::AssociationTargetSource::LexiconNext)
            )
        }) {
            issues.push(issue(
                variant.id,
                "form_links",
                "发布前请移除或更换旧版词条关联",
            ));
        }
    }
    let mut warnings = Vec::new();
    for sentence in &sentence_resources {
        if sentence.target_language != entry.target_language || sentence.draft.variants.is_empty() {
            issues.push(issue(
                sentence.id,
                "sentence_ids",
                "关联例句的目标语言或内容无效",
            ));
        }
        for variant in &sentence.draft.variants {
            if variant
                .associations
                .iter()
                .flatten()
                .any(|a| match &a.target {
                    super::sentence_model::NextSentenceTarget::Linked { target_source, .. }
                    | super::sentence_model::NextSentenceTarget::EntryOnly {
                        target_source, ..
                    } => !matches!(
                        target_source,
                        Some(crate::lexicon::dto::AssociationTargetSource::LexiconNext)
                    ),
                    super::sentence_model::NextSentenceTarget::Pending { .. } => false,
                })
            {
                issues.push(issue(
                    variant.id,
                    "associations",
                    "发布前请移除或更换旧版词条关联",
                ));
            }
            if variant.associations.iter().flatten().any(|annotation| {
                matches!(
                    &annotation.target,
                    super::sentence_model::NextSentenceTarget::Linked {
                        target_source: Some(crate::lexicon::dto::AssociationTargetSource::LexiconNext),
                        target_entry_id,
                        target_pos_id,
                        target_sense_id,
                        target_base_form_id,
                        target_form_id,
                        target_publication_id: None,
                        ..
                    } if *target_entry_id == entry.id && !super::sentences::dedicated_target_allowed(
                        &entry.draft,
                        *target_pos_id,
                        *target_sense_id,
                        *target_base_form_id,
                        *target_form_id,
                    )
                )
            }) {
                issues.push(issue(
                    variant.id,
                    "associations",
                    "发布前请重新选择例句关联的专用词形词义",
                ));
            }
            if variant.content.text().trim().is_empty() {
                issues.push(issue(variant.id, "content", "请填写例句原文"));
            }
        }
    }
    let pairs = super::dialect_pairs::project(tx, id, revision, true).await?;
    for sense in &pairs {
        if sense.paired && sense.target.is_none() {
            warnings.push(issue(
                sense.sense_id,
                "dialect_pairs",
                "对方尚未发布同一配对，本侧可先发布；双方发布后链接生效",
            ));
        }
    }
    let relation_targets = prepare_relation_targets(tx, &entry, &mut issues, &mut warnings).await?;
    issues.extend(super::components::publication_issues(tx, &mut entry).await?);
    issues.extend(
        super::definition_associations::check_targets(
            tx,
            entry.id,
            entry.medium_locale.as_deref(),
            &entry.kind,
            &mut entry.draft,
            super::definition_associations::Check::Publication,
        )
        .await?,
    );
    let audio =
        form_audio_preparation::load(tx, id, base, entry.draft.form_editor.as_mut()).await?;
    let review = if review_items::required(state) {
        review_items::inspect(tx, &entry, &sentence_resources).await?
    } else {
        review_items::Review::default()
    };
    let mut snapshot = NextPublicationSnapshot {
        draft: entry.draft,
        sentence_resources,
        relation_targets,
    };
    let mut assets = BTreeMap::new();
    let document = serde_json::to_value(&snapshot.draft).map_err(AppError::internal)?;
    collect_assets(&document, id, &mut assets)?;
    for sentence in &snapshot.sentence_resources {
        collect_assets(
            &serde_json::to_value(&sentence.draft).map_err(AppError::internal)?,
            sentence.id,
            &mut assets,
        )?;
    }
    if !assets.is_empty() {
        let (asset_ids, resource_ids): (Vec<Uuid>, Vec<Uuid>) =
            assets.iter().map(|(&a, &r)| (a, r)).unzip();
        // Keep the ordered lock and the subsequent validation in separate statements. A waiting
        // lock can outlive the snapshot that was current when its statement started.
        sqlx::query("SELECT id FROM lexicon.audio_assets WHERE id=ANY($1) ORDER BY id FOR UPDATE")
            .bind(&asset_ids)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        let reused = match &audio {
            Status::Reused { assets, test_run } => {
                // All snapshot assets are locked in the global order above.
                form_audio_preparation::validate_assets(tx, id, assets, test_run.as_deref())
                    .await?;
                assets.as_slice()
            }
            _ => &[],
        };
        let invalid = sqlx::query_scalar::<_, Uuid>(
            "SELECT wanted.resource_id
             FROM unnest($1::uuid[], $2::uuid[]) AS wanted(asset_id, resource_id)
             WHERE NOT EXISTS (
                 SELECT 1 FROM lexicon.audio_assets a
                 WHERE a.id=wanted.asset_id AND a.reclamation_started_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM lexicon.audio_generations g
                                   WHERE g.asset_id=a.id AND g.state<>'ready')
                   AND (EXISTS (SELECT 1 FROM lexicon_next.audio_asset_references r
                                WHERE r.asset_id=a.id AND r.entry_id=wanted.resource_id)
                     OR (wanted.resource_id=$3 AND $4 AND EXISTS (
                         SELECT 1 FROM lexicon_next.form_audio_preparation_assets r
                         WHERE r.asset_id=a.id AND r.entry_id=wanted.resource_id))
                     OR (wanted.resource_id=$3 AND a.id=ANY($5) AND EXISTS (
                         SELECT 1 FROM lexicon_next.entries e
                         JOIN LATERAL (
                             SELECT id FROM lexicon_next.publications WHERE entry_id=e.id
                             ORDER BY lifecycle_revision DESC LIMIT 1
                         ) p ON true
                         JOIN lexicon_next.publication_audio_references r ON r.publication_id=p.id
                         WHERE e.id=$3 AND e.status='published' AND r.resource_id=$3 AND r.asset_id=a.id))
                     OR EXISTS (SELECT 1 FROM lexicon_next.sentence_audio_asset_references r
                                WHERE r.asset_id=a.id AND r.sentence_id=wanted.resource_id))
             )
             ORDER BY wanted.asset_id",
        )
        .bind(&asset_ids)
        .bind(&resource_ids)
        .bind(id)
        .bind(matches!(audio, Status::Ready))
        .bind(reused)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        for resource in invalid {
            issues.push(issue(
                resource,
                "audio_assets",
                "音频资产未就绪、已失效或归属不匹配",
            ));
        }
    }
    let recording_objects = if require_sentence_publication {
        let objects = sentence_publication::prepare(
            tx,
            &snapshot.draft,
            &mut snapshot.sentence_resources,
            entry.medium_locale.as_deref().unwrap_or("zh-Hans"),
            &mut issues,
        )
        .await?;
        // Only the surviving tracks are retained by the frozen publication.
        assets.retain(|_, resource_id| *resource_id == id);
        for sentence in &snapshot.sentence_resources {
            collect_assets(
                &serde_json::to_value(&sentence.draft).map_err(AppError::internal)?,
                sentence.id,
                &mut assets,
            )?;
        }
        objects
    } else {
        vec![]
    };
    let mut taxonomies = BTreeSet::new();
    collect_taxonomies(
        &serde_json::to_value(&snapshot).map_err(AppError::internal)?,
        &mut taxonomies,
    )?;
    let taxonomy_ids: Vec<_> = taxonomies.iter().copied().collect();
    let existing = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM catalog.lexicon_taxonomies WHERE id=ANY($1) ORDER BY id FOR KEY SHARE",
    )
    .bind(&taxonomy_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if existing.len() != taxonomy_ids.len() {
        issues.push(issue(
            id,
            "metadata",
            "语体、行业或标签配置已失效，请重新选择后发布",
        ));
    }
    // Other content types retain their non-blocking audio warnings.
    audio_warnings(&document, &mut warnings);
    if !require_sentence_publication {
        for sentence in &snapshot.sentence_resources {
            audio_warnings(
                &serde_json::to_value(&sentence.draft).map_err(AppError::internal)?,
                &mut warnings,
            );
        }
    }
    // Catalog iteration must be stable between preview and publish.
    let catalog: BTreeMap<_, _> = parents.into_iter().collect();
    let include_reviews = preview && review_items::negotiated(headers);
    issues.extend(review.issues.into_iter().map(|row| {
        if include_reviews {
            row
        } else {
            issue(row.node_id, &row.field, &row.message)
        }
    }));
    let mut digest = Sha256::new();
    if review_items::required(state) {
        digest.update(b"example-review-v1:");
        digest.update(serde_json::to_vec(&review.evidence).map_err(AppError::internal)?);
    }
    if require_sentence_publication {
        digest.update(b"sentence-publication-v1:");
    }
    digest.update(
        serde_json::to_vec(&(
            id,
            &entry.target_language,
            &entry.medium_locale,
            &snapshot,
            &pairs,
            catalog,
            revision,
            lifecycle,
        ))
        .map_err(AppError::internal)?,
    );
    let token = digest
        .finalize()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect();
    let readiness = headers
        .get("x-tsz-follow-along-readiness")
        .is_some_and(|v| v == "v1");
    let include_clips = headers
        .get("x-tsz-next-form-audio-preview")
        .is_some_and(|v| v == "v1")
        && issues.is_empty()
        && matches!(audio, Status::Ready | Status::Reused { .. });
    let (follow_along_readiness, prepared_form_audio) = if preview
        && (readiness || include_clips)
        && entry.target_language == "en"
        && snapshot.draft.form_editor.is_some()
    {
        let result = preview_playback(
            tx,
            DictionaryPublication {
                id,
                publication_id: Uuid::nil(),
                kind: match entry.kind {
                    NextEntryKind::Word => WordEntryKindV3::Word,
                    NextEntryKind::Phrase => WordEntryKindV3::Phrase,
                },
                medium: entry.medium_locale.unwrap_or_else(|| "zh-Hans".into()),
                snapshot: snapshot.clone(),
                assets: assets.keys().copied().collect(),
            },
            &audio,
            include_clips,
        )
        .await;
        match result {
            Ok((rows, clips)) => (readiness.then_some(rows), clips),
            // An incomplete draft may have no valid dictionary projection yet.
            Err(error) if !issues.is_empty() && error.status_code().is_client_error() => {
                (None, None)
            }
            Err(error) => return Err(error),
        }
    } else {
        (None, None)
    };
    Ok(Prepared {
        audio,
        preview: NextPublicationPreview {
            entry_id: id,
            revision,
            lifecycle_revision: lifecycle,
            preview_token: token,
            can_publish: issues.is_empty(),
            follow_along_readiness,
            prepared_form_audio,
            issues,
            warnings,
        },
        snapshot,
        assets,
        recording_objects,
        pending_reviews: review.pending,
        settled_reviews: review.settled,
        taxonomies,
    })
}

async fn prepare_relation_targets(
    conn: &mut sqlx::PgConnection,
    entry: &NextEntry,
    issues: &mut Vec<NextPublicationIssue>,
    warnings: &mut Vec<NextPublicationIssue>,
) -> Result<Vec<NextPublicationRelation>, AppError> {
    let mut by_entry = BTreeMap::<Uuid, Vec<(usize, Uuid)>>::new();
    // A slot per linked relation preserves author order in both the snapshot and the preview token.
    let mut slots = Vec::new();
    for sense in &entry.draft.senses {
        for relation in sense.relations.iter().flatten() {
            if let (Some(target), Some(sense_id)) =
                (relation.target_word_id, relation.target_sense_id)
            {
                by_entry
                    .entry(target)
                    .or_default()
                    .push((slots.len(), sense_id));
                slots.push((relation.id, None));
            } else {
                warnings.push(issue(
                    relation.id,
                    "relations",
                    "拓展词尚未关联，将仅显示已填写的文本",
                ));
            }
        }
    }
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    let target_ids: Vec<_> = by_entry.keys().copied().collect();
    let mut rows = sqlx::query(
        "SELECT e.id AS entry_id, p.id AS publication_id, p.snapshot
         FROM lexicon_next.entries e
         JOIN LATERAL (
             SELECT id,snapshot FROM lexicon_next.publications WHERE entry_id=e.id
             ORDER BY lifecycle_revision DESC LIMIT 1
         ) p ON true
         WHERE e.id=ANY($1) AND e.status='published' AND e.target_language=$2 AND e.medium_locale=$3",
    )
    .bind(&target_ids)
    .bind(&entry.target_language)
    .bind(&entry.medium_locale)
    .fetch(conn);
    let medium = entry.medium_locale.as_deref().unwrap_or("zh-Hans");
    while let Some(row) = futures_util::TryStreamExt::try_next(&mut rows)
        .await
        .map_err(AppError::internal)?
    {
        let target: Uuid = row.get("entry_id");
        let publication_id = row.get("publication_id");
        let mut value: Value = row.get("snapshot");
        if let Some(draft) = value.get_mut("draft") {
            super::model::strip_legacy_creation_detection(draft);
        }
        let snapshot: NextPublicationSnapshot =
            serde_json::from_value(value).map_err(AppError::internal)?;
        let senses: BTreeMap<_, _> = snapshot.draft.senses.iter().map(|s| (s.id, s)).collect();
        let mut matches = by_entry[&target]
            .iter()
            .filter_map(|&(index, id)| senses.get(&id).map(|&sense| (index, sense)))
            .peekable();
        if matches.peek().is_none() {
            continue;
        }
        let forms = super::forms::projection(&snapshot.draft)?;
        for (index, sense) in matches {
            let gloss = sense
                .definitions
                .iter()
                .find(|d| d.locale == medium)
                .map(|d| &d.text)
                .or_else(|| {
                    sense
                        .equivalents
                        .iter()
                        .find(|e| e.locale == medium)
                        .map(|e| &e.text)
                })
                .cloned()
                .unwrap_or_default();
            slots[index].1 = Some(NextPublicationRelation {
                entry_id: target,
                sense_id: sense.id,
                publication_id,
                headword: snapshot.draft.headword.clone(),
                forms: forms.clone(),
                gloss,
            });
        }
    }
    let mut targets = Vec::with_capacity(slots.len());
    for (relation_id, resolved) in slots {
        if let Some(resolved) = resolved {
            targets.push(resolved);
        } else {
            issues.push(issue(
                relation_id,
                "relations",
                "关联拓展词或目标词义尚未发布，请先发布目标或改为待关联文本",
            ));
        }
    }
    Ok(targets)
}

fn collect_taxonomies(value: &Value, ids: &mut BTreeSet<Uuid>) -> Result<(), AppError> {
    match value {
        Value::Object(fields) => {
            for (key, child) in fields {
                if matches!(key.as_str(), "register_ids" | "domain_ids" | "tag_ids") {
                    for id in child.as_array().ok_or_else(language::invalid)? {
                        ids.insert(
                            serde_json::from_value(id.clone()).map_err(|_| language::invalid())?,
                        );
                    }
                } else if key == "domain_id" && !child.is_null() {
                    ids.insert(
                        serde_json::from_value(child.clone()).map_err(|_| language::invalid())?,
                    );
                }
                collect_taxonomies(child, ids)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_taxonomies(child, ids)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn collect_assets(
    value: &Value,
    resource: Uuid,
    ids: &mut BTreeMap<Uuid, Uuid>,
) -> Result<(), AppError> {
    for (_, assets) in crate::speech::generated_references::asset_references(value) {
        for asset in assets {
            ids.insert(asset, resource);
        }
    }
    fn recordings(
        value: &Value,
        resource: Uuid,
        ids: &mut BTreeMap<Uuid, Uuid>,
    ) -> Result<(), AppError> {
        if let Some(rows) = value.get("audio_assets").and_then(Value::as_array) {
            for row in rows {
                let asset = row
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|v| Uuid::parse_str(v).ok())
                    .ok_or_else(language::invalid)?;
                ids.insert(asset, resource);
            }
        }
        match value {
            Value::Object(fields) => {
                for child in fields.values() {
                    recordings(child, resource, ids)?;
                }
            }
            Value::Array(items) => {
                for child in items {
                    recordings(child, resource, ids)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    recordings(value, resource, ids)
}
fn audio_warnings(value: &Value, warnings: &mut Vec<NextPublicationIssue>) {
    let covered_readings =
        crate::speech::publication_audio::next_forms::readings_with_shared_spelling_audio(
            &value["form_editor"],
        );
    collect_audio_warnings(value, warnings, &covered_readings);
}

fn collect_audio_warnings(
    value: &Value,
    warnings: &mut Vec<NextPublicationIssue>,
    covered_readings: &BTreeSet<Uuid>,
) {
    if let Some(id) = value
        .get("id")
        .and_then(Value::as_str)
        .and_then(|v| Uuid::parse_str(v).ok())
    {
        let has_text = value
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            || value
                .get("content")
                .and_then(|v| v.get("text"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
        let english = value
            .get("locale")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "en" || s.starts_with("en-"))
            || value.get("actual_pron").is_some();
        let mut assets = BTreeMap::new();
        let _ = collect_assets(value, id, &mut assets);
        if (has_text || value.get("actual_pron").is_some())
            && english
            && assets.is_empty()
            && !covered_readings.contains(&id)
        {
            warnings.push(issue(
                id,
                "audio_assets",
                "部分内容缺少音频，将按文本发布。",
            ));
        }
    }
    match value {
        Value::Object(fields) => {
            for child in fields.values() {
                collect_audio_warnings(child, warnings, covered_readings);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_audio_warnings(child, warnings, covered_readings);
            }
        }
        _ => {}
    }
}
fn completeness(id: Uuid, draft: &NextDraft, medium: &str) -> Vec<NextPublicationIssue> {
    let mut issues = Vec::new();
    let forms = draft.form_editor.as_ref();
    if forms.is_none_or(|f| f.pos.is_empty()) {
        issues.push(issue(id, "form_editor", "请至少添加一种基本词性和原形"));
    }
    if let Some(editor) = forms {
        for pos in &editor.pos {
            if !pos.forms.iter().any(|f| f.form_type == "base") {
                issues.push(issue(pos.pos_id, "forms", "每种基本词性至少需要一个原形"));
            }
        }
        let projected = super::forms::projection(draft).unwrap_or_default();
        for locale in ["en-GB", "en-US"] {
            if !projected
                .iter()
                .any(|f| (f.locale == locale || f.locale == "en") && !f.text.trim().is_empty())
            {
                issues.push(issue(id, "forms", &format!("请填写{locale}词形")));
            }
        }
    }
    if draft.senses.is_empty() {
        issues.push(issue(id, "senses", "请至少添加一个词义"));
    }
    let groups = draft.sense_groups.as_deref().unwrap_or_default();
    for group in groups {
        if group.name_zh.trim().is_empty() || group.name_en.trim().is_empty() {
            issues.push(issue(
                group.id,
                "sense_groups",
                "请填写语义区间的中英文名称",
            ));
        }
    }
    for sense in &draft.senses {
        if sense
            .part_of_speech
            .as_ref()
            .is_none_or(|pos| forms.is_none_or(|f| !f.pos.iter().any(|p| &p.pos == pos)))
        {
            issues.push(issue(
                sense.id,
                "part_of_speech",
                "请选择已添加原形的基本词性",
            ));
        }
        if sense.level.is_none() {
            issues.push(issue(sense.id, "level", "请选择词义等级"));
        }
        if sense
            .sense_group_id
            .is_none_or(|id| !groups.iter().any(|g| g.id == id))
        {
            issues.push(issue(sense.id, "sense_group_id", "请选择语义区间"));
        }
        for locale in ["en-GB", "en-US"] {
            if !sense
                .definitions
                .iter()
                .any(|d| (d.locale == locale || d.locale == "en") && !d.text.trim().is_empty())
            {
                issues.push(issue(
                    sense.id,
                    "definitions",
                    &format!("请填写{locale}目标语释义"),
                ));
            }
        }
        if !sense
            .definitions
            .iter()
            .any(|d| d.locale == medium && !d.text.trim().is_empty())
            && !sense
                .equivalents
                .iter()
                .any(|e| e.locale == medium && !e.text.trim().is_empty())
            && !sense.no_equivalents.iter().any(|v| v == medium)
        {
            issues.push(issue(
                sense.id,
                "equivalents",
                "请填写所属媒介语言的解释或译词，或明确无对应译词",
            ));
        }
        for definition in &sense.definitions {
            if definition.level.is_none() {
                issues.push(issue(definition.id, "level", "请选择释义等级"));
            }
        }
    }
    issues
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/publication-preview", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("x-tsz-next-sentence-review-items"=Option<String>,Header,description="v1 exposes precise example review locations without changing the publication gate"),("x-tsz-follow-along-readiness"=Option<String>, Header, description="v1 exposes follow-along readiness by accent"),("x-tsz-next-form-audio-preview"=Option<String>, Header, description="v1 includes prepared_form_audio only for a successful check of this revision"),("id"=Uuid, Path),("X-TSZ-Test-Run"=Option<String>, Header, description="正式配音使用词条所属的隔离批次")), request_body=NextPublicationBase, responses((status=200, body=NextPublicationPreview), (status=401), (status=403), (status=404), (status=409), (status=422), (status=503)))]
pub(crate) async fn preview(
    axum::Extension(deadline): axum::Extension<crate::reliability::PublicationPreviewDeadline>,
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiJson(base): ApiJson<NextPublicationBase>,
) -> Result<Json<NextPublicationPreview>, AppError> {
    let mut result = preview_entry(state, auth, id, headers, base, Some(deadline.0)).await?;
    // A later review or recording check can still block an otherwise ready draft.
    if !result.can_publish {
        result.prepared_form_audio = None;
    }
    Ok(Json(result))
}

fn preview_timeout() -> AppError {
    AppError::unavailable(ErrorCode::ServiceUnavailable, "发布检查超时，请重新检查")
}

// Recompute the current review inputs after the external wait. Catalogs,
// other entries and audio assets are checked again by the final prepare.
async fn save_review(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth: &AdminAuth,
    id: Uuid,
    run: Option<&str>,
    claim: Uuid,
    checks: review_items::Evaluation,
    timing: &mut PreviewTiming,
) -> Result<ReviewReceipt, AppError> {
    timing.enter(Stage::ReviewWrite);
    let access = lock_publisher(tx, auth, Some(timing)).await?;
    let (revision, lifecycle) = lock_entry(tx, &access, id).await?;
    let entry = super::repository::get_on(tx, id).await?;
    let sentences = locked_sentences(tx, &access, &entry).await?;
    let review = review_items::inspect(tx, &entry, &sentences).await?;
    super::assistant_tasks::lock_active_session(tx, auth).await?;
    let registered = crate::test_resources::entry_run(tx, id).await?;
    crate::test_resources::require_same_run(run, registered.as_deref())?;
    if let Some(run) = run {
        crate::test_resources::lock_registered_run(tx, auth.subject, run).await?;
    }
    let issues = review_items::save(tx, id, claim, &review.pending, checks).await?;
    Ok(ReviewReceipt {
        issues,
        revision,
        lifecycle,
        sentences: sentences.iter().map(|s| (s.id, s.revision)).collect(),
    })
}

struct ReviewReceipt {
    issues: Option<Vec<review_items::ReviewDiagnostic>>,
    revision: i64,
    lifecycle: i64,
    sentences: Vec<(Uuid, i64)>,
}

/// Only a direct preview request has the HTTP work deadline. The assistant
/// uses its own task lease and checks the same publication rules.
pub(super) async fn preview_entry(
    state: AppState,
    auth: AdminAuth,
    id: Uuid,
    headers: axum::http::HeaderMap,
    base: NextPublicationBase,
    work_until: Option<tokio::time::Instant>,
) -> Result<NextPublicationPreview, AppError> {
    let source = if work_until.is_some() {
        "http"
    } else {
        "assistant"
    };
    super::practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let mut timing = PreviewTiming::new(source, base.poll_only);
    let mut poll_only = base.poll_only;
    let mut reviewed = false;
    let mut polled = false;
    let recovery = review_items::recovery(&headers)?;
    if base.base_revision < 1 || base.base_lifecycle_revision < 1 {
        return Err(language::invalid());
    }
    let mut review_basis = None;
    let mut review_issues = Vec::new();
    loop {
        if work_until.is_some_and(|end| tokio::time::Instant::now() >= end) {
            return Err(preview_timeout());
        }
        timing.enter(Stage::Acquire);
        let begin = state.pool.begin();
        let mut tx = match work_until {
            Some(end) => tokio::time::timeout_at(end, begin)
                .await
                .map_err(|_| preview_timeout())?,
            None => begin.await,
        }
        .map_err(AppError::internal)?;
        timing.enter(Stage::Authorize);
        let prepare_entry = async {
            let access = lock_publisher(&mut tx, &auth, Some(&mut timing)).await?;
            prepare(&mut tx, &access, id, &base, &state, &headers, true).await
        };
        let mut prepared = match work_until {
            Some(end) => tokio::time::timeout_at(end, prepare_entry)
                .await
                .map_err(|_| preview_timeout())?,
            None => prepare_entry.await,
        }?;
        let sentence_versions = || {
            prepared
                .snapshot
                .sentence_resources
                .iter()
                .map(|sentence| (sentence.id, sentence.revision))
        };
        let same_review_basis = review_basis
            .as_ref()
            .is_none_or(|initial: &Vec<_>| sentence_versions().eq(initial.iter().copied()));
        if !same_review_basis {
            return Err(conflict("例句版本已变化，请重新加载并检查发布"));
        }
        if poll_only && !polled && !reviewed && !prepared.pending_reviews.is_empty() {
            let (_, run) =
                crate::test_resources::scoped_state(&state, &headers, auth.subject, true)?;
            let registered = crate::test_resources::entry_run(&mut tx, id).await?;
            crate::test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
            tx.commit().await.map_err(AppError::internal)?;
            polled = true;
            timing.enter(Stage::Review);
            review_issues = review_items::poll(
                &state,
                &prepared.pending_reviews,
                run.as_deref(),
                work_until,
            )
            .await;
            continue;
        }
        let mut visible = review_items::current_issues(
            std::mem::take(&mut review_issues),
            &prepared.pending_reviews,
            review_items::negotiated(&headers),
        );
        if !visible.is_empty() {
            prepared.preview.can_publish = false;
            prepared.preview.issues.append(&mut visible);
        }
        if !reviewed && recovery.is_some() && poll_only {
            return Err(conflict("只读检查不能恢复例句复核"));
        }
        if !reviewed && !poll_only && (!prepared.pending_reviews.is_empty() || recovery.is_some()) {
            let (_, run) = crate::test_resources::scoped_write(&state, &headers, auth.subject)?;
            let registered = crate::test_resources::entry_run(&mut tx, id).await?;
            crate::test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
            if let Some(run) = run.as_deref() {
                crate::test_resources::lock_run(&mut tx, auth.subject, run).await?;
            }
            if let Some(claim) = review_items::claim(&mut tx, id).await? {
                review_basis = Some(sentence_versions().collect());
                tx.commit().await.map_err(AppError::internal)?;
                timing.enter(Stage::Review);
                reviewed = true;
                if recovery.is_some() {
                    prepared
                        .pending_reviews
                        .append(&mut prepared.settled_reviews);
                }
                // Leave the final ten seconds available for the transaction even
                // if the shared work budget expired while waiting for the Agent.
                let result = async {
                    let mut checks = review_items::evaluate(
                        &state,
                        prepared.pending_reviews,
                        recovery.as_ref(),
                        run.as_deref(),
                        work_until,
                    )
                    .await?;
                    let after_save_error = checks.after_save_error.take();
                    timing.enter(Stage::Acquire);
                    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
                    let receipt = save_review(
                        &mut tx,
                        &auth,
                        id,
                        run.as_deref(),
                        claim,
                        checks,
                        &mut timing,
                    )
                    .await?;
                    tx.commit().await.map_err(AppError::internal)?;
                    Ok((receipt, after_save_error))
                }
                .await;
                let (receipt, after_save_error) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        review_items::abandon(&state, id, claim).await?;
                        return Err(error);
                    }
                };
                review_issues = receipt
                    .issues
                    .ok_or_else(|| conflict("复核租约已失效，请重新检查发布"))?;
                if receipt.revision != base.base_revision
                    || receipt.lifecycle != base.base_lifecycle_revision
                    || review_basis.as_ref() != Some(&receipt.sentences)
                {
                    return Err(conflict("词条或例句版本已变化，请重新加载并检查发布"));
                }
                if let Some(error) = after_save_error {
                    return Err(error);
                }
                continue;
            } else if recovery.is_some() {
                return Err(conflict("例句复核正在进行，恢复请求尚未受理，请稍后重试"));
            }
        }
        // Do inexpensive editorial checks before starting paid synthesis.
        if !prepared.preview.can_publish || prepared.audio.blocking_issue(id).is_none() {
            let storage = if prepared.preview.can_publish && !prepared.recording_objects.is_empty()
            {
                let (scoped, run) =
                    crate::test_resources::scoped_state(&state, &headers, auth.subject, true)?;
                let registered = crate::test_resources::entry_run(&mut tx, id).await?;
                crate::test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
                Some(scoped.object_storage)
            } else {
                None
            };
            tx.commit().await.map_err(AppError::internal)?;
            if let Some(storage) = storage {
                timing.enter(Stage::RecordingCheck);
                let check =
                    sentence_publication::check_objects(&storage, &prepared.recording_objects);
                let issues = match work_until {
                    Some(end) => tokio::time::timeout_at(end, check)
                        .await
                        .map_err(|_| preview_timeout())?,
                    None => check.await,
                }?;
                prepared.preview.issues.extend(issues);
                prepared.preview.can_publish = prepared.preview.issues.is_empty();
            }
            timing.finish(prepared.preview.can_publish);
            return Ok(prepared.preview);
        }
        if poll_only || matches!(prepared.audio, Status::Running { .. }) {
            if let Some((node, field, message)) = prepared.audio.blocking_issue(id) {
                prepared.preview.issues.push(issue(node, field, message));
                prepared.preview.can_publish = false;
            }
            tx.commit().await.map_err(AppError::internal)?;
            timing.finish(prepared.preview.can_publish);
            return Ok(prepared.preview);
        }
        let key = match prepared.audio {
            Status::Failed { key, .. } | Status::Missing(key) => key,
            _ => unreachable!("only missing or failed jobs may be claimed"),
        };
        let (scoped, run) = crate::test_resources::scoped_write(&state, &headers, auth.subject)?;
        let registered = crate::test_resources::entry_run(&mut tx, id).await?;
        crate::test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
        if let Some(run) = run.as_deref() {
            crate::test_resources::lock_run(&mut tx, auth.subject, run).await?;
            sqlx::query("UPDATE lexicon_next.test_resource_runs SET publication_audio_used=true WHERE run_id=$1 AND NOT publication_audio_used")
                .bind(run).execute(&mut *tx).await.map_err(AppError::internal)?;
        }
        let editor = prepared
            .snapshot
            .draft
            .form_editor
            .ok_or_else(language::invalid)?;
        let job = Job::claim(&mut tx, id, base.clone(), key, editor).await?;
        let wait = std::time::Duration::from_millis(700);
        if work_until.is_some_and(|end| tokio::time::Instant::now() + wait > end) {
            return Err(preview_timeout());
        }
        tx.commit().await.map_err(AppError::internal)?;
        timing.enter(Stage::FormAudioWait);
        let worker = tokio::spawn(job.run(scoped, auth.clone(), run));
        // Fast checks keep the existing single-response workflow. A long check
        // continues even if the HTTP connection or the editor goes away.
        if let Ok(joined) = tokio::time::timeout(wait, worker).await
            && let Err(error) = joined.map_err(AppError::internal)?
            && matches!(
                error.status_code(),
                axum::http::StatusCode::FORBIDDEN | axum::http::StatusCode::UNAUTHORIZED
            )
        {
            return Err(error);
        }
        poll_only = true;
    }
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/publications", tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("x-tsz-next-grammar"=Option<String>,Header,description="v1 enables grammar structures and definition bindings."),("x-tsz-next-grammar-multi-sub-pos"=Option<String>,Header,description="v1 with x-tsz-next-grammar: v1 enables sub_pos_codes arrays. Unnegotiated clients cannot read or overwrite multiple tags."),("x-tsz-next-definition-associations"=Option<String>,Header,description="v1 includes associations on English definitions. Requires x-tsz-next-definitions: v1. Omit associations to preserve links for an unchanged definition, or send [] to remove links."),("x-tsz-next-definitions"=Option<String>,Header,description="v1 enables negotiation of additional definition fields."),("x-tsz-next-sense-group-subtitles"=Option<String>,Header,description="v1 negotiates optional bilingual sense group subtitles. Omission hides them and preserves them by group ID on draft saves."),("x-tsz-next-dedicated-forms"=Option<String>,Header,description="v1 exposes bindings between dedicated form groups and senses."),("X-TSZ-Reading-Spelling-Speech"=Option<String>,Header,description="v1 exposes per-reading spelling audio settings"),("x-tsz-next-published-sentence-texts"=Option<String>,Header,description="v1 includes frozen sentence texts on a restricted response, including idempotent replay."),("X-TSZ-Test-Run"=Option<String>, Header, description="专用测试管理员的独占批次"),("x-tsz-next-component-usages"=Option<String>,Header,description="v1 includes phrase component word links by sense."),("x-tsz-next-form-questions"=Option<String>,Header,description="v1 exposes concrete form question eligibility"),("id"=Uuid, Path)), request_body=NextPublishInput, responses((status=200, body=NextPublication), (status=401), (status=403), (status=404), (status=409), (status=422), (status=503)))]
pub async fn publish(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: axum::http::HeaderMap,
    ApiJson(input): ApiJson<NextPublishInput>,
) -> Result<Json<NextPublication>, AppError> {
    if input.request_id.is_nil()
        || input.preview_token.len() != 64
        || !input.preview_token.bytes().all(|v| v.is_ascii_hexdigit())
    {
        return Err(language::invalid());
    }
    let mut checked_objects = None;
    let (mut tx, access, request, prepared) = loop {
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        let access = lock_publisher(&mut tx, &auth, None).await?;
        let owner: Uuid =
            sqlx::query_scalar("SELECT owner_id FROM lexicon_next.entries WHERE id=$1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(AppError::internal)?
                .ok_or_else(|| AppError::not_found("entry not found"))?;
        access.require_owned_action("words.publish", owner)?;
        let (scoped, run) = crate::test_resources::scoped_write(&state, &headers, auth.subject)?;
        let registered = crate::test_resources::entry_run(&mut tx, id).await?;
        crate::test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
        if let Some(run) = run.as_deref() {
            crate::test_resources::lock_run(&mut tx, auth.subject, run).await?;
        }
        let request = serde_json::json!({"entry_id":id,"input":input});
        let existing: Option<(Value, Uuid)> = sqlx::query_as("SELECT request,publication_id FROM lexicon_next.publication_commands WHERE actor_id=$1 AND request_id=$2").bind(auth.subject).bind(input.request_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        if let Some((old, publication)) = existing {
            if old != request {
                return Err(conflict("请求标识已用于其他发布内容"));
            }
            let row = sqlx::query("SELECT * FROM lexicon_next.publications WHERE id=$1")
                .bind(publication)
                .fetch_one(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            return Ok(Json(for_reader(
                decode(row, &headers)?,
                access.has("sentences.access"),
                &headers,
            )));
        }
        if input.base_revision < 1 || input.base_lifecycle_revision < 1 {
            return Err(language::invalid());
        }
        let prepared = prepare(
            &mut tx,
            &access,
            id,
            &NextPublicationBase {
                poll_only: true,
                base_revision: input.base_revision,
                base_lifecycle_revision: input.base_lifecycle_revision,
            },
            &state,
            &headers,
            false,
        )
        .await?;
        if prepared.audio.blocking_issue(id).is_some() {
            return Err(conflict("请先复核并等待词形配音完成"));
        }
        if prepared.preview.preview_token != input.preview_token {
            return Err(conflict("发布内容或依赖已变化，请重新检查并确认发布"));
        }
        if !prepared.preview.can_publish {
            return Err(AppError::unprocessable(
                ErrorCode::InvalidRequestBody,
                "发布检查未通过，请重新检查并补齐阻塞项",
            ));
        }
        if let Some(objects) = &checked_objects {
            if *objects != prepared.recording_objects {
                return Err(conflict("例句录音已变化，请重新检查发布"));
            }
        } else if !prepared.recording_objects.is_empty() {
            // No publication writes have happened. Check the object store outside
            // the writer lock, then revalidate revisions, assets and permissions.
            tx.rollback().await.map_err(AppError::internal)?;
            if !sentence_publication::check_objects(
                &scoped.object_storage,
                &prepared.recording_objects,
            )
            .await?
            .is_empty()
            {
                return Err(AppError::unprocessable(
                    ErrorCode::InvalidRequestBody,
                    "例句录音无法读取，请重新检查并补齐配音",
                ));
            }
            checked_objects = Some(prepared.recording_objects);
            continue;
        }
        break (tx, access, request, prepared);
    };
    let row = persist(&mut tx, &state, auth.subject, &input, request, prepared).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(for_reader(
        decode(row, &headers)?,
        access.has("sentences.access"),
        &headers,
    )))
}

/// Keep all publication side effects inside the caller's transaction.
async fn persist(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &AppState,
    actor: Uuid,
    input: &NextPublishInput,
    request: Value,
    prepared: Prepared,
) -> Result<sqlx::postgres::PgRow, AppError> {
    let id = prepared.preview.entry_id;
    let publication = Uuid::now_v7();
    sqlx::query("UPDATE lexicon_next.entries SET status='published',lifecycle_revision=lifecycle_revision+1 WHERE id=$1").bind(id).execute(&mut **tx).await.map_err(AppError::internal)?;
    let row = sqlx::query("INSERT INTO lexicon_next.publications(id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot) VALUES($1,$2,$3,$4,$5,$6) RETURNING *").bind(publication).bind(id).bind(input.base_revision).bind(input.base_lifecycle_revision + 1).bind(actor).bind(serde_json::to_value(&prepared.snapshot).map_err(AppError::internal)?).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    if !prepared.assets.is_empty() {
        let (asset_ids, resource_ids): (Vec<_>, Vec<_>) = prepared.assets.into_iter().unzip();
        sqlx::query(
            "INSERT INTO lexicon_next.publication_audio_references(publication_id,asset_id,resource_id)
             SELECT $1, asset_id, resource_id FROM unnest($2::uuid[], $3::uuid[]) AS r(asset_id,resource_id)",
        )
        .bind(publication)
        .bind(asset_ids)
        .bind(resource_ids)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    }
    if let Some(run) = crate::test_resources::entry_run(tx, id).await? {
        if state.test_resource_purge_enabled
            && prepared.snapshot.draft.form_editor.is_some()
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM private_practice.copies WHERE run_id=$1 AND entry_id=$2)",
            )
            .bind(&run)
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?
        {
            super::learning_publication::project_private(
                tx,
                id,
                publication,
                &run,
                prepared.snapshot.clone(),
            )
            .await?;
        }
    } else {
        super::learning_publication::project_current(tx, id).await?;
    }
    if state.multiselect_review_enabled
        && state.vocabulary_agent.is_some()
        && (2..=8).contains(&prepared.snapshot.draft.senses.len())
        && prepared
            .snapshot
            .draft
            .grammar_structures
            .as_ref()
            .is_some_and(|rows| (1..=4).contains(&rows.len()))
    {
        crate::learning_tasks::question::structured::schedule_multiselect_preparation(
            tx,
            id,
            publication,
        )
        .await?;
    }
    // The immutable snapshot owns the successful bindings after this commit.
    sqlx::query("DELETE FROM lexicon_next.form_audio_preparations WHERE entry_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    for taxonomy in prepared.taxonomies {
        sqlx::query("INSERT INTO lexicon_next.publication_taxonomy_refs(publication_id,taxonomy_id) VALUES($1,$2)")
            .bind(publication).bind(taxonomy).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    sqlx::query("INSERT INTO lexicon_next.publication_commands(actor_id,request_id,request,publication_id) VALUES($1,$2,$3,$4)").bind(actor).bind(input.request_id).bind(request).bind(publication).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(row)
}

#[cfg(test)]
mod audio_warning_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selected_shared_spelling_audio_does_not_trigger_a_missing_reading_warning() {
        let legacy = Uuid::from_u128(1);
        let explicit = Uuid::from_u128(2);
        let ipa = Uuid::from_u128(3);
        let wrong_accent = Uuid::from_u128(4);
        let reading_override = Uuid::from_u128(5);
        let common_missing_us = Uuid::from_u128(6);
        let asset = Uuid::from_u128(7);
        let disabled = Uuid::from_u128(8);
        let gb = json!({"content":{"text":"personal space"},"voice_profile":{"voices":[
            {"voice_id":"sonia","enabled":true,"locale":"en-GB","audio_asset_id":asset,"rate_percent":0}
        ]}});
        let us_disabled = json!({"content":{"text":"personal space"},"voice_profile":{"voices":[
            {"voice_id":"andrew","enabled":false,"locale":"en-US","audio_asset_id":asset,"rate_percent":0}
        ]}});
        let raw = json!({"form_editor":{"contents":[
            {"regional_variants":{"mode":"uk_us","uk":{"spelling_speech":gb,"pronunciations":[
                {"id":legacy,"actual_pron":"p"},
                {"id":explicit,"actual_pron":"p","synthesis":{"uk":{"source":"spelling"}}},
                {"id":ipa,"actual_pron":"p","synthesis":{"uk":{"source":"ipa"}}},
                {"id":reading_override,"actual_pron":"p","synthesis":{"uk":{"source":"spelling","spelling_speech":{"voice_profile":{"voices":[]}}}}}
            ]},"us":{"spelling_speech":gb,"pronunciations":[
                {"id":wrong_accent,"actual_pron":"p","synthesis":{"use_spelling":true}}
            ]}}},
            {"regional_variants":{"mode":"uk_us_many","uk":[],"us":[{"spelling_speech":us_disabled,"pronunciations":[
                {"id":disabled,"actual_pron":"p"}
            ]}]}},
            {"regional_variants":{"mode":"common","common":{"spelling_speech":gb,"pronunciations":[
                {"id":common_missing_us,"actual_pron":"p","synthesis":{"use_spelling":true}}
            ]}}}
        ]}});
        let mut warnings = Vec::new();
        audio_warnings(&raw, &mut warnings);
        let warned: BTreeSet<_> = warnings.iter().map(|warning| warning.node_id).collect();
        assert_eq!(
            warned,
            BTreeSet::from([
                ipa,
                wrong_accent,
                reading_override,
                common_missing_us,
                disabled
            ])
        );
    }
}
