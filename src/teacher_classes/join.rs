use super::{common::*, model::*, reports};
use crate::{
    error::{AppError, ErrorCode},
    state::AppState,
};
use uuid::Uuid;

async fn resolve(state: &AppState, user: Uuid, raw: String, apply: bool) -> Result<JoinInfo> {
    student(state, user).await?;
    let code = raw.trim().to_ascii_uppercase();
    if code.len() != 6 || !code.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err(invalid("请输入六位班级码"));
    }
    // Count even unsuccessful lookups. One bounded row per account; no raw codes are recorded.
    let attempts:i32=sqlx::query_scalar("INSERT INTO class_lookup_limits AS l VALUES($1,clock_timestamp(),1)
        ON CONFLICT(student_id) DO UPDATE SET
        window_start=CASE WHEN l.window_start<=now()-interval '1 minute' THEN now() ELSE l.window_start END,
        attempts=CASE WHEN l.window_start<=now()-interval '1 minute' THEN 1 ELSE l.attempts+1 END RETURNING attempts")
        .bind(user).fetch_one(&state.pool).await.map_err(AppError::internal)?;
    if attempts > 20 {
        return Err(AppError::rate_limited(
            ErrorCode::ClassCodeRateLimited,
            "班级码查询过于频繁，请稍后重试",
        )
        .with_retry_after(60));
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let mut info:JoinInfo=sqlx::query_as("SELECT c.id class_id,c.name class_name,c.campus_name,u.display_name teacher_name,'none'::text status
        FROM teacher_classes c JOIN users u ON u.id=c.teacher_id
        JOIN teacher_profiles t ON t.user_id=c.teacher_id AND t.verified
        WHERE c.code=$1 AND c.teacher_id<>$2 AND u.status='active' AND NOT EXISTS
        (SELECT FROM account_deletion_requests d WHERE d.user_id=u.id AND d.status='pending' AND d.effective_at<=clock_timestamp())
        FOR UPDATE OF c FOR SHARE OF t")
        .bind(code).bind(user).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(missing)?;
    info.status=sqlx::query_scalar("SELECT status FROM class_members WHERE class_id=$1 AND student_id=$2 ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(info.class_id).bind(user).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.unwrap_or(info.status);
    if apply && !matches!(info.status.as_str(), "approved" | "pending") {
        sqlx::query(
            "INSERT INTO class_members(id,class_id,student_id,status) VALUES($1,$2,$3,'pending')",
        )
        .bind(Uuid::now_v7())
        .bind(info.class_id)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        info.status = "pending".into();
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(info)
}
pub(super) async fn lookup(s: &AppState, user: Uuid, q: CodeQuery) -> Result<JoinInfo> {
    resolve(s, user, q.code, false).await
}
pub(super) async fn apply(s: &AppState, user: Uuid, input: ClassCodeInput) -> Result<JoinInfo> {
    resolve(s, user, input.code, true).await
}
pub(super) async fn mine(state: &AppState, user: Uuid) -> Result<JoinList> {
    student(state, user).await?;
    let items = sqlx::query_as::<_, JoinInfo>(
        "WITH latest AS (
            SELECT DISTINCT ON(m.class_id) m.class_id,c.name class_name,c.campus_name,
                u.display_name teacher_name,m.status,m.created_at,
                (m.status<>'approved' OR (p.verified IS TRUE AND u.status='active' AND NOT EXISTS(
                    SELECT FROM account_deletion_requests d WHERE d.user_id=u.id
                    AND d.status='pending' AND d.effective_at<=clock_timestamp()))) visible
            FROM class_members m JOIN teacher_classes c ON c.id=m.class_id
            JOIN users u ON u.id=c.teacher_id LEFT JOIN teacher_profiles p ON p.user_id=u.id
            WHERE m.student_id=$1 ORDER BY m.class_id,m.created_at DESC,m.id DESC
         )
         SELECT class_id,class_name,status,CASE WHEN visible THEN campus_name END campus_name,
                CASE WHEN visible THEN teacher_name ELSE '' END teacher_name
         FROM latest ORDER BY created_at DESC,class_id",
    )
    .bind(user)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::internal)?;
    Ok(JoinList {
        total: items.len() as i64,
        items,
    })
}
pub(super) async fn applications(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    q: ClassSearch,
) -> Result<ClassRequests> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, false).await?;
    let (q, limit, offset) = q.params()?;
    let items=sqlx::query_as("SELECT m.id,u.display_name student_name,COALESCE(u.avatar_url,'') avatar_url,m.created_at
        FROM class_members m JOIN users u ON u.id=m.student_id WHERE m.class_id=$1 AND m.status='pending'
        AND strpos(lower(u.display_name),lower($2))>0 ORDER BY m.created_at,m.id LIMIT $3 OFFSET $4")
        .bind(id).bind(q).bind(limit).bind(offset).fetch_all(&mut *tx).await.map_err(AppError::internal)?;
    let total = sqlx::query_scalar(
        "SELECT count(*) FROM class_members m JOIN users u ON u.id=m.student_id
        WHERE m.class_id=$1 AND m.status='pending' AND strpos(lower(u.display_name),lower($2))>0",
    )
    .bind(id)
    .bind(q)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    Ok(ClassRequests { items, total })
}
pub(super) async fn review(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    request: Uuid,
    input: ClassDecision,
) -> Result<()> {
    transition(
        state,
        owner,
        id,
        request,
        if input.approve {
            "approved"
        } else {
            "rejected"
        },
    )
    .await
}
pub(super) async fn remove(state: &AppState, owner: Uuid, id: Uuid, member: Uuid) -> Result<()> {
    transition(state, owner, id, member, "removed").await
}
async fn transition(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    member: Uuid,
    status: &str,
) -> Result<()> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, true).await?;
    change_membership(tx, id, member, status).await
}

