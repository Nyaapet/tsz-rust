//! One claim covers one preflight entry, one generation, one publication or the final import.
use super::*;
use crate::{
    deployment_workers,
    lexicon_next::batch_publication::{self, Binding},
};
use DictationBatchState::*;
use sqlx::Acquire;
use std::time::Duration;

macro_rules! next_review_entry {
    ($id:literal) => {
        concat!("SELECT i.entry_id FROM dictation_batch_items i
         WHERE i.batch_id=", $id, "
         GROUP BY i.entry_id
         HAVING bool_and(i.publication_id IS NULL AND i.asset_id IS NOT NULL AND i.sha256 IS NOT NULL)
           AND bool_and(i.accepted IS DISTINCT FROM false)
           AND (bool_and(i.accepted IS TRUE AND i.error IS NULL)
                OR bool_or(i.accepted IS NULL AND i.error IS NULL))
         ORDER BY min(i.position) LIMIT 1")
    };
}

#[derive(Clone, Copy, sqlx::FromRow)]
pub(super) struct Job {
    pub id: Uuid,
    pub actor_id: Uuid,
    state: DictationBatchState,
    lease_token: Uuid,
}

#[derive(sqlx::FromRow)]
pub(super) struct Item {
    pub id: Uuid,
    #[sqlx(json)]
    pub candidate: DictationCandidate,
    pin: Option<Value>,
    asset_id: Option<Uuid>,
    sha256: Option<String>,
    accepted: Option<bool>,
    error: Option<String>,
}
impl Item {
    async fn verified(&self, tx: &mut Tx<'_>) -> Result<plan::Pin> {
        let live = plan::resolve(tx, &self.candidate).await?;
        if self.pin.as_ref() != Some(&json!(live)) {
            return Err(conflict("例句或声音配置已变化"));
        }
        Ok(live)
    }
}

impl Job {
    async fn claim(state: &AppState) -> Result<Option<Self>> {
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        let selected: Option<Uuid> = sqlx::query_scalar(concat!(
            "SELECT b.id FROM dictation_batches b
             WHERE ((b.state IN ('checking','generating','publishing','importing')
                    OR (b.state='review' AND (b.id=$1 OR
                        (b.id=ANY($2) AND EXISTS (
                            SELECT FROM dictation_batch_events e
                            WHERE e.batch_id=b.id AND e.kind='bulk_approved'
                        ))) AND EXISTS (",
            next_review_entry!("b.id"),
            "))) AND (b.lease_until IS NULL OR b.lease_until<=clock_timestamp()))
             OR (b.state IN ('generating','review','publishing','importing','paused') AND
                 b.expires_at<=clock_timestamp())
             ORDER BY b.created_at FOR UPDATE SKIP LOCKED LIMIT 1",
        ))
        .bind(state.dictation_auto_review_batch)
        .bind(
            state
                .dictation_bulk_approval
                .as_ref()
                .map_or(&[][..], |scope| scope.batch_ids.as_slice()),
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let Some(id) = selected else { return Ok(None) };
        if control::expire(&mut tx, id).await? {
            tx.commit().await.map_err(AppError::internal)?;
            return Ok(None);
        }
        let job = sqlx::query_as(
            "UPDATE dictation_batches SET lease_until=clock_timestamp()+interval '10 minutes',lease_token=gen_random_uuid()
             WHERE id=$1
             RETURNING id,actor_id,state,lease_token",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)?;
        Ok(Some(job))
    }

    pub(super) async fn lock(&self, tx: &mut Tx<'_>) -> Result<i64> {
        let valid:Option<Uuid> = sqlx::query_scalar(
            "SELECT id
             FROM dictation_batches
             WHERE id=$1 AND state=$2 AND lease_token=$3 AND lease_until>clock_timestamp() FOR UPDATE",
        )
        .bind(self.id)
        .bind(self.state)
        .bind(self.lease_token)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if valid.is_none() {
            return Err(conflict("批次已暂停、撤销或任务租约已变更"));
        }
        if self.state == Checking {
            return Ok(authority(tx, self.actor_id).await?.0);
        }
        authorize_work(tx, self.id, self.actor_id, self.state).await
    }

    async fn finish(&self, mut tx: Tx<'_>, next: DictationBatchState) -> Result<()> {
        self.lock(&mut tx).await?;
        sqlx::query(
            "UPDATE dictation_batches SET state=$2,lease_token=NULL,lease_until=NULL
             WHERE id=$1",
        )
        .bind(self.id)
        .bind(next)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if next != self.state {
            event(&mut tx, self.id, "stage", json!({"state":next})).await?;
        }
        tx.commit().await.map_err(AppError::internal)
    }

    async fn fail(&self, state: &AppState, entry: Option<Uuid>, err: &AppError) -> Result<()> {
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        let detail = if err.status_code().is_server_error() {
            "服务暂不可用，请检查运行状态".to_owned()
        } else {
            err.to_string().chars().take(220).collect()
        };
        // Errors never resurrect a cancelled claim. A preflight collects all blocked entries.
        let more =
            self.state == Checking && entry.is_some() && !err.status_code().is_server_error();
        let updated = sqlx::query(
            "UPDATE dictation_batches SET
             resume_state=CASE WHEN state='checking' THEN NULL ELSE state END,
             state=CASE WHEN $3 THEN 'checking' WHEN state='checking' THEN 'blocked' ELSE 'paused' END,
             error=CASE WHEN $3 THEN NULL ELSE $4 END,lease_token=NULL,lease_until=NULL
             WHERE id=$1 AND lease_token=$2",
        )
        .bind(self.id)
        .bind(self.lease_token)
        .bind(more)
        .bind(&detail)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if updated.rows_affected() == 0 {
            return Ok(());
        }
        // Do not hide accepted entries from the Review queue on a transient failure.
        if let Some(entry) = entry.filter(|_| self.state != Review) {
            sqlx::query(
                "UPDATE dictation_batch_items SET error=$3 WHERE batch_id=$1 AND entry_id=$2",
            )
            .bind(self.id)
            .bind(entry)
            .bind(&detail)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        }
        event(
            &mut tx,
            self.id,
            "failure",
            json!({"entry":entry,"code":err.code(),"message":detail}),
        )
        .await?;
        tx.commit().await.map_err(AppError::internal)
    }

    async fn publish_entry(
        &self,
        state: &AppState,
        tx: &mut Tx<'_>,
        entry: Uuid,
        old: Uuid,
        items: &[Item],
    ) -> Result<Uuid> {
        let mut bindings = Vec::new();
        for item in items {
            let pin = item.verified(tx).await?;
            let asset = item.asset_id.ok_or_else(invalid)?;
            if item.accepted != Some(true)
                || item.sha256.as_ref()
                    != Some(&audio::read(state, self.actor_id, item.id, asset).await?)
            {
                return Err(conflict("音频与验收记录不符"));
            }
            bindings.push(Binding {
                sentence_id: item.candidate.sentence_id,
                revision: pin.revision,
                variant_id: pin.variant_id,
                locale: item.candidate.accent.locale().into(),
                text: item.candidate.sentence.clone(),
                voice: pin.voice,
                asset_id: asset,
            });
        }
        let publication =
            batch_publication::apply(tx, state, self.actor_id, entry, old, items[0].id, &bindings)
                .await?;
        sqlx::query(
            "UPDATE dictation_batch_items SET publication_id=$3
             WHERE batch_id=$1 AND entry_id=$2",
        )
        .bind(self.id)
        .bind(entry)
        .bind(publication)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        event(
            tx,
            self.id,
            "published",
            json!({"entry":entry,"previous":old,"publication":publication}),
        )
        .await?;
        Ok(publication)
    }

    async fn save_machine_review(
        &self,
        tx: &mut Tx<'_>,
        item: &Item,
        reason: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE dictation_batch_items SET accepted=$3,error=$4
             WHERE batch_id=$1 AND id=$2 AND accepted IS NULL AND publication_id IS NULL",
        )
        .bind(self.id)
        .bind(item.id)
        .bind(reason.is_none().then_some(true))
        .bind(reason)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        event(tx, self.id, "auto_review_result", json!({
            "item": item.id, "asset": item.asset_id, "sha256": item.sha256,
            "policy": "azure_dictation_transcript_v1", "passed": reason.is_none(), "reason": reason,
        })).await
    }

    async fn automatic_review(
        &self,
        state: &AppState,
        mut tx: Tx<'_>,
        entry: Uuid,
        old: Uuid,
        items: &[Item],
    ) -> Result<()> {
        if state.dictation_auto_review_batch != Some(self.id)
            && !state
                .dictation_bulk_approval
                .as_ref()
                .is_some_and(|scope| scope.batch_ids.contains(&self.id))
        {
            return Err(conflict("测试服自动验收未授权此批次"));
        }
        if items
            .iter()
            .all(|item| item.accepted == Some(true) && item.error.is_none())
        {
            let mut word = tx.begin().await.map_err(AppError::internal)?;
            let published = async {
                let publication = self
                    .publish_entry(state, &mut word, entry, old, items)
                    .await?;
                register::import_entry(&mut word, self.id, entry, publication).await
            }
            .await;
            if let Err(err) = published {
                word.rollback().await.map_err(AppError::internal)?;
                if err.status_code().is_server_error() {
                    return Err(err);
                }
                let reason = err.to_string().chars().take(200).collect::<String>();
                if offline::reject_publication(&mut tx, self.id, entry, &reason).await? {
                    return self.finish(tx, Review).await;
                }
                // The original decisions remain in the audit events.
                sqlx::query(
                    "UPDATE dictation_batch_items SET accepted=NULL,error=$3
                     WHERE batch_id=$1 AND entry_id=$2 AND publication_id IS NULL",
                )
                .bind(self.id)
                .bind(entry)
                .bind(&reason)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
                event(
                    &mut tx,
                    self.id,
                    "auto_publication_needs_review",
                    json!({
                        "entry": entry, "reason": reason,
                    }),
                )
                .await?;
                return self.finish(tx, Review).await;
            }
            word.commit().await.map_err(AppError::internal)?;
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM dictation_batch_items
                  WHERE batch_id=$1 AND publication_id IS NULL)",
            )
            .bind(self.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            return self
                .finish(tx, if pending { Review } else { Importing })
                .await;
        }
        let item = items
            .iter()
            .find(|item| item.accepted.is_none() && item.error.is_none())
            .ok_or_else(invalid)?;
        let started: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM dictation_batch_events
             WHERE batch_id=$1 AND kind='auto_review_started' AND detail->>'item'=$2)",
        )
        .bind(self.id)
        .bind(item.id.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let asset = item.asset_id.ok_or_else(invalid)?;
        let hash = item.sha256.as_deref().ok_or_else(invalid)?;
        let speech = state.follow_along_speech.as_ref();
        let reason = if started {
            "自动识别已有请求记录，请人工核对"
        } else if speech.is_none() {
            "自动识别服务未配置，请人工核对"
        } else if !crate::speech::follow_along::dictation_supported_text(&item.candidate.sentence) {
            "正文含自动识别不支持的符号，请人工核对"
        } else if let Err(err) = item.verified(&mut tx).await {
            if err.status_code().is_server_error() {
                return Err(err);
            }
            "例句或声音配置已变化，请人工核对"
        } else {
            match audio::review_wav(state, self.actor_id, item.id, asset, hash).await {
                Ok(Some(wav)) => {
                    event(
                        &mut tx,
                        self.id,
                        "auto_review_started",
                        json!({
                            "item": item.id, "asset": asset, "sha256": hash,
                            "audio_ms": (wav.len().saturating_sub(44) * 1000) / 32_000,
                        }),
                    )
                    .await?;
                    tx.commit().await.map_err(AppError::internal)?;
                    let outcome = speech
                        .ok_or_else(invalid)?
                        .dictation_matches(
                            wav,
                            &item.candidate.sentence,
                            item.candidate.accent.locale(),
                        )
                        .await;
                    tx = state.pool.begin().await.map_err(AppError::internal)?;
                    self.lock(&mut tx).await?;
                    let reason = match outcome {
                        Ok(true) => None,
                        Ok(false) => Some("自动转写与正文不一致或置信度不足，请人工核对"),
                        Err(_) => Some("自动识别结果未确认，请人工核对"),
                    };
                    self.save_machine_review(&mut tx, item, reason).await?;
                    return self.finish(tx, Review).await;
                }
                Ok(None) => "录音超出自动识别时长或格式范围，请人工核对",
                Err(_) => "录音归属、解码或摘要核对失败，请人工核对",
            }
        };
        self.save_machine_review(&mut tx, item, Some(reason))
            .await?;
        self.finish(tx, Review).await
    }

    async fn step(self, state: &AppState, current: &mut Option<Uuid>) -> Result<()> {
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        let security = self.lock(&mut tx).await?;
        let (_, run) = crate::test_resources::scoped_write(
            state,
            &axum::http::HeaderMap::new(),
            self.actor_id,
        )?;
        if run.is_some() {
            return Err(conflict("不允许测试批次"));
        }
        if self.state == Importing {
            super::register::import(&mut tx, self.id).await?;
            return self.finish(tx, Completed).await;
        }
        let entry: Option<Uuid> = if self.state == Review {
            sqlx::query_scalar(next_review_entry!("$1"))
                .bind(self.id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(AppError::internal)?
        } else {
            sqlx::query_scalar(
                "SELECT entry_id
                 FROM dictation_batch_items
                 WHERE batch_id=$1 AND CASE $2::text
                    WHEN 'checking' THEN pin IS NULL AND error IS NULL
                    WHEN 'generating' THEN asset_id IS NULL
                    WHEN 'publishing' THEN publication_id IS NULL
                    ELSE false END
                 ORDER BY position LIMIT 1",
            )
            .bind(self.id)
            .bind(self.state)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::internal)?
        };
        *current = entry;
        let Some(entry) = entry else {
            let next = match self.state {
                Checking => {
                    let blocked: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT
                         FROM dictation_batch_items
                         WHERE batch_id=$1 AND error IS NOT NULL)",
                    )
                    .bind(self.id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                    if blocked {
                        sqlx::query("UPDATE dictation_batches SET error=$2 WHERE id=$1")
                            .bind(self.id)
                            .bind("部分词条预检失败，请查看明细")
                            .execute(&mut *tx)
                            .await
                            .map_err(AppError::internal)?;
                        Blocked
                    } else {
                        let (hash, total) = control::manifest(&mut tx, self.id).await?;
                        sqlx::query(
                            "UPDATE dictation_batches SET manifest_hash=$2,quoted_characters=$3
                             WHERE id=$1",
                        )
                        .bind(self.id)
                        .bind(hash)
                        .bind(total)
                        .execute(&mut *tx)
                        .await
                        .map_err(AppError::internal)?;
                        Ready
                    }
                }
                Generating | Review => Review,
                Publishing => Importing,
                _ => return Err(invalid()),
            };
            return self.finish(tx, next).await;
        };
        let items: Vec<Item> = sqlx::query_as(
            "SELECT *
             FROM dictation_batch_items
             WHERE batch_id=$1 AND entry_id=$2
             ORDER BY position",
        )
        .bind(self.id)
        .bind(entry)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let old = items.first().ok_or_else(invalid)?.candidate.publication_id;
        if items
            .iter()
            .any(|i| i.candidate.publication_id != old || i.candidate.entry_id != entry)
        {
            return Err(conflict("同一词条的来源不一致"));
        }
        match self.state {
            Checking => {
                let mut targets = Vec::new();
                for item in &items {
                    let pin = plan::resolve(&mut tx, &item.candidate).await?;
                    targets.push(pin.variant_id);
                    sqlx::query(
                        "UPDATE dictation_batch_items SET pin=$2,characters=$3 WHERE id=$1",
                    )
                    .bind(item.id)
                    .bind(json!(pin))
                    .bind(pin.characters)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                }
                batch_publication::check(&mut tx, state, self.actor_id, entry, old, &targets)
                    .await?;
            }
            Generating => {
                let item = items
                    .iter()
                    .find(|i| i.asset_id.is_none())
                    .ok_or_else(invalid)?;
                let pin = item.verified(&mut tx).await?;
                let targets = items
                    .iter()
                    .map(|i| {
                        serde_json::from_value::<Uuid>(
                            i.pin.as_ref().ok_or_else(invalid)?["variant_id"].clone(),
                        )
                        .map_err(AppError::internal)
                    })
                    .collect::<Result<Vec<_>>>()?;
                batch_publication::check(&mut tx, state, self.actor_id, entry, old, &targets)
                    .await?;
                // No business or batch lock is held across a provider request.
                tx.commit().await.map_err(AppError::internal)?;
                let (asset, hash) = audio::generate(state, self, security, item, &pin).await?;
                tx = state.pool.begin().await.map_err(AppError::internal)?;
                self.lock(&mut tx).await?;
                item.verified(&mut tx).await?;
                sqlx::query("UPDATE dictation_batch_items SET asset_id=$2,sha256=$3 WHERE id=$1")
                    .bind(item.id)
                    .bind(asset)
                    .bind(&hash)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                event(
                    &mut tx,
                    self.id,
                    "generated",
                    json!({"item":item.id,"asset":asset,"sha256":hash}),
                )
                .await?;
            }
            Publishing => {
                self.publish_entry(state, &mut tx, entry, old, &items)
                    .await?;
            }
            Review => return self.automatic_review(state, tx, entry, old, &items).await,
            _ => return Err(invalid()),
        }
        sqlx::query(
            "UPDATE dictation_batch_items SET error=NULL
             WHERE batch_id=$1 AND entry_id=$2 AND error IS NOT NULL",
        )
        .bind(self.id)
        .bind(entry)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        self.finish(tx, self.state).await
    }
}

pub async fn run_once(state: &AppState) -> Result<bool> {
    let Some(job) = Job::claim(state).await? else {
        return Ok(false);
    };
    let mut entry = None;
    if let Err(error) = job.step(state, &mut entry).await {
        job.fail(state, entry, &error).await?;
        tracing::warn!(batch=%job.id,stage=?job.state,code=?error.code(),"dictation batch step stopped");
    }
    Ok(true)
}
pub(crate) fn run_worker(state: AppState, workers: &mut deployment_workers::Workers) {
    workers.spawn("dictation_batches", |mut stop| async move {
        let mut wait = Duration::ZERO;
        while deployment_workers::next(&mut stop, tokio::time::sleep(wait)).await {
            wait = match run_once(&state).await {
                Ok(true) => Duration::from_millis(10),
                Ok(false) => Duration::from_secs(2),
                Err(error) => {
                    tracing::warn!(code=?error.code(),"dictation batch worker unavailable");
                    Duration::from_secs(5)
                }
            }
        }
    });
}
