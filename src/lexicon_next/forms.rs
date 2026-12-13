//! Reuse the V1 authoring contract, never its entry IDs or storage.
use std::collections::{HashMap, HashSet};

use sqlx::PgConnection;
use uuid::Uuid;

use super::{language, model::*};
use crate::{
    error::{AppError, ErrorCode},
    lexicon::dto::*,
};

pub(super) fn reading_spelling_supported(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-tsz-reading-spelling-speech")
        .is_some_and(|value| value == "v1")
}

fn reading_variants(draft: &mut NextDraft) -> impl Iterator<Item = &mut FormContentVariantV3> {
    draft
        .form_editor
        .iter_mut()
        .flat_map(|editor| &mut editor.contents)
        .flat_map(|content| content.regional_variants.variants_mut())
}

pub(super) fn hide_reading_spelling(draft: &mut NextDraft) {
    for variant in reading_variants(draft) {
        for synthesis in variant
            .pronunciations
            .iter_mut()
            .filter_map(|row| row.synthesis.as_mut())
        {
            for candidate in [&mut synthesis.uk, &mut synthesis.us].into_iter().flatten() {
                candidate.spelling_speech = None;
            }
        }
    }
}

pub(super) fn preserve_reading_spelling(draft: &mut NextDraft, previous: &NextDraft) {
    let mut old = HashMap::new();
    for content in previous
        .form_editor
        .iter()
        .flat_map(|editor| &editor.contents)
    {
        for (_, variant) in content.regional_variants.variants() {
            for row in &variant.pronunciations {
                let Some(synthesis) = &row.synthesis else {
                    continue;
                };
                old.insert((variant.id, row.id), (&variant.spelling, synthesis));
            }
        }
    }
    for variant in reading_variants(draft) {
        for row in &mut variant.pronunciations {
            let Some((spelling, before)) = old.get(&(variant.id, row.id)) else {
                continue;
            };
            if *spelling != &variant.spelling {
                continue;
            }
            let Some(after) = &mut row.synthesis else {
                continue;
            };
            for (candidate, previous) in [(&mut after.uk, &before.uk), (&mut after.us, &before.us)]
            {
                if let (Some(candidate), Some(previous)) = (candidate, previous)
                    && candidate.spelling_speech.is_none()
                    && previous.spelling_speech.is_some()
                {
                    candidate
                        .spelling_speech
                        .clone_from(&previous.spelling_speech);
                    candidate.source = candidate.source.or(previous.source);
                }
            }
        }
    }
}

pub(super) fn has_dedicated_binding(sense: &NextSense, group_id: Uuid) -> bool {
    sense
        .form_group_ids
        .as_ref()
        .is_some_and(|ids| ids.contains(&group_id))
}

pub(super) fn hide_dedicated_bindings(draft: &mut NextDraft) {
    for sense in &mut draft.senses {
        sense.form_group_ids = None;
    }
}

pub(super) fn preserve_dedicated_bindings(draft: &mut NextDraft, previous: &NextDraft) {
    // Omitted bindings survive older or restored drafts when both endpoints still match.
    let previous_bindings: HashMap<_, _> = previous
        .senses
        .iter()
        .filter_map(|sense| Some((sense.id, sense.form_group_ids.as_ref()?)))
        .collect();
    let groups: HashMap<_, _> = draft
        .form_editor
        .iter()
        .flat_map(|editor| &editor.pos)
        .flat_map(|pos| {
            pos.form_groups.iter().filter_map(|group| {
                (group.scope == FormGroupScopeV3::Dedicated).then_some((group.id, pos.pos.as_str()))
            })
        })
        .collect();
    for sense in &mut draft.senses {
        if sense.form_group_ids.is_none()
            && let Some(ids) = previous_bindings.get(&sense.id)
        {
            sense.form_group_ids = Some(
                ids.iter()
                    .copied()
                    .filter(|id| {
                        groups
                            .get(id)
                            .copied()
                            .is_some_and(|pos| Some(pos) == sense.part_of_speech.as_deref())
                    })
                    .collect(),
            );
        }
    }
}

