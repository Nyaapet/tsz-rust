//! Independent, locale-scoped sentence drafts; never resolves legacy sentence identities.
use super::{audio, language, model::NextDraft, sentence_details, sentence_model::*};
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath, ApiQuery},
    error::{AppError, ErrorCode},
    lexicon::{normalization::MAX_HEADWORD_CODEPOINTS, text_tokenization::tokenize},
    state::AppState,
    test_resources,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header::VARY},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder, Row};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const DETAILS_HEADER: &str = "x-tsz-next-sentence-details";

pub(super) fn supports_details(headers: &HeaderMap) -> bool {
    headers
        .get(DETAILS_HEADER)
        .is_some_and(|value| value == "v1")
}
pub(super) fn has_pre_a1(draft: &NextSentenceDraft) -> bool {
    draft.variants.iter().any(|v| v.level == "Pre-A1")
}
fn for_client(mut sentence: NextSentence, headers: &HeaderMap) -> NextSentence {
    if !supports_details(headers) {
        for variant in &mut sentence.draft.variants {
            variant.metadata = None;
            for translation in &mut variant.translations {
                translation.metadata = None;
            }
        }
    }
    sentence
}
fn require_details(
    variant: &NextSentenceVariant,
    medium: &str,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    if !supports_details(headers) && sentence_details::has_details(variant, medium) {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "例句包含新版自由度、标签或来源，请刷新页面后编辑；当前输入已保留",
        ));
    }
    Ok(())
}

pub(super) fn valid_source_segments(text: &str, associations: &[NextSentenceAnnotation]) -> bool {
    if associations.len() > 100 {
        return false;
    }
    let chars: Vec<_> = text.chars().collect();
    let tokens = tokenize(text);
    let mut ids = HashSet::new();
    let mut occupied = HashSet::new();
    associations.iter().all(|association| {
        if association.id.is_nil()
            || !ids.insert(association.id)
            || association.source_segments.is_empty()
            || association.source_segments.len() > 20
        {
            return false;
        }
        let mut previous_end = 0;
        for segment in &association.source_segments {
            let start = segment.start;
            let end = segment.end;
            if start >= end
                || start < previous_end
                || end > chars.len()
                || segment.surface.trim().is_empty()
                || !tokens.iter().any(|token| token.range.start == start)
                || !tokens.iter().any(|token| token.range.end == end)
                || chars[start..end].iter().collect::<String>() != segment.surface
                || chars[start..end]
                    .iter()
                    .any(|character| matches!(character, '\n' | '\r'))
                || (start..end).any(|index| !occupied.insert(index))
            {
                return false;
            }
            previous_end = end;
        }
        let first = association.source_segments.first().unwrap().start;
        let last = association.source_segments.last().unwrap().end;
        !chars[first..last]
            .iter()
            .any(|character| matches!(character, '\n' | '\r'))
    })
}

const LEVELS: &[&str] = &crate::cefr::LEVELS;
const COLUMNS: &str = "s.id,s.target_language,s.owner_id,s.revision,s.updated_at,s.document,(SELECT count(*) FROM lexicon_next.sentence_references r WHERE r.sentence_id=s.id) AS reference_count";

pub(super) fn decode(row: sqlx::postgres::PgRow) -> Result<NextSentence, AppError> {
    Ok(NextSentence {
        id: row.get("id"),
        target_language: row.get("target_language"),
        owner_id: row.get("owner_id"),
        revision: row.get("revision"),
        updated_at: row.get("updated_at"),
        reference_count: row.get("reference_count"),
        draft: serde_json::from_value(row.get("document")).map_err(AppError::internal)?,
    })
}

fn decode_association(row: &sqlx::postgres::PgRow) -> Result<NextSentenceAnnotation, AppError> {
    let segments = serde_json::from_value(row.get::<serde_json::Value, _>("source_segments"))
        .map_err(AppError::internal)?;
    let target = match row.get::<String, _>("state").as_str() {
        "linked" => NextSentenceTarget::Linked {
            target_source: match row.get::<String, _>("target_source").as_str() {
                "v3" => None,
                "lexicon_next" => Some(crate::lexicon::dto::AssociationTargetSource::LexiconNext),
                _ => return Err(language::invalid()),
            },
            target_entry_id: row.get("target_word_id"),
            target_pos_id: row.get("target_pos_id"),
            target_base_form_id: row.get("target_base_form_id"),
            target_form_id: row.get("target_form_id"),
            target_variant_id: row.get("target_variant_id"),
            target_sense_id: row.get("target_sense_id"),
            target_dialect: row
                .get::<Option<String>, _>("target_dialect")
                .map(|value| {
                    crate::lexicon::dto::Dialect::parse(&value).ok_or_else(language::invalid)
                })
                .transpose()?,
            target_publication_id: row.get("target_publication_id"),
        },
        "entry_only" => NextSentenceTarget::EntryOnly {
            target_source: match row.get::<String, _>("target_source").as_str() {
                "v3" => None,
                "lexicon_next" => Some(crate::lexicon::dto::AssociationTargetSource::LexiconNext),
                _ => return Err(language::invalid()),
            },
            target_entry_id: row.get("target_word_id"),
        },
        "pending" => NextSentenceTarget::Pending {
            kind: row.get::<String, _>("target_kind"),
            headword: row.get::<String, _>("pending_headword"),
            gloss: row.get("pending_gloss"),
        },
        _ => {
            return Err(AppError::internal(anyhow::anyhow!(
                "invalid sentence association state"
            )));
        }
    };
    Ok(NextSentenceAnnotation {
        id: row.get("id"),
        source_dialect: row.get("source_dialect"),
        source_segments: segments,
        target,
    })
}

