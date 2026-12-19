//! Narrow internal adapter for an already-authorized dictation batch.
//! The caller owns the authorization lock, receipt and outer transaction.
use super::*;
use crate::{
    lexicon::dto::{VoiceProfileV3, VoiceSettingV3},
    lexicon_next::{
        repository, sentence_details, sentence_drafts,
        sentence_model::{NextSentence, NextSentenceVariant},
        sentences,
    },
    test_resources,
};
use axum::http::HeaderMap;
use sqlx::{Acquire, Postgres, Transaction};

pub struct Binding {
    pub sentence_id: Uuid,
    pub revision: i64,
    pub variant_id: Uuid,
    pub locale: String,
    pub text: String,
    pub voice: Value,
    pub asset_id: Uuid,
}

fn check_issues(issues: &[NextPublicationIssue], targets: &BTreeSet<Uuid>) -> Result<(), AppError> {
    if let Some(blocker) = issues
        .iter()
        .find(|issue| issue.field != "audio_assets" || !targets.contains(&issue.node_id))
    {
        return Err(conflict(&blocker.message));
    }
    Ok(())
}

fn require_empty(variant: &NextSentenceVariant) -> Result<(), AppError> {
    if variant.voice_profile.is_some()
        || !variant.audio_assets.is_empty()
        || variant.content.decoration_count() != 0
    {
        return Err(conflict("例句已有声音配置、录音或发音标注，请人工核对"));
    }
    Ok(())
}

fn bind(sentence: &mut NextSentence, binding: &Binding) -> Result<(), AppError> {
    let variant = sentence
        .draft
        .variants
        .iter_mut()
        .find(|v| v.id == binding.variant_id)
        .ok_or_else(|| conflict("找不到指定的例句变体"))?;
    if sentence.id != binding.sentence_id
        || sentence.revision != binding.revision
        || variant.locale != binding.locale
        || variant.content.text() != binding.text
    {
        return Err(conflict("例句版本、地区或原文已变化"));
    }
    require_empty(variant)?;
    let mut voice: VoiceSettingV3 =
        serde_json::from_value(binding.voice.clone()).map_err(|_| language::invalid())?;
    if !voice.enabled
        || voice.audio_asset_id.is_some()
        || binding.asset_id.is_nil()
        || voice
            .locale
            .is_none_or(|locale| locale.as_str() != variant.locale)
    {
        return Err(language::invalid());
    }
    voice.audio_asset_id = Some(binding.asset_id);
    variant.voice_profile = Some(VoiceProfileV3 {
        voices: vec![voice],
        dubbing: None,
        legacy_dubbing: None,
    });
    Ok(())
}

// Use the same legacy draft migration as publication reads, then normalize
// timestamps and serde defaults without projecting away any business fields.
fn canonical_snapshot(mut raw: Value) -> Result<Value, AppError> {
    if let Some(draft) = raw.get_mut("draft") {
        strip_legacy_creation_detection(draft);
    }
    let snapshot: NextPublicationSnapshot =
        serde_json::from_value(raw).map_err(|_| conflict("无法核对旧版发布快照，请人工复核"))?;
    serde_json::to_value(snapshot).map_err(AppError::internal)
}

struct Batch {
    state: AppState,
    actor: Uuid,
    entry: Uuid,
    publication: Uuid,
    targets: BTreeSet<Uuid>,
    headers: HeaderMap,
}

impl Batch {
    fn new(
        state: &AppState,
        actor: Uuid,
        entry: Uuid,
        publication: Uuid,
        targets: &[Uuid],
    ) -> Result<Self, AppError> {
        let unique: BTreeSet<_> = targets.iter().copied().collect();
        if unique.is_empty() || unique.contains(&Uuid::nil()) || unique.len() != targets.len() {
            return Err(language::invalid());
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-tsz-next-grammar",
            axum::http::HeaderValue::from_static("v1"),
        );
        headers.insert(
            "x-tsz-next-grammar-multi-sub-pos",
            axum::http::HeaderValue::from_static("v1"),
        );
        // This path never accepts a temporary run or a dedicated test operator.
        let (state, _) = test_resources::scoped_write(state, &headers, actor)?;
        Ok(Self {
            state,
            actor,
            entry,
            publication,
            targets: unique,
            headers,
        })
    }

