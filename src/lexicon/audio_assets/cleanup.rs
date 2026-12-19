use std::{sync::Arc, time::Duration};

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::platform::storage::{ObjectKey, ObjectStore};

const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// 零引用资产的宽限期。它保护的是「已 confirm 但还没保存进草稿」的那一段：
/// 管理员选完文件去开会、回来再保存，中间资产一直是零引用。
/// 与 `audio/uploads/` 的生命周期规则同为 7 天，两处一起改。
const GRACE_DAYS: i32 = 7;

/// 一轮最多回收多少条，避免突发的对象存储流量。
const BATCH: usize = 100;

/// 单次对象删除的时限。这一步跨在资产行的排他锁与一个数据库连接上，底座的 OSS operator
/// 没有配 HTTP 超时，不设时限的话一次挂死的 DELETE 会让回收在本进程内**静默**停摆
/// （`reclaim_once` 还没返回，错误分支也不会触发），同时把引用同一条资产的词义保存
/// 顶在 `FOR SHARE` 上无限期等待。
const DELETE_TIMEOUT: Duration = Duration::from_secs(30);

/// 周期性回收失去全部引用的音频资产：先删对象再删行。
///
/// 顺序不能反。先删行的话，一旦对象删除失败，这个对象就再也没有任何记录指向它——
/// `ObjectStore` 没有 `list`（`docs/object-storage-design.md` §4），`assets/` 前缀又不能挂
/// 按年龄回收的生命周期规则（那会误删正式资产），于是它成为永久且不可发现的垃圾。
/// 反过来先删对象、行没删掉，下一轮会重来一次：`delete` 是幂等的，重复删只是一次 no-op。
pub(crate) fn run_worker(
    pool: PgPool,
    storage: Option<Arc<dyn ObjectStore>>,
    workers: &mut crate::deployment_workers::Workers,
) {
    let Some(storage) = storage else {
        // 没配 audio 空间的环境根本不会产生资产，跑这个 worker 只是白占一个任务。
        return;
    };
    workers.spawn("lexicon/audio_assets/cleanup", |mut stop| async move {
        let mut delay = std::time::Duration::ZERO;
        while crate::deployment_workers::next(&mut stop, tokio::time::sleep(delay)).await {
            delay = INTERVAL;
            match reclaim_until_shutdown(&pool, &storage, || *stop.borrow()).await {
                Ok(0) => {}
                Ok(deleted) => tracing::info!(deleted, "audio assets reclaimed"),
                Err(error) => tracing::error!(
                    error_kind = crate::safe_log::error_kind(&error),
                    operation = "audio_asset_cleanup",
                    "audio asset cleanup failed"
                ),
            }
        }
    });
}

/// 先持锁标记回收并提交，再用独立事务串行删除对象与记录。
///
/// 锁是必须的。不加锁的话，「查到零引用」与「删对象」之间有一个窗口，
/// 管理员恰好在这一刻把这条资产存进草稿，就会得到一条引用完好、对象已被删掉的资产——
/// 线上播不出声且不可恢复。保存路径的校验对同一行取 `FOR UPDATE`，于是两者必然串行：
/// 要么保存先拿到锁、worker 随后看到引用而跳过，要么 worker 先标记、保存的校验拒绝该资产。
/// 标记必须先提交：对象可能已删除但响应丢失，失败回滚不能让资产再次被引用。
/// 锁只在一次对象删除期间持有，且只挡住引用同一条资产的保存。
pub async fn reclaim_once(
    pool: &PgPool,
    storage: &Arc<dyn ObjectStore>,
) -> Result<usize, sqlx::Error> {
    reclaim_until_shutdown(pool, storage, || false).await
}