pub(super) async fn hydrate_associations(
    conn: &mut PgConnection,
    sentences: &mut [NextSentence],
) -> Result<(), AppError> {
    let mut by_variant: HashMap<_, Vec<_>> = sentences
        .iter()
        .flat_map(|sentence| {
            sentence
                .draft
                .variants
                .iter()
                .map(move |variant| ((sentence.id, variant.id), Vec::new()))
        })
        .collect();
    if by_variant.is_empty() {
        return Ok(());
    }
    let sentence_ids: Vec<_> = sentences.iter().map(|sentence| sentence.id).collect();
    let mut rows = sqlx::query(
        "SELECT sentence_id, id, source_variant_id, source_dialect, source_segments, state,
            target_kind, target_source, target_word_id, target_publication_id, target_pos_id,
            target_base_form_id, target_sense_id, target_form_id, target_variant_id,
            target_dialect, pending_headword, pending_gloss
         FROM lexicon_next.sentence_associations
         WHERE sentence_id=ANY($1) ORDER BY sentence_id,source_variant_id,source_start",
    )
    .bind(&sentence_ids)
    .fetch(conn);
    while let Some(row) = futures_util::TryStreamExt::try_next(&mut rows)
        .await
        .map_err(AppError::internal)?
    {
        let key = (row.get("sentence_id"), row.get("source_variant_id"));
        if let Some(associations) = by_variant.get_mut(&key) {
            associations.push(decode_association(&row)?);
        }
    }
    for sentence in sentences {
        for variant in &mut sentence.draft.variants {
            // Documents written before relational associations keep their original value.
            if let Some(associations) = by_variant.remove(&(sentence.id, variant.id))
                && !associations.is_empty()
            {
                variant.associations = Some(associations);
            }
        }
    }
    Ok(())
}

async fn validate_target(
    conn: &mut PgConnection,
    sentence_id: Uuid,
    association: &NextSentenceAnnotation,
    target_kind: &str,
    current_word: Option<(Uuid, &NextDraft)>,
) -> Result<(), AppError> {
    let (source, entry, nodes) = match &association.target {
        NextSentenceTarget::Linked {
            target_source,
            target_entry_id,
            target_pos_id,
            target_sense_id,
            target_base_form_id,
            target_form_id,
            target_variant_id,
            target_publication_id,
            ..
        } => (
            target_source.as_ref(),
            *target_entry_id,
            Some((
                *target_pos_id,
                *target_sense_id,
                *target_base_form_id,
                *target_form_id,
                *target_variant_id,
                *target_publication_id,
            )),
        ),
        NextSentenceTarget::EntryOnly {
            target_source,
            target_entry_id,
        } => (target_source.as_ref(), *target_entry_id, None),
        NextSentenceTarget::Pending { .. } => return Ok(()),
    };
    let next = matches!(
        source,
        Some(crate::lexicon::dto::AssociationTargetSource::LexiconNext)
    );
    if !next {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "例句关联须选择新版词条",
        ));
    }
    let target_run = test_resources::entry_run(conn, entry).await?;
    let source_run = test_resources::sentence_run(conn, sentence_id).await?;
    if target_run.is_some() {
        test_resources::require_same_run(source_run.as_deref(), target_run.as_deref())?;
    } else if let Some(run) = source_run
        && super::practice_copy::is_practice_run(conn, &run).await?
    {
        return Err(test_resources::scope_conflict());
    }
    let valid: bool = if let Some((pos, sense, base_form, form, variant, publication)) = nodes {
        let document = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT COALESCE(p.snapshot->'draft', r.document)
             FROM lexicon_next.entries e
             JOIN lexicon_next.draft_revisions r ON r.entry_id=e.id AND r.revision=e.revision
             LEFT JOIN lexicon_next.publications p ON p.entry_id=e.id AND p.id=$7
             WHERE e.id=$1 AND e.kind=$8 AND ($7::uuid IS NULL OR p.id IS NOT NULL)
             AND EXISTS(SELECT 1 FROM lexicon_next.nodes WHERE id=$2 AND entry_id=$1 AND kind='sense')
             AND EXISTS(SELECT 1 FROM lexicon_next.form_editor_nodes WHERE id=$3 AND entry_id=$1 AND role='pos')
             AND EXISTS(SELECT 1 FROM lexicon_next.form_editor_nodes WHERE id=$4 AND entry_id=$1 AND role='form' AND parent_id=$3)
             AND EXISTS(SELECT 1 FROM lexicon_next.form_editor_nodes WHERE id=$5 AND entry_id=$1 AND role='form' AND parent_id=$3)
             AND EXISTS(SELECT 1 FROM lexicon_next.form_editor_nodes WHERE id=$6 AND entry_id=$1 AND role='variant' AND parent_id=$5)",
        )
        .bind(entry).bind(sense).bind(pos).bind(base_form).bind(form).bind(variant).bind(publication).bind(target_kind)
        .fetch_optional(&mut *conn).await.map_err(AppError::internal)?;
        if let Some(mut document) = document {
            // A single draft save can change both the word's scope and its inline sentences.
            let stored;
            let draft = if let Some((_, draft)) =
                current_word.filter(|(id, _)| *id == entry && publication.is_none())
            {
                draft
            } else {
                super::model::strip_legacy_creation_detection(&mut document);
                stored = serde_json::from_value(document).map_err(AppError::internal)?;
                &stored
            };
            if !dedicated_target_allowed(draft, pos, sense, base_form, form) {
                return Err(AppError::unprocessable(
                    ErrorCode::InvalidRequestBody,
                    "例句关联须选择该专用词形绑定的词义",
                ));
            }
            // Legacy word links can predate the form editor. New phrase links must
            // still match a live spelling and sense, not just historical node IDs.
            target_kind != "phrase"
                || super::definition_associations::matches_target(draft, target_kind, association)
        } else {
            false
        }
    } else {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM lexicon_next.entries WHERE id=$1 AND kind='word')",
        )
        .bind(entry)
        .fetch_one(&mut *conn)
        .await
        .map_err(AppError::internal)?
    };
    if valid {
        Ok(())
    } else {
        Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "例句关联目标词条或词义不存在，请重新选择",
        ))
    }
}