    async fn locked(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        bindings: &[Binding],
    ) -> Result<Prepared, AppError> {
        let access = permissions::lock(tx, self.actor).await?;
        repository::lock_list_writers(tx).await?;
        let (revision, lifecycle) = lock_entry(tx, &access, self.entry).await?;
        test_resources::require_same_run(
            None,
            test_resources::entry_run(tx, self.entry).await?.as_deref(),
        )?;
        let frozen: Value = sqlx::query_scalar(
            "SELECT p.snapshot FROM learning_source.next_entries e
             JOIN lexicon_next.publications p ON p.id=e.current_publication_id
             JOIN lexicon_next.entries d ON d.id=e.id
             WHERE e.id=$1 AND p.id=$2 AND p.revision=$3 AND p.lifecycle_revision=$4
               AND d.medium_locale='zh-Hans'",
        )
        .bind(self.entry)
        .bind(self.publication)
        .bind(revision)
        .bind(lifecycle)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| conflict("当前发布或词条修订已变化"))?;
        // Import locks the same entry before registering materials. A new publication
        // would strand these existing materials on a no-longer-current snapshot.
        let registered:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM learning_dictation_materials WHERE publication_id=$1 AND enabled)"
        ).bind(self.publication).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
        if registered {
            return Err(conflict(
                "当前发布已有启用的听写材料，请先核对旧材料的迁移范围",
            ));
        }
        let base = NextPublicationBase {
            poll_only: true,
            base_revision: revision,
            base_lifecycle_revision: lifecycle,
        };
        let before = prepare(
            tx,
            &access,
            self.entry,
            &base,
            &self.state,
            &self.headers,
            false,
        )
        .await?;
        if let Some((_, _, message)) = before.audio.blocking_issue(self.entry) {
            return Err(conflict(message));
        }
        check_issues(&before.preview.issues, &self.targets)?;
        // Compare the complete candidate, including dependency projections,
        // and also the unfiltered drafts. Publication may discard stale tracks.
        let mut expected = before.snapshot.clone();
        let frozen = canonical_snapshot(frozen)?;
        if serde_json::to_value(&expected).map_err(AppError::internal)? != frozen {
            return Err(conflict("词条、关联例句或发布依赖存在未发布改动"));
        }
        let current = sentence_drafts::resources(tx, &expected.draft).await?;
        if serde_json::to_value(&current).map_err(AppError::internal)?
            != frozen["sentence_resources"]
        {
            return Err(conflict("关联例句与当前发布不一致"));
        }
        let mut found = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for sentence in &current {
            for variant in &sentence.draft.variants {
                if self.targets.contains(&variant.id) {
                    access.require_owned_action("sentences.edit", sentence.owner_id)?;
                    require_empty(variant)?;
                    if !found.insert(variant.id) {
                        return Err(conflict("例句变体不唯一"));
                    }
                    ids.insert(sentence.id);
                }
            }
        }
        if found != self.targets {
            return Err(conflict("目标变体未关联当前词条"));
        }
        for id in &ids {
            test_resources::require_same_run(
                None,
                test_resources::sentence_run(tx, *id).await?.as_deref(),
            )?;
        }
        let shared: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM lexicon_next.sentence_references
                WHERE sentence_id=ANY($1) AND entry_id<>$2
                UNION ALL
                SELECT FROM learning_source.next_entries e
                JOIN lexicon_next.publications p ON p.id=e.current_publication_id
                CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'sentence_resources') s
                WHERE e.id<>$2 AND (s->>'id')::uuid=ANY($1)
             )",
        )
        .bind(ids.iter().copied().collect::<Vec<_>>())
        .bind(self.entry)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if shared {
            return Err(conflict("目标例句被其他词条草稿或发布版本引用"));
        }
        if bindings.is_empty() {
            return Ok(before);
        }

        for binding in bindings {
            let sentence = expected
                .sentence_resources
                .iter_mut()
                .find(|s| s.id == binding.sentence_id)
                .ok_or_else(|| conflict("例句不属于本词条"))?;
            bind(sentence, binding)?;
        }
        for sentence in &mut expected.sentence_resources {
            if !ids.contains(&sentence.id) {
                continue;
            }
            let mut draft = sentence.draft.clone();
            for variant in &mut draft.variants {
                if self.targets.contains(&variant.id) {
                    sentence_details::normalize(variant)?;
                }
            }
            sentences::validate(sentence.id, &draft)?;
            for binding in bindings.iter().filter(|b| b.sentence_id == sentence.id) {
                sentences::prepare(
                    tx,
                    self.actor,
                    sentence.id,
                    &mut draft,
                    &binding.locale,
                    None,
                )
                .await?;
            }
            let document = serde_json::to_value(&draft).map_err(AppError::internal)?;
            if document != serde_json::to_value(&sentence.draft).map_err(AppError::internal)? {
                return Err(conflict("例句保存将改动补音范围以外的内容"));
            }
            sentence.updated_at = sqlx::query_scalar(
                "UPDATE lexicon_next.sentences SET revision=revision+1,document=$2,updated_at=clock_timestamp()
                 WHERE id=$1 AND revision=$3 RETURNING updated_at"
            ).bind(sentence.id).bind(document).bind(sentence.revision)
             .fetch_optional(&mut **tx).await.map_err(AppError::internal)?
             .ok_or_else(||conflict("例句修订已变化"))?;
            sentence.revision += 1;
        }
        let mut after = prepare(
            tx,
            &access,
            self.entry,
            &base,
            &self.state,
            &self.headers,
            false,
        )
        .await?;
        if !after.preview.can_publish
            || after.audio.blocking_issue(self.entry).is_some()
            || serde_json::to_value(&after.snapshot).map_err(AppError::internal)?
                != serde_json::to_value(&expected).map_err(AppError::internal)?
        {
            return Err(conflict("补音后发布检查未通过或快照包含额外改动"));
        }
        if !self.state.lexicon_next_sentence_publication_required
            && !review_items::required(&self.state)
        {
            after.recording_objects = sentence_publication::bound_recordings(
                tx,
                &after.snapshot.sentence_resources,
                &self.targets,
            )
            .await?;
        }
        if bindings.iter().any(|binding| {
            !after.recording_objects.iter().any(|object| {
                object.generated
                    && object.variant_id == binding.variant_id
                    && object.asset_id == binding.asset_id
            })
        }) {
            return Err(conflict("目标例句录音未就绪或与绑定不一致"));
        }
        Ok(after)
    }

    // Roll back the nested transaction before storage I/O, releasing the
    // lexicon writer lock without releasing the caller's authorization lock.
    async fn verify_objects(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        bindings: &[Binding],
    ) -> Result<Vec<RecordingObject>, AppError> {
        let mut probe = tx.begin().await.map_err(AppError::internal)?;
        let result = self.locked(&mut probe, bindings).await;
        probe.rollback().await.map_err(AppError::internal)?;
        let objects = result?.recording_objects;
        if !sentence_publication::check_objects(&self.state.object_storage, &objects)
            .await?
            .is_empty()
        {
            return Err(conflict("例句录音无法读取，请重新检查"));
        }
        Ok(objects)
    }
}