pub(super) fn dedicated_binding_issues(
    forms: &DraftFormsStepContentV3,
    senses: &[NextSense],
    intent: StepSaveIntent,
) -> Vec<DraftValidationIssue> {
    crate::lexicon::v3_contract::validate_form_group_bindings(
        forms,
        senses.iter().map(|sense| {
            let pos_id = forms
                .pos
                .iter()
                .find(|pos| Some(pos.pos.as_str()) == sense.part_of_speech.as_deref())
                .map(|pos| pos.pos_id);
            (
                pos_id,
                sense.id,
                sense.form_group_ids.as_deref().unwrap_or_default(),
            )
        }),
        intent,
    )
}

pub(super) fn validate(
    editor: &SharedFormsStepContentV3,
    senses: &[NextSense],
    ids: &mut HashSet<Uuid>,
) -> Result<(), AppError> {
    let forms = editor
        .clone()
        .resolve()
        .map_err(|error| error.into_app_error())?;
    let mut issues = crate::lexicon::v3_contract::validate_forms(&forms, StepSaveIntent::Save);
    issues.extend(dedicated_binding_issues(
        &forms,
        senses,
        StepSaveIntent::Save,
    ));
    if !issues.is_empty() {
        return Err(crate::lexicon::v3_contract::contract_validation_error(
            &issues,
        ));
    }
    for (id, _, _) in nodes(editor) {
        language::identity(ids, id)?;
    }
    Ok(())
}

fn nodes(editor: &SharedFormsStepContentV3) -> Vec<(Uuid, &'static str, Option<Uuid>)> {
    let mut nodes = Vec::new();
    for content in &editor.contents {
        nodes.push((content.id, "content", None));
        for (_, variant) in content.regional_variants.variants() {
            nodes.push((variant.id, "content_variant", Some(content.id)));
            for pronunciation in &variant.pronunciations {
                nodes.push((pronunciation.id, "content_pronunciation", Some(variant.id)));
            }
        }
    }
    for pos in &editor.pos {
        nodes.push((pos.pos_id, "pos", None));
        for group in &pos.form_groups {
            nodes.push((group.id, "group", Some(pos.pos_id)));
            for member in &group.members {
                nodes.push((member.id, "membership", Some(group.id)));
            }
        }
        for form in &pos.forms {
            nodes.push((form.id, "form", Some(pos.pos_id)));
            for (_, variant) in form.regional_bindings.variants() {
                nodes.push((variant.id, "variant", Some(form.id)));
                for pronunciation in &variant.pronunciations {
                    nodes.push((pronunciation.id, "pronunciation", Some(variant.id)));
                }
            }
        }
    }
    nodes
}

/// Only new bindings inherit the catalog. A legacy write may omit all settings.
pub(super) async fn prepare_question_eligibility(
    conn: &mut PgConnection,
    draft: &mut NextDraft,
    previous: &NextDraft,
) -> Result<(), AppError> {
    let saved_ids: HashSet<_> = previous
        .form_editor
        .iter()
        .flat_map(|e| &e.pos)
        .flat_map(|p| &p.forms)
        .map(|f| f.id)
        .collect();
    let saved_disabled: HashSet<_> = previous
        .form_question_eligibility
        .iter()
        .filter(|setting| !setting.eligible)
        .map(|setting| setting.form_id)
        .collect();
    let mut submitted = std::collections::HashMap::new();
    for setting in std::mem::take(&mut draft.form_question_eligibility) {
        if submitted
            .insert(setting.form_id, setting.eligible)
            .is_some()
        {
            return Err(language::invalid());
        }
    }
    let mut pending = Vec::new();
    let mut disabled_ids = Vec::new();
    for form in draft
        .form_editor
        .iter()
        .flat_map(|e| &e.pos)
        .flat_map(|p| &p.forms)
    {
        match submitted.remove(&form.id) {
            Some(false) => disabled_ids.push(form.id),
            Some(true) => {}
            None if saved_disabled.contains(&form.id) => disabled_ids.push(form.id),
            None if !saved_ids.contains(&form.id) => pending.push((form.id, &form.form_type)),
            None => {}
        }
    }
    if !submitted.is_empty() {
        return Err(language::invalid());
    }
    if !pending.is_empty() {
        let disabled: HashSet<String> = sqlx::query_scalar(
            "SELECT code FROM catalog.form_types WHERE NOT default_question_eligible",
        )
        .fetch_all(conn)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .collect();
        disabled_ids.extend(
            pending
                .into_iter()
                .filter(|(_, kind)| disabled.contains(*kind))
                .map(|(id, _)| id),
        );
    }
    disabled_ids.sort_unstable();
    draft.form_question_eligibility = disabled_ids
        .into_iter()
        .map(|form_id| NextFormQuestionEligibility {
            form_id,
            eligible: false,
        })
        .collect();
    Ok(())
}