pub(super) fn dedicated_target_allowed(
    draft: &NextDraft,
    pos_id: Uuid,
    sense_id: Uuid,
    base_form_id: Uuid,
    form_id: Uuid,
) -> bool {
    let Some(pos) = draft
        .form_editor
        .as_ref()
        .and_then(|editor| editor.pos.iter().find(|pos| pos.pos_id == pos_id))
    else {
        return true;
    };
    let Some(group) = pos.form_groups.iter().find(|group| {
        group.scope == crate::lexicon::dto::FormGroupScopeV3::Dedicated
            && group.members.iter().any(|member| member.form_id == form_id)
    }) else {
        return true;
    };
    group
        .members
        .iter()
        .any(|member| member.form_id == base_form_id)
        && draft.senses.iter().any(|sense| {
            sense.id == sense_id
                && sense.part_of_speech.as_deref() == Some(pos.pos.as_str())
                && super::forms::has_dedicated_binding(sense, group.id)
        })
}

async fn get(
    conn: &mut PgConnection,
    id: Uuid,
    headers: &HeaderMap,
) -> Result<NextSentence, AppError> {
    let mut query = QueryBuilder::<Postgres>::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM lexicon_next.sentences s WHERE s.id=")
        .push_bind(id);
    let row = query
        .build()
        .fetch_optional(&mut *conn)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("例句不存在"))?;
    let mut sentence = decode(row)?;
    hydrate_associations(conn, std::slice::from_mut(&mut sentence)).await?;
    super::require_pre_a1(super::supports_pre_a1(headers), has_pre_a1(&sentence.draft))?;
    Ok(sentence)
}

fn target(locale: &str) -> Result<(), AppError> {
    if matches!(locale, "en-GB" | "en-US") {
        Ok(())
    } else {
        Err(language::unavailable())
    }
}

pub(super) fn validate(id: Uuid, draft: &NextSentenceDraft) -> Result<(), AppError> {
    if draft.schema_version != 1 || draft.variants.is_empty() {
        return Err(language::invalid());
    }
    let mut ids = HashSet::new();
    language::identity(&mut ids, id)?;
    let mut locales = HashSet::new();
    for variant in &draft.variants {
        target(&variant.locale)?;
        language::identity(&mut ids, variant.id)?;
        if !locales.insert(&variant.locale)
            || !LEVELS.contains(&variant.level.as_str())
            || variant.content.text().trim().is_empty()
            || !crate::lexicon::rich_text::is_valid_native(&variant.content)
            || variant.audio_assets.len() > 8
            || variant
                .audio_assets
                .iter()
                .map(|a| a.id)
                .collect::<HashSet<_>>()
                .len()
                != variant.audio_assets.len()
        {
            return Err(language::invalid());
        }
        let mut issues = Vec::new();
        crate::lexicon::v3_contract::validate_voice_profile(
            variant.voice_profile.as_ref(),
            variant.id,
            &mut issues,
        );
        if !issues.is_empty()
            || variant
                .voice_profile
                .as_ref()
                .and_then(|p| p.dubbing.as_ref())
                .is_some_and(|p| p.area != crate::lexicon::dto::DubbingAreaV3::Example)
        {
            return Err(language::invalid());
        }
        for translation in &variant.translations {
            language::identity(&mut ids, translation.id)?;
            language::require_medium(&translation.locale)?;
            if !crate::lexicon::rich_text::is_valid_native(&translation.content) {
                return Err(language::invalid());
            }
        }
    }
    Ok(())
}

async fn node(
    conn: &mut PgConnection,
    id: Uuid,
    sentence: Uuid,
    kind: &str,
    locale: &str,
    parent: Option<Uuid>,
) -> Result<(), AppError> {
    sqlx::query("INSERT INTO lexicon_next.sentence_nodes(id,sentence_id,kind,locale,parent_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(id) DO NOTHING").bind(id).bind(sentence).bind(kind).bind(locale).bind(parent).execute(&mut *conn).await.map_err(AppError::internal)?;
    let existing: (Uuid, String, String, Option<Uuid>) = sqlx::query_as(
        "SELECT sentence_id,kind,locale,parent_id FROM lexicon_next.sentence_nodes WHERE id=$1",
    )
    .bind(id)
    .fetch_one(conn)
    .await
    .map_err(AppError::internal)?;
    if existing != (sentence, kind.into(), locale.into(), parent) {
        return Err(AppError::conflict(
            ErrorCode::StableNodeIdChanged,
            None,
            "例句节点已属于其他资源、语言或位置",
        ));
    }
    Ok(())
}

