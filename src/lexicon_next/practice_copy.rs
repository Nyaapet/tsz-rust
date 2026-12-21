//! Copy a revision-pinned, unpublished word. Identity and audio receipts are
//! never shared with the original. The normal save pipeline validates the copy.
use super::{
    dialect_pairs::{self, NextDialectChange},
    model::{NextDraft, NextEntryKind, SaveNextDraft},
    repository,
    save_timing::SaveTiming,
    sentence_drafts,
    sentence_model::{NextSentenceDraftChange, NextSentenceTarget},
};
use crate::{
    admin::{AdminAuth, permissions},
    api::ApiJson,
    error::{AppError, ErrorCode},
    state::AppState,
    test_resources,
};
use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CopyPracticeDraft {
    entry_id: Uuid,
    revision: i64,
    lifecycle_revision: i64,
    sentence_revisions: BTreeMap<Uuid, i64>,
}

#[derive(Serialize, ToSchema)]
pub struct PracticeDraftCopy {
    id: Uuid,
}

fn conflict() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "原稿、例句版本或批次归属已变化，请核对后重试",
    )
}

// The three schemas share nested editor nodes. Allocate the entire identity
// graph before rewriting forward references. External taxonomy and voice
// configuration IDs are references, not editor node declarations.
fn allocate(value: &mut Value, ids: &mut BTreeMap<Uuid, Uuid>) {
    match value {
        Value::Array(items) => {
            for item in items {
                allocate(item, ids)
            }
        }
        Value::Object(fields) => {
            fields.remove("audio_assets");
            fields.remove("audio_asset_id");
            for (key, child) in fields {
                if matches!(key.as_str(), "id" | "pos_id")
                    && let Some(old) = child.as_str().and_then(|s| s.parse().ok())
                {
                    ids.entry(old).or_insert_with(Uuid::now_v7);
                }
                allocate(child, ids);
            }
        }
        _ => {}
    }
}

fn remap(value: &mut Value, ids: &BTreeMap<Uuid, Uuid>) {
    match value {
        Value::Array(items) => {
            for item in items {
                remap(item, ids)
            }
        }
        Value::Object(fields) => {
            for (name, child) in fields {
                if matches!(child, Value::Object(_) | Value::Array(_))
                    || name == "id"
                    || name.ends_with("_id")
                {
                    remap(child, ids);
                }
            }
        }
        Value::String(text) => {
            if let Ok(old) = text.parse::<Uuid>()
                && let Some(new) = ids.get(&old)
            {
                *text = new.to_string();
            }
        }
        _ => {}
    }
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/test-resources/copy-draft",tag="admin-lexicon-next-test-fixtures",
    security(("bearer_auth"=[])),params(("X-TSZ-Test-Run"=String,Header)),
    request_body=CopyPracticeDraft,responses((status=200,body=PracticeDraftCopy),(status=400),(status=401),(status=403),(status=404),(status=409),(status=422)))]
