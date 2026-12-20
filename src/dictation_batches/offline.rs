//! Accept evidence from a trusted test-host operation. The standard worker still
//! validates the generated audio and atomically publishes and registers each word.
mod grouped;
mod recheck;

use super::*;
use crate::speech::follow_along::{dictation_supported_text, dictation_tokens};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};

pub const MAX_OFFLINE_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
const POLICY: &str = "zipformer_whisper_dictation_v1";
const RESULT_EVENT: &str = "offline_review_result";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    policy: String,
    zipformer_model_sha256: String,
    whisper_model_sha256: String,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    batch_id: Uuid,
    authorization_id: Uuid,
    entry_id: Uuid,
    target: Clip,
    peer: Clip,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    id: Uuid,
    asset_id: Uuid,
    sha256: String,
    zipformer: String,
    whisper: String,
}

#[derive(sqlx::FromRow)]
struct Batch {
    actor_id: Uuid,
    authorization_id: Option<Uuid>,
    state: DictationBatchState,
    leased: bool,
    bulk_approved: bool,
}

#[derive(sqlx::FromRow)]
struct Track {
    id: Uuid,
    #[sqlx(json)]
    candidate: DictationCandidate,
    pinned: bool,
    asset_id: Option<Uuid>,
    sha256: Option<String>,
    accepted: Option<bool>,
    publication_id: Option<Uuid>,
    error: Option<String>,
    azure_pass: Option<bool>,
}

#[derive(Serialize)]
struct Receipt {
    batch_id: Uuid,
    entry_id: Uuid,
    target: Uuid,
    outcome: &'static str,
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn transcripts_match(expected: &str, transcripts: [&str; 4]) -> bool {
    let words = dictation_tokens(expected);
    !words.is_empty()
        && dictation_supported_text(expected)
        && transcripts
            .iter()
            .all(|text| dictation_supported_text(text) && dictation_tokens(text) == words)
}

fn require_manifest_digest(input: &[u8], expected_sha: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        input.len() <= MAX_OFFLINE_MANIFEST_BYTES
            && valid_digest(expected_sha)
            && digest(input) == expected_sha,
        "offline review manifest does not match the pinned digest"
    );
    Ok(())
}

fn decode_manifest(input: &[u8]) -> anyhow::Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(input)
        .map_err(|_| anyhow::anyhow!("invalid offline review evidence format"))?;
    anyhow::ensure!(
        manifest.policy == POLICY
            && valid_digest(&manifest.zipformer_model_sha256)
            && valid_digest(&manifest.whisper_model_sha256)
            && manifest.zipformer_model_sha256 != manifest.whisper_model_sha256
            && (1..=512).contains(&manifest.entries.len()),
        "invalid offline review policy or evidence size"
    );
    let mut words = HashSet::new();
    let mut clips = HashSet::new();
    let mut assets = HashSet::new();
    for entry in &manifest.entries {
        anyhow::ensure!(
            ![entry.batch_id, entry.entry_id, entry.authorization_id]
                .iter()
                .any(Uuid::is_nil)
                && words.insert((entry.batch_id, entry.entry_id)),
            "invalid or duplicate offline review word"
        );
        for clip in [&entry.target, &entry.peer] {
            anyhow::ensure!(
                !clip.id.is_nil()
                    && !clip.asset_id.is_nil()
                    && valid_digest(&clip.sha256)
                    && clips.insert(clip.id)
                    && assets.insert(clip.asset_id)
                    && [&clip.zipformer, &clip.whisper]
                        .iter()
                        .all(|text| text.len() <= 4000),
                "invalid or duplicate offline review audio evidence"
            );
        }
    }
    Ok(manifest)
}

fn same_audio(clip: &Clip, track: &Track) -> bool {
    track.pinned
        && track.asset_id == Some(clip.asset_id)
        && track.sha256.as_deref() == Some(&clip.sha256)
}

