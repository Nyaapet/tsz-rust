//! Pilot lessons reference immutable, reviewed public wordlist revisions. They use
//! the regular skill scheduler, signed questions, grading and review history.
use super::*;
use crate::{api::ApiJson, error::ErrorCode, state::AppState};
use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct StarterWord {
    pub spelling: String,
    pub meaning: String,
}
#[derive(Serialize, ToSchema)]
pub struct StarterGroup {
    pub id: Uuid,
    pub position: i16,
    pub title: String,
    pub level: String,
    pub words: Vec<StarterWord>,
    pub fingerprint: String,
    pub active_run_id: Option<Uuid>,
}
#[derive(Serialize, ToSchema, Default)]
pub struct StarterCourse {
    pub can_select_pre_a1: bool,
    pub completed_count: i64,
    pub total_count: i64,
    pub next_group: Option<StarterGroup>,
    pub review_group: Option<StarterGroup>,
    pub active_plan_id: Option<Uuid>,
    pub unavailable_reason: Option<String>,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartStarter {
    pub group_id: Uuid,
    pub fingerprint: String,
}
#[derive(Serialize, ToSchema)]
pub struct StarterPlan {
    pub task_id: Uuid,
    pub revision: i64,
    pub active_run_id: Option<Uuid>,
    pub after_run_id: Option<Uuid>,
    pub start_key: Uuid,
}

#[derive(sqlx::FromRow)]
struct Group {
    id: Uuid,
    position: i16,
    title: String,
    level: String,
    first_lesson: bool,
    wordlist_id: Uuid,
    revision: i64,
    public_generation: i64,
    entry_ids: Vec<Uuid>,
    sense_ids: Vec<Uuid>,
    publication_ids: Vec<Uuid>,
    task_id: Option<Uuid>,
    active_run_id: Option<Uuid>,
    completed: bool,
    due: bool,
}

async fn groups(tx: &mut Tx<'_>, user: Uuid) -> Result<Vec<Group>, AppError> {
    sqlx::query_as("SELECT g.*,t.id task_id,
       (SELECT r.id FROM learning_runs r WHERE r.task_id=t.id AND r.state='active'
         AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp()) ORDER BY r.started_at DESC LIMIT 1) active_run_id,
       EXISTS(SELECT FROM learning_runs r WHERE r.task_id=t.id AND r.state='completed') completed,
       EXISTS(SELECT FROM learning_cycles c JOIN learning_cycle_units u ON u.cycle_id=c.id
              WHERE c.task_id=t.id AND c.state='active' AND u.covered_answer_id IS NOT NULL
              AND u.practice_next_day<=$2 AND u.practice_last_day<$2) due
       FROM starter_groups g LEFT JOIN starter_plans sp ON sp.group_id=g.id AND sp.user_id=$1
       LEFT JOIN learning_tasks t ON t.id=sp.task_id AND t.user_id=$1 AND t.state='active'
       WHERE g.enabled AND g.audio_checked ORDER BY g.level,g.position FOR SHARE OF g")
       .bind(user).bind(business_window(now(tx).await?).0)
       .fetch_all(&mut **tx).await.map_err(AppError::internal)
}

fn request(list: Uuid) -> PreviewLearningPlan {
    PreviewLearningPlan {
        skill_config: Some(skills::SkillConfig {
            text: true,
            entry: skills::SkillEntry::Plan,
            question_types: vec![skills::SkillKind::SingleChoice],
        }),
        weak_from_run_id: None,
        reuse_active: false,
        follow_along_mode: None,
        translation_mode: None,
        choice_policy: None,
        practice_mode: Some(skills::MODE.into()),
        question_type: None,
        task_type: LearningTaskType::Longterm,
        wordlist_ids: vec![list],
        daily_question_count: None,
        schedule: None,
    }
}

struct Prepared {
    group: StarterGroup,
    candidates: Vec<Candidate>,
    summary: skills::SkillPreview,
    settings: LearningContext,
}

async fn ready(
    tx: &mut Tx<'_>,
    user: Uuid,
    g: &Group,
    variant: &str,
    account_level: &str,
) -> Result<Option<Prepared>, AppError> {
    let list = g.wordlist_id;
    if let Some(id) = g.active_run_id {
        let row = sqlx::query_as::<_, RunRow>(
            "SELECT * FROM learning_runs WHERE id=$1 AND user_id=$2 AND state='active' FOR SHARE",
        )
        .bind(id)
        .bind(user)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let Some(row) = row else { return Ok(None) };
        let qs = questions(tx, id).await?;
        let access = question_sources_for_user(tx, user, &[list], &row, &qs).await?;
        if effective_run_state(&row, &qs, &access, now(tx).await?) != LearningRunState::Active
            || !has_answerable_question(&qs, &answers(tx, id).await?, &access)
        {
            return Ok(None);
        }
    }
    // A retired source must not veto another valid first lesson.
    if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM wordlists WHERE id=$1 AND state='published' AND deleted_at IS NULL)")
        .bind(list).fetch_one(&mut **tx).await.map_err(AppError::internal)? { return Ok(None); }
    let access = sources_for_owner(tx, user, &[list]).await?;
    if access.practice_run.is_some() || !access.custom.is_empty() || !access.ordered.iter().map(|(_,entry)|entry).eq(g.entry_ids.iter()) ||
        access.lists.get(&list).is_none_or(|(rev,_)|*rev!=g.revision) ||
        !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM wordlists WHERE id=$1 AND revision=$2 AND learning_public_generation=$3 AND state='published' AND deleted_at IS NULL)")
        .bind(list).bind(g.revision).bind(g.public_generation).fetch_one(&mut **tx).await.map_err(AppError::internal)? {
        return Ok(None);
    }
    let settings = LearningContext {
        cefr_level: g.level.clone(),
        english_variant: variant.into(),
    };
    let (pool, _, settings, summary) =
        skills::prepare_in_context(tx, user, &request(list), settings, access, 5).await?;
    if summary.main_count != 5
        || pool.candidates.len() != 5
        || g.entry_ids.iter().collect::<HashSet<_>>().len() != 5
    {
        return Ok(None);
    }
    let mut words = Vec::new();
    let mut seen = HashSet::new();
    for ((id, sense), publication) in g.entry_ids.iter().zip(&g.sense_ids).zip(&g.publication_ids) {
        let Some(c) = pool.candidates.iter().find(|c| {
            c.entry_id == Some(*id)
                && c.sense_id == Some(*sense)
                && c.publication_id == Some(*publication)
        }) else {
            return Ok(None);
        };
        let Some(choice) = &c.answer.choice else {
            return Ok(None);
        };
        let target = &choice.content.target;
        if target.level != g.level
            || !seen.insert(target.spelling.to_lowercase())
            || target.definition.trim().is_empty()
            || choice.content.options.len() != 4
            || choice
                .content
                .options
                .iter()
                .any(|o| !crate::cefr::within_level(&o.candidate.level, &g.level))
        {
            return Ok(None);
        }
        words.push(StarterWord {
            spelling: target.spelling.clone(),
            meaning: target.definition.clone(),
        });
    }
    let fingerprint = digest(&(
        user,
        g.id,
        account_level,
        g.revision,
        g.public_generation,
        &g.publication_ids,
        &g.sense_ids,
        &settings,
        &words,
    ))?;
    Ok(Some(Prepared {
        group: StarterGroup {
            id: g.id,
            position: g.position,
            title: g.title.clone(),
            level: g.level.clone(),
            words,
            fingerprint,
            active_run_id: g.active_run_id,
        },
        candidates: pool.candidates,
        summary,
        settings,
    }))
}

