//! Materialise a single authorised version per source. Only teacher-owned drafts and
//! current public lists may create a grant. No account notes enter the exercise.
use super::{common::*, model::*};
use crate::{
    error::AppError,
    learning_tasks::{
        dto::{LearningContext, LearningPrompt},
        plans::{dto::PracticeQuestionType, mixed_questions::class_candidates},
        question::{self, AnswerSnapshot, Candidate},
        repository,
    },
    question_bank::learning as choice,
    state::AppState,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(sqlx::FromRow, Serialize)]
pub(super) struct Grant {
    pub wordlist_id: Uuid,
    pub revision: i64,
    pub grant_generation: i64,
    pub public_generation: Option<i64>,
    pub item_count: i64,
    pub platform_entry_ids: Vec<Uuid>,
    pub custom_count: i64,
    #[serde(skip)]
    pub reading_items: Option<serde_json::Value>,
    pub content_hash: Vec<u8>,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Exercise {
    pub prompt: LearningPrompt,
    pub answer: AnswerSnapshot,
    pub publication_id: Option<Uuid>,
    pub pos_id: Option<Uuid>,
    pub sense_id: Option<Uuid>,
}
impl Exercise {
    pub(super) fn class_question_type(&self) -> ClassQuestionType {
        if self.answer.dictation.is_some() {
            return ClassQuestionType::Dictation;
        }
        if !self.answer.custom_options.is_empty() {
            return ClassQuestionType::SingleChoice;
        }
        match self.question_type() {
            PracticeQuestionType::SingleChoice => ClassQuestionType::SingleChoice,
            PracticeQuestionType::MultiSelect => ClassQuestionType::MultiSelect,
            PracticeQuestionType::Spelling => ClassQuestionType::Spelling,
            PracticeQuestionType::Translation => ClassQuestionType::Translation,
            PracticeQuestionType::FollowAlong => ClassQuestionType::FollowAlong,
        }
    }
    pub(super) fn question_type(&self) -> PracticeQuestionType {
        let answer = &self.answer;
        if answer.translation.is_some() {
            PracticeQuestionType::Translation
        } else if answer.follow_along.is_some() {
            PracticeQuestionType::FollowAlong
        } else if answer.multi_select.is_some() {
            PracticeQuestionType::MultiSelect
        } else if answer.choice.is_some() {
            PracticeQuestionType::SingleChoice
        } else {
            PracticeQuestionType::Spelling
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum QuestionMode<'a> {
    Spelling,
    LegacyMixed,
    Configured(&'a [PracticeQuestionType]),
}

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Goal {
    pub id: Uuid,
    pub profile: String,
    pub unit_key: String,
    pub position: i32,
    pub entry_id: Option<Uuid>,
    pub archive_generation: Option<i64>,
    pub exercise: sqlx::types::Json<Exercise>,
    pub sources: Vec<Uuid>,
    pub memberships: Vec<Uuid>,
}
pub(super) struct Scope {
    pub grants: Vec<Grant>,
    pub goals: Vec<Goal>,
    pub deltas: BTreeMap<String, (i64, i64)>,
    pub digest: String,
}

pub(super) async fn sources(
    state: &AppState,
    owner: Uuid,
    id: Uuid,
    interactions: bool,
) -> Result<ClassSources> {
    let mut tx = teacher(state, owner).await?;
    owned(&mut tx, owner, id, false).await?;
    let revision = revision(&mut tx, id).await?;
    Ok(ClassSources {
        revision,
        items: read_sources(&mut tx, id, interactions).await?,
    })
}
pub(super) async fn revision(tx: &mut Tx<'_>, id: Uuid) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT revision FROM class_tasks WHERE id=$1 AND kind='fixed'")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(AppError::internal)?
            .unwrap_or(0),
    )
}
pub(super) async fn read(tx: &mut Tx<'_>, task: Uuid) -> Result<Vec<ClassSource>> {
    read_sources(tx, task, false).await
}

// Older clients reject unknown fields, including inside nested task reports.
async fn read_sources(tx: &mut Tx<'_>, task: Uuid, interactions: bool) -> Result<Vec<ClassSource>> {
    sqlx::query_as("SELECT s.wordlist_id id,
        CASE WHEN NOT $2 OR NOT s.available OR s.public_generation IS NULL THEN NULL
             WHEN w.owner_user_id=t.teacher_id THEN 'own'
             WHEN w.owner_admin_id IS NOT NULL THEN 'platform' ELSE 'public' END interaction,
        CASE WHEN s.available OR w.owner_user_id=t.teacher_id THEN w.name ELSE '—' END AS name,
        CASE WHEN s.available THEN COALESCE(u.display_name,a.display_name,'') ELSE '' END AS author_name,
        s.public_generation IS NULL AS is_private, s.available,
        s.available AND ((t.kind='fixed' AND frozen.reading_items IS NULL) OR COALESCE(s.content_hash<>ident.hash,false)) AS changed,
        s.item_count,s.custom_count, counts.min_questions,counts.max_questions,
        (SELECT count(*) FROM wordlist_interactions i WHERE i.wordlist_id=w.id AND i.kind='like' AND s.available AND w.state='published') like_count,
        (SELECT count(*) FROM wordlist_interactions i WHERE i.wordlist_id=w.id AND i.kind='favorite' AND s.available AND w.state='published') favorite_count,
        (SELECT COALESCE(sum(tip.amount),0)::text FROM wordlist_tips tip WHERE tip.wordlist_id=w.id AND s.available AND w.state='published') tip_amount,
        (SELECT count(*) FROM class_sources other JOIN class_targets trg ON trg.task_id=other.task_id WHERE trg.class_id=$1
            AND other.wordlist_id=s.wordlist_id AND other.task_id<>$1) other_task_count
        FROM class_source_access s JOIN class_sources frozen USING(task_id,wordlist_id) JOIN class_tasks t ON t.id=s.task_id LEFT JOIN wordlists w ON w.id=s.wordlist_id
        LEFT JOIN users u ON u.id=w.owner_user_id LEFT JOIN admins a ON a.id=w.owner_admin_id
        LEFT JOIN LATERAL (SELECT sha256(convert_to(COALESCE(jsonb_agg(jsonb_build_array(item_id,learning_membership_id,custom_word,cp.publication_id,cp.wordlist_archive_generation,cp.teaching_eligible) ORDER BY position)::text,''),'UTF8')) hash
           FROM wordlist_items i LEFT JOIN learning_source.current_publications cp ON cp.entry_id=i.entry_id WHERE s.available AND i.wordlist_id=w.id) ident ON true
        LEFT JOIN LATERAL (SELECT min(n) min_questions,max(n) max_questions FROM (
            SELECT count(*) n FROM class_goals g WHERE g.task_id=s.task_id AND s.wordlist_id=ANY(g.sources)
            AND EXISTS(SELECT FROM class_works cw JOIN class_recipients r ON r.work_id=cw.id JOIN class_members m ON m.id=r.member_id
                       WHERE cw.task_id=g.task_id AND cw.profile=g.profile AND m.status='approved')
            GROUP BY g.profile) by_profile) counts ON true
        WHERE s.task_id=$1 ORDER BY s.position")
        .bind(task).bind(interactions).fetch_all(&mut **tx).await.map_err(AppError::internal)
}

// Both queries use w for the wordlist and $2 for the teacher.
const SHAREABLE: &str = "w.deleted_at IS NULL
        AND NOT EXISTS (SELECT FROM private_practice.grants WHERE wordlist_id=w.id)
        AND (w.state='published' OR (w.owner_user_id=$2 AND w.state='draft'
        AND w.review_state='none' AND w.withdraw_reason IS NULL AND NOT EXISTS (
           SELECT FROM wordlist_review_requests r WHERE r.wordlist_id=w.id AND r.state='rejected'
             AND NOT EXISTS(SELECT FROM wordlist_review_requests newer WHERE newer.wordlist_id=w.id AND newer.state='approved' AND newer.created_at>r.created_at))))";

pub(super) async fn unshareable_ids(
    tx: &mut Tx<'_>,
    owner: Uuid,
    ids: &[Uuid],
) -> Result<Vec<Uuid>> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT w.id FROM wordlists w WHERE w.id=ANY($1) AND (NOT ({SHAREABLE})
         OR NOT EXISTS (SELECT FROM wordlist_items i WHERE i.wordlist_id=w.id)) ORDER BY w.id"
    )))
    .bind(ids)
    .bind(owner)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}

