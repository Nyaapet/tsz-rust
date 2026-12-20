use super::*;

pub(super) const RECHECK_POLICY: &str = "parakeet_whisper_turbo_dictation_recheck_v3";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecheckManifest {
    policy: String,
    parakeet_model_sha256: String,
    whisper_turbo_model_sha256: String,
    entries: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    batch_id: Uuid,
    authorization_id: Uuid,
    entry_id: Uuid,
    tracks: Vec<Evidence>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    id: Uuid,
    asset_id: Uuid,
    sha256: String,
    parakeet: String,
    whisper_turbo: String,
    previous_result_id: Option<i64>,
}

impl Group {
    fn targets(&self) -> impl Iterator<Item = &Evidence> {
        self.tracks
            .iter()
            .filter(|clip| clip.previous_result_id.is_some())
    }

    fn receipt(&self, clip: &Evidence, outcome: &'static str) -> Receipt {
        Receipt {
            batch_id: self.batch_id,
            entry_id: self.entry_id,
            target: clip.id,
            outcome,
        }
    }

    fn receipts(&self, outcome: &'static str) -> Vec<Receipt> {
        self.targets()
            .map(|clip| self.receipt(clip, outcome))
            .collect()
    }
}

fn matches(sentence: &str, models: [&str; 2]) -> bool {
    let words = dictation_tokens(sentence);
    !words.is_empty()
        && dictation_supported_text(sentence)
        && models
            .into_iter()
            .all(|text| dictation_supported_text(text) && dictation_tokens(text) == words)
}

fn classification(
    sentence: &str,
    models: [&str; 2],
    group_matches: bool,
    prior_matches: bool,
) -> &'static str {
    if group_matches {
        if prior_matches {
            "linked_group_recovered"
        } else {
            "recognition_false_negative"
        }
    } else if matches(sentence, models) {
        "linked_group_unregistered"
    } else if models.iter().any(|text| text.trim().is_empty()) {
        "transcription_unavailable"
    } else {
        let first = dictation_tokens(models[0]);
        if models.into_iter().all(dictation_supported_text)
            && !first.is_empty()
            && first == dictation_tokens(models[1])
            && first != dictation_tokens(sentence)
        {
            "suspected_misread"
        } else {
            "decoder_disagreement"
        }
    }
}

fn parse(
    input: &[u8],
    scope: &DictationBulkScope,
    pilot: Option<Uuid>,
) -> anyhow::Result<RecheckManifest> {
    let manifest: RecheckManifest = serde_json::from_slice(input)
        .map_err(|_| anyhow::anyhow!("invalid offline recheck evidence format"))?;
    anyhow::ensure!(
        manifest.policy == RECHECK_POLICY
            && valid_digest(&manifest.parakeet_model_sha256)
            && valid_digest(&manifest.whisper_turbo_model_sha256)
            && manifest.parakeet_model_sha256 != manifest.whisper_turbo_model_sha256
            && (1..=512).contains(&manifest.entries.len()),
        "invalid offline recheck policy or evidence size"
    );
    let mut groups = HashSet::new();
    let mut recordings = HashSet::new();
    let mut assets = HashSet::new();
    let mut prior_events = HashSet::new();
    for group in &manifest.entries {
        anyhow::ensure!(
            ![group.batch_id, group.entry_id, group.authorization_id]
                .iter()
                .any(Uuid::is_nil)
                && groups.insert((group.batch_id, group.entry_id))
                && (scope.batch_ids.contains(&group.batch_id) || pilot == Some(group.batch_id))
                && (1..=64).contains(&group.tracks.len())
                && group.targets().next().is_some(),
            "invalid, duplicate, or unauthorized offline recheck word"
        );
        for clip in &group.tracks {
            anyhow::ensure!(
                !clip.id.is_nil()
                    && !clip.asset_id.is_nil()
                    && valid_digest(&clip.sha256)
                    && recordings.insert(clip.id)
                    && assets.insert(clip.asset_id)
                    && [&clip.parakeet, &clip.whisper_turbo]
                        .iter()
                        .all(|text| text.len() <= 4000)
                    && clip
                        .previous_result_id
                        .is_none_or(|id| id > 0 && prior_events.insert(id)),
                "invalid or duplicate offline recheck audio evidence"
            );
        }
    }
    anyhow::ensure!(
        prior_events.len() <= 512,
        "too many offline recheck targets"
    );
    Ok(manifest)
}