/// Poll-only publication gate. Never starts review, synthesis or publication.
pub async fn check(
    tx: &mut Transaction<'_, Postgres>,
    state: &AppState,
    actor: Uuid,
    entry: Uuid,
    publication: Uuid,
    targets: &[Uuid],
) -> Result<(), AppError> {
    Batch::new(state, actor, entry, publication, targets)?
        .verify_objects(tx, &[])
        .await?;
    Ok(())
}

/// Bind and republish one entry. The caller commits the receipt in the same transaction.
pub async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    state: &AppState,
    actor: Uuid,
    entry: Uuid,
    publication: Uuid,
    request_id: Uuid,
    bindings: &[Binding],
) -> Result<Uuid, AppError> {
    if request_id.is_nil() {
        return Err(language::invalid());
    }
    let targets = bindings.iter().map(|b| b.variant_id).collect::<Vec<_>>();
    let batch = Batch::new(state, actor, entry, publication, &targets)?;
    let objects = batch.verify_objects(tx, bindings).await?;
    let mut write = tx.begin().await.map_err(AppError::internal)?;
    let prepared = batch.locked(&mut write, bindings).await?;
    if objects != prepared.recording_objects {
        return Err(conflict("例句录音已变化，请重新检查发布"));
    }
    let input = NextPublishInput {
        request_id,
        base_revision: prepared.preview.revision,
        base_lifecycle_revision: prepared.preview.lifecycle_revision,
        preview_token: prepared.preview.preview_token.clone(),
    };
    let request = serde_json::json!({"entry_id":entry,"input":input});
    let row = persist(&mut write, state, actor, &input, request, prepared).await?;
    write.commit().await.map_err(AppError::internal)?;
    Ok(row.get("id"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preflight_allows_only_missing_audio_on_the_selected_variant() {
        let id = Uuid::now_v7();
        let targets = BTreeSet::from([id]);
        let mut issues = vec![issue(id, "audio_assets", "缺音")];
        assert!(check_issues(&issues, &targets).is_ok());
        assert!(check_issues(&issues, &BTreeSet::new()).is_err());
        issues.push(issue(Uuid::now_v7(), "audio_assets", "其他变体缺音"));
        assert!(check_issues(&issues, &targets).is_err());
        issues[1] = issue(id, "translations", "未完成译文");
        assert!(check_issues(&issues, &targets).is_err());
    }

    fn example() -> (NextSentence, [Binding; 2]) {
        let sentence_id = Uuid::now_v7();
        let bindings = ["en-GB", "en-US"].map(|locale| Binding {
            sentence_id, revision: 3, variant_id: Uuid::now_v7(), locale: locale.into(),
            text: "Meet me here.".into(),
            voice: json!({"voice_id": "voice", "version_id":Uuid::now_v7(), "version_name":"Natural", "enabled": true, "locale": locale, "rate_percent": 0}),
            asset_id: Uuid::now_v7(),
        });
        let variants = bindings.each_ref().map(|b| {
            json!({
                "id": b.variant_id, "locale": b.locale, "level":"A1",
                "content":{"version":2, "text": b.text, "annotations":[]}, "translations":[],
            })
        });
        let sentence = serde_json::from_value(json!({
            "id": sentence_id, "target_language":"en", "owner_id":Uuid::now_v7(), "revision":3,
            "updated_at":"2024-01-01T00:00:00Z", "reference_count":1,
            "draft":{"schema_version":1,"variants":variants}
        }))
        .unwrap();
        (sentence, bindings)
    }

    #[test]
    fn legacy_snapshot_dates_and_defaults_normalize_but_other_content_is_pinned() {
        let (sentence, _) = example();
        let expected = json!({
            "draft":{"schema_version":1,"headword":"meet","forms":[],"senses":[]},
            "sentence_resources":[sentence], "relation_targets":[]
        });
        let mut old = expected.clone();
        old["sentence_resources"][0]["updated_at"] = json!("2024-01-01T00:00:00+00:00");
        old["draft"]["form_question_eligibility"] = json!([]);
        assert_eq!(canonical_snapshot(old.clone()).unwrap(), expected);
        old["sentence_resources"][0]["draft"]["variants"][1]["content"]["text"] =
            json!("Meet her.");
        assert_ne!(canonical_snapshot(old).unwrap(), expected);
    }

    #[test]
    fn binds_both_accents_at_one_revision_without_overwriting_a_voice() {
        let (mut sentence, [gb, us]) = example();
        let mut expected = serde_json::to_value(&sentence).unwrap();
        bind(&mut sentence, &us).unwrap();
        bind(&mut sentence, &gb).unwrap();
        for (index, b) in [&gb, &us].into_iter().enumerate() {
            let mut voice = b.voice.clone();
            voice["audio_asset_id"] = json!(b.asset_id);
            expected["draft"]["variants"][index]["voice_profile"] = json!({"voices":[voice]});
        }
        assert_eq!(serde_json::to_value(&sentence).unwrap(), expected);
        assert!(bind(&mut sentence, &gb).is_err());
    }

    #[test]
    fn rejects_stale_source_and_mismatched_voice() {
        let (mut sentence, [mut gb, us]) = example();
        gb.revision += 1;
        assert!(bind(&mut sentence, &gb).is_err());
        gb.revision -= 1;
        gb.text.push('!');
        assert!(bind(&mut sentence, &gb).is_err());
        gb.text.pop();
        gb.voice = us.voice;
        assert!(bind(&mut sentence, &gb).is_err());
    }
}