pub(super) fn scoped_variant(
    locale: &str,
    medium: &str,
    variant: &NextSentenceVariant,
) -> Result<(), AppError> {
    target(locale)?;
    language::require_medium(medium)?;
    if variant.locale != locale || variant.translations.iter().any(|v| v.locale != medium) {
        return Err(language::invalid());
    }
    Ok(())
}

pub(super) async fn prepare(
    conn: &mut PgConnection,
    actor: Uuid,
    id: Uuid,
    draft: &mut NextSentenceDraft,
    changed_locale: &str,
    current_word: Option<(Uuid, &NextDraft)>,
) -> Result<(), AppError> {
    sentence_details::persist_taxonomies(conn, id, draft).await?;
    for variant in &draft.variants {
        node(conn, variant.id, id, "variant", &variant.locale, None).await?;
        for translation in &variant.translations {
            node(
                conn,
                translation.id,
                id,
                "translation",
                &translation.locale,
                Some(variant.id),
            )
            .await?;
        }
        // Associations belong to the variant and must be persisted even when
        // the sentence has no translations in the current medium.
        if let Some(associations) = &variant.associations {
            if !valid_source_segments(variant.content.text(), associations) {
                return Err(language::invalid());
            }
            sqlx::query(
                "DELETE FROM lexicon_next.sentence_associations WHERE source_variant_id=$1",
            )
            .bind(variant.id)
            .execute(&mut *conn)
            .await
            .map_err(AppError::internal)?;
            for association in associations {
                if association.source_segments.is_empty()
                    || association.source_dialect
                        != match variant.locale.as_str() {
                            "en-GB" => "uk",
                            "en-US" => "us",
                            _ => "common",
                        }
                {
                    return Err(language::invalid());
                }
                let first = association.source_segments.first().unwrap();
                // Adjacent words can share a segment, while a split phrase has several.
                let target_kind = match &association.target {
                    NextSentenceTarget::Linked { .. }
                        if association.source_segments.len() > 1
                            || tokenize(&first.surface).len() > 1 =>
                    {
                        "phrase"
                    }
                    NextSentenceTarget::Pending { kind, .. } => kind.as_str(),
                    _ => "word",
                };
                let (
                    state,
                    target_source,
                    target_word_id,
                    target_publication_id,
                    target_pos_id,
                    target_base_form_id,
                    target_sense_id,
                    target_form_id,
                    target_variant_id,
                    target_dialect,
                    pending_headword,
                    pending_gloss,
                ) = match &association.target {
                    NextSentenceTarget::Linked {
                        target_source,
                        target_entry_id,
                        target_pos_id,
                        target_base_form_id,
                        target_form_id,
                        target_variant_id,
                        target_sense_id,
                        target_dialect,
                        target_publication_id,
                    } => (
                        "linked",
                        Some(
                            target_source
                                .as_ref()
                                .map(|source| match source {
                                    crate::lexicon::dto::AssociationTargetSource::V3 => "v3",
                                    crate::lexicon::dto::AssociationTargetSource::LexiconNext => {
                                        "lexicon_next"
                                    }
                                })
                                .unwrap_or("v3"),
                        ),
                        Some(*target_entry_id),
                        *target_publication_id,
                        Some(*target_pos_id),
                        Some(*target_base_form_id),
                        Some(*target_sense_id),
                        Some(*target_form_id),
                        Some(*target_variant_id),
                        target_dialect.map(|v| v.as_str().to_string()),
                        None,
                        None,
                    ),
                    NextSentenceTarget::EntryOnly {
                        target_source,
                        target_entry_id,
                    } => (
                        "entry_only",
                        Some(
                            target_source
                                .as_ref()
                                .map(|source| match source {
                                    crate::lexicon::dto::AssociationTargetSource::V3 => "v3",
                                    crate::lexicon::dto::AssociationTargetSource::LexiconNext => {
                                        "lexicon_next"
                                    }
                                })
                                .unwrap_or("v3"),
                        ),
                        Some(*target_entry_id),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    ),
                    NextSentenceTarget::Pending {
                        headword, gloss, ..
                    } => (
                        "pending",
                        Some("v3"),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(headword.as_str()),
                        gloss.as_deref(),
                    ),
                };
                validate_target(conn, id, association, target_kind, current_word).await?;
                sqlx::query(
                    "INSERT INTO lexicon_next.sentence_associations (id,sentence_id,source_variant_id,source_dialect,source_segments,source_start,source_end,source_surface,state,target_kind,target_source,target_word_id,target_publication_id,target_pos_id,target_base_form_id,target_sense_id,target_form_id,target_variant_id,target_dialect,pending_headword,pending_gloss) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21)",
                )
                .bind(association.id)
                .bind(id)
                .bind(variant.id)
                .bind(&association.source_dialect)
                .bind(serde_json::to_value(&association.source_segments).map_err(AppError::internal)?)
                .bind(first.start as i32)
                .bind(association.source_segments.last().unwrap().end as i32)
                .bind(&first.surface)
                .bind(state)
                .bind(target_kind)
                .bind(target_source)
                .bind(target_word_id)
                .bind(target_publication_id)
                .bind(target_pos_id)
                .bind(target_base_form_id)
                .bind(target_sense_id)
                .bind(target_form_id)
                .bind(target_variant_id)
                .bind(target_dialect)
                .bind(pending_headword)
                .bind(pending_gloss)
                .execute(&mut *conn)
                .await
                .map_err(AppError::internal)?;
            }
        }
    }
    let mut serialized = serde_json::to_value(&draft).map_err(AppError::internal)?;
    let mut bindings = serde_json::to_value(
        draft
            .variants
            .iter()
            .filter(|v| v.locale == changed_locale)
            .collect::<Vec<_>>(),
    )
    .map_err(AppError::internal)?;
    for variant in bindings.as_array_mut().expect("typed sentence variants") {
        variant["dialect"] = if variant["locale"] == "en-GB" {
            "uk".into()
        } else {
            "us".into()
        };
    }
    crate::speech::generated::validate_bindings(conn, &bindings).await?;
    audio::persist_value(conn, actor, audio::Owner::Sentence(id), &mut serialized).await?;
    *draft = serde_json::from_value(serialized).map_err(AppError::internal)?;
    for variant in &draft.variants {
        let accent = if variant.locale == "en-GB" {
            crate::speech::locale::AccentGroup::Uk
        } else {
            crate::speech::locale::AccentGroup::Us
        };
        if variant.voice_profile.as_ref().is_some_and(|profile| {
            profile.voices.iter().any(|voice| {
                voice.enabled && voice.accent_group().is_some_and(|group| group != accent)
            })
        }) || variant
            .audio_assets
            .iter()
            .any(|asset| asset.locale.accent_group() != accent)
        {
            return Err(language::invalid());
        }
    }
    super::sentence_publication::remember_recordings(conn, draft, changed_locale).await?;
    Ok(())
}