pub(super) async fn grant(tx: &mut Tx<'_>, owner: Uuid, id: Uuid) -> Result<Grant> {
    let grant: Grant = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT w.id AS wordlist_id,w.revision,w.classroom_generation grant_generation,
        CASE WHEN w.state='published' THEN w.learning_public_generation END AS public_generation,
        items.* FROM wordlists w CROSS JOIN LATERAL (
          SELECT jsonb_agg(jsonb_build_object('item_id',i.item_id,'position',i.position,'custom_word',i.custom_word,
            'entry_id',i.entry_id,'publication_id',cp.publication_id,'generation',cp.wordlist_archive_generation) ORDER BY i.position) reading_items, count(*) AS item_count,count(custom_word) AS custom_count,COALESCE(array_agg(i.entry_id ORDER BY position) FILTER (WHERE i.entry_id IS NOT NULL),ARRAY[]::uuid[]) platform_entry_ids,
          sha256(convert_to(COALESCE(jsonb_agg(jsonb_build_array(item_id,learning_membership_id,custom_word,cp.publication_id,cp.wordlist_archive_generation,cp.teaching_eligible) ORDER BY position)::text,''),'UTF8')) content_hash
          FROM wordlist_items i LEFT JOIN learning_source.current_publications cp ON cp.entry_id=i.entry_id WHERE i.wordlist_id=w.id) items
        WHERE w.id=$1 AND {SHAREABLE}")))
        .bind(id).bind(owner).fetch_optional(&mut **tx).await.map_err(AppError::internal)?
        .ok_or_else(||invalid("词表不可分享，请检查公开状态或审核结果"))?;
    if grant.item_count == 0 {
        return Err(invalid("不能添加空词表"));
    }
    Ok(grant)
}

