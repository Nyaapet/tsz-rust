//! The preview fingerprint binds both the recipients and the authorised teaching content.
//! A receipt is checked before the revision so an uncertain response can be retried.
pub(super) mod assignment;
use super::{
    common::*,
    model::*,
    reports,
    sources::{self, QuestionMode, Scope},
};
use crate::{
    error::AppError, learning_tasks::plans::dto::PracticeQuestionType, platform::hash_json,
    state::AppState,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(super) fn fingerprint(value: &impl Serialize) -> Result<String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    Ok(URL_SAFE_NO_PAD.encode(hash_json(value)?))
}

#[derive(Clone, Serialize, sqlx::FromRow, PartialEq)]
struct Recipient {
    member_id: Uuid,
    student_id: Uuid,
    class_id: Uuid,
    profile: Option<String>,
    student_name: String,
}
async fn roster(tx: &mut Tx<'_>, ids: &[Uuid]) -> Result<Vec<Recipient>> {
    sqlx::query_as("SELECT m.id member_id,m.student_id,m.class_id,COALESCE(u.display_name,'') AS student_name,s.cefr_level || '/' || s.english_variant AS profile
        FROM class_members m JOIN users u ON u.id=m.student_id LEFT JOIN student_profiles s ON s.user_id=u.id
        WHERE m.class_id=ANY($1) AND m.status='approved' AND u.status='active'
        AND NOT EXISTS(SELECT FROM account_deletion_requests d WHERE d.user_id=u.id AND d.status='pending' AND d.effective_at<=clock_timestamp())
        ORDER BY m.student_id,m.class_id")
        .bind(ids).fetch_all(&mut **tx).await.map_err(AppError::internal)
}

pub(super) async fn receipt(
    tx: &mut Tx<'_>,
    owner: Uuid,
    key: Uuid,
    hash: &[u8],
) -> Result<Option<Uuid>> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("class/{owner}/{key}"))
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    if let Some((task, prior)) = sqlx::query_as::<_, (Uuid, Vec<u8>)>(
        "SELECT task_id,request_hash FROM class_receipts WHERE teacher_id=$1 AND key=$2",
    )
    .bind(owner)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?
    {
        if hash != prior {
            return Err(AppError::conflict(
                crate::error::ErrorCode::IdempotencyConflict,
                None,
                "幂等键已用于其他请求",
            ));
        }
        return Ok(Some(task));
    }
    Ok(None)
}
pub(super) async fn record(
    tx: &mut Tx<'_>,
    owner: Uuid,
    key: Uuid,
    hash: Vec<u8>,
    task: Uuid,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO class_receipts(teacher_id,key,request_hash,task_id) VALUES($1,$2,$3,$4)",
    )
    .bind(owner)
    .bind(key)
    .bind(hash)
    .bind(task)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

async fn distribute(tx: &mut Tx<'_>, task: Uuid, people: &[Recipient]) -> Result<()> {
    // One execution for a student even if several of the teacher's classes overlap.
    sqlx::query("WITH recipients AS (
        SELECT * FROM jsonb_to_recordset($2) AS x(member_id uuid, student_id uuid, class_id uuid, profile text)
        WHERE NOT EXISTS (SELECT FROM class_recipients r WHERE r.task_id=$1 AND r.member_id=x.member_id)
      ), works AS (
        INSERT INTO class_works(id,task_id,student_id,profile)
        SELECT gen_random_uuid(),$1,student_id,profile FROM recipients GROUP BY student_id,profile RETURNING id,student_id
      ) INSERT INTO class_recipients(task_id,class_id,student_id,work_id,member_id)
        SELECT $1,r.class_id,r.student_id,w.id,r.member_id FROM recipients r JOIN works w USING(student_id)")
        .bind(task).bind(sqlx::types::Json(people)).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}

fn counts(scope: &Scope) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    for g in &scope.goals {
        *counts.entry(g.profile.clone()).or_default() += 1
    }
    counts
}