pub(super) fn merge_variant(
    previous: &NextSentenceVariant,
    next: &mut NextSentenceVariant,
    medium: &str,
) -> Result<(), AppError> {
    if let Some(metadata) = &mut next.metadata
        && metadata.tag_ids.is_none()
    {
        metadata.tag_ids = previous.metadata.as_ref().and_then(|m| m.tag_ids.clone());
    }
    if previous.metadata.is_some() && next.metadata.is_none()
        || previous.translations.iter().any(|row| {
            row.locale == medium
                && row.metadata.is_some()
                && next
                    .translations
                    .iter()
                    .any(|next| next.id == row.id && next.metadata.is_none())
        })
    {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "例句扩展字段缺失，请重新加载后保存",
        ));
    }
    if previous.id != next.id {
        return Err(AppError::conflict(
            ErrorCode::StableNodeIdChanged,
            None,
            "同一语言的例句节点身份不能变更",
        ));
    }
    next.translations.extend(
        previous
            .translations
            .iter()
            .filter(|v| v.locale != medium)
            .cloned(),
    );
    Ok(())
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/sentences/{id}",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("id"=Uuid,Path),("x-tsz-next-sentence-details"=Option<String>, Header, description="v1 negotiates sentence_details: freedom, taxonomy and manual source metadata. Omission hides metadata; legacy writes to enhanced content are refused.")),responses((status=422,description="capability_unavailable"),(status=200,body=NextSentence),(status=401),(status=403),(status=404)))]
pub async fn read(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("sentences.access")?;
    super::practice_copy::require_scope(&state, &headers, auth.subject, &[id]).await?;
    let mut tx = super::repository::read_snapshot(&state.pool).await?;
    let sentence = get(&mut tx, id, &headers).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok((
        [(VARY, DETAILS_HEADER)],
        Json(for_client(sentence, &headers)),
    )
        .into_response())
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/sentences",tag="admin-lexicon-next",security(("bearer_auth"=[])),request_body=CreateNextSentence,params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("X-TSZ-Test-Run"=Option<String>, Header, description="专用测试管理员的独占批次"),("x-tsz-next-sentence-details"=Option<String>, Header, description="v1 negotiates sentence_details: freedom, taxonomy and manual source metadata. Omission hides metadata; legacy writes to enhanced content are refused.")),responses((status=201,body=NextSentence),(status=401),(status=403),(status=409),(status=422)))]
pub async fn create(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<CreateNextSentence>,
) -> Result<Response, AppError> {
    super::require_pre_a1(
        super::supports_pre_a1(&headers),
        input.variant.level == "Pre-A1",
    )?;
    require_details(&input.variant, &input.medium_locale, &headers)?;
    sentence_details::normalize(&mut input.variant)?;
    language::require_language(&input.target_language)?;
    scoped_variant(&input.target_locale, &input.medium_locale, &input.variant)?;
    let digest = Sha256::digest(
        serde_json::to_vec(&(
            &input.target_language,
            &input.target_locale,
            &input.medium_locale,
            &input.variant,
        ))
        .map_err(AppError::internal)?,
    )
    .to_vec();
    let mut draft = NextSentenceDraft {
        schema_version: 1,
        variants: vec![input.variant],
    };
    validate(input.id, &draft)?;
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "sentences.create").await?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_run(&mut tx, auth.subject, run).await?;
    }
    let foreign:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM lexicon.shared_sentences WHERE id=$1 UNION ALL SELECT 1 FROM lexicon_next.entries WHERE id=$1)").bind(input.id).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    if foreign {
        return Err(AppError::conflict(
            ErrorCode::IdempotencyConflict,
            None,
            "例句身份已属于其他资源",
        ));
    }
    super::authorize_pre_a1_edit(
        &mut tx,
        super::supports_pre_a1(&headers),
        has_pre_a1(&draft),
    )
    .await?;
    let inserted=sqlx::query("INSERT INTO lexicon_next.sentences(id,target_language,owner_id,revision,document,create_digest) VALUES($1,$2,$3,1,$4,$5) ON CONFLICT(id) DO NOTHING").bind(input.id).bind(&input.target_language).bind(auth.subject).bind(serde_json::to_value(&draft).map_err(AppError::internal)?).bind(&digest).execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
    if inserted == 0 {
        let existing: (Uuid, Vec<u8>) = sqlx::query_as(
            "SELECT owner_id,create_digest FROM lexicon_next.sentences WHERE id=$1 FOR UPDATE",
        )
        .bind(input.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let registered = test_resources::sentence_run(&mut tx, input.id).await?;
        test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
        if existing != (auth.subject, digest) {
            return Err(AppError::conflict(
                ErrorCode::IdempotencyConflict,
                None,
                "例句创建身份已用于其他内容",
            ));
        }
    } else {
        if let Some(run) = run.as_deref() {
            test_resources::register_sentence(&mut tx, run, input.id).await?;
        }
        prepare(
            &mut tx,
            auth.subject,
            input.id,
            &mut draft,
            &input.target_locale,
            None,
        )
        .await?;
        sqlx::query("UPDATE lexicon_next.sentences SET document=$2 WHERE id=$1")
            .bind(input.id)
            .bind(serde_json::to_value(draft).map_err(AppError::internal)?)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    }
    let sentence = get(&mut tx, input.id, &headers).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok((
        StatusCode::CREATED,
        [(VARY, DETAILS_HEADER)],
        Json(for_client(sentence, &headers)),
    )
        .into_response())
}