pub(super) fn add_goal(goals: &mut BTreeMap<(String, String), Goal>, profile: &str, c: Candidate) {
    let index = goals.len() as i32;
    let key = (profile.to_owned(), c.unit_key.clone());
    // A publication from a previous archive generation is never a grant for the new one.
    // Only the list currently being authorised may carry the replacement.
    if let Some(old) = goals.get(&key) {
        if old.archive_generation != c.entry_archive_generation {
            goals.remove(&key);
        } else if crate::question_bank::list_choices::is_list(&old.exercise.answer)
            || crate::question_bank::list_choices::is_list(&c.answer)
        {
            // Selected meanings belong to the original wordlist. A different
            // teacher grant must not authorize those frozen options.
            return;
        }
    }
    let row = goals.entry(key).or_insert_with(|| Goal {
        id: Uuid::now_v7(),
        profile: profile.into(),
        unit_key: c.unit_key,
        position: index,
        entry_id: c.entry_id,
        archive_generation: c.entry_archive_generation,
        exercise: sqlx::types::Json(Exercise {
            prompt: c.prompt,
            answer: c.answer,
            publication_id: c.publication_id,
            pos_id: c.pos_id,
            sense_id: c.sense_id,
        }),
        sources: vec![],
        memberships: vec![],
    });
    row.sources.push(c.source_wordlist_id);
    row.memberships.push(c.source_membership_id);
}

pub(super) fn profiles() -> BTreeSet<String> {
    ["A1", "A2", "B1", "B2", "C1", "C2"]
        .into_iter()
        .flat_map(|l| ["BrE", "AmE"].map(|v| format!("{l}/{v}")))
        .collect()
}
pub(super) fn settings(profile: &str) -> Result<LearningContext> {
    let (cefr_level, english_variant) = profile.split_once('/').ok_or_else(changed)?;
    Ok(LearningContext {
        cefr_level: cefr_level.into(),
        english_variant: english_variant.into(),
    })
}

