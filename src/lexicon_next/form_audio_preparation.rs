//! The draft owns configuration and recordings. This receipt owns the rendering
//! for one checked revision until publish transfers it to an immutable snapshot.
use super::{publication_model::NextPublicationBase, repository::lock_list_writers};
use crate::{
    admin::{AdminAuth, permissions},
    error::{AppError, ErrorCode},
    lexicon::dto::SharedFormsStepContentV3,
    speech::publication_audio::next_forms,
    state::AppState,
};
use sqlx::{PgConnection, Row};
use std::{future::Future, time::Duration};
use uuid::Uuid;

pub(super) enum Status {
    Unneeded,
    Missing(String),
    Running {
        node: Uuid,
        message: String,
    },
    Failed {
        key: String,
        message: String,
        node: Uuid,
    },
    Ready,
    Reused {
        assets: Vec<Uuid>,
        test_run: Option<String>,
    },
}

impl Status {
    pub(super) fn blocking_issue(&self, entry: Uuid) -> Option<(Uuid, &str, &str)> {
        match self {
            Self::Unneeded | Self::Ready | Self::Reused { .. } => None,
            Self::Missing(_) => Some((
                entry,
                "form_audio_unprepared",
                "词形配音尚未准备，请启动复核和配音。",
            )),
            Self::Running { node, message } => Some((*node, "form_audio_preparing", message)),
            Self::Failed { message, node, .. } => Some((*node, "form_audio_failed", message)),
        }
    }
}

// Group order, catalog eligibility and provider versions affect the selected
// voices even when nobody has edited this entry since the previous check.
async fn catalog_key(conn: &mut PgConnection) -> Result<String, AppError> {
    sqlx::query_scalar(
        "SELECT g.revision::text || ':' || COALESCE((
             SELECT md5(string_agg(to_jsonb(v)::text, ',' ORDER BY v.id))
             FROM speech.voices v WHERE v.enabled AND v.provider='azure'
         ), '') FROM speech.dubbing_groups g WHERE singleton",
    )
    .fetch_one(conn)
    .await
    .map_err(AppError::internal)
}

/// A running receipt only authorizes another progress update. Any other
/// state must go through the full preview, including the catalog check.
pub(super) async fn running_progress(
    conn: &mut PgConnection,
    entry: Uuid,
    revision: i64,
    lifecycle: i64,
) -> Result<Option<(Uuid, String)>, AppError> {
    let key = catalog_key(conn).await?;
    sqlx::query_as(
        "SELECT COALESCE(progress_node_id,entry_id), COALESCE(progress,'正在准备词形配音')
         FROM lexicon_next.form_audio_preparations
         WHERE entry_id=$1 AND revision=$2 AND lifecycle_revision=$3 AND catalog_key=$4
           AND state='running' AND heartbeat >= clock_timestamp() - interval '2 minutes'
         FOR SHARE",
    )
    .bind(entry)
    .bind(revision)
    .bind(lifecycle)
    .bind(key)
    .fetch_optional(conn)
    .await
    .map_err(AppError::internal)
}