async fn reclaim_until_shutdown(
    pool: &PgPool,
    storage: &Arc<dyn ObjectStore>,
    shutting_down: impl Fn() -> bool,
) -> Result<usize, sqlx::Error> {
    expire_form_audio_preparations(pool).await?;
    let mut deleted = 0;
    // 删不掉的行会被 rollback 放回候选集，不记下来就会在同一轮里被反复选中，
    // 一个坏对象足以把这一轮的名额全部耗光、挡住其余资产的回收。
    let mut skipped: Vec<Uuid> = Vec::new();
    for _ in 0..BATCH {
        if shutting_down() {
            break;
        }
        let mut tx = pool.begin().await?;
        let row = sqlx::query(
            r#"
            SELECT asset.id, asset.object_key
            FROM lexicon.audio_assets asset
            WHERE asset.created_at < now() - make_interval(days => $1)
              AND asset.id <> ALL($2)
              -- Managed test generations keep their version journal until the exact purge.
              AND NOT EXISTS (SELECT 1 FROM lexicon.audio_generations g WHERE g.asset_id=asset.id AND g.test_run_id IS NOT NULL)
              AND NOT EXISTS (
                  SELECT 1 FROM lexicon.v3_audio_asset_references reference
                  WHERE reference.asset_id = asset.id
              )
              AND NOT EXISTS (
                  SELECT 1 FROM lexicon.shared_sentence_audio_asset_references reference
                  WHERE reference.asset_id = asset.id
              )
              AND NOT EXISTS (SELECT 1 FROM lexicon_next.audio_asset_references reference WHERE reference.asset_id = asset.id)
              AND NOT EXISTS (SELECT 1 FROM lexicon_next.sentence_audio_asset_references reference WHERE reference.asset_id=asset.id)
              AND NOT EXISTS (SELECT 1 FROM lexicon_next.form_audio_preparation_assets r WHERE r.asset_id=asset.id)
              AND NOT EXISTS (SELECT 1 FROM lexicon_next.publication_audio_references reference WHERE reference.asset_id=asset.id)
              AND NOT EXISTS (SELECT 1 FROM dictation_batch_items i JOIN dictation_batches b ON i.batch_id=b.id WHERE i.asset_id=asset.id AND b.state NOT IN ('revoked','completed'))
              AND NOT EXISTS (SELECT 1 FROM learning_question_audio reference WHERE reference.asset_id = asset.id)
            ORDER BY asset.created_at
            LIMIT 1
            FOR UPDATE OF asset SKIP LOCKED
            "#,
        )
        .bind(GRACE_DAYS)
        .bind(&skipped)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            break;
        };

        let id: Uuid = row.get("id");
        // 候选查询的语句快照可能早于并发保存提交。持有资产排他锁后，
        // 用新的 READ COMMITTED 快照再次确认，不能先删对象再靠 FK 拒绝删行。
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM lexicon.v3_audio_asset_references WHERE asset_id = $1 UNION ALL SELECT 1 FROM lexicon.shared_sentence_audio_asset_references WHERE asset_id = $1 UNION ALL SELECT 1 FROM dictation_batch_items i JOIN dictation_batches b ON i.batch_id=b.id WHERE i.asset_id=$1 AND b.state NOT IN ('revoked','completed') UNION ALL SELECT 1 FROM learning_question_audio WHERE asset_id = $1 UNION ALL SELECT 1 FROM lexicon_next.audio_asset_references WHERE asset_id = $1 UNION ALL SELECT 1 FROM lexicon_next.sentence_audio_asset_references WHERE asset_id=$1 UNION ALL SELECT 1 FROM lexicon_next.form_audio_preparation_assets WHERE asset_id=$1 UNION ALL SELECT 1 FROM lexicon_next.publication_audio_references WHERE asset_id=$1)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        let recent: bool = sqlx::query_scalar("SELECT created_at >= now() - make_interval(days => $2) FROM lexicon.audio_assets WHERE id=$1")
            .bind(id).bind(GRACE_DAYS).fetch_one(&mut *tx).await?;
        if referenced || recent {
            tx.rollback().await?;
            skipped.push(id);
            continue;
        }
        let object_key: String = row.get("object_key");
        let Ok(key) = ObjectKey::parse(object_key) else {
            // 库里的键不合法说明写入侧出过 bug，删不了也报不出去；留着行以便排查。
            tracing::error!(
                asset_id = %id,
                operation = "audio_asset_key",
                "stored audio asset key is not a valid object key; skipping reclamation"
            );
            tx.rollback().await?;
            skipped.push(id);
            continue;
        };
        sqlx::query(
            "UPDATE lexicon.audio_assets SET reclamation_started_at = COALESCE(reclamation_started_at, now()) WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        // 另一 worker 可能已接手或删完；只让取得行锁的一方执行对象删除。
        let mut tx = pool.begin().await?;
        let locked: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM lexicon.audio_assets WHERE id = $1 AND reclamation_started_at IS NOT NULL FOR UPDATE SKIP LOCKED",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            tx.rollback().await?;
            skipped.push(id);
            continue;
        }
        let deleted_object = match tokio::time::timeout(DELETE_TIMEOUT, storage.delete(&key)).await
        {
            Ok(result) => result.map_err(|error| crate::safe_log::error_kind(&error)),
            Err(_) => Err("storage_timeout"),
        };
        if let Err(error) = deleted_object {
            tracing::warn!(
                asset_id = %id,
                error_kind = error,
                operation = "storage_delete",
                "audio asset object delete failed; row kept for the next round"
            );
            tx.rollback().await?;
            skipped.push(id);
            continue;
        }
        sqlx::query("DELETE FROM lexicon.audio_assets WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        deleted += 1;
    }
    Ok(deleted)
}

// Preparation receipts are temporary. Published audio has its own references;
// abandoned checks and superseded partial results must not pin objects forever.
async fn expire_form_audio_preparations(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH expired AS (
            SELECT entry_id FROM lexicon_next.form_audio_preparations
            WHERE heartbeat < now() - make_interval(days => $1)
            ORDER BY heartbeat LIMIT $2 FOR UPDATE SKIP LOCKED
         )
         DELETE FROM lexicon_next.form_audio_preparations p
         USING expired WHERE p.entry_id=expired.entry_id",
    )
    .bind(GRACE_DAYS)
    .bind(BATCH as i64)
    .execute(pool)
    .await?;
    sqlx::query(
        "WITH expired AS (
            SELECT a.entry_id,a.asset_id FROM lexicon_next.form_audio_preparation_assets a
            JOIN lexicon_next.form_audio_preparations p ON p.entry_id=a.entry_id
            WHERE p.state<>'ready' AND a.retained_at < now() - make_interval(days => $1)
            ORDER BY a.retained_at LIMIT $2 FOR UPDATE OF p,a SKIP LOCKED
         )
         DELETE FROM lexicon_next.form_audio_preparation_assets a
         USING expired WHERE a.entry_id=expired.entry_id AND a.asset_id=expired.asset_id",
    )
    .bind(GRACE_DAYS)
    .bind(BATCH as i64)
    .execute(pool)
    .await?;
    Ok(())
}