fn pair_matches(entry: &Entry, target: &Track, peer: &Track, current: Option<Uuid>) -> bool {
    let c = &target.candidate;
    let p = &peer.candidate;
    same_audio(&entry.target, target)
        && same_audio(&entry.peer, peer)
        && c.entry_id == entry.entry_id
        && p.entry_id == entry.entry_id
        && c.sentence_id == p.sentence_id
        && c.sense_id == p.sense_id
        && c.accent != p.accent
        && c.sentence == p.sentence
        && c.answer == p.answer
        && c.publication_id == p.publication_id
        && current == Some(c.publication_id)
}

async fn load_tracks(tx: &mut Tx<'_>, batch: Uuid, entry: Uuid) -> Result<Vec<Track>> {
    sqlx::query_as(
        "SELECT i.id,i.candidate,i.pin IS NOT NULL AS pinned,i.asset_id,i.sha256,
                i.accepted,i.publication_id,i.error,
                (SELECT (e.detail->>'passed')::boolean FROM dictation_batch_events e
                 WHERE e.batch_id=i.batch_id AND e.kind='auto_review_result'
                   AND e.detail->>'policy'='azure_dictation_transcript_v1'
                   AND e.detail->>'item'=i.id::text AND e.detail->>'asset'=i.asset_id::text
                   AND e.detail->>'sha256'=i.sha256
                 ORDER BY e.id DESC LIMIT 1) AS azure_pass
         FROM dictation_batch_items i WHERE i.batch_id=$1 AND i.entry_id=$2",
    )
    .bind(batch)
    .bind(entry)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}

async fn current_publication(tx: &mut Tx<'_>, entry: Uuid) -> Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT current_publication_id FROM learning_source.next_entries
         WHERE id=$1 AND teaching_eligible",
    )
    .bind(entry)
    .fetch_optional(&mut **tx)
    .await
    .map(Option::flatten)
    .map_err(AppError::internal)
}

async fn set_machine_decision(
    tx: &mut Tx<'_>,
    batch: Uuid,
    clip: &Clip,
    rejected: Option<&str>,
) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE dictation_batch_items SET accepted=$5,error=$6
                 WHERE batch_id=$1 AND id=$2 AND asset_id=$3 AND sha256=$4
                   AND publication_id IS NULL AND accepted IS NULL",
    )
    .bind(batch)
    .bind(clip.id)
    .bind(clip.asset_id)
    .bind(&clip.sha256)
    .bind(rejected.is_none())
    .bind(rejected)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if changed.rows_affected() != 1 {
        return Err(conflict("离线验收期间原录音状态已变化"));
    }
    Ok(())
}