pub(super) async fn load(
    conn: &mut PgConnection,
    entry: Uuid,
    base: &NextPublicationBase,
    editor: Option<&mut SharedFormsStepContentV3>,
) -> Result<Status, AppError> {
    let Some(editor) = editor.filter(|e| next_forms::has_configured_audio(e)) else {
        return Ok(Status::Unneeded);
    };
    let key = catalog_key(conn).await?;
    let row = sqlx::query(
        "SELECT state, failure, failure_node_id, progress, progress_node_id, form_editor, heartbeat < now() - interval '2 minutes' AS interrupted
         FROM lexicon_next.form_audio_preparations
         WHERE entry_id=$1 AND revision=$2 AND lifecycle_revision=$3 AND catalog_key=$4",
    )
    .bind(entry)
    .bind(base.base_revision)
    .bind(base.base_lifecycle_revision)
    .bind(&key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    // A failed or abandoned historical preparation must not force a fresh
    // render if the current published assets already match every effect.
    // Keep a valid ready receipt or a live job authoritative.
    let may_reuse = row.as_ref().is_none_or(|row| {
        let state = row.get::<&str, _>("state");
        state == "failed" || (state == "running" && row.get::<bool, _>("interrupted"))
    });
    if may_reuse {
        let run = crate::test_resources::entry_run(conn, entry).await?;
        if let Some(assets) =
            next_forms::reuse_published(conn, entry, editor, run.as_deref()).await?
        {
            return Ok(Status::Reused {
                assets,
                test_run: run,
            });
        }
    }
    let Some(row) = row else {
        return Ok(Status::Missing(key));
    };
    match row.get::<&str, _>("state") {
        "ready" => {
            *editor = serde_json::from_value(row.get("form_editor")).map_err(AppError::internal)?;
            Ok(Status::Ready)
        }
        "failed" => Ok(Status::Failed {
            key,
            message: row.get("failure"),
            node: row
                .get::<Option<Uuid>, _>("failure_node_id")
                .unwrap_or(entry),
        }),
        _ if row.get::<bool, _>("interrupted") => Ok(Status::Failed {
            key,
            node: entry,
            message: "词形配音准备已中断，请重试检查发布。".into(),
        }),
        _ => Ok(Status::Running {
            node: row
                .get::<Option<Uuid>, _>("progress_node_id")
                .unwrap_or(entry),
            message: row
                .get::<Option<String>, _>("progress")
                .unwrap_or_else(|| "正在准备词形配音".into()),
        }),
    }
}

/// One publisher may resume another publisher's partial preparation. The
/// receipt is a temporary reference for the current publisher only; never
/// grant general word readers access to working or outdated recordings.
/// Isolated test batches must keep the existing actor-only access path.
pub(crate) async fn can_read_prepared_form_audio(
    pool: &sqlx::PgPool,
    access: &permissions::AdminAuthorization,
    asset: Uuid,
) -> Result<bool, AppError> {
    if !access.has("words.access") || !access.has("words.publish") {
        return Ok(false);
    }
    let mut conn = pool.acquire().await.map_err(AppError::internal)?;
    let receipt: Option<(Uuid, String, Vec<Uuid>)> = sqlx::query_as(
        "SELECT e.owner_id,p.catalog_key,
             ARRAY(SELECT DISTINCT s.owner_id FROM lexicon_next.sentence_references sr
                   JOIN lexicon_next.sentences s ON s.id=sr.sentence_id WHERE sr.entry_id=e.id)
         FROM lexicon_next.form_audio_preparation_assets r
         JOIN lexicon_next.form_audio_preparations p ON p.entry_id=r.entry_id AND p.state='ready'
         JOIN lexicon_next.entries e ON e.id=p.entry_id AND e.status<>'archived'
           AND e.revision=p.revision AND e.lifecycle_revision=p.lifecycle_revision
         JOIN lexicon.audio_generations g ON g.asset_id=r.asset_id AND g.state='ready'
         LEFT JOIN lexicon_next.test_resource_entries t ON t.entry_id=e.id
         WHERE r.asset_id=$1 AND g.test_run_id IS NULL AND t.run_id IS NULL",
    )
    .bind(asset)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    let Some((owner, key, sentence_owners)) = receipt else {
        return Ok(false);
    };
    if access.require_owned_action("words.publish", owner).is_err()
        || sentence_owners.iter().any(|owner| {
            !access.has("sentences.access")
                || access
                    .require_owned_action("sentences.publish", *owner)
                    .is_err()
        })
    {
        return Ok(false);
    }
    Ok(key == catalog_key(&mut conn).await?)
}

/// Pin each successful output before attempting the next voice. A different
/// authorized publisher can resume a partially failed check without paying twice.
pub(crate) async fn retain_prepared_form_audio(
    pool: &sqlx::PgPool,
    entry: Uuid,
    job: Uuid,
    asset: Uuid,
    run: Option<&str>,
) -> Result<(), AppError> {
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    lock_list_writers(&mut tx).await?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM lexicon_next.form_audio_preparations p
         JOIN lexicon_next.entries e ON e.id=p.entry_id AND e.revision=p.revision
                                    AND e.lifecycle_revision=p.lifecycle_revision
         WHERE p.entry_id=$1 AND p.job_id=$2 AND p.state='running' AND e.status<>'archived')",
    )
    .bind(entry)
    .bind(job)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if run.is_some() {
        super::test_purge::ensure_lifecycle_available(&mut tx, entry).await?;
    }
    if !current {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "词条或配音任务已变化，请重新检查发布",
        ));
    }
    validate_assets(&mut tx, entry, &[asset], run).await?;
    sqlx::query(
        "INSERT INTO lexicon_next.form_audio_preparation_assets(entry_id,asset_id) VALUES($1,$2)
                 ON CONFLICT(entry_id,asset_id) DO UPDATE SET retained_at=clock_timestamp()",
    )
    .bind(entry)
    .bind(asset)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)
}