pub async fn copy_draft(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(input): ApiJson<CopyPracticeDraft>,
) -> Result<Json<PracticeDraftCopy>, AppError> {
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let run = run
        .filter(|_| state.test_resource_purge_enabled)
        .ok_or_else(|| AppError::forbidden(ErrorCode::Forbidden, "仅限已启用回收的专用测试批次"))?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    crate::lexicon::rich_text_repair::lock_transaction(&mut tx)
        .await
        .map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.create").await?;
    repository::lock_list_writers(&mut tx).await?;
    test_resources::lock_run(&mut tx, auth.subject, &run).await?;
    let access = permissions::lock(&mut tx, auth.subject).await?;
    for key in [
        "words.access",
        "words.edit",
        "sentences.access",
        "sentences.create",
    ] {
        access.require(key)?;
    }
    // A practice run is exclusively composed of these copies. Do not
    // silently reclassify an earlier, independent fixture as private.
    let full: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM private_practice.grants WHERE run_id=$1)
        OR EXISTS(SELECT FROM lexicon_next.test_resource_entries t WHERE t.run_id=$1
            AND NOT EXISTS (SELECT FROM private_practice.copies c WHERE c.entry_id=t.entry_id))
        OR (SELECT count(*) FROM lexicon_next.test_resource_entries WHERE run_id=$1)>=100",
    )
    .bind(&run)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let source = input.entry_id;
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM lexicon_next.entries e
         WHERE e.id=$1 AND e.revision=$2 AND e.lifecycle_revision=$3 AND e.status='draft'
         AND NOT EXISTS(SELECT FROM lexicon_next.test_resource_entries WHERE entry_id=e.id)
         AND NOT EXISTS(SELECT FROM lexicon_next.publications WHERE entry_id=e.id))",
    )
    .bind(source)
    .bind(input.revision)
    .bind(input.lifecycle_revision)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if !valid {
        return Err(conflict());
    }
    let original = repository::get_on(&mut tx, source).await?;
    if original.target_language != "en"
        || original.medium_locale.as_deref() != Some("zh-Hans")
        || original.kind != NextEntryKind::Word
    {
        return Err(super::language::invalid());
    }
    sentence_drafts::lock_resources(&mut tx, &original.draft).await?;
    let sentences = sentence_drafts::resources(&mut tx, &original.draft).await?;
    if sentences.len() != input.sentence_revisions.len()
        || sentences
            .iter()
            .any(|s| input.sentence_revisions.get(&s.id) != Some(&s.revision))
    {
        return Err(conflict());
    }
    let versions = serde_json::to_value(&input).map_err(AppError::internal)?;
    let previous:Option<(Uuid,Value)>=sqlx::query_as(
        "SELECT entry_id,source_versions FROM private_practice.copies WHERE run_id=$1 AND source_id=$2")
        .bind(&run).bind(source).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
    if let Some((id, prior)) = previous {
        if prior != versions {
            return Err(conflict());
        }
        return Ok(Json(PracticeDraftCopy { id }));
    }
    if full {
        return Err(conflict());
    }
    let pairs = dialect_pairs::project(&mut tx, source, input.revision, false).await?;
    if pairs.iter().any(|p| p.paired) {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "请先核对跨词条的方言配对",
        ));
    }
    let id = Uuid::now_v7();
    let mut ids = BTreeMap::from([(source, id)]);
    let mut changes = Vec::new();
    let mut new_sentences = Vec::new();
    for sentence in sentences {
        if test_resources::sentence_run(&mut tx, sentence.id)
            .await?
            .is_some()
        {
            return Err(conflict());
        }
        let prior:Option<(Uuid,i64)>=sqlx::query_as("SELECT sentence_id,revision FROM private_practice.sentences WHERE run_id=$1 AND source_id=$2")
            .bind(&run).bind(sentence.id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        if let Some((copy, version)) = prior {
            if version != sentence.revision {
                return Err(conflict());
            }
            ids.insert(sentence.id, copy);
            continue;
        }
        let copy = Uuid::now_v7();
        ids.insert(sentence.id, copy);
        new_sentences.push((sentence.id, sentence.revision, copy));
        for mut variant in sentence.draft.variants {
            for annotation in variant.associations.iter_mut().flatten() {
                match &mut annotation.target {
                    NextSentenceTarget::Linked {
                        target_entry_id,
                        target_publication_id,
                        ..
                    } if *target_entry_id == source => *target_publication_id = None,
                    NextSentenceTarget::EntryOnly {
                        target_entry_id, ..
                    } if *target_entry_id == source => {}
                    NextSentenceTarget::Pending { .. } => {}
                    _ => {
                        return Err(AppError::conflict(
                            ErrorCode::RevisionConflict,
                            None,
                            "例句关联了批次外的词条",
                        ));
                    }
                }
            }
            variant.translations.retain(|t| t.locale == "zh-Hans");
            changes.push(NextSentenceDraftChange {
                id: copy,
                expected_revision: None,
                target_locale: variant.locale.clone(),
                medium_locale: "zh-Hans".into(),
                variant,
            });
        }
    }
    let sentence_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon_next.test_resource_sentences WHERE run_id=$1",
    )
    .bind(&run)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if sentence_count as usize + new_sentences.len() > 100 {
        return Err(conflict());
    }
    let dialect_changes = pairs
        .into_iter()
        .map(|p| NextDialectChange {
            sense_id: p.sense_id,
            usage: p.usage,
            no_equivalent: p.no_equivalent,
            note: p.note,
            target: None,
            previous_target_revision: None,
        })
        .collect();
    let mut raw = serde_json::to_value(SaveNextDraft {
        expected_revision: 1,
        draft: original.draft,
        sentence_changes: changes,
        dialect_changes,
    })
    .map_err(AppError::internal)?;
    allocate(&mut raw["draft"], &mut ids);
    for change in raw["sentence_changes"].as_array_mut().into_iter().flatten() {
        allocate(&mut change["variant"], &mut ids);
    }
    remap(&mut raw, &ids);
    let mut save: SaveNextDraft = serde_json::from_value(raw).map_err(AppError::internal)?;
    let empty = NextDraft {
        schema_version: 1,
        headword: save.draft.headword.clone(),
        forms: vec![],
        senses: vec![],
        form_editor: None,
        grammar_structures: None,
        sense_groups: None,
        form_question_eligibility: vec![],
    };
    sqlx::query("INSERT INTO lexicon_next.entries(id,target_language,medium_locale,kind,headword,owner_id,revision) VALUES($1,'en','zh-Hans','word',$2,$3,1)")
        .bind(id).bind(&empty.headword).bind(auth.subject).execute(&mut *tx).await.map_err(AppError::internal)?;
    test_resources::register_entry(&mut tx, &run, auth.subject, id).await?;
    sqlx::query("INSERT INTO private_practice.copies(run_id,source_id,source_versions,entry_id) VALUES($1,$2,$3,$4)")
        .bind(&run).bind(source).bind(versions).bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
    repository::snapshot(&mut tx, id, 1, auth.subject, &empty, &[]).await?;
    let mut timing = SaveTiming::new(save.draft.senses.len());
    let options = || repository::SaveOptions {
        capabilities: repository::SaveCapabilities {
            pre_a1: true,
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
            sentences: true,
        },
        assistant: None,
    };
    // Linked examples validate against persisted node identities. Stage the
    // word graph before those examples, inside the same transaction.
    if sentence_drafts::has_associations(&save.sentence_changes) {
        let mut draft = save.draft.clone();
        for sense in &mut draft.senses {
            sense.sentence_ids = None;
        }
        let initial = SaveNextDraft {
            expected_revision: 1,
            draft,
            sentence_changes: vec![],
            dialect_changes: vec![],
        };
        let staged = repository::save_in_tx(
            &mut tx,
            &auth,
            id,
            initial,
            Some(&run),
            &mut timing,
            options(),
        )
        .await?;
        save.expected_revision = staged.revision;
    }
    repository::save_in_tx(&mut tx, &auth, id, save, Some(&run), &mut timing, options()).await?;
    for (old, revision, new) in new_sentences {
        sqlx::query("INSERT INTO private_practice.sentences(run_id,source_id,revision,sentence_id) VALUES($1,$2,$3,$4)")
            .bind(&run).bind(old).bind(revision).bind(new).execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(PracticeDraftCopy { id }))
}
pub(super) async fn is_practice_run(
    conn: &mut sqlx::PgConnection,
    run: &str,
) -> Result<bool, AppError> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM private_practice.copies WHERE run_id=$1)")
        .bind(run)
        .fetch_one(conn)
        .await
        .map_err(AppError::internal)
}