async fn lock_authorized_batch(
    tx: &mut Tx<'_>,
    batch_id: Uuid,
    pilot: bool,
) -> Result<Option<Uuid>> {
    // The normal worker and admin review both serialize changes on the batch row.
    let batch: Option<Batch> = sqlx::query_as(
            "SELECT b.actor_id,b.authorization_id,b.state,
                    coalesce(b.lease_until>clock_timestamp(),false) AS leased,
                    EXISTS (SELECT FROM dictation_batch_events e WHERE e.batch_id=b.id
                            AND e.kind='bulk_approved' AND e.detail->>'grant'=b.authorization_id::text) AS bulk_approved
             FROM dictation_batches b WHERE b.id=$1 FOR UPDATE",
        )
        .bind(batch_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let usable = match batch {
        Some(b)
            if b.state == DictationBatchState::Review
                && !b.leased
                && (b.bulk_approved || pilot) =>
        {
            match authorize_work(tx, batch_id, b.actor_id, b.state).await {
                Ok(_) => b.authorization_id,
                Err(error) if error.status_code().is_server_error() => return Err(error),
                Err(_) => None,
            }
        }
        _ => None,
    };
    Ok(usable)
}

async fn decide(
    tx: &mut Tx<'_>,
    entry: &Entry,
    manifest: &Manifest,
    manifest_sha: &str,
    apply: bool,
) -> Result<&'static str> {
    let replay: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM dictation_batch_events WHERE batch_id=$1 AND kind=$2
         AND detail->>'target'=$3)",
    )
    .bind(entry.batch_id)
    .bind(RESULT_EVENT)
    .bind(entry.target.id.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if replay {
        return Ok("already_recorded");
    }
    let rows = load_tracks(tx, entry.batch_id, entry.entry_id).await?;
    let (Some(target), Some(peer)) = (
        rows.iter().find(|item| item.id == entry.target.id),
        rows.iter().find(|item| item.id == entry.peer.id),
    ) else {
        return Ok("original_pair_missing");
    };
    if target.accepted.is_some() || rows.iter().any(|item| item.publication_id.is_some()) {
        return Ok("already_decided");
    }
    let current = current_publication(tx, entry.entry_id).await?;
    let reason = if rows.len() != 2 || !pair_matches(entry, target, peer, current) {
        Some("original_pair_changed")
    } else if peer.accepted != Some(true)
        || peer.error.is_some()
        || peer.azure_pass != Some(true)
        || target.azure_pass != Some(false)
    {
        Some("original_review_state_changed")
    } else if !transcripts_match(
        &target.candidate.sentence,
        [
            &entry.target.zipformer,
            &entry.target.whisper,
            &entry.peer.zipformer,
            &entry.peer.whisper,
        ],
    ) {
        Some("transcripts_disagree")
    } else {
        None
    };
    if apply {
        if same_audio(&entry.target, target) {
            let rejected = reason.map(|reason| match reason {
                "transcripts_disagree" => "离线双模型未同时匹配原句",
                _ => "离线验收时原配对录音或审核状态已变化",
            });
            set_machine_decision(tx, entry.batch_id, &entry.target, rejected).await?;
        }
        event(
            tx,
            entry.batch_id,
            RESULT_EVENT,
            json!({
                "policy": POLICY, "entry": entry.entry_id, "target": entry.target.id,
                "authorization": entry.authorization_id, "manifest_sha256": manifest_sha,
                "zipformer_model_sha256": manifest.zipformer_model_sha256,
                "whisper_model_sha256": manifest.whisper_model_sha256,
                "target_evidence": entry.target, "peer_evidence": entry.peer,
                "passed": reason.is_none(), "reason": reason,
            }),
        )
        .await?;
    }
    Ok(reason.unwrap_or(if apply {
        "queued_for_publication"
    } else {
        "would_queue"
    }))
}

/// A later manual decision still takes precedence over offline evidence.
pub(super) async fn reject_publication(
    tx: &mut Tx<'_>,
    batch: Uuid,
    entry: Uuid,
    reason: &str,
) -> Result<bool> {
    let rejected: Vec<(Uuid, String)> = sqlx::query_as(
        "WITH target AS (
             SELECT DISTINCT ON (i.id) i.id, e.detail->>'policy' AS policy FROM dictation_batch_items i
             JOIN dictation_batches b ON b.id=i.batch_id
             JOIN dictation_batch_events e ON e.batch_id=i.batch_id AND e.kind=$4
              AND e.detail->>'target'=i.id::text AND e.detail->>'passed'='true'
              AND e.detail->>'policy' IN ('zipformer_whisper_dictation_v1','zipformer_whisper_dictation_group_v2',
                  'parakeet_whisper_turbo_dictation_recheck_v3')
              AND e.detail->>'authorization'=b.authorization_id::text
              AND e.detail#>>'{target_evidence,asset_id}'=i.asset_id::text
              AND e.detail#>>'{target_evidence,sha256}'=i.sha256
             WHERE i.batch_id=$1 AND i.entry_id=$2 AND i.accepted IS TRUE AND i.publication_id IS NULL
              AND NOT EXISTS (SELECT FROM dictation_batch_events manual
                  WHERE manual.batch_id=i.batch_id AND manual.kind='reviewed' AND manual.id>e.id
                   AND manual.detail @> jsonb_build_array(jsonb_build_object('item_id', i.id)))
             ORDER BY i.id,e.id DESC
         )
         UPDATE dictation_batch_items i SET accepted=false,error=$3
         FROM target WHERE i.id=target.id RETURNING i.id,target.policy",
    )
    .bind(batch)
    .bind(entry)
    .bind(reason)
    .bind(RESULT_EVENT)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    for (item, policy) in &rejected {
        event(
            tx,
            batch,
            "offline_publication_rejected",
            json!({
                "policy": policy, "entry": entry, "target": item, "reason": reason,
            }),
        )
        .await?;
    }
    Ok(!rejected.is_empty())
}