async fn both(tx: &mut Tx<'_>, user: Uuid, items: &[Group], level: &str) -> Result<bool, AppError> {
    for g in items.iter().filter(|g| g.level == level && g.first_lesson) {
        if ready(tx, user, g, "BrE", level).await?.is_some()
            && ready(tx, user, g, "AmE", level).await?.is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn admissible(tx: &mut Tx<'_>, user: Uuid) -> Result<bool, AppError> {
    let allowed=sqlx::query_scalar::<_,bool>("SELECT admitting FROM pre_a1_controls JOIN pre_a1_pilot_students ON user_id=$1 WHERE singleton FOR SHARE")
        .bind(user).fetch_optional(&mut **tx).await.map_err(AppError::internal)?.unwrap_or(false);
    if !allowed {
        return Ok(false);
    }
    let items = groups(tx, user).await?;
    Ok(both(tx, user, &items, "Pre-A1").await? && both(tx, user, &items, "A1").await?)
}

// A saved preference or promotion alone never grants course access.
// Existing plans can continue when new admissions close.
async fn enrolled(tx: &mut Tx<'_>, user: Uuid) -> Result<bool, AppError> {
    let started: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM starter_plans WHERE user_id=$1)")
            .bind(user)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    if started {
        return Ok(true);
    }
    admissible(tx, user).await
}

#[utoipa::path(get,path="/api/v1/me/starter-course",tag="learning_plans",security(("bearer_auth"=[])),
 responses((status=200,body=StarterCourse),(status=401,description="invalid_token"),(status=403,description="student required")))]