pub(super) async fn leave(state: &AppState, user: Uuid, id: Uuid, member: Uuid) -> Result<()> {
    student(state, user).await?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    // Lock the class before the episode, as in review/remove. A removed episode
    // remains a valid receipt even after a new one was approved.
    sqlx::query(
        "SELECT c.id FROM teacher_classes c JOIN class_members m ON m.class_id=c.id
        WHERE c.id=$1 AND m.id=$2 AND m.student_id=$3 AND m.status IN ('approved','removed')
        FOR UPDATE OF c",
    )
    .bind(id)
    .bind(member)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(missing)?;
    change_membership(tx, id, member, "removed").await
}

async fn change_membership(mut tx: Tx<'_>, id: Uuid, member: Uuid, status: &str) -> Result<()> {
    let previous: String = sqlx::query_scalar(
        "SELECT status FROM class_members WHERE class_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(member)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(missing)?;
    if previous == status {
        return Ok(());
    }
    if previous
        != if status == "removed" {
            "approved"
        } else {
            "pending"
        }
    {
        return Err(changed());
    }
    if status != "rejected" {
        reports::before_membership_change(&mut tx, id, member).await?;
    }
    sqlx::query("UPDATE class_members SET status=$2,joined_at=CASE WHEN $2='approved' THEN clock_timestamp() ELSE joined_at END,
        removed_at=CASE WHEN $2='removed' THEN clock_timestamp() ELSE NULL END WHERE id=$1")
        .bind(member).bind(status).execute(&mut *tx).await.map_err(AppError::internal)?;
    if status == "removed" {
        // Snapshot only when the last class grant ends. Continuing students keep one live execution.
        sqlx::query("UPDATE class_works cw SET closed_revision=t.revision,closed_progress=jsonb_build_object(
            'total',v.total,'covered',v.answered,'answered',v.answered,'graded',v.answered,'correct',v.correct)
            FROM class_coverage v,class_tasks t,class_recipients old
            WHERE cw.task_id=t.id AND v.work_id=cw.id AND old.work_id=cw.id AND old.member_id=$1
             AND NOT EXISTS(SELECT FROM class_recipients r JOIN class_members m ON m.id=r.member_id
                        WHERE r.work_id=cw.id AND m.status='approved')")
            .bind(member).execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    if status == "approved" {
        sqlx::query("WITH work AS (INSERT INTO class_works(id,task_id,student_id,profile)
            SELECT gen_random_uuid(),m.class_id,m.student_id,s.cefr_level || '/' || s.english_variant
            FROM class_members m JOIN class_tasks t ON t.id=m.class_id AND t.kind='fixed'
            LEFT JOIN student_profiles s ON s.user_id=m.student_id WHERE m.id=$1 RETURNING *)
            INSERT INTO class_recipients(task_id,class_id,student_id,work_id,member_id) SELECT task_id,task_id,student_id,id,$1 FROM work")
            .bind(member).execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    tx.commit().await.map_err(AppError::internal)
}