#[utoipa::path(put,path="/api/v1/admin/lexicon-next/sentences/{id}",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 enables Pre-A1 levels. Unnegotiated readers receive a restricted view or capability_unavailable. Saving a draft containing hidden levels requires v1."),("X-TSZ-Test-Run"=Option<String>, Header, description="专用测试管理员的独占批次"),("id"=Uuid,Path),("x-tsz-next-sentence-details"=Option<String>, Header, description="v1 negotiates sentence_details: freedom, taxonomy and manual source metadata. Omission hides metadata; legacy writes to enhanced content are refused.")),request_body=SaveNextSentence,responses((status=200,body=NextSentence),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub async fn save(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<SaveNextSentence>,
) -> Result<Response, AppError> {
    super::require_pre_a1(
        super::supports_pre_a1(&headers),
        input.variant.level == "Pre-A1",
    )?;
    require_details(&input.variant, &input.medium_locale, &headers)?;
    sentence_details::normalize(&mut input.variant)?;
    if input.expected_revision < 1 {
        return Err(language::invalid());
    }
    scoped_variant(&input.target_locale, &input.medium_locale, &input.variant)?;
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "sentences.edit").await?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_run(&mut tx, auth.subject, run).await?;
    }
    let existing: Option<(Uuid, i64, serde_json::Value)> = sqlx::query_as(
        "SELECT owner_id,revision,document FROM lexicon_next.sentences WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let (owner, revision, document) = existing.ok_or_else(|| AppError::not_found("例句不存在"))?;
    permissions::lock(&mut tx, auth.subject)
        .await?
        .require_owned_action("sentences.edit", owner)?;
    let registered = test_resources::sentence_run(&mut tx, id).await?;
    test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
    if revision != input.expected_revision {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            Some("expected_revision"),
            "例句已更新，输入已保留，请重新加载后保存",
        ));
    }
    let mut draft: NextSentenceDraft =
        serde_json::from_value(document).map_err(AppError::internal)?;
    super::authorize_pre_a1_edit(
        &mut tx,
        super::supports_pre_a1(&headers),
        has_pre_a1(&draft) || input.variant.level == "Pre-A1",
    )
    .await?;
    if let Some(position) = draft
        .variants
        .iter()
        .position(|v| v.locale == input.target_locale)
    {
        let previous = &draft.variants[position];
        require_details(previous, &input.medium_locale, &headers)?;
        merge_variant(previous, &mut input.variant, &input.medium_locale)?;
        draft.variants[position] = input.variant;
    } else {
        draft.variants.push(input.variant);
    }
    validate(id, &draft)?;
    prepare(
        &mut tx,
        auth.subject,
        id,
        &mut draft,
        &input.target_locale,
        None,
    )
    .await?;
    sqlx::query("UPDATE lexicon_next.sentences SET revision=revision+1,document=$2,updated_at=clock_timestamp() WHERE id=$1").bind(id).bind(serde_json::to_value(draft).map_err(AppError::internal)?).execute(&mut *tx).await.map_err(AppError::internal)?;
    let sentence = get(&mut tx, id, &headers).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok((
        [(VARY, DETAILS_HEADER)],
        Json(for_client(sentence, &headers)),
    )
        .into_response())
}

#[derive(Clone, Copy)]
enum ReferencingEntry<'a> {
    Headword(&'a str),
    Id(Uuid),
}