pub async fn course(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> Result<Json<StarterCourse>, AppError> {
    let mut result = StarterCourse::default();
    if !state.learning_skills_enabled || !skills::capable(&headers) {
        return Ok(Json(result));
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let initialized = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM student_profiles WHERE user_id=$1 AND cefr_level IS NOT NULL)",
    )
    .bind(auth.subject)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if !initialized {
        result.can_select_pre_a1 = admissible(&mut tx, auth.subject).await?;
        return Ok(Json(result));
    }
    if !enrolled(&mut tx, auth.subject).await? {
        return Ok(Json(result));
    }
    // Serialize the course read with promotion and variant changes.
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR SHARE")
        .bind(auth.subject)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let settings = learner(&mut tx, &auth).await?;
    let mut items = groups(&mut tx, auth.subject).await?;
    let promoted = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM pre_a1_promotions WHERE user_id=$1)",
    )
    .bind(auth.subject)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let level = if promoted { "A1" } else { "Pre-A1" };
    let completed = items
        .iter()
        .filter(|g| g.level == level && g.completed)
        .count();
    result.total_count = items.iter().filter(|g| g.level == level).count() as i64;
    result.completed_count = completed as i64;
    items.sort_by_key(|g| (g.active_run_id.is_none(), g.position));
    for g in &items {
        if g.active_run_id.is_none()
            && !g.due
            && (g.completed || g.level != level || (completed == 0 && !g.first_lesson))
        {
            continue;
        }
        if g.level == "A1" && level == "Pre-A1" {
            continue;
        }
        let slot = if g.due && g.active_run_id.is_none() {
            &mut result.review_group
        } else {
            &mut result.next_group
        };
        if slot.is_some() {
            continue;
        }
        if let Some(prepared) = ready(
            &mut tx,
            auth.subject,
            g,
            &settings.english_variant,
            &settings.cefr_level,
        )
        .await?
        {
            if g.active_run_id.is_some() {
                result.active_plan_id = g.task_id;
            }
            *slot = Some(prepared.group);
        }
    }
    if result.next_group.is_none()
        && (result.total_count == 0 || result.completed_count < result.total_count)
    {
        result.unavailable_reason = Some("no_ready_lesson".into());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(result))
}

#[utoipa::path(post,path="/api/v1/me/starter-course/practice",tag="learning_plans",security(("bearer_auth"=[])),request_body=StartStarter,
 responses((status=200,body=StarterPlan),(status=401,description="invalid_token"),(status=403,description="student required"),(status=409,description="lesson changed")))]
