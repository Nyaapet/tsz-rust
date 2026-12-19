//! One claim covers one preflight entry, one generation, one publication or the final import.
use super::*;
use crate::{
    deployment_workers,
    lexicon_next::batch_publication::{self, Binding},
};
use DictationBatchState::*;
use std::time::Duration;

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
        let selected:Option<Uuid> = sqlx::query_scalar(
            "SELECT id
             FROM dictation_batches
             WHERE (state IN ('checking','generating','publishing','importing') AND (lease_until IS NULL OR
                 lease_until<=clock_timestamp()))
             OR (state IN ('generating','review','publishing','importing','paused') AND
                 expires_at<=clock_timestamp())
             ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1",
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
        if let Some(entry) = entry {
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
        let entry: Option<Uuid> = sqlx::query_scalar(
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
        .map_err(AppError::internal)?;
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
                Generating => Review,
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
                let mut bindings = Vec::new();
                for item in &items {
                    let pin = item.verified(&mut tx).await?;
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
                let publication = batch_publication::apply(
                    &mut tx,
                    state,
                    self.actor_id,
                    entry,
                    old,
                    items[0].id,
                    &bindings,
                )
                .await?;
                sqlx::query(
                    "UPDATE dictation_batch_items SET publication_id=$3
                     WHERE batch_id=$1 AND entry_id=$2",
                )
                .bind(self.id)
                .bind(entry)
                .bind(publication)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
                event(
                    &mut tx,
                    self.id,
                    "published",
                    json!({"entry":entry,"previous":old,"publication":publication}),
                )
                .await?;
            }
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