// Per-source projection preserves all authorisations for a shared sense; only the goal
// is deduplicated. Keeping fixed-task profiles allows later admissions without re-reading drafts.
async fn project(
    tx: &mut Tx<'_>,
    owner: Uuid,
    grant: &Grant,
    profiles: &BTreeSet<String>,
    mode: QuestionMode<'_>,
    goals: &mut BTreeMap<(String, String), Goal>,
) -> Result<()> {
    let id = grant.wordlist_id;
    let access = repository::sources_for_owner(tx, owner, &[id]).await?;
    if !access.lists.contains_key(&id) {
        return Err(changed());
    }
    for profile in profiles {
        let context = settings(profile)?;
        if let QuestionMode::Configured(kinds) = mode {
            for mut candidate in class_candidates(tx, &access, &context, kinds).await? {
                if let Some(options) = candidate.answer.choice.as_mut() {
                    choice::freeze_options(options);
                }
                add_goal(goals, profile, candidate);
            }
            continue;
        }
        let sources = access.learning_sources(&context.english_variant)?;
        let mut pool = question::build_wordlist_candidates(&sources, &context)?;
        if matches!(mode, QuestionMode::LegacyMixed) && !sources.is_empty() {
            let alternatives =
                choice::build_pool(tx, &sources, &context, false, false, None, None).await?;
            let mut by_key: BTreeMap<_, _> = alternatives
                .candidates
                .into_iter()
                .map(|c| (c.unit_key, c.answer.choice))
                .collect();
            for c in &mut pool.candidates {
                if let Some(Some(mut opt)) = by_key.remove(&c.unit_key) {
                    opt.deferred = false;
                    opt.options = opt
                        .content
                        .options
                        .iter()
                        .map(|o| crate::learning_tasks::dto::LearningOption {
                            option_id: o.option_id.clone(),
                            spelling: o.candidate.spelling.clone(),
                        })
                        .collect();
                    opt.correct_option_id = opt.content.correct_option_id.clone();
                    c.answer.choice = Some(opt);
                    choice::shuffle_answer(&mut c.answer, None);
                }
            }
        }
        for c in pool.candidates {
            add_goal(goals, profile, c)
        }
        for item in &access.custom {
            if let Ok(c) = question::custom_candidate(item, grant.revision, grant.public_generation)
            {
                add_goal(goals, profile, c)
            }
        }
    }
    Ok(())
}