// Existing goals remain readable when admissions pause. Only new projections are gated.
async fn enabled_profiles(
    tx: &mut Tx<'_>,
    mut profiles: BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    if profiles.iter().any(|p| p.starts_with("Pre-A1/"))
        && !sqlx::query_scalar::<_, bool>(
            "SELECT admitting FROM pre_a1_controls WHERE singleton FOR SHARE",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?
    {
        profiles.retain(|p| !p.starts_with("Pre-A1/"));
    }
    Ok(profiles)
}

async fn lock_recipients(tx: &mut Tx<'_>, people: &[Recipient]) -> Result<()> {
    let ids: Vec<_> = people.iter().map(|p| p.student_id).collect();
    sqlx::query("SELECT id FROM users WHERE id=ANY($1) ORDER BY id FOR SHARE NOWAIT")
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(|err| {
            if err.as_database_error().and_then(|db| db.code()).as_deref() == Some("55P03") {
                changed()
            } else {
                AppError::internal(err)
            }
        })?;
    Ok(())
}

async fn fixed_scope(
    tx: &mut Tx<'_>,
    owner: Uuid,
    id: Uuid,
    edit: &SourceEdit,
    write: bool,
) -> Result<(SourcePreview, Scope, Vec<Recipient>)> {
    if sources::revision(tx, id).await? != edit.revision {
        return Err(changed());
    }
    let mut people = roster(tx, &[id]).await?;
    let original = write.then(|| people.clone());
    // Preserve the assigned profile even when a student was promoted afterwards.
    let assigned: BTreeMap<Uuid, String> = sqlx::query_as(
        "SELECT r.member_id,w.profile FROM class_works w JOIN class_recipients r ON w.id=r.work_id
        WHERE w.task_id=$1 AND w.profile IS NOT NULL AND w.closed_progress IS NULL",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?
    .into_iter()
    .collect();
    for person in &mut people {
        if let Some(profile) = assigned.get(&person.member_id) {
            person.profile = Some(profile.clone())
        }
    }
    let mut profiles = sources::profiles();
    profiles.extend(
        people
            .iter()
            .filter_map(|p| p.profile.as_ref())
            .filter(|p| p.starts_with("Pre-A1/"))
            .cloned(),
    );
    let profiles = enabled_profiles(tx, profiles).await?;
    let scope = sources::prepare(
        tx,
        owner,
        Some(id),
        &edit.wordlist_ids,
        &edit.refresh_ids,
        &profiles,
        QuestionMode::Spelling,
    )
    .await?;
    if let Some(original) = original {
        lock_recipients(tx, &original).await?;
        if roster(tx, &[id]).await? != original {
            return Err(changed());
        }
    }
    let sizes = counts(&scope);
    let mut active: BTreeSet<_> = people.iter().filter_map(|r| r.profile.as_ref()).collect();
    if active.is_empty() {
        active.extend(&profiles)
    }
    let range: Vec<_> = active
        .iter()
        .map(|p| sizes.get(*p).copied().unwrap_or(0))
        .collect();
    let delta: Vec<_> = active.iter().filter_map(|p| scope.deltas.get(*p)).collect();
    let missing = people
        .iter()
        .filter(|person| {
            person
                .profile
                .as_deref()
                .is_some_and(|p| p.starts_with("Pre-A1/") && !sizes.contains_key(p))
        })
        .count();
    let preview = SourcePreview {
        missing_starter_students: (missing > 0 && !scope.grants.is_empty())
            .then_some(missing as i64),
        fingerprint: fingerprint(&(id, edit, &people, &scope.digest))?,
        member_count: people.len() as i64,
        added: delta.iter().map(|d| d.0).max().unwrap_or(0),
        removed: delta.iter().map(|d| d.1).max().unwrap_or(0),
        private_count: scope
            .grants
            .iter()
            .filter(|g| g.public_generation.is_none())
            .count() as i64,
        min_questions: range.iter().min().copied().unwrap_or(0),
        max_questions: range.iter().max().copied().unwrap_or(0),
    };
    Ok((preview, scope, people))
}
pub(super) async fn preview_sources(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    input: SourceEdit,
) -> Result<SourcePreview> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, false).await?;
    Ok(fixed_scope(&mut tx, owner, id, &input, false).await?.0)
}