/// Require the precise prior automatic failed decision, and refuse to override
/// later control decisions or a different recording/version.
async fn previous_transcripts(
    tx: &mut Tx<'_>,
    group: &Group,
    clip: &Evidence,
) -> Result<Option<(String, String)>> {
    if let Some(previous) = clip.previous_result_id {
        sqlx::query_as(
            "SELECT e.detail#>>'{target_evidence,zipformer}',e.detail#>>'{target_evidence,whisper}'
             FROM dictation_batch_events e WHERE e.id=$1 AND e.batch_id=$2 AND e.kind=$3
               AND e.detail->>'target'=$4 AND e.detail->>'entry'=$5 AND e.detail->>'authorization'=$6
               AND e.detail->>'passed'='false'
               AND e.detail->>'policy' IN ('zipformer_whisper_dictation_v1','zipformer_whisper_dictation_group_v2')
               AND e.detail#>>'{target_evidence,asset_id}'=$7 AND e.detail#>>'{target_evidence,sha256}'=$8
               AND NOT EXISTS (
                 SELECT FROM dictation_batch_events newer
                 WHERE newer.batch_id=e.batch_id AND newer.id>e.id
                   AND ((newer.kind='reviewed' AND newer.detail @> jsonb_build_array(jsonb_build_object('item_id',$4::text)))
                     OR (newer.kind IN ($3,'offline_publication_rejected') AND newer.detail->>'target'=$4))
               )",
        )
        .bind(previous)
        .bind(group.batch_id)
        .bind(RESULT_EVENT)
        .bind(clip.id.to_string())
        .bind(group.entry_id.to_string())
        .bind(group.authorization_id.to_string())
        .bind(clip.asset_id.to_string())
        .bind(&clip.sha256)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)
    } else {
        Ok(None)
    }
}

fn matching_recording(track: &Track, clip: &Evidence) -> bool {
    track.pinned
        && track.asset_id == Some(clip.asset_id)
        && track.sha256.as_deref() == Some(&clip.sha256)
}

