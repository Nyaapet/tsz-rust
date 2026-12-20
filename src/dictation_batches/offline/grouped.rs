use super::*;

pub(super) const GROUPED_POLICY: &str = "zipformer_whisper_dictation_group_v2";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupedManifest {
    policy: String,
    zipformer_model_sha256: String,
    whisper_model_sha256: String,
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
    decide: bool,
    recording: Clip,
}

fn matches(sentence: &str, zipformer: &str, whisper: &str) -> bool {
    let words = dictation_tokens(sentence);
    !words.is_empty()
        && [sentence, zipformer, whisper]
            .into_iter()
            .all(dictation_supported_text)
        && dictation_tokens(zipformer) == words
        && dictation_tokens(whisper) == words
}

fn process_manifest(
    input: &[u8],
    scope: &DictationBulkScope,
    pilot: Option<Uuid>,
) -> anyhow::Result<GroupedManifest> {
    let manifest: GroupedManifest = serde_json::from_slice(input)
        .map_err(|_| anyhow::anyhow!("invalid grouped offline review evidence format"))?;
    anyhow::ensure!(
        manifest.policy == GROUPED_POLICY
            && valid_digest(&manifest.zipformer_model_sha256)
            && valid_digest(&manifest.whisper_model_sha256)
            && manifest.zipformer_model_sha256 != manifest.whisper_model_sha256
            && (1..=512).contains(&manifest.entries.len()),
        "invalid grouped offline review policy or evidence size"
    );
    let mut groups = HashSet::new();
    let mut recordings = HashSet::new();
    let mut assets = HashSet::new();
    let mut targets = 0usize;
    for group in &manifest.entries {
        anyhow::ensure!(
            ![group.batch_id, group.entry_id, group.authorization_id]
                .iter()
                .any(Uuid::is_nil)
                && groups.insert((group.batch_id, group.entry_id))
                && (scope.batch_ids.contains(&group.batch_id) || pilot == Some(group.batch_id))
                && (1..=64).contains(&group.tracks.len())
                && group.tracks.iter().any(|e| e.decide),
            "invalid, duplicate, or unauthorized grouped offline review word"
        );
        for Evidence { decide, recording } in &group.tracks {
            anyhow::ensure!(
                !recording.id.is_nil()
                    && !recording.asset_id.is_nil()
                    && valid_digest(&recording.sha256)
                    && recordings.insert(recording.id)
                    && assets.insert(recording.asset_id)
                    && [&recording.zipformer, &recording.whisper]
                        .iter()
                        .all(|text| text.len() <= 4000),
                "invalid or duplicate grouped offline review audio evidence"
            );
            targets += usize::from(*decide);
        }
    }
    anyhow::ensure!(targets <= 512, "too many grouped offline review targets");
    Ok(manifest)
}

impl Group {
    fn targets(&self) -> impl Iterator<Item = &Evidence> {
        self.tracks.iter().filter(|e| e.decide)
    }

    fn receipt(&self, clip: &Clip, outcome: &'static str) -> Receipt {
        Receipt {
            batch_id: self.batch_id,
            entry_id: self.entry_id,
            target: clip.id,
            outcome,
        }
    }

    fn receipts(&self, outcome: &'static str) -> Vec<Receipt> {
        self.targets()
            .map(|e| self.receipt(&e.recording, outcome))
            .collect()
    }
}

