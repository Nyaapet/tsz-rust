use super::*;
use crate::admin::AdminAuth;
use DictationBatchState::*;
use std::collections::HashSet;

pub(super) enum Command {
    Preflight,
    Approve(ApproveDictationBatch),
    Pause,
    Resume,
    Revoke,
    Review(ReviewDictationBatch),
}

fn validate(input: &CreateDictationBatch) -> Result<()> {
    let mut sources = HashSet::new();
    let mut variants = HashSet::new();
    if input.request_id.is_nil() || !(1..=5000).contains(&input.items.len()) {
        return Err(invalid());
    }
    for c in &input.items {
        if [c.entry_id, c.publication_id, c.sense_id, c.sentence_id]
            .iter()
            .any(Uuid::is_nil)
            || ![(&c.source_id, 100), (&c.sentence, 1000), (&c.answer, 200)]
                .iter()
                .all(|(s, max)| {
                    s.trim() == s.as_str()
                        && !s.is_empty()
                        && s.chars().count() <= *max
                        && !s.chars().any(char::is_control)
                })
            || !matches!(
                c.min_level.as_str(),
                "A1" | "A2" | "B1" | "B2" | "C1" | "C2"
            )
            || !c.sentence.to_lowercase().contains(&c.answer.to_lowercase())
            || !sources.insert(&c.source_id)
            || !variants.insert((c.sentence_id, c.accent))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) async fn operator(tx: &mut Tx<'_>, auth: &AdminAuth) -> Result<(i64, i64)> {
    let versions = authority(tx, auth.subject).await?;
    if versions.0 != auth.security_version {
        return Err(AppError::unauthorized(
            ErrorCode::InvalidToken,
            "请重新登录",
        ));
    }
    Ok(versions)
}

pub(super) async fn create(
    state: &AppState,
    auth: &AdminAuth,
    input: CreateDictationBatch,
) -> Result<Uuid> {
    validate(&input)?;
    let hash = digest(&serde_json::to_vec(&input).map_err(AppError::internal)?);
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    operator(&mut tx, auth).await?;
    let id = Uuid::now_v7();
    let inserted = sqlx::query(
        "INSERT INTO dictation_batches(id,actor_id,request_id,input_hash)
         VALUES($1,$2,$3,$4) ON CONFLICT(actor_id,request_id) DO NOTHING",
    )
    .bind(id)
    .bind(auth.subject)
    .bind(input.request_id)
    .bind(&hash)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if inserted.rows_affected() == 0 {
        return sqlx::query_scalar(
            "SELECT id
             FROM dictation_batches
             WHERE actor_id=$1 AND request_id=$2 AND input_hash=$3",
        )
        .bind(auth.subject)
        .bind(input.request_id)
        .bind(hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| conflict("请求编号已用于另一份清单"));
    }
    sqlx::query(
        "INSERT INTO dictation_batch_items(id,batch_id,position,entry_id,candidate)
         SELECT gen_random_uuid(),$1,idx,(item->>'entry_id')::uuid,item
         FROM jsonb_array_elements($2) WITH ORDINALITY AS x(item,idx)",
    )
    .bind(id)
    .bind(sqlx::types::Json(&input.items))
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    event(
        &mut tx,
        id,
        "created",
        json!({"items":input.items.len(),"input_hash":hash}),
    )
    .await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(id)
}

pub(super) async fn manifest(tx: &mut Tx<'_>, id: Uuid) -> Result<(String, i64)> {
    let (body, total, ready): (String, i64, bool) = sqlx::query_as(
        "SELECT jsonb_agg(jsonb_build_array(id,candidate,pin,characters)
         ORDER BY position)::text,sum(characters),bool_and(pin IS NOT NULL AND characters>0)
         FROM dictation_batch_items
         WHERE batch_id=$1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let nonce: Option<Uuid> =
        sqlx::query_scalar("SELECT authorization_id FROM dictation_batches WHERE id=$1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    if !ready {
        return Err(conflict("未完成预检"));
    }
    Ok((
        digest(format!("dictation-v1:{id}:{nonce:?}:{body}").as_bytes()),
        total,
    ))
}

pub(super) async fn expire(tx: &mut Tx<'_>, id: Uuid) -> Result<bool> {
    let changed = sqlx::query(
        "UPDATE dictation_batches SET
             resume_state=coalesce(resume_state,state),state='expired',lease_token=NULL,lease_until=NULL
         WHERE id=$1 AND expires_at<=clock_timestamp() AND state IN
             ('generating','review','publishing','importing','paused')",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .rows_affected()>0;
    if changed {
        // Rotate the approval challenge so replaying an earlier request cannot renew it.
        let (hash, _) = manifest(tx, id).await?;
        sqlx::query("UPDATE dictation_batches SET manifest_hash=$2 WHERE id=$1")
            .bind(id)
            .bind(hash)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        event(tx, id, "expired", json!({})).await?;
    }
    Ok(changed)
}

pub(super) async fn grant(
    tx: &mut Tx<'_>,
    id: Uuid,
    actor: Uuid,
    versions: (i64, i64),
    hash: &str,
    limit: i64,
) -> Result<Uuid> {
    let grant = Uuid::now_v7();
    let updated = sqlx::query(
        "WITH grant_row AS (
         INSERT INTO dictation_batch_authorizations(
             id,batch_id,actor_id,security_version,permission_version,
             manifest_hash,max_characters,expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,transaction_timestamp()+interval '24 hours')
         RETURNING expires_at)
         UPDATE dictation_batches SET
             authorization_id=$1,expires_at=grant_row.expires_at,max_characters=$7
         FROM grant_row
         WHERE id=$2 AND spent_characters<=$7",
    )
    .bind(grant)
    .bind(id)
    .bind(actor)
    .bind(versions.0)
    .bind(versions.1)
    .bind(hash)
    .bind(limit)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if updated.rows_affected() != 1 {
        return Err(conflict("预算不能低于已使用额度"));
    }
    Ok(grant)
}

pub(super) async fn command(
    state: &AppState,
    auth: &AdminAuth,
    id: Uuid,
    cmd: Command,
) -> Result<()> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let (security, version) = operator(&mut tx, auth).await?;
    let (current, resume, hash, quoted): (
        DictationBatchState,
        Option<DictationBatchState>,
        Option<String>,
        i64,
    ) = sqlx::query_as(
        "SELECT state,resume_state,manifest_hash,quoted_characters
         FROM dictation_batches
         WHERE id=$1 AND actor_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(auth.subject)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(missing)?;
    if expire(&mut tx, id).await? {
        tx.commit().await.map_err(AppError::internal)?;
        return Err(conflict("授权已过期，请刷新后重新审批"));
    }
    let (next, kind, info) = match cmd {
        Command::Preflight if matches!(current, Draft | Blocked) => {
            sqlx::query(
                "UPDATE dictation_batch_items SET pin=NULL,characters=0,error=NULL
                 WHERE batch_id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            (Checking, "checking", json!({}))
        }
        Command::Approve(input) if matches!(current, Ready | Expired) => {
            if hash.as_deref() != Some(&input.manifest_hash)
                || input.max_characters < quoted
                || input.max_characters > 100_000_000
                || manifest(&mut tx, id).await? != (input.manifest_hash.clone(), quoted)
            {
                return Err(conflict("审批摘要或预算不符，请刷新批次"));
            }
            let bulk_limit: Option<i64> = sqlx::query_scalar(
                "SELECT (detail->>'max_characters')::bigint FROM dictation_batch_events
                 WHERE batch_id=$1 AND kind='bulk_approved' ORDER BY id LIMIT 1",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            if bulk_limit.is_some_and(|limit| input.max_characters > limit) {
                return Err(conflict("不能超过本次批量审批分配的字符上限"));
            }
            let grant = grant(
                &mut tx,
                id,
                auth.subject,
                (security, version),
                &input.manifest_hash,
                input.max_characters,
            )
            .await?;
            (
                resume.unwrap_or(Generating),
                "approved",
                json!({"grant":grant,"hash":input.manifest_hash,"max_characters":input.max_characters}),
            )
        }
        Command::Pause if matches!(current, Generating | Review | Publishing | Importing) => {
            (Paused, "paused", json!({}))
        }
        Command::Resume if current == Paused => {
            authorize_work(&mut tx, id, auth.subject, Paused).await?;
            (resume.ok_or_else(invalid)?, "resumed", json!({}))
        }
        Command::Revoke if !matches!(current, Completed | Revoked) => {
            sqlx::query(
                "UPDATE dictation_batch_authorizations SET revoked_at=clock_timestamp()
                 WHERE batch_id=$1 AND revoked_at IS NULL AND expires_at>now()",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            (Revoked, "revoked", json!({}))
        }
        Command::Review(input) if current == Review => {
            authorize_work(&mut tx, id, auth.subject, Review).await?;
            let mut seen = HashSet::new();
            if input.items.is_empty()
                || input.items.len() > 5000
                || input.items.iter().any(|r| !seen.insert(r.item_id))
            {
                return Err(invalid());
            }
            let changed = sqlx::query(
                "UPDATE dictation_batch_items i SET accepted=r.accepted,error=CASE
                     WHEN r.accepted THEN NULL ELSE i.error END
                 FROM jsonb_to_recordset($2) r(item_id uuid,sha256 text,accepted boolean)
                 WHERE i.batch_id=$1 AND i.id=r.item_id AND i.sha256=r.sha256 AND i.asset_id IS NOT NULL AND i.publication_id IS NULL",
            )
            .bind(id)
            .bind(sqlx::types::Json(&input.items))
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            if changed.rows_affected() != input.items.len() as u64 {
                return Err(conflict("验音摘要不匹配"));
            }
            let ready: bool = sqlx::query_scalar(
                "SELECT bool_and(accepted IS TRUE)
                 FROM dictation_batch_items
                 WHERE batch_id=$1",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
            (
                if ready { Publishing } else { Review },
                "reviewed",
                json!(input.items),
            )
        }
        _ => return Err(conflict("批次状态已变化，请刷新后再操作")),
    };
    sqlx::query(
        "UPDATE dictation_batches SET resume_state=CASE WHEN $2='paused' THEN state
             END,state=$2,error=NULL,lease_token=NULL,lease_until=NULL
         WHERE id=$1",
    )
    .bind(id)
    .bind(next)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    event(&mut tx, id, kind, info).await?;
    tx.commit().await.map_err(AppError::internal)
}