pub(super) async fn save_sources(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    input: ConfirmSources,
) -> Result<()> {
    let mut tx = teacher(state, owner).await?;
    let hash = hash_json(&(id, &input))?;
    if receipt(&mut tx, owner, input.idempotency_key, &hash)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let name = owned(&mut tx, owner, id, true).await?;
    let repair = input.revision > 0
        && input.refresh_ids.is_empty()
        && !input.wordlist_ids.is_empty()
        && sqlx::query_scalar::<_, Uuid>(
            "SELECT wordlist_id FROM class_sources WHERE task_id=$1 ORDER BY position",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::internal)?
            == input.wordlist_ids;
    if input.revision > 0 && !repair {
        reports::archive_fixed(&mut tx, id).await?;
    }
    let edit = SourceEdit {
        wordlist_ids: input.wordlist_ids,
        refresh_ids: input.refresh_ids,
        revision: input.revision,
    };
    let (preview, scope, people) = fixed_scope(&mut tx, owner, id, &edit, true).await?;
    if input.fingerprint != preview.fingerprint {
        return Err(changed());
    }
    if preview.missing_starter_students.is_some() {
        return Err(invalid("启蒙学生没有可练目标，请更换词表或调整接收对象"));
    }
    if repair {
        let old: BTreeSet<String> =
            sqlx::query_scalar("SELECT DISTINCT profile FROM class_goals WHERE task_id=$1")
                .bind(id)
                .fetch_all(&mut *tx)
                .await
                .map_err(AppError::internal)?
                .into_iter()
                .collect();
        let additional: Vec<_> = scope
            .goals
            .into_iter()
            .filter(|g| g.profile.starts_with("Pre-A1/") && !old.contains(&g.profile))
            .collect();
        if !additional.is_empty() {
            sources::insert_goals(&mut tx, id, &additional).await?;
            sqlx::query("UPDATE class_tasks SET revision=revision+1 WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
        }
        distribute(&mut tx, id, &people).await?;
        record(&mut tx, owner, input.idempotency_key, hash, id).await?;
        return tx.commit().await.map_err(AppError::internal);
    }
    if !scope.grants.is_empty() && scope.goals.is_empty() {
        return Err(invalid("没有可练的学习目标"));
    }
    sqlx::query("INSERT INTO class_tasks(id,teacher_id,name,kind,question_type) VALUES($1,$2,$3,'fixed','spelling')
        ON CONFLICT(id) DO UPDATE SET revision=class_tasks.revision+1, scope_revision=class_tasks.scope_revision+1")
        .bind(id).bind(owner).bind(format!("{name} · 班级长期任务")).execute(&mut *tx).await.map_err(AppError::internal)?;
    sqlx::query("INSERT INTO class_targets(task_id,class_id) VALUES($1,$1) ON CONFLICT DO NOTHING")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    sources::store(&mut tx, id, &scope).await?;
    distribute(&mut tx, id, &people).await?;
    sqlx::query("UPDATE class_works SET started_at=NULL,added=COALESCE(($2::jsonb->profile->>0)::int,0),removed=COALESCE(($2::jsonb->profile->>1)::int,0)
        WHERE task_id=$1 AND EXISTS(SELECT FROM class_recipients r JOIN class_members m ON m.id=r.member_id WHERE r.work_id=class_works.id AND m.status='approved')")
        .bind(id).bind(sqlx::types::Json(&scope.deltas)).execute(&mut *tx).await.map_err(AppError::internal)?;
    record(&mut tx, owner, input.idempotency_key, hash, id).await?;
    tx.commit().await.map_err(AppError::internal)
}

pub(super) fn type_available(state: &AppState, kind: PracticeQuestionType) -> bool {
    match kind {
        PracticeQuestionType::FollowAlong => state.follow_along_speech.is_some(),
        PracticeQuestionType::Translation => state.translation_reviewer.is_some(),
        _ => true,
    }
}

async fn assignment(
    state: &AppState,
    tx: &mut Tx<'_>,
    owner: Uuid,
    d: &TaskDraft,
    write: bool,
) -> Result<(TaskPreview, Scope, Vec<Recipient>)> {
    let ids: BTreeSet<Uuid> = d.class_ids.iter().copied().collect();
    if ids.len() != d.class_ids.len()
        || !(1..=100).contains(&ids.len())
        || !(1..=5).contains(&d.wordlist_ids.len())
        || !(1..=50).contains(&d.name.trim().chars().count())
        || d.name.chars().any(char::is_control)
    {
        return Err(invalid("请检查任务名称、班级、词表和题型"));
    }
    let available: Vec<_> = d
        .question_types
        .iter()
        .flatten()
        .copied()
        .filter(|kind| type_available(state, *kind))
        .collect();
    let mode = match (d.question_type.as_str(), d.question_types.as_deref()) {
        ("spelling", None) => QuestionMode::Spelling,
        ("mixed", None) => QuestionMode::LegacyMixed,
        ("configured", Some(kinds))
            if !kinds.is_empty() && kinds.iter().collect::<BTreeSet<_>>().len() == kinds.len() =>
        {
            QuestionMode::Configured(&available)
        }
        _ => return Err(invalid("请选择至少一种不重复的题型")),
    };
    let day = today(tx).await?;
    match d.kind.as_str() {
        "daily"
            if d.daily_count.is_some_and(|n| (1..=999).contains(&n))
                && match (d.start_date, d.end_date) {
                    (Some(a), Some(b)) => a >= day && b >= a,
                    (None, None) => true,
                    _ => false,
                } => {}
        "longterm" if d.daily_count.is_none() && d.start_date.is_none() && d.end_date.is_none() => {
        }
        _ => return Err(invalid("任务类型、每日题量或日期计划无效")),
    }
    let mut classes = Vec::new();
    for id in ids {
        let name = owned(tx, owner, id, write).await?;
        classes.push(ClassTarget {
            id,
            name,
            member_count: 0,
        });
    }
    let people = roster(tx, &d.class_ids).await?;
    for c in &mut classes {
        c.member_count = people.iter().filter(|r| r.class_id == c.id).count() as i64;
    }
    let learners: BTreeMap<_, _> = people
        .iter()
        .map(|r| (r.student_id, r.profile.as_ref()))
        .collect();
    let profiles =
        enabled_profiles(tx, learners.values().filter_map(|p| p.cloned()).collect()).await?;
    let scope = sources::prepare(tx, owner, None, &d.wordlist_ids, &[], &profiles, mode).await?;
    if write {
        lock_recipients(tx, &people).await?;
        if roster(tx, &d.class_ids).await? != people {
            return Err(changed());
        }
    }
    let sizes = counts(&scope);
    let eligible: Vec<_> = learners
        .values()
        .filter_map(|p| sizes.get((*p)?).copied())
        .collect();
    let max_questions = eligible.iter().copied().max().unwrap_or(0);
    let insufficient_days = match (d.start_date, d.end_date, d.daily_count) {
        (Some(a), Some(b), Some(n)) => ((b - a).num_days() + 1) * n < max_questions,
        _ => false,
    };
    let missing_question_types = d.question_types.as_ref().map(|kinds| {
        let available: BTreeSet<_> = scope
            .goals
            .iter()
            .map(|g| g.exercise.question_type())
            .collect();
        kinds
            .iter()
            .copied()
            .filter(|kind| !available.contains(kind))
            .collect()
    });
    let preview = TaskPreview {
        missing_question_types,
        fingerprint: fingerprint(&(d, &people, &scope.digest, day))?,
        classes,
        participating: eligible.len() as i64,
        excluded: (learners.len() - eligible.len()) as i64,
        missing_settings: learners.values().filter(|s| s.is_none()).count() as i64,
        min_questions: eligible.iter().copied().min().unwrap_or(0),
        max_questions,
        insufficient_days,
        private_count: scope
            .grants
            .iter()
            .filter(|g| g.public_generation.is_none())
            .count() as i64,
    };
    Ok((preview, scope, people))
}
pub(super) async fn preview_task(
    state: &AppState,
    owner: Uuid,
    draft: TaskDraft,
) -> Result<TaskPreview> {
    let mut tx = teacher(state, owner).await?;
    Ok(assignment(state, &mut tx, owner, &draft, false).await?.0)
}
pub(super) async fn publish(
    state: &AppState,
    owner: Uuid,
    input: PublishTask,
) -> Result<ClassTask> {
    let mut tx = teacher(state, owner).await?;
    let hash = hash_json(&input)?;
    let mut publication_day = None;
    let id = if let Some(id) = receipt(&mut tx, owner, input.idempotency_key, &hash).await? {
        id
    } else {
        let d = &TaskDraft {
            name: input.name,
            kind: input.kind,
            question_type: input.question_type,
            question_types: input.question_types,
            wordlist_ids: input.wordlist_ids,
            class_ids: input.class_ids,
            daily_count: input.daily_count,
            start_date: input.start_date,
            end_date: input.end_date,
        };
        if d.kind == "daily" {
            publication_day = Some(today(&mut tx).await?);
        }
        let (preview, scope, people) = assignment(state, &mut tx, owner, d, true).await?;
        if input.fingerprint != preview.fingerprint {
            return Err(changed());
        }
        let sizes = counts(&scope);
        if people.iter().any(|p| {
            p.profile
                .as_deref()
                .is_some_and(|l| l.starts_with("Pre-A1/") && !sizes.contains_key(l))
        }) {
            return Err(invalid("启蒙学生没有可练目标，请更换词表或调整接收对象"));
        }
        if preview.insufficient_days || preview.participating == 0 {
            return Err(invalid("请检查接收学生和可用学习日"));
        }
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO class_tasks(id,teacher_id,name,kind,question_type,daily_count,start_date,end_date,question_types)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(id).bind(owner).bind(d.name.trim()).bind(&d.kind).bind(&d.question_type)
            .bind(d.daily_count.map(|n|n as i32)).bind(d.start_date).bind(d.end_date)
            .bind(d.question_types.as_ref().map(sqlx::types::Json))
            .execute(&mut *tx).await.map_err(AppError::internal)?;
        sqlx::query("INSERT INTO class_targets(task_id,class_id) SELECT $1,unnest($2::uuid[])")
            .bind(id)
            .bind(&d.class_ids)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        sources::store(&mut tx, id, &scope).await?;
        distribute_eligible(&mut tx, id, people, &scope).await?;
        record(&mut tx, owner, input.idempotency_key, hash, id).await?;
        id
    };
    let summary = reports::summary(&mut tx, id, None).await?.0;
    if let Some(day) = publication_day
        && day != today(&mut tx).await?
    {
        return Err(changed());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(summary)
}

fn exclusion(person: &Recipient, sizes: &BTreeMap<String, i64>) -> Option<&'static str> {
    match person.profile.as_ref() {
        None => Some("missing_settings"),
        Some(p) if !sizes.contains_key(p) => Some("no_questions"),
        _ => None,
    }
}

async fn distribute_eligible(
    tx: &mut Tx<'_>,
    task: Uuid,
    people: Vec<Recipient>,
    scope: &Scope,
) -> Result<()> {
    let sizes = counts(scope);
    let mut eligible = Vec::new();
    let mut excluded = Vec::new();
    for person in people {
        if let Some(reason) = exclusion(&person, &sizes) {
            excluded.push(serde_json::json!({"member_id":person.member_id,"student_id":person.student_id,"class_id":person.class_id,"reason":reason}));
        } else {
            eligible.push(person)
        }
    }
    if !excluded.is_empty() {
        sqlx::query("INSERT INTO class_task_exclusions(task_id,class_id,member_id,student_id,reason)
            SELECT $1,x.class_id,x.member_id,x.student_id,x.reason FROM jsonb_to_recordset($2) AS x(class_id uuid,member_id uuid,student_id uuid,reason text)")
            .bind(task).bind(sqlx::types::Json(excluded)).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    distribute(tx, task, &eligible).await
}