async fn decide_group(
    tx: &mut Tx<'_>,
    group: &Group,
    manifest: &GroupedManifest,
    manifest_sha: &str,
    apply: bool,
) -> Result<Vec<Receipt>> {
    let prior: HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT detail->>'target' FROM dictation_batch_events
         WHERE batch_id=$1 AND kind=$2 AND detail->>'entry'=$3",
    )
    .bind(group.batch_id)
    .bind(RESULT_EVENT)
    .bind(group.entry_id.to_string())
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .into_iter()
    .collect();
    if group
        .targets()
        .any(|e| prior.contains(&e.recording.id.to_string()))
    {
        return Ok(group
            .targets()
            .map(|e| {
                group.receipt(
                    &e.recording,
                    if prior.contains(&e.recording.id.to_string()) {
                        "already_recorded"
                    } else {
                        "review_group_changed"
                    },
                )
            })
            .collect());
    }

    let current_tracks = load_tracks(tx, group.batch_id, group.entry_id).await?;
    let by_id: BTreeMap<_, _> = current_tracks.iter().map(|item| (item.id, item)).collect();
    if by_id.len() != group.tracks.len()
        || group.tracks.iter().any(|e| {
            !by_id
                .get(&e.recording.id)
                .is_some_and(|r| same_audio(&e.recording, r))
        })
    {
        return Ok(group.receipts("original_tracks_changed"));
    }
    let current = current_publication(tx, group.entry_id).await?;
    let existing_status_changed = group.tracks.iter().any(|e| {
        let track = by_id[&e.recording.id];
        track.publication_id.is_some()
            || if e.decide {
                track.accepted.is_some()
            } else {
                track.accepted != Some(true) || track.error.is_some()
            }
    });
    let publication_changed = current_tracks.iter().any(|r| {
        r.candidate.entry_id != group.entry_id || current != Some(r.candidate.publication_id)
    });
    let transcript_matches: BTreeMap<_, _> = group
        .tracks
        .iter()
        .map(|e| {
            let clip = &e.recording;
            (
                clip.id,
                matches(
                    &by_id[&clip.id].candidate.sentence,
                    &clip.zipformer,
                    &clip.whisper,
                ),
            )
        })
        .collect();
    let all_match = transcript_matches.values().all(|m| *m);
    let mut receipts = Vec::new();
    for e in group.targets() {
        let clip = &e.recording;
        let track = by_id[&clip.id];
        if track.accepted.is_some() || track.publication_id.is_some() {
            receipts.push(group.receipt(clip, "already_decided"));
            continue;
        }
        let reason = if publication_changed {
            Some((
                "original_publication_changed",
                "离线验收时词条当前发布已变化",
            ))
        } else if existing_status_changed {
            Some((
                "original_review_state_changed",
                "同词条的其他原录音审核状态已变化",
            ))
        } else if !transcript_matches[&clip.id] {
            Some(("transcripts_disagree", "该原录音的双模型转写未全部匹配原句"))
        } else if !all_match {
            Some((
                "other_transcripts_disagree",
                "同词条其他原录音的双模型转写未全部匹配原句",
            ))
        } else {
            None
        };
        if apply {
            set_machine_decision(tx, group.batch_id, clip, reason.map(|r| r.1)).await?;
            event(
                tx,
                group.batch_id,
                RESULT_EVENT,
                json!({
                    "policy": GROUPED_POLICY, "entry": group.entry_id, "target": clip.id,
                    "authorization": group.authorization_id, "manifest_sha256": manifest_sha,
                    "zipformer_model_sha256": manifest.zipformer_model_sha256,
                    "whisper_model_sha256": manifest.whisper_model_sha256,
                    "target_evidence": clip, "group_evidence": group.tracks,
                    "passed": reason.is_none(), "reason": reason.map(|r| r.0),
                }),
            )
            .await?;
        }
        receipts.push(group.receipt(
            clip,
            reason.map(|r| r.0).unwrap_or(if apply {
                "queued_for_publication"
            } else {
                "would_queue"
            }),
        ));
    }
    Ok(receipts)
}

pub(super) async fn stage_grouped(
    pool: &PgPool,
    scope: &DictationBulkScope,
    pilot: Option<Uuid>,
    input: &[u8],
    manifest_sha: &str,
    apply: bool,
) -> anyhow::Result<Vec<Receipt>> {
    let manifest = process_manifest(input, scope, pilot)?;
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
    fn dictation_offline_group_checks_each_track_against_its_own_sentence() {
        assert!(matches(
            "Meet at the centre.",
            "MEET AT THE CENTRE",
            "Meet at the centre."
        ));
        assert!(matches(
            "Meet at the center.",
            "MEET AT THE CENTER",
            "Meet at the center."
        ));
        assert!(!matches(
            "Meet at the center.",
            "MEET AT THE CENTRE",
            "Meet at the center."
        ));
        assert!(!matches("Meet at the center.", "MEET AT THE CENTER", ""));
    }
}