pub(super) async fn validate_assets(
    conn: &mut PgConnection,
    entry: Uuid,
    assets: &[Uuid],
    run: Option<&str>,
) -> Result<(), AppError> {
    // Use the same lock and fresh-snapshot order as reclamation and draft binding.
    sqlx::query("SELECT id FROM lexicon.audio_assets WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(assets)
        .fetch_all(&mut *conn)
        .await
        .map_err(AppError::internal)?;
    let ready: i64 = sqlx::query_scalar(
            "SELECT count(*)
         FROM lexicon.audio_assets a JOIN lexicon.audio_generations g ON a.id=g.asset_id
             WHERE a.id=ANY($1) AND a.reclamation_started_at IS NULL AND g.state='ready'
               AND g.test_run_id IS NOT DISTINCT FROM $2
               AND NOT EXISTS (SELECT 1 FROM lexicon_next.audio_asset_references r WHERE r.asset_id=a.id AND r.entry_id<>$3)
               AND NOT EXISTS (SELECT 1 FROM lexicon_next.publication_audio_references r WHERE r.asset_id=a.id AND r.resource_id<>$3)
               AND NOT EXISTS (SELECT 1 FROM lexicon_next.form_audio_preparation_assets r WHERE r.asset_id=a.id AND r.entry_id<>$3)
               AND NOT EXISTS (SELECT 1 FROM lexicon_next.sentence_audio_asset_references r WHERE r.asset_id=a.id)
               AND NOT EXISTS (SELECT 1 FROM lexicon.v3_audio_asset_references r WHERE r.asset_id=a.id)
               AND NOT EXISTS (SELECT 1 FROM lexicon.shared_sentence_audio_asset_references r WHERE r.asset_id=a.id)
               AND NOT EXISTS (SELECT 1 FROM learning_question_audio r WHERE r.asset_id=a.id)"
        )
    .bind(assets)
    .bind(run)
    .bind(entry)
    .fetch_one(&mut *conn)
    .await.map_err(AppError::internal)?;
    if ready != assets.len() as i64 {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            None,
            "词形音频已失效，请重试检查发布",
        ));
    }
    Ok(())
}

pub(super) struct Job {
    id: Uuid,
    entry: Uuid,
    base: NextPublicationBase,
    key: String,
    editor: SharedFormsStepContentV3,
}