pub(super) async fn require_scope(
    state: &AppState,
    headers: &HeaderMap,
    actor: Uuid,
    ids: &[Uuid],
) -> Result<bool, AppError> {
    let runs: Vec<(String,Uuid,i64)>=sqlx::query_as(
        "SELECT r.run_id,r.actor_id,count(DISTINCT managed.id)
         FROM lexicon_next.test_resource_runs r
         JOIN (
            SELECT run_id,entry_id AS id FROM private_practice.copies WHERE entry_id=ANY($1)
            UNION ALL
            SELECT run_id,sentence_id FROM lexicon_next.test_resource_sentences s
            WHERE sentence_id=ANY($1) AND EXISTS(SELECT FROM private_practice.copies c WHERE c.run_id=s.run_id)
         ) managed ON managed.run_id=r.run_id GROUP BY r.run_id,r.actor_id")
        .bind(ids).fetch_all(&state.pool).await.map_err(AppError::internal)?;
    if runs.is_empty() {
        return Ok(false);
    }
    let (_, run) = test_resources::scoped_state(state, headers, actor, true)?;
    if !state.test_resource_purge_enabled
        || runs.len() != 1
        || runs[0].1 != actor
        || run.as_ref() != Some(&runs[0].0)
    {
        return Err(AppError::not_found("resource not found"));
    }
    if runs[0].2 != ids.len() as i64 {
        return Err(test_resources::scope_conflict());
    }
    Ok(true)
}