async fn stage(
    pool: &PgPool,
    scope: &DictationBulkScope,
    manifest: &Manifest,
    manifest_sha: &str,
    apply: bool,
) -> Result<Vec<Receipt>> {
    let mut batches: BTreeMap<Uuid, Vec<&Entry>> = BTreeMap::new();
    for entry in &manifest.entries {
        if !scope.batch_ids.contains(&entry.batch_id) {
            return Err(conflict("离线验收包含未配置的批次"));
        }
        batches.entry(entry.batch_id).or_default().push(entry);
    }
    let mut receipts = Vec::with_capacity(manifest.entries.len());
    for (batch_id, entries) in batches {
        let mut tx = pool.begin().await.map_err(AppError::internal)?;
        let usable = lock_authorized_batch(&mut tx, batch_id, false).await?;
        for entry in entries {
            let outcome = if usable == Some(entry.authorization_id) {
                decide(&mut tx, entry, manifest, manifest_sha, apply).await?
            } else {
                "batch_unavailable"
            };
            receipts.push(Receipt {
                batch_id,
                entry_id: entry.entry_id,
                target: entry.target.id,
                outcome,
            });
        }
        tx.commit().await.map_err(AppError::internal)?;
    }
    Ok(receipts)
}

/// An explicit local operations command. This path never starts an HTTP service.
pub async fn run_offline_review(
    apply: bool,
    input: &[u8],
    expected_sha: &str,
) -> anyhow::Result<Value> {
    let config = crate::config::load_config()?;
    anyhow::ensure!(
        config.test_resources.is_some()
            && !config.deployment_smoke_only
            && std::env::var("OBJECT_STORAGE_AUDIO_OSS_BUCKET").as_deref()
                == Ok("tshb-test-assets"),
        "offline review requires the test audio deployment"
    );
    let scope = config
        .dictation_bulk_approval
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("offline review requires a configured test batch scope"))?;
    #[derive(Deserialize)]
    struct Header {
        policy: String,
    }
    require_manifest_digest(input, expected_sha)?;
    let header: Header = serde_json::from_slice(input)
        .map_err(|_| anyhow::anyhow!("invalid offline review evidence header"))?;
    let pool = crate::platform::connect_db(&config.database_url).await?;
    let receipts = if header.policy == recheck::RECHECK_POLICY {
        recheck::stage_recheck(
            &pool,
            scope,
            config.dictation_auto_review_batch,
            input,
            expected_sha,
            apply,
        )
        .await?
    } else if header.policy == grouped::GROUPED_POLICY {
        grouped::stage_grouped(
            &pool,
            scope,
            config.dictation_auto_review_batch,
            input,
            expected_sha,
            apply,
        )
        .await?
    } else {
        let manifest = decode_manifest(input)?;
        stage(&pool, scope, &manifest, expected_sha, apply)
            .await
            .map_err(anyhow::Error::new)?
    };
    Ok(json!({"apply":apply,"manifest_sha256":expected_sha,"items":receipts}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_offline_review_requires_four_matching_transcripts() {
        let expected = "Don't leave it here.";
        let correct = [
            "DON'T LEAVE IT HERE",
            expected,
            "Don’t leave it here",
            expected,
        ];
        assert!(transcripts_match(expected, correct));
        for mismatch in [
            "",
            "Do not leave it here.",
            "Don't leave here.",
            "Don't leave it there.",
        ] {
            let mut different = correct;
            different[2] = mismatch;
            assert!(!transcripts_match(expected, different));
        }
    }

    async fn word(
        pool: &PgPool,
        batch: Uuid,
        auth: Uuid,
        actor: Uuid,
        position: i32,
        mismatch: bool,
    ) -> Entry {
        let id = Uuid::now_v7();
        let publication = Uuid::now_v7();
        let sentence = Uuid::now_v7();
        let sense = Uuid::now_v7();
        sqlx::query(
            "WITH entry AS (
               INSERT INTO lexicon_next.entries(id,target_language,kind,headword,owner_id,revision,status)
               VALUES($1,'en','word',$4,$3,1,'published') RETURNING id
             ), draft AS (
               INSERT INTO lexicon_next.draft_revisions(entry_id,revision,actor_id,document)
               SELECT id,1,$3,'{\"schema_version\":1}' FROM entry RETURNING entry_id
             ), source AS (
               INSERT INTO lexicon_next.publications
                   (id,entry_id,revision,lifecycle_revision,published_by_admin_id,snapshot)
               SELECT $2,entry_id,1,1,$3,'{}' FROM draft RETURNING id,entry_id
             )
             INSERT INTO learning_source.reviewed_publications(id,entry_id,snapshot)
             SELECT id,entry_id,'{}' FROM source",
        )
        .bind(id)
        .bind(publication)
        .bind(actor)
        .bind(format!("test-{position}"))
        .execute(pool)
        .await
        .unwrap();

        async fn clip(
            pool: &PgPool,
            batch: Uuid,
            position: i32,
            candidate: &DictationCandidate,
            previous_pass: bool,
            transcript: &str,
        ) -> Clip {
            let id = Uuid::now_v7();
            let asset = Uuid::now_v7();
            let hash = digest(asset.as_bytes());
            sqlx::query(
                "INSERT INTO dictation_batch_items(
                   id,batch_id,entry_id,position,candidate,pin,asset_id,sha256,accepted,error
                 ) VALUES($1,$2,$3,$4,$5,'{}',$6,$7,$8,$9)",
            )
            .bind(id)
            .bind(batch)
            .bind(candidate.entry_id)
            .bind(position)
            .bind(json!(candidate))
            .bind(asset)
            .bind(&hash)
            .bind(previous_pass.then_some(true))
            .bind((!previous_pass).then_some("原识别未通过"))
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO dictation_batch_events(batch_id,kind,detail)
                 VALUES($1,'auto_review_result',$2)",
            )
            .bind(batch)
            .bind(json!({"item":id,"asset":asset,"sha256":hash,
                         "policy":"azure_dictation_transcript_v1","passed":previous_pass}))
            .execute(pool)
            .await
            .unwrap();
            Clip {
                id,
                asset_id: asset,
                sha256: hash,
                zipformer: candidate.sentence.clone(),
                whisper: transcript.to_owned(),
            }
        }
        let mut candidate = DictationCandidate {
            source_id: position.to_string(),
            entry_id: id,
            publication_id: publication,
            sentence_id: sentence,
            sense_id: sense,
            accent: DictationAccent::Uk,
            min_level: "B1".into(),
            sentence: "Read the report.".into(),
            answer: "report".into(),
        };
        let target = clip(
            pool,
            batch,
            position,
            &candidate,
            false,
            if mismatch {
                "Read the reports."
            } else {
                &candidate.sentence
            },
        )
        .await;
        candidate.source_id = (position + 1).to_string();
        candidate.accent = DictationAccent::Us;
        let peer = clip(
            pool,
            batch,
            position + 1,
            &candidate,
            true,
            &candidate.sentence,
        )
        .await;
        Entry {
            batch_id: batch,
            authorization_id: auth,
            entry_id: id,
            target,
            peer,
        }
    }

    async fn review_batch(pool: &PgPool, bulk: bool) -> (Uuid, Uuid, Uuid) {
        let actor = Uuid::now_v7();
        let batch = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO admins(id,phone,display_name,password_hash,role,must_change_password)
                     VALUES($1,'1000000','Offline test','fixture','super_admin',false)",
        )
        .bind(actor)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO dictation_batches(id,actor_id,request_id,input_hash,state,manifest_hash)
                     VALUES($1,$2,$1,'fixture','review','batch-manifest')",
        )
        .bind(batch)
        .bind(actor)
        .execute(pool)
        .await
        .unwrap();
        let mut setup = pool.begin().await.unwrap();
        let versions = authority(&mut setup, actor).await.unwrap();
        let auth = control::grant(&mut setup, batch, actor, versions, "batch-manifest", 200)
            .await
            .unwrap();
        if bulk {
            event(
                &mut setup,
                batch,
                "bulk_approved",
                json!({"grant":auth,"manifest_hash":"cohort-manifest"}),
            )
            .await
            .unwrap();
        }
        setup.commit().await.unwrap();

        (actor, batch, auth)
    }

    #[sqlx::test]
    async fn dictation_offline_review_records_terminal_decisions_once(pool: PgPool) {
        let (actor, batch, auth) = review_batch(&pool, true).await;

        let manifest = Manifest {
            policy: POLICY.into(),
            zipformer_model_sha256: "a".repeat(64),
            whisper_model_sha256: "b".repeat(64),
            entries: vec![
                word(&pool, batch, auth, actor, 1, false).await,
                word(&pool, batch, auth, actor, 3, true).await,
            ],
        };
        let unknown_scope =
            DictationBulkScope::new(vec![Uuid::now_v7(), Uuid::now_v7()], 200).unwrap();
        let scope = DictationBulkScope::new(vec![batch, Uuid::now_v7()], 200).unwrap();
        let stamp = "1".repeat(64);
        assert!(
            stage(&pool, &unknown_scope, &manifest, &stamp, true)
                .await
                .is_err()
        );
        let dry = stage(&pool, &scope, &manifest, &stamp, false)
            .await
            .unwrap();
        assert_eq!(
            dry.iter().map(|r| r.outcome).collect::<Vec<_>>(),
            ["would_queue", "transcripts_disagree"],
        );
        let read_states =
            || async {
                sqlx::query_scalar::<_, Option<bool>>(
                "SELECT accepted FROM dictation_batch_items WHERE batch_id=$1 ORDER BY position",
            )
            .bind(batch).fetch_all(&pool).await.unwrap()
            };
        assert_eq!(
            read_states().await,
            vec![None, Some(true), None, Some(true)]
        );
        let actual = stage(&pool, &scope, &manifest, &stamp, true).await.unwrap();
        assert_eq!(
            actual.iter().map(|r| r.outcome).collect::<Vec<_>>(),
            ["queued_for_publication", "transcripts_disagree"],
        );
        assert_eq!(
            read_states().await,
            vec![Some(true), Some(true), Some(false), Some(true)]
        );
        let again = stage(&pool, &scope, &manifest, &stamp, true).await.unwrap();
        assert!(again.iter().all(|r| r.outcome == "already_recorded"));
        let counts: (i64,i64,i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE kind='offline_review_result'),
                    count(*) FILTER (WHERE kind='reviewed'),
                    count(*) FILTER (WHERE kind='reserved') FROM dictation_batch_events WHERE batch_id=$1",
        )
        .bind(batch).fetch_one(&pool).await.unwrap();
        assert_eq!(counts, (2, 0, 0));

        let mut tx = pool.begin().await.unwrap();
        assert!(
            reject_publication(&mut tx, batch, manifest.entries[0].entry_id, "发布冲突")
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert_eq!(
            read_states().await,
            vec![Some(false), Some(true), Some(false), Some(true)]
        );
    }

    #[sqlx::test]
    async fn dictation_offline_group_handles_pilot_single_track_and_atomic_word(pool: PgPool) {
        let (actor, batch, auth) = review_batch(&pool, false).await;
        let two = word(&pool, batch, auth, actor, 1, false).await;
        let bad = word(&pool, batch, auth, actor, 3, true).await;
        let single = word(&pool, batch, auth, actor, 5, false).await;
        for id in [two.peer.id, bad.peer.id] {
            sqlx::query("UPDATE dictation_batch_items SET accepted=NULL WHERE id=$1")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("DELETE FROM dictation_batch_items WHERE id=$1")
            .bind(single.peer.id)
            .execute(&pool)
            .await
            .unwrap();
        let as_group = |word: &Entry, peer: bool| {
            let mut tracks = vec![json!({"decide":true,"recording":word.target})];
            if peer {
                tracks.push(json!({"decide":true,"recording":word.peer}));
            }
            json!({"batch_id":batch,"authorization_id":auth,"entry_id":word.entry_id,"tracks":tracks})
        };
        let raw = serde_json::to_vec(&json!({
            "policy":grouped::GROUPED_POLICY,
            "zipformer_model_sha256":"a".repeat(64),
            "whisper_model_sha256":"b".repeat(64),
            "entries":[as_group(&two,true),as_group(&bad,true),as_group(&single,false)]
        }))
        .unwrap();
        let stamp = digest(&raw);
        let other_scope =
            DictationBulkScope::new(vec![Uuid::now_v7(), Uuid::now_v7()], 100).unwrap();
        assert!(
            grouped::stage_grouped(&pool, &other_scope, None, &raw, &stamp, true)
                .await
                .is_err()
        );
        let dry = grouped::stage_grouped(&pool, &other_scope, Some(batch), &raw, &stamp, false)
            .await
            .unwrap();
        assert_eq!(
            dry.iter().map(|r| r.outcome).collect::<Vec<_>>(),
            [
                "would_queue",
                "would_queue",
                "transcripts_disagree",
                "other_transcripts_disagree",
                "would_queue"
            ]
        );
        let read_states =
            || async {
                sqlx::query_scalar::<_, Option<bool>>(
                "SELECT accepted FROM dictation_batch_items WHERE batch_id=$1 ORDER BY position",
            ).bind(batch).fetch_all(&pool).await.unwrap()
            };
        assert_eq!(read_states().await, vec![None; 5]);
        let applied = grouped::stage_grouped(&pool, &other_scope, Some(batch), &raw, &stamp, true)
            .await
            .unwrap();
        assert_eq!(
            applied
                .iter()
                .filter(|r| r.outcome == "queued_for_publication")
                .count(),
            3
        );
        assert_eq!(
            read_states().await,
            vec![Some(true), Some(true), Some(false), Some(false), Some(true)]
        );
        let retry = grouped::stage_grouped(&pool, &other_scope, Some(batch), &raw, &stamp, true)
            .await
            .unwrap();
        assert!(retry.iter().all(|r| r.outcome == "already_recorded"));

        let mut tx = pool.begin().await.unwrap();
        assert!(
            reject_publication(&mut tx, batch, two.entry_id, "发布冲突")
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert_eq!(
            read_states().await,
            vec![
                Some(false),
                Some(false),
                Some(false),
                Some(false),
                Some(true)
            ]
        );
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE kind='offline_review_result'),
                     count(*) FILTER (WHERE kind='offline_publication_rejected'),
                     count(*) FILTER (WHERE kind IN ('reviewed','reserved'))
              FROM dictation_batch_events WHERE batch_id=$1",
        )
        .bind(batch)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(counts, (5, 2, 0));
    }

    #[sqlx::test]
    async fn dictation_offline_recheck_replays_exact_prior_failures_once(pool: PgPool) {
        let (actor, batch, auth) = review_batch(&pool, true).await;
        let recovered = word(&pool, batch, auth, actor, 1, true).await;
        let linked = word(&pool, batch, auth, actor, 3, false).await;
        let superseded = word(&pool, batch, auth, actor, 5, true).await;

        async fn failed_result(pool: &PgPool, word: &Entry) -> i64 {
            sqlx::query(
                "UPDATE dictation_batch_items SET accepted=false,error='原离线未通过' WHERE id=$1",
            )
            .bind(word.target.id)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query_scalar(
                "INSERT INTO dictation_batch_events(batch_id,kind,detail)
                 VALUES($1,'offline_review_result',$2) RETURNING id",
            )
            .bind(word.batch_id)
            .bind(
                json!({"policy":POLICY,"entry":word.entry_id,"target":word.target.id,
                         "authorization":word.authorization_id,"passed":false,
                         "target_evidence":word.target,"peer_evidence":word.peer}),
            )
            .fetch_one(pool)
            .await
            .unwrap()
        }
        let first = failed_result(&pool, &recovered).await;
        let second = failed_result(&pool, &linked).await;
        let third = failed_result(&pool, &superseded).await;
        sqlx::query(
            "INSERT INTO dictation_batch_events(batch_id,kind,detail)
                     VALUES($1,'reviewed',$2)",
        )
        .bind(batch)
        .bind(json!([{"item_id":superseded.target.id,"accepted":false}]))
        .execute(&pool)
        .await
        .unwrap();
        let proof = |word: &Entry, previous: i64, peer_text: &str| {
            json!({
                "batch_id":batch,"authorization_id":auth,"entry_id":word.entry_id,
                "tracks":[
                    {"id":word.target.id,"asset_id":word.target.asset_id,"sha256":word.target.sha256,
                     "parakeet":"READ THE REPORT","whisper_turbo":"Read the report.","previous_result_id":previous},
                    {"id":word.peer.id,"asset_id":word.peer.asset_id,"sha256":word.peer.sha256,
                     "parakeet":peer_text,"whisper_turbo":peer_text}
                ]
            })
        };
        let raw=serde_json::to_vec(&json!({
            "policy":recheck::RECHECK_POLICY,
            "parakeet_model_sha256":"a".repeat(64),
            "whisper_turbo_model_sha256":"b".repeat(64),
            "entries":[proof(&recovered,first,"Read the report."),proof(&linked,second,"Read the reports."),proof(&superseded,third,"Read the report.")]
        })).unwrap();
        let stamp = digest(&raw);
        let scope = DictationBulkScope::new(vec![batch, Uuid::now_v7()], 100).unwrap();
        let positions = [recovered.target.id, linked.target.id, superseded.target.id];
        let states = || async {
            sqlx::query_scalar::<_, Option<bool>>(
                "SELECT accepted FROM dictation_batch_items
                 WHERE id=ANY($1) ORDER BY position",
            )
            .bind(&positions[..])
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let preview = recheck::stage_recheck(&pool, &scope, None, &raw, &stamp, false)
            .await
            .unwrap();
        assert_eq!(
            preview.iter().map(|r| r.outcome).collect::<Vec<_>>(),
            [
                "would_queue",
                "linked_group_unregistered",
                "prior_automatic_result_changed"
            ]
        );
        assert_eq!(states().await, vec![Some(false); 3]);

        let applied = recheck::stage_recheck(&pool, &scope, None, &raw, &stamp, true)
            .await
            .unwrap();
        assert_eq!(
            applied.iter().map(|r| r.outcome).collect::<Vec<_>>(),
            [
                "queued_for_publication",
                "linked_group_unregistered",
                "prior_automatic_result_changed"
            ]
        );
        assert_eq!(states().await, vec![Some(true), Some(false), Some(false)]);
        let repeated = recheck::stage_recheck(&pool, &scope, None, &raw, &stamp, true)
            .await
            .unwrap();
        assert_eq!(
            repeated.iter().map(|r| r.outcome).collect::<Vec<_>>(),
            [
                "already_rechecked",
                "already_rechecked",
                "prior_automatic_result_changed"
            ]
        );
        let audit: Vec<(String, bool)> = sqlx::query_as(
            "SELECT detail->>'classification',(detail->>'passed')::boolean
             FROM dictation_batch_events WHERE batch_id=$1 AND kind='offline_review_result'
               AND detail->>'policy'=$2 ORDER BY id",
        )
        .bind(batch)
        .bind(recheck::RECHECK_POLICY)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            audit,
            vec![
                ("recognition_false_negative".into(), true),
                ("linked_group_unregistered".into(), false)
            ]
        );
        let mut publication = pool.begin().await.unwrap();
        assert!(
            reject_publication(&mut publication, batch, recovered.entry_id, "发布冲突")
                .await
                .unwrap()
        );
        publication.commit().await.unwrap();
        assert_eq!(states().await, vec![Some(false); 3]);
    }
}