pub(super) fn projection(draft: &NextDraft) -> Result<Vec<NextForm>, AppError> {
    let mut rows = draft.forms.clone();
    if let Some(editor) = &draft.form_editor {
        for content in &editor.contents {
            for (region, variant) in content.regional_variants.variants() {
                if !variant.spelling.trim().is_empty() {
                    rows.push(NextForm {
                        id: variant.id,
                        locale: match region {
                            "uk" => "en-GB",
                            "us" => "en-US",
                            _ => "en",
                        }
                        .into(),
                        text: variant.spelling.clone(),
                    });
                }
            }
        }
    }
    let mut ids = HashSet::new();
    for row in &rows {
        language::identity(&mut ids, row.id)?;
    }
    Ok(rows)
}

async fn claim_editor_nodes(
    conn: &mut PgConnection,
    entry: Uuid,
    nodes: &[(Uuid, &str, Option<Uuid>)],
) -> Result<(), AppError> {
    if nodes.is_empty() {
        return Ok(());
    }
    let mut ids = Vec::with_capacity(nodes.len());
    let mut roles = Vec::with_capacity(nodes.len());
    let mut parents = Vec::with_capacity(nodes.len());
    for &(id, role, parent) in nodes {
        if id.is_nil() {
            return Err(language::invalid());
        }
        ids.push(id);
        roles.push(role);
        parents.push(parent);
    }
    let grammar_claimed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM lexicon_next.nodes WHERE id=ANY($1) AND kind IN ('grammar','grammar_en','grammar_en_gb','grammar_en_us'))")
        .bind(&ids).fetch_one(&mut *conn).await.map_err(AppError::internal)?;
    if grammar_claimed {
        return Err(AppError::conflict(
            ErrorCode::StableNodeIdChanged,
            None,
            "forms identity already belongs to grammar",
        ));
    }
    sqlx::query(
        "INSERT INTO lexicon_next.form_editor_nodes(id,entry_id,role,parent_id)
         SELECT id,$1,role,parent_id FROM unnest($2::uuid[], $3::text[], $4::uuid[])
            AS desired(id,role,parent_id)
         ORDER BY id ON CONFLICT (id) DO NOTHING",
    )
    .bind(entry)
    .bind(&ids)
    .bind(&roles)
    .bind(&parents)
    .execute(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    // Use a fresh statement snapshot after waiting for any concurrent claimant.
    let mismatch: bool = sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT FROM unnest($2::uuid[], $3::text[], $4::uuid[]) AS desired(id,role,parent_id)
           LEFT JOIN lexicon_next.form_editor_nodes saved ON saved.id=desired.id
           WHERE saved.entry_id IS DISTINCT FROM $1 OR saved.role IS DISTINCT FROM desired.role
              OR saved.parent_id IS DISTINCT FROM desired.parent_id
         )",
    )
    .bind(entry)
    .bind(&ids)
    .bind(&roles)
    .bind(&parents)
    .fetch_one(conn)
    .await
    .map_err(AppError::internal)?;
    if mismatch {
        return Err(AppError::conflict(
            ErrorCode::StableNodeIdChanged,
            None,
            "form editor node identity changed",
        ));
    }
    Ok(())
}

pub(super) async fn persist(
    conn: &mut PgConnection,
    entry: Uuid,
    draft: &NextDraft,
    previous: &NextDraft,
) -> Result<(), AppError> {
    let Some(editor) = &draft.form_editor else {
        return Ok(());
    };
    let resolved = editor
        .clone()
        .resolve()
        .map_err(|error| error.into_app_error())?;
    let previous = previous
        .form_editor
        .as_ref()
        .and_then(|editor| editor.clone().resolve().ok());
    crate::speech::generated::validate_draft_form_bindings(
        conn,
        entry,
        &resolved,
        previous.as_ref(),
    )
    .await?;
    claim_editor_nodes(conn, entry, &nodes(editor)).await
}