impl Job {
    /// Called under the same entry lock as preview and publish.
    pub(super) async fn claim(
        conn: &mut PgConnection,
        entry: Uuid,
        base: NextPublicationBase,
        key: String,
        editor: SharedFormsStepContentV3,
    ) -> Result<Self, AppError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO lexicon_next.form_audio_preparations
             (entry_id,job_id,revision,lifecycle_revision,catalog_key,state)
             VALUES ($1,$2,$3,$4,$5,'running')
             ON CONFLICT(entry_id) DO UPDATE SET job_id=excluded.job_id,revision=excluded.revision,
                 lifecycle_revision=excluded.lifecycle_revision,catalog_key=excluded.catalog_key,
                 state='running',heartbeat=clock_timestamp(),form_editor=NULL,failure=NULL,failure_node_id=NULL,progress=NULL,progress_node_id=NULL",
        )
        .bind(entry)
    .bind(id)
    .bind(base.base_revision)
    .bind(base.base_lifecycle_revision)
    .bind(&key)
        .execute(conn)
    .await.map_err(AppError::internal)?;
        Ok(Self {
            id,
            entry,
            base,
            key,
            editor,
        })
    }

    async fn render(
        &mut self,
        state: &AppState,
        auth: &AdminAuth,
        run: Option<&str>,
    ) -> Result<(), AppError> {
        let assets =
            next_forms::prepare(state, auth, self.entry, &mut self.editor, run, self.id).await?;
        let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
        permissions::lock_session(&mut tx, auth, "words.publish").await?;
        lock_list_writers(&mut tx).await?;
        let (owner, revision, lifecycle): (Uuid, i64, i64) = sqlx::query_as(
            "SELECT owner_id,revision,lifecycle_revision FROM lexicon_next.entries WHERE id=$1 FOR UPDATE"
        )
    .bind(self.entry)
    .fetch_one(&mut *tx)
    .await.map_err(AppError::internal)?;
        permissions::lock(&mut tx, auth.subject)
            .await?
            .require_owned_action("words.publish", owner)?;
        if let Some(run) = run {
            crate::test_resources::lock_run(&mut tx, auth.subject, run).await?;
        }
        if revision != self.base.base_revision
            || lifecycle != self.base.base_lifecycle_revision
            || self.key != catalog_key(&mut tx).await?
        {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "词条或语音配置已变化，请重新检查发布",
            ));
        }
        let updated = sqlx::query(
            "UPDATE lexicon_next.form_audio_preparations SET state='ready',form_editor=$3,failure=NULL,heartbeat=clock_timestamp()
             WHERE entry_id=$1 AND job_id=$2 AND state='running'",
        )
    .bind(self.entry)
    .bind(self.id)
    .bind(sqlx::types::Json(&self.editor))
            .execute(&mut *tx)
    .await.map_err(AppError::internal)?;
        if updated.rows_affected() == 0 {
            return Ok(());
        }
        validate_assets(&mut tx, self.entry, &assets, run).await?;
        sqlx::query("DELETE FROM lexicon_next.form_audio_preparation_assets WHERE entry_id=$1 AND asset_id<>ALL($2)")
            .bind(self.entry)
    .bind(&assets)
    .execute(&mut *tx)
    .await.map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)
    }

    pub(super) async fn run(
        mut self,
        state: AppState,
        auth: AdminAuth,
        run: Option<String>,
    ) -> Result<(), AppError> {
        let job_id = self.id;
        let entry = self.entry;
        let result = render_with_heartbeat(self.render(&state, &auth, run.as_deref()), || {
            let pool = &state.pool;
            async move {
                let _ = sqlx::query(
                    "UPDATE lexicon_next.form_audio_preparations SET heartbeat=clock_timestamp()
                     WHERE entry_id=$1 AND job_id=$2 AND state='running'",
                )
                .bind(entry)
                .bind(job_id)
                .execute(pool)
                .await;
            }
        })
        .await;
        if let Err(err) = &result {
            let issue = err.first_field_issue();
            let message = issue.map_or_else(|| err.to_string(), |issue| issue.message.clone());
            sqlx::query(
                "UPDATE lexicon_next.form_audio_preparations SET state='failed',failure=$3,failure_node_id=$4,heartbeat=clock_timestamp()
                 WHERE entry_id=$1 AND job_id=$2 AND state='running'",
            )
            .bind(entry)
            .bind(job_id)
            .bind(message)
            .bind(issue.map(|issue| issue.node_id))
            .execute(&state.pool)
            .await
            .map_err(AppError::internal)?;
        }
        result
    }
}

async fn render_with_heartbeat<T, P: Future<Output = ()>>(
    render: impl Future<Output = T>,
    mut refresh: impl FnMut() -> P,
) -> T {
    let maintain_heartbeat = async {
        let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
        heartbeat.tick().await;
        loop {
            heartbeat.tick().await;
            refresh().await;
        }
    };
    // Keep polling the renderer while the heartbeat waits for a connection or row lock.
    tokio::select! {
        result = render => result,
        () = maintain_heartbeat => unreachable!("heartbeat runs until rendering completes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Notify;

    #[tokio::test(start_paused = true)]
    async fn rendering_can_release_a_lock_while_the_heartbeat_waits_for_it() {
        let heartbeat_started = Notify::new();
        let result = tokio::time::timeout(
            Duration::from_secs(21),
            render_with_heartbeat(async { heartbeat_started.notified().await }, || async {
                heartbeat_started.notify_one();
                std::future::pending::<()>().await;
            }),
        )
        .await;
        assert!(
            result.is_ok(),
            "a stalled heartbeat must not block rendering"
        );
    }
}