pub async fn practice(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    ApiJson(input): ApiJson<StartStarter>,
) -> Result<Json<StarterPlan>, AppError> {
    if !state.learning_skills_enabled || !skills::capable(&headers) {
        return Err(unavailable());
    }
    let list: Uuid =
        sqlx::query_scalar("SELECT wordlist_id FROM starter_groups WHERE id=$1 AND enabled")
            .bind(input.group_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(unavailable)?;
    let mut tx = begin(&state.pool, &auth, &[list]).await?;
    let settings = learner(&mut tx, &auth).await?;
    if !enrolled(&mut tx, auth.subject).await? {
        return Err(AppError::forbidden(ErrorCode::Forbidden, "未加入启蒙课程"));
    }
    let group = groups(&mut tx, auth.subject)
        .await?
        .into_iter()
        .find(|g| g.id == input.group_id && g.wordlist_id == list)
        .ok_or_else(unavailable)?;
    if !crate::cefr::within_level(&group.level, &settings.cefr_level) {
        return Err(unavailable());
    }
    let prepared = ready(
        &mut tx,
        auth.subject,
        &group,
        &settings.english_variant,
        &settings.cefr_level,
    )
    .await?
    .ok_or_else(unavailable)?;
    if prepared.group.fingerprint != input.fingerprint {
        return Err(conflict("课程已变化，请刷新后重试"));
    }
    if group.completed && !group.due && group.active_run_id.is_none() {
        return Err(conflict("本组已完成，请返回课程查看下一组"));
    }
    let id = if let Some(id) = group.task_id {
        id
    } else {
        let id = Uuid::now_v7();
        let config = request(list).skill_config.ok_or_else(unavailable)?;
        let (kind, policy) = config.stored();
        let name = format!("{} · {} {}", group.level, group.position, group.title);
        sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,create_key,create_hash,generation_policy,question_type,choice_policy,skill_text_config,settings_snapshot)
            VALUES($1,$2,$3,'longterm',$4,$5,$6,'skill_v1',$7,$8,$9,$10)")
            .bind(id).bind(auth.subject).bind(name).bind(vec![list]).bind(Uuid::now_v7()).bind(hash(&input.fingerprint)?).bind(kind).bind(policy)
            .bind(sqlx::types::Json(config)).bind(serde_json::to_value(&prepared.settings).map_err(AppError::internal)?).execute(&mut *tx).await.map_err(AppError::internal)?;
        let day = business_window(now(&mut tx).await?).0;
        let cycle = write_cycle(
            &mut tx,
            &auth,
            id,
            None,
            day,
            (&prepared.settings, Some(&prepared.summary)),
            &prepared.candidates,
        )
        .await?;
        ensure_cycle_sources(&mut tx, &auth, &[list], cycle).await?;
        sqlx::query("INSERT INTO starter_plans(user_id,group_id,task_id) VALUES($1,$2,$3) ON CONFLICT(user_id,group_id) DO UPDATE SET task_id=excluded.task_id")
            .bind(auth.subject).bind(group.id).bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
        id
    };
    let revision = task(&mut tx, &auth, id).await?.revision;
    let last: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM learning_runs WHERE task_id=$1 ORDER BY started_at DESC,id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash(&("starter-v1", auth.subject, id, revision, last))?[..16]);
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(StarterPlan {
        task_id: id,
        revision,
        active_run_id: group.active_run_id,
        after_run_id: last,
        start_key: Uuid::from_bytes(bytes),
    }))
}

/// Guard the ordinary runs endpoint too. An already-issued page retains its normal
/// question authorization; an old plan must not mint new runs after unpublication.
pub(super) async fn ensure_startable(tx: &mut Tx<'_>, task: Uuid) -> Result<(), AppError> {
    let valid:Option<bool>=sqlx::query_scalar(
        "SELECT g.enabled AND g.audio_checked AND EXISTS (
           SELECT FROM wordlists w WHERE w.id=g.wordlist_id AND w.state='published'
             AND w.deleted_at IS NULL AND w.revision=g.revision AND w.learning_public_generation=g.public_generation
             AND ARRAY(SELECT i.entry_id FROM wordlist_items i WHERE i.wordlist_id=w.id ORDER BY position)=g.entry_ids
             AND ARRAY(SELECT e.current_publication_id FROM unnest(g.entry_ids) WITH ORDINALITY ids(id,seq)
                  JOIN learning_source.next_entries e ON e.id=ids.id AND e.teaching_eligible AND e.archived_at IS NULL ORDER BY seq)=g.publication_ids
        ) FROM starter_plans sp JOIN starter_groups g ON g.id=sp.group_id
          WHERE sp.task_id=$1 FOR SHARE OF g")
       .bind(task).fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
    if valid == Some(false) {
        return Err(unavailable());
    }
    Ok(())
}