fn filter(
    query: &mut QueryBuilder<Postgres>,
    selection: &NextSentenceQuery,
    referencing_entry: Option<ReferencingEntry<'_>>,
    select_variant: bool,
) {
    query.push(" FROM lexicon_next.sentences s ");
    if select_variant {
        query.push("CROSS JOIN LATERAL (SELECT variant ");
    } else {
        query.push("WHERE EXISTS (SELECT 1 ");
    }
    query.push("FROM jsonb_array_elements(s.document->'variants') WITH ORDINALITY AS v(variant,ord) WHERE ");
    if selection.target_locale == "all" {
        query.push("variant->>'locale' IN ('en-US', 'en-GB')");
    } else {
        query
            .push("variant->>'locale'=")
            .push_bind(&selection.target_locale);
    }
    if let Some(level) = &selection.level {
        query.push(" AND variant->>'level'=").push_bind(level);
    }
    if let Some(keyword) = selection
        .keyword
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let pattern = format!(
            "%{}%",
            keyword
                .trim()
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        query
            .push(" AND (variant->'content'->>'text' ILIKE ")
            .push_bind(pattern.clone());
        if let Ok(id) = Uuid::parse_str(keyword.trim()) {
            query.push(" OR s.id=").push_bind(id);
        }
        query.push(" OR EXISTS(SELECT 1 FROM jsonb_array_elements(variant->'translations') translation WHERE translation->>'locale'=").push_bind(&selection.medium_locale).push(" AND translation->'content'->>'text' ILIKE ").push_bind(pattern).push("))");
    }
    if select_variant {
        query.push(" ORDER BY (variant->>'locale'='en-US') DESC, ord LIMIT 1) matched WHERE ");
    } else {
        query.push(") AND ");
    }
    query
        .push("NOT EXISTS(SELECT FROM lexicon_next.test_resource_sentences managed JOIN private_practice.copies c USING(run_id) WHERE managed.sentence_id=s.id) AND s.target_language=")
        .push_bind(&selection.target_language);
    if let Some(entry) = referencing_entry {
        query.push(
            " AND EXISTS (
                SELECT 1 FROM lexicon_next.sentence_references r
                JOIN lexicon_next.entries entry ON entry.id = r.entry_id
                WHERE r.sentence_id = s.id AND entry.target_language = s.target_language",
        );
        match entry {
            ReferencingEntry::Id(id) => {
                query.push(" AND r.entry_id = ").push_bind(id);
            }
            ReferencingEntry::Headword(headword) => {
                query
                    .push(
                        r#" AND (lexicon_next.headword_key(entry.headword) COLLATE "und-x-icu" = lexicon_next.headword_key("#,
                    )
                    .push_bind(headword)
                    .push(
                        r#") COLLATE "und-x-icu" OR EXISTS (
                            SELECT 1 FROM lexicon_next.nodes node
                            JOIN lexicon_next.forms form ON form.id = node.id
                            WHERE node.entry_id = entry.id
                              AND lexicon_next.headword_key(form.text) COLLATE "und-x-icu" = lexicon_next.headword_key("#,
                    )
                    .push_bind(headword)
                    .push(r#") COLLATE "und-x-icu"))"#);
            }
        }
        query.push(")");
    }
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/sentences",tag="admin-lexicon-next",security(("bearer_auth"=[])),params(NextSentenceQuery),responses((status=200,body=NextSentenceList),(status=401),(status=403),(status=422)))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<NextSentenceQuery>,
) -> Result<Json<NextSentenceList>, AppError> {
    permissions::load(&state, &auth)
        .await?
        .require("sentences.access")?;
    list_with_filter(&state.pool, query, None).await
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/lexicon-next/sentences/by-referencing-entry",
    tag = "admin-lexicon-next",
    security(("bearer_auth" = [])),
    params(NextSentenceReferencingEntryQuery),
    responses(
        (status = 200, body = NextSentenceList),
        (status = 400),
        (status = 401),
        (status = 403),
        (status = 422)
    )
)]
pub async fn list_by_referencing_entry(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<NextSentenceReferencingEntryQuery>,
) -> Result<Json<NextSentenceList>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("sentences.access")?;
    access.require("words.access")?;
    let NextSentenceReferencingEntryQuery {
        target_language,
        target_locale,
        medium_locale,
        referencing_entry,
        keyword,
        level,
        page,
        page_size,
    } = query;
    let headword = referencing_entry.trim();
    language::text(headword, MAX_HEADWORD_CODEPOINTS).map_err(|_| {
        AppError::validation(
            ErrorCode::InvalidQuery,
            "referencing_entry",
            "invalid entry name",
        )
    })?;
    let selection = NextSentenceQuery {
        target_language,
        target_locale,
        medium_locale,
        keyword,
        level,
        page,
        page_size,
    };
    list_with_filter(
        &state.pool,
        selection,
        Some(ReferencingEntry::Headword(headword)),
    )
    .await
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/lexicon-next/sentences/by-referencing-entry/{entry_id}",
    tag = "admin-lexicon-next",
    security(("bearer_auth" = [])),
    params(
        ("entry_id" = Uuid, Path, description = "Exact ID of the newer entry whose senses reference the sentences."),
        ("target_language" = String, Query),
        ("target_locale" = String, Query, description = "en-US, en-GB, or all. All returns one row per sentence and prefers en-US when both variants match."),
        ("medium_locale" = String, Query),
        ("keyword" = Option<String>, Query, description = "Matches an exact sentence ID, original text or a translation in medium_locale."),
        ("level" = Option<String>, Query),
        ("page" = Option<i32>, Query),
        ("page_size" = Option<i32>, Query)
    ),
    responses(
        (status = 200, body = NextSentenceList),
        (status = 400),
        (status = 401),
        (status = 403),
        (status = 422)
    )
)]
pub async fn list_by_referencing_entry_id(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(entry_id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<NextSentenceQuery>,
) -> Result<Json<NextSentenceList>, AppError> {
    let access = permissions::load(&state, &auth).await?;
    access.require("sentences.access")?;
    access.require("words.access")?;
    list_with_filter(&state.pool, query, Some(ReferencingEntry::Id(entry_id))).await
}

async fn list_with_filter(
    pool: &PgPool,
    query: NextSentenceQuery,
    referencing_entry: Option<ReferencingEntry<'_>>,
) -> Result<Json<NextSentenceList>, AppError> {
    language::require_language(&query.target_language)?;
    if query.target_locale != "all" {
        target(&query.target_locale)?;
    }
    language::require_medium(&query.medium_locale)?;
    let page = query.page.unwrap_or(1);
    let size = query.page_size.unwrap_or(20);
    if page < 1
        || !(1..=100).contains(&size)
        || query
            .keyword
            .as_ref()
            .is_some_and(|v| v.chars().count() > 200)
        || query
            .level
            .as_ref()
            .is_some_and(|v| !LEVELS.contains(&v.as_str()))
    {
        return Err(language::invalid());
    }
    let mut tx = super::repository::read_snapshot(pool).await?;
    let mut count = QueryBuilder::new("SELECT count(*)");
    filter(&mut count, &query, referencing_entry, false);
    let total: i64 = count
        .build_query_scalar()
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let mut rows = QueryBuilder::new(
        "SELECT s.id,s.owner_id,s.revision,s.updated_at,matched.variant,
            (SELECT count(*) FROM lexicon_next.sentence_references r WHERE r.sentence_id=s.id) AS reference_count"
    );
    filter(&mut rows, &query, referencing_entry, true);
    rows.push(" ORDER BY s.updated_at DESC,s.id DESC LIMIT ")
        .push_bind(size)
        .push(" OFFSET ")
        .push_bind(i64::from(page - 1) * i64::from(size));
    let page_rows = rows
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    let mut items = Vec::with_capacity(page_rows.len());
    for row in page_rows {
        let variant = row
            .try_get::<sqlx::types::Json<NextSentenceVariant>, _>("variant")
            .map_err(AppError::internal)?
            .0;
        items.push(NextSentenceListItem {
            id: row.get("id"),
            owner_id: row.get("owner_id"),
            revision: row.get("revision"),
            updated_at: row.get("updated_at"),
            reference_count: row.get("reference_count"),
            locale: variant.locale,
            level: variant.level,
            content: variant.content,
            translation_count: variant
                .translations
                .iter()
                .filter(|v| v.locale == query.medium_locale && !v.content.text().trim().is_empty())
                .count(),
        });
    }
    Ok(Json(NextSentenceList {
        items,
        pagination: crate::api::page_meta(page as u32, size as u32, total),
    }))
}

pub(super) fn hide_references(draft: &mut NextDraft) {
    for sense in &mut draft.senses {
        sense.sentence_ids = None;
    }
}

pub(super) fn preserve(
    draft: &mut NextDraft,
    previous: &NextDraft,
    supported: bool,
    can_read: bool,
) -> Result<(), AppError> {
    for sense in &mut draft.senses {
        let old = previous
            .senses
            .iter()
            .find(|v| v.id == sense.id)
            .and_then(|v| v.sentence_ids.as_ref());
        if !supported || (!can_read && sense.sentence_ids.is_none()) {
            sense.sentence_ids = old.cloned();
        } else if old.is_some() && sense.sentence_ids.is_none() {
            return Err(AppError::unprocessable(
                ErrorCode::InvalidRequestBody,
                "例句引用缺失，请重新打开词条后保存",
            ));
        }
        if let Some(ids) = &sense.sentence_ids
            && (ids.iter().any(Uuid::is_nil)
                || ids.iter().collect::<HashSet<_>>().len() != ids.len())
        {
            return Err(language::invalid());
        }
    }
    Ok(())
}

pub(super) async fn persist_references(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    actor: Uuid,
    entry: Uuid,
    language: &str,
    draft: &NextDraft,
    previous: &NextDraft,
) -> Result<(), AppError> {
    let mut ids = draft
        .senses
        .iter()
        .flat_map(|s| s.sentence_ids.iter().flatten().copied())
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    let previous_references = previous
        .senses
        .iter()
        .flat_map(|sense| {
            sense
                .sentence_ids
                .iter()
                .flatten()
                .map(move |id| (sense.id, *id))
        })
        .collect::<HashSet<_>>();
    if draft.senses.iter().any(|sense| {
        sense
            .sentence_ids
            .iter()
            .flatten()
            .any(|id| !previous_references.contains(&(sense.id, *id)))
    }) {
        permissions::lock(tx, actor)
            .await?
            .require("sentences.access")?;
    }
    let conn = &mut **tx;
    let existing:Vec<(Uuid,String,Option<String>)>=sqlx::query_as("SELECT s.id,s.target_language,t.run_id FROM lexicon_next.sentences s LEFT JOIN lexicon_next.test_resource_sentences t ON t.sentence_id=s.id WHERE s.id=ANY($1) ORDER BY s.id FOR SHARE OF s").bind(&ids).fetch_all(&mut *conn).await.map_err(AppError::internal)?;
    if existing.len() != ids.len() || existing.iter().any(|(_, value, _)| value != language) {
        return Err(language::invalid());
    }
    if !existing.is_empty() {
        let run = test_resources::entry_run(conn, entry).await?;
        for (_, _, sentence_run) in &existing {
            test_resources::require_same_run(run.as_deref(), sentence_run.as_deref())?;
        }
    }
    sqlx::query("DELETE FROM lexicon_next.sentence_references WHERE entry_id=$1")
        .bind(entry)
        .execute(&mut *conn)
        .await
        .map_err(AppError::internal)?;
    for sense in &draft.senses {
        for (position, id) in sense.sentence_ids.iter().flatten().enumerate() {
            sqlx::query("INSERT INTO lexicon_next.sentence_references(entry_id,sense_id,sentence_id,position) VALUES($1,$2,$3,$4)").bind(entry).bind(sense.id).bind(id).bind(position as i32).execute(&mut *conn).await.map_err(AppError::internal)?;
        }
    }
    Ok(())
}