async fn decide_group(
    tx: &mut Tx<'_>,
    group: &Group,
    manifest: &RecheckManifest,
    manifest_sha: &str,
    apply: bool,
) -> Result<Vec<Receipt>> {
    let prior: HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT detail->>'target' FROM dictation_batch_events WHERE batch_id=$1 AND kind=$2
         AND detail->>'entry'=$3 AND detail->>'policy'=$4",
    )
    .bind(group.batch_id)
    .bind(RESULT_EVENT)
    .bind(group.entry_id.to_string())
    .bind(RECHECK_POLICY)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .into_iter()
    .collect();
    if group
        .targets()
        .any(|clip| prior.contains(&clip.id.to_string()))
    {
        return Ok(group
            .targets()
            .map(|clip| {
                group.receipt(
                    clip,
                    if prior.contains(&clip.id.to_string()) {
                        "already_rechecked"
                    } else {
                        "recheck_group_changed"
                    },
                )
            })
            .collect());
    }

    let tracks = load_tracks(tx, group.batch_id, group.entry_id).await?;
    let by_id: BTreeMap<_, _> = tracks.iter().map(|track| (track.id, track)).collect();
    if by_id.len() != group.tracks.len()
        || group.tracks.iter().any(|clip| {
            !by_id
                .get(&clip.id)
                .is_some_and(|track| matching_recording(track, clip))
        })
    {
        return Ok(group.receipts("original_tracks_changed"));
    }
    let current = current_publication(tx, group.entry_id).await?;
    if group.tracks.iter().any(|clip| {
        let track = by_id[&clip.id];
        current != Some(track.candidate.publication_id)
            || track.candidate.entry_id != group.entry_id
            || track.publication_id.is_some()
            || if clip.previous_result_id.is_some() {
                track.accepted != Some(false)
            } else {
                track.accepted != Some(true) || track.error.is_some()
            }
    }) {
        return Ok(group.receipts("original_review_state_changed"));
    }

    let mut old_transcripts = BTreeMap::new();
    for clip in group.targets() {
        let Some(original) = previous_transcripts(tx, group, clip).await? else {
            return Ok(group.receipts("prior_automatic_result_changed"));
        };
        old_transcripts.insert(clip.id, original);
    }
    let group_passes = group.tracks.iter().all(|clip| {
        matches(
            &by_id[&clip.id].candidate.sentence,
            [&clip.parakeet, &clip.whisper_turbo],
        )
    });
    let mut receipts = Vec::new();
    for clip in group.targets() {
        let expected = &by_id[&clip.id].candidate.sentence;
        let (old_first, old_second) = &old_transcripts[&clip.id];
        let cause = classification(
            expected,
            [&clip.parakeet, &clip.whisper_turbo],
            group_passes,
            matches(expected, [old_first, old_second]),
        );
        if apply {
            let explanation = if group_passes {
                None
            } else {
                Some(match cause {
                    "suspected_misread" => "两套复核转写同向偏离原句，疑似读错",
                    "linked_group_unregistered" => "本段匹配原句，同词条另有录音未通过",
                    "transcription_unavailable" => "至少一套复核转写无有效结果",
                    _ => "两套复核转写证据不一致",
                })
            };
            let changed = sqlx::query(
                "UPDATE dictation_batch_items SET accepted=$5,error=$6
                 WHERE batch_id=$1 AND id=$2 AND asset_id=$3 AND sha256=$4
                   AND publication_id IS NULL AND accepted IS FALSE",
            )
            .bind(group.batch_id)
            .bind(clip.id)
            .bind(clip.asset_id)
            .bind(&clip.sha256)
            .bind(group_passes)
            .bind(explanation)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
            if changed.rows_affected() != 1 {
                return Err(conflict("复核期间原录音状态已变化"));
            }
            event(tx, group.batch_id, RESULT_EVENT, json!({
                "policy":RECHECK_POLICY,"entry":group.entry_id,"target":clip.id,
                "authorization":group.authorization_id,"manifest_sha256":manifest_sha,
                "prior_result_id":clip.previous_result_id,"parakeet_model_sha256":manifest.parakeet_model_sha256,
                "whisper_turbo_model_sha256":manifest.whisper_turbo_model_sha256,
                "target_evidence":clip,"group_evidence":group.tracks,
                "passed":group_passes,"classification":cause,
                "reason":(!group_passes).then_some(cause),
            })).await?;
        }
        receipts.push(group.receipt(
            clip,
            if group_passes {
                if apply {
                    "queued_for_publication"
                } else {
                    "would_queue"
                }
            } else {
                cause
            },
        ));
    }
    Ok(receipts)
}

pub(super) async fn stage_recheck(
    pool: &PgPool,
    scope: &DictationBulkScope,
    pilot: Option<Uuid>,
    input: &[u8],
    manifest_sha: &str,
    apply: bool,
) -> anyhow::Result<Vec<Receipt>> {
    let manifest = parse(input, scope, pilot)?;
    let mut batches: BTreeMap<Uuid, Vec<&Group>> = BTreeMap::new();
    for group in &manifest.entries {
        batches.entry(group.batch_id).or_default().push(group);
    }
    let mut receipts = Vec::new();
    for (batch, groups) in batches {
        let mut tx = pool.begin().await.map_err(AppError::internal)?;
        let grant = lock_authorized_batch(&mut tx, batch, pilot == Some(batch)).await?;
        for group in groups {
            if grant == Some(group.authorization_id) {
                receipts
                    .extend(decide_group(&mut tx, group, &manifest, manifest_sha, apply).await?);
            } else {
                receipts.extend(group.receipts("batch_unavailable"));
            }
        }
        tx.commit().await.map_err(AppError::internal)?;
    }
    Ok(receipts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_offline_recheck_distinguishes_original_and_group_disagreement() {
        let sentence = "Read the report.";
        let exact = ["READ THE REPORT", "Read the report."];
        assert_eq!(
            classification(sentence, exact, true, false),
            "recognition_false_negative"
        );
        assert_eq!(
            classification(sentence, exact, true, true),
            "linked_group_recovered"
        );
        assert_eq!(
            classification(sentence, exact, false, true),
            "linked_group_unregistered"
        );
        assert_eq!(
            classification(
                sentence,
                ["Read the reports", "READ THE REPORTS."],
                false,
                false
            ),
            "suspected_misread"
        );
        assert_eq!(
            classification(
                sentence,
                ["Read the report", "Read the reports"],
                false,
                false
            ),
            "decoder_disagreement"
        );
    }
}
