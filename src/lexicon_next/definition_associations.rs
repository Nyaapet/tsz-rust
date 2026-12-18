//! Word and phrase links belong to one definition in the versioned entry document.
use super::{
    language,
    model::{NextDefinition, NextDraft, NextEntryKind},
    publication_model::NextPublicationIssue,
    sentence_model::{NextSentenceAnnotation, NextSentenceTarget},
    sentences,
};
use crate::{
    error::{AppError, ErrorCode},
    lexicon::{
        dto::{AssociationTargetSource, FormGroupScopeV3},
        normalization::{normalize_headword, normalize_text_key},
        text_tokenization::tokenize,
    },
};
use futures_util::TryStreamExt;
use sqlx::{PgConnection, Row};
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

fn invalid(message: &str) -> AppError {
    AppError::unprocessable(ErrorCode::InvalidRequestBody, message)
}

fn literal(link: &NextSentenceAnnotation) -> String {
    link.source_segments
        .iter()
        .map(|part| part.surface.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn validate_source(
    definition: &NextDefinition,
    ids: &mut HashSet<Uuid>,
) -> Result<(), AppError> {
    let Some(links) = &definition.associations else {
        return Ok(());
    };
    let dialect = match definition.locale.as_str() {
        "en" => "common",
        "en-GB" => "uk",
        "en-US" => "us",
        _ => return Err(invalid("仅英文释义可关联单词或短语")),
    };
    if !sentences::valid_source_segments(&definition.text, links) {
        return Err(invalid("英文释义的关联选区已失效或重叠，请重新选择"));
    }
    for link in links {
        language::identity(ids, link.id)?;
        if link.source_dialect != dialect {
            return Err(invalid("关联选区与英文释义的语言版本不一致"));
        }
        match &link.target {
            NextSentenceTarget::Linked {
                target_source: Some(AssociationTargetSource::LexiconNext),
                ..
            } => {}
            NextSentenceTarget::Pending {
                kind,
                headword,
                gloss,
            } => {
                let text = literal(link);
                let expected = if tokenize(&text).len() == 1 {
                    "word"
                } else {
                    "phrase"
                };
                if kind != expected
                    || normalize_headword(headword).is_err()
                    || normalize_text_key(headword) != normalize_text_key(&text)
                {
                    return Err(invalid("待关联的词面或类型与选区不一致"));
                }
                if let Some(gloss) = gloss {
                    language::text(gloss, 2000)?;
                }
            }
            _ => return Err(invalid("释义关联须选择新版词条的具体词义和词形")),
        }
    }
    Ok(())
}

// Inspect the selected document, not the node registry. Registry identities survive
// removal from the current draft and do not establish current form/sense membership.
pub(super) fn matches_target(draft: &NextDraft, kind: &str, link: &NextSentenceAnnotation) -> bool {
    let NextSentenceTarget::Linked {
        target_pos_id,
        target_base_form_id,
        target_form_id,
        target_variant_id,
        target_sense_id,
        target_dialect,
        ..
    } = &link.target
    else {
        return false;
    };
    let Some(editor) = &draft.form_editor else {
        return false;
    };
    let Some(pos) = editor.pos.iter().find(|p| p.pos_id == *target_pos_id) else {
        return false;
    };
    let Some(form) = pos.forms.iter().find(|f| f.id == *target_form_id) else {
        return false;
    };
    if !draft.senses.iter().any(|sense| {
        sense.id == *target_sense_id && sense.part_of_speech.as_deref() == Some(&pos.pos)
    }) || !pos
        .forms
        .iter()
        .any(|f| f.id == *target_base_form_id && f.form_type == "base")
        || (form.form_type == "base" && form.id != *target_base_form_id)
        || !sentences::dedicated_target_allowed(
            draft,
            *target_pos_id,
            *target_sense_id,
            *target_base_form_id,
            *target_form_id,
        )
    {
        return false;
    }
    // 同组有原形时只能关联同组。没有原形的通用组才可借用另一通用组的原形。
    let group_for = |id: Uuid| {
        pos.form_groups
            .iter()
            .find(|group| group.members.iter().any(|member| member.form_id == id))
    };
    let (Some(group), Some(base_group)) = (group_for(form.id), group_for(*target_base_form_id))
    else {
        return false;
    };
    if group.id != base_group.id {
        if group.scope != FormGroupScopeV3::General || base_group.scope != FormGroupScopeV3::General
        {
            return false;
        }
        let members: HashSet<_> = group.members.iter().map(|m| m.form_id).collect();
        if pos
            .forms
            .iter()
            .any(|candidate| candidate.form_type == "base" && members.contains(&candidate.id))
        {
            return false;
        }
    }
    let Some((dialect, binding)) = form
        .regional_bindings
        .variants()
        .into_iter()
        .find(|(_, v)| v.id == *target_variant_id)
    else {
        return false;
    };
    if target_dialect.is_some_and(|d| d.as_str() != dialect)
        || (link.source_dialect != "common"
            && dialect != "common"
            && link.source_dialect != dialect)
    {
        return false;
    }
    let text = literal(link);
    if (kind == "word") != (tokenize(&text).len() == 1) {
        return false;
    }
    editor
        .contents
        .iter()
        .find(|content| content.id == form.content_id)
        .is_some_and(|content| {
            content
                .regional_variants
                .variants()
                .into_iter()
                .any(|(side, slot)| {
                    side == dialect
                        && slot.id == binding.content_slot_id
                        && normalize_text_key(&slot.spelling) == normalize_text_key(&text)
                })
        })
}

pub(super) enum Check<'a> {
    // Keep unchanged external links editable even if their targets have since changed.
    Draft(&'a HashSet<(Uuid, Uuid)>),
    Publication,
}

// Both save and publication hold the list writer lock. Fetch a document once per
// target version, even when a definition refers to the same word several times.
pub(super) async fn check_targets(
    conn: &mut PgConnection,
    entry: Uuid,
    medium: Option<&str>,
    kind: &NextEntryKind,
    draft: &mut NextDraft,
    check: Check<'_>,
) -> Result<Vec<NextPublicationIssue>, AppError> {
    let publishing = matches!(check, Check::Publication);
    let mut wanted = BTreeMap::<(Uuid, Option<Uuid>), Vec<_>>::new();
    let mut issues = BTreeMap::new();
    let mut pins = HashMap::new();
    let missing = "英文释义关联的词形或词义已失效，请重新选择";
    for definition in draft.senses.iter().flat_map(|s| &s.definitions) {
        for link in definition.associations.iter().flatten() {
            let NextSentenceTarget::Linked {
                target_entry_id,
                target_publication_id,
                ..
            } = link.target
            else {
                if publishing {
                    issues.insert(definition.id, "请完成或清除英文释义中的待关联项");
                }
                continue;
            };
            if target_entry_id == entry && target_publication_id.is_none() {
                let own_kind = match kind {
                    NextEntryKind::Word => "word",
                    NextEntryKind::Phrase => "phrase",
                };
                if !matches_target(draft, own_kind, link) {
                    issues.insert(definition.id, missing);
                }
            } else if !matches!(check, Check::Draft(preserved) if preserved.contains(&(definition.id, link.id)))
            {
                wanted
                    .entry((target_entry_id, target_publication_id))
                    .or_default()
                    .push((definition.id, link));
            }
        }
    }
    if !wanted.is_empty() {
        let (ids, versions): (Vec<_>, Vec<_>) = wanted.keys().copied().unzip();
        let mut rows = sqlx::query(
            "SELECT e.id, desired.pin, e.kind, p.id AS publication,
                CASE WHEN $4 OR desired.pin IS NOT NULL THEN p.snapshot->'draft' ELSE d.document END AS document
             FROM unnest($1::uuid[], $2::uuid[]) AS desired(id, pin)
             JOIN lexicon_next.entries e ON e.id=desired.id AND e.status<>'archived'
             JOIN lexicon_next.draft_revisions d ON d.entry_id=e.id AND d.revision=e.revision
             LEFT JOIN LATERAL (
                 SELECT id,snapshot FROM lexicon_next.publications
                 WHERE entry_id=e.id AND (desired.pin IS NULL OR id=desired.pin)
                 ORDER BY lifecycle_revision DESC LIMIT 1
             ) p ON e.status='published' AND ($4 OR desired.pin IS NOT NULL)
             LEFT JOIN lexicon_next.test_resource_entries target_run ON target_run.entry_id=e.id
             LEFT JOIN lexicon_next.test_resource_entries source_run ON source_run.entry_id=$5
             WHERE e.medium_locale=$3 AND e.target_language='en'
               AND (target_run.run_id=source_run.run_id OR (target_run.run_id IS NULL AND
                    NOT EXISTS(SELECT FROM private_practice.copies WHERE entry_id=$5)))"
        )
        .bind(&ids)
        .bind(&versions)
        .bind(medium)
        .bind(publishing)
        .bind(entry)
        .fetch(conn);
        while let Some(row) = rows.try_next().await.map_err(AppError::internal)? {
            let Some(mut document) = row.get::<Option<serde_json::Value>, _>("document") else {
                continue;
            };
            super::model::strip_legacy_creation_detection(&mut document);
            let target: NextDraft = serde_json::from_value(document).map_err(AppError::internal)?;
            let key = (row.get("id"), row.get("pin"));
            let publication: Option<Uuid> = row.get("publication");
            for (id, link) in wanted.remove(&key).unwrap_or_default() {
                if !matches_target(&target, row.get("kind"), link) {
                    issues.insert(id, missing);
                } else if publishing && let Some(version) = publication {
                    pins.insert(link.id, version);
                }
            }
        }
        for (id, _) in wanted.into_values().flatten() {
            issues.insert(
                id,
                if publishing {
                    "英文释义关联的词条不存在或尚未发布，请先发布目标或更换关联"
                } else {
                    missing
                },
            );
        }
    }
    if !publishing && let Some(message) = issues.values().next() {
        return Err(invalid(message));
    }
    // Only the preview's snapshot is pinned; the editable revision stays unchanged.
    if !pins.is_empty() {
        for link in draft
            .senses
            .iter_mut()
            .flat_map(|s| &mut s.definitions)
            .flat_map(|d| d.associations.iter_mut().flatten())
        {
            if let NextSentenceTarget::Linked {
                target_publication_id,
                ..
            } = &mut link.target
                && let Some(version) = pins.get(&link.id)
            {
                *target_publication_id = Some(*version);
            }
        }
    }
    Ok(issues
        .into_iter()
        .map(|(id, message)| NextPublicationIssue::new(id, "associations", message))
        .collect())
}

// The association is embedded in revision JSON, so no relational FK fences a
// concurrent archive, permanent delete or test-batch purge.
pub(super) async fn ensure_not_referenced(
    conn: &mut PgConnection,
    ids: &[Uuid],
    permanent: bool,
) -> Result<(), AppError> {
    let reference: Option<(String, bool)> = sqlx::query_as(
        "SELECT e.headword, docs.frozen FROM lexicon_next.entries e
            CROSS JOIN LATERAL (
                SELECT d.document, false AS frozen FROM lexicon_next.draft_revisions d
                WHERE d.entry_id=e.id AND d.revision=e.revision
                UNION ALL
                (SELECT p.snapshot->'draft', true FROM lexicon_next.publications p
                 WHERE p.entry_id=e.id AND (e.status='published' OR $2)
                 ORDER BY p.lifecycle_revision DESC LIMIT 1)
            ) docs
            WHERE e.id<>ALL($1) AND ($2 OR e.status<>'archived')
              AND jsonb_path_exists(docs.document,
                '$.senses[*].definitions[*].associations[*].target ? (
                  @.target_source == \"lexicon_next\" && @.target_entry_id == $ids[*]
                )',jsonb_build_object('ids',to_jsonb($1::uuid[])))
            LIMIT 1",
    )
    .bind(ids)
    .bind(permanent)
    .fetch_optional(conn)
    .await
    .map_err(AppError::internal)?;
    if let Some((headword, frozen)) = reference {
        let source = if frozen { "发布版" } else { "草稿" };
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            format!("词条仍被「{headword}」{source}的英文释义引用，请先更新引用方"),
        ));
    }
    Ok(())
}

pub(super) async fn ensure_restorable(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<(), AppError> {
    let unavailable: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT FROM lexicon_next.entries e
            CROSS JOIN LATERAL (
                SELECT d.document, false AS frozen FROM lexicon_next.draft_revisions d
                WHERE d.entry_id=e.id AND d.revision=e.revision
                UNION ALL
                (SELECT p.snapshot->'draft', true FROM lexicon_next.publications p
                 WHERE p.entry_id=e.id AND e.status='published'
                 ORDER BY p.lifecycle_revision DESC LIMIT 1)
            ) docs
            CROSS JOIN LATERAL jsonb_path_query(docs.document,
                '$.senses[*].definitions[*].associations[*].target ? (@.target_source == \"lexicon_next\")'
            ) link
            WHERE e.id=ANY($1) AND NOT EXISTS(
                SELECT FROM lexicon_next.entries target
                WHERE target.id=(link->>'target_entry_id')::uuid
                  AND target.status<>'archived' AND (NOT docs.frozen OR target.status='published')
            )
        )"
    ).bind(ids).fetch_one(conn).await.map_err(AppError::internal)?;
    if unavailable {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "英文释义关联的目标尚未恢复，请先恢复目标或一并恢复",
        ));
    }
    Ok(())
}