pub(super) async fn prepare(
    tx: &mut Tx<'_>,
    owner: Uuid,
    existing: Option<Uuid>,
    ids: &[Uuid],
    refresh: &[Uuid],
    profiles: &BTreeSet<String>,
    mode: QuestionMode<'_>,
) -> Result<Scope> {
    let desired: BTreeSet<_> = ids.iter().copied().collect();
    if ids.len() > 100
        || desired.len() != ids.len()
        || refresh.iter().any(|id| !desired.contains(id))
    {
        return Err(invalid("请检查重复或无效的词表"));
    }
    sqlx::query("SELECT id FROM wordlists WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let mut old = sqlx::query_as::<_, Grant>("SELECT * FROM class_sources WHERE task_id=$1")
        .bind(existing)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .into_iter()
        .map(|s| (s.wordlist_id, s))
        .collect::<BTreeMap<_, _>>();
    let prior =
        sqlx::query_as::<_, Goal>("SELECT * FROM class_goals WHERE task_id=$1 ORDER BY position")
            .bind(existing)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    let mut previous = BTreeMap::new();
    let mut goals = BTreeMap::new();
    for mut g in prior {
        let key = (g.profile.clone(), g.unit_key.clone());
        previous.insert(
            key.clone(),
            (
                g.id,
                g.exercise.prompt.clone(),
                g.exercise.answer.keys.clone(),
                g.archive_generation,
            ),
        );
        let (lists, members): (Vec<_>, Vec<_>) = g
            .sources
            .into_iter()
            .zip(g.memberships)
            .filter(|(id, _)| desired.contains(id) && !refresh.contains(id))
            .unzip();
        if !lists.is_empty() {
            g.sources = lists;
            g.memberships = members;
            g.position = goals.len() as i32;
            goals.insert(key, g);
        }
    }
    // Older fixed tasks have no Pre-A1 projections. Rebuild only absent profiles
    // when the teacher explicitly confirms the same source set, without refresh.
    let keep_sources = existing.is_some()
        && refresh.is_empty()
        && old.keys().copied().collect::<BTreeSet<_>>() == desired;
    let missing_profiles: BTreeSet<String> = profiles
        .iter()
        .filter(|profile| {
            keep_sources
                && profile.starts_with("Pre-A1/")
                && !previous.keys().any(|(p, _)| p == *profile)
        })
        .cloned()
        .collect();
    let mut grants = Vec::new();
    for id in ids {
        if let Some(g) = old.remove(id)
            && !refresh.contains(id)
        {
            if !missing_profiles.is_empty() {
                let current = grant(tx, owner, *id).await?;
                if current.revision != g.revision
                    || current.grant_generation != g.grant_generation
                    || current.public_generation != g.public_generation
                    || current.content_hash != g.content_hash
                {
                    return Err(changed());
                }
                project(tx, owner, &current, &missing_profiles, mode, &mut goals).await?;
            }
            grants.push(g);
            continue;
        }
        let g = grant(tx, owner, *id).await?;
        project(tx, owner, &g, profiles, mode, &mut goals).await?;
        grants.push(g);
    }
    let mut deltas = BTreeMap::<String, (i64, i64)>::new();
    for ((profile, key), g) in &mut goals {
        let delta = deltas.entry(profile.clone()).or_default();
        if let Some((id, prompt, keys, archive)) = previous.remove(&(profile.clone(), key.clone()))
        {
            if prompt.definition == g.exercise.prompt.definition
                && keys == g.exercise.answer.keys
                && archive == g.archive_generation
            {
                g.id = id;
                continue;
            }
            delta.1 += 1;
        }
        delta.0 += 1;
    }
    for (profile, _) in previous.keys() {
        deltas.entry(profile.clone()).or_default().1 += 1
    }
    // Stable ordering even when a replacement displaced a previously retained goal.
    let mut ordered: Vec<_> = goals.values_mut().collect();
    ordered.sort_by_key(|g| g.position);
    for (i, g) in ordered.into_iter().enumerate() {
        g.position = i as i32;
    }
    let digest = super::publish::fingerprint(&(
        &grants,
        goals
            .values()
            .map(|g| {
                (
                    &g.profile,
                    &g.unit_key,
                    &g.exercise.prompt,
                    g.exercise.publication_id,
                    &g.exercise.answer.keys,
                    &g.sources,
                )
            })
            .collect::<Vec<_>>(),
    ))?;
    let digest = if matches!(mode, QuestionMode::Configured(_)) {
        super::publish::fingerprint(&(
            &digest,
            goals
                .values()
                .map(|g| {
                    let a = &g.exercise.answer;
                    (
                        g.exercise.question_type(),
                        a.choice.as_ref().map(|c| &c.content),
                        a.multi_select.as_ref().map(|m| {
                            (
                                &m.prompt,
                                m.highlight_start,
                                m.highlight_end,
                                m.options
                                    .iter()
                                    .map(|o| (&o.definition, &o.source, o.correct))
                                    .collect::<Vec<_>>(),
                            )
                        }),
                        &a.follow_along,
                        &a.translation,
                    )
                })
                .collect::<Vec<_>>(),
        ))?
    } else {
        digest
    };
    if matches!(mode, QuestionMode::Configured(_)) {
        for goal in goals.values_mut() {
            let answer = &mut goal.exercise.answer;
            choice::shuffle_answer(answer, None);
            if let Some(multi) = &mut answer.multi_select {
                multi.shuffle();
            }
        }
    }
    Ok(Scope {
        grants,
        goals: goals.into_values().collect(),
        deltas,
        digest,
    })
}

pub(super) async fn store(tx: &mut Tx<'_>, task: Uuid, scope: &Scope) -> Result<()> {
    sqlx::query("DELETE FROM class_sources WHERE task_id=$1")
        .bind(task)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    for (position, g) in scope.grants.iter().enumerate() {
        sqlx::query("INSERT INTO class_sources(task_id,wordlist_id,position,revision,public_generation,content_hash,item_count,custom_count,grant_generation,platform_entry_ids,reading_items)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,CASE WHEN EXISTS (SELECT FROM class_tasks WHERE id=$1 AND kind='fixed') THEN $11::jsonb END)").bind(task).bind(g.wordlist_id).bind(position as i32).bind(g.revision)
           .bind(g.public_generation).bind(&g.content_hash).bind(g.item_count).bind(g.custom_count).bind(g.grant_generation).bind(&g.platform_entry_ids).bind(&g.reading_items)
           .execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    sqlx::query("DELETE FROM class_goals WHERE task_id=$1")
        .bind(task)
        .execute(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    insert_goals(tx, task, &scope.goals).await
}

pub(super) async fn insert_goals(tx: &mut Tx<'_>, task: Uuid, goals: &[Goal]) -> Result<()> {
    for batch in goals.chunks(250) {
        sqlx::query("INSERT INTO class_goals(id,task_id,profile,unit_key,position,entry_id,archive_generation,exercise,sources,memberships)
        SELECT id,$1,profile,unit_key,position,entry_id,archive_generation,exercise,sources,memberships FROM jsonb_to_recordset($2)
        AS g(id uuid,profile text,unit_key text,position integer,entry_id uuid,archive_generation bigint,exercise jsonb,sources uuid[],memberships uuid[])")
          .bind(task).bind(sqlx::types::Json(batch)).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    Ok(())
}
