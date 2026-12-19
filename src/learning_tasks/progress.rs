//! Current word-list targets and the learner's own accepted answer counts.
use super::{follow_along, mastery, question, repository, translation};
use crate::{api::ApiPath, auth::extract::AuthUser, error::AppError, state::AppState};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, header},
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WordlistLearningProgress {
    pub revision: i64,
    pub items: Vec<WordlistProgressItem>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WordlistProgressItem {
    pub item_id: Uuid,
    pub units: Vec<WordlistProgressUnit>,
    // A standalone pronunciation exercise has no target sense.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub read_aloud: Option<WordlistPracticeResult>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WordlistProgressUnit {
    pub definition: String,
    pub results: Vec<WordlistPracticeResult>,
}

// Personal skill results include listening even though configured class tasks
// still only support the five existing practice question types.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WordlistProgressKind {
    Spelling,
    SingleChoice,
    MultiSelect,
    FollowAlong,
    Translation,
    Dictation,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WordlistPracticeResult {
    /// Graded multi-select attempts already counted under another meaning of this word.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 1)]
    pub shared_attempts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 0)]
    pub shared_correct: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub skill_status: Option<String>,
    pub question_type: WordlistProgressKind,
    #[schema(minimum = 1)]
    pub answered: i64,
    #[schema(minimum = 0)]
    pub graded: i64,
    #[schema(minimum = 0)]
    pub correct: i64,
}

#[derive(sqlx::FromRow)]
struct ResultRow {
    shared_attempts: i64,
    shared_correct: i64,
    skill_status: Option<String>,
    membership: Uuid,
    unit_key: Option<String>,
    grading_version: String,
    answered: i64,
    graded: i64,
    correct: i64,
}

#[utoipa::path(get,path="/api/v1/me/wordlists/{id}/learning-progress",tag="learning_tasks",
    security(("bearer_auth"=[])),params(("id"=Uuid,Path)),
    responses((status=200,description="本人在当前词表的词义覆盖与题型统计",body=WordlistLearningProgress),
    (status=400,description="词表标识或范围无效"),(status=401,description="会话失效"),
    (status=403,description="需要已绑定手机的学生资格"),(status=404,description="词表不存在或不可见"),
    (status=409,description="需要学习设置")))]
pub(crate) async fn wordlist_progress(
    client: HeaderMap,
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(HeaderMap, Json<WordlistLearningProgress>), AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let context = repository::learner(&mut tx, &auth).await?;
    let mut access = repository::progress_memberships(&mut tx, &auth, id).await?;
    let &(revision, generation) = access
        .lists
        .get(&id)
        .ok_or_else(|| AppError::not_found("词表不存在"))?;
    let text = super::skills::capable(&client)
        && super::plans::handler::has_capability(&client, "skill-text-v1");
    // Use the same targets as word-list practice, without materializing all entry
    // snapshots and answer variants for a large list at the same time.
    let mut projected = Vec::new();
    let mut members = access.ordered.clone();
    members.sort_unstable();
    for batch in members.chunks(256) {
        let ids: Vec<_> = batch.iter().map(|(_, entry)| *entry).collect();
        access.entries = crate::lexicon::published::read_learning_in(&mut tx, &ids).await?;
        access.ordered.clear();
        access.ordered.extend_from_slice(batch);
        let sources = access.learning_sources(&context.english_variant)?;
        let spelling = question::build_wordlist_candidates(&sources, &context)?;
        let mut targets: HashMap<_, _> = spelling
            .candidates
            .into_iter()
            .map(|c| (c.unit_key, c.prompt.definition))
            .collect();
        // A translation clue can be safe even if the gloss reveals the spelling.
        // Only load example sentences when spelling did not cover all senses.
        let senses: usize = sources
            .iter()
            .flat_map(|s| &s.content.meanings.pos)
            .map(|p| p.senses.len())
            .sum();
        if targets.len() < senses && state.translation_reviewer.is_some() {
            for c in translation::candidates(&mut tx, &access, &context).await? {
                if let Some(example) = c.answer.translation {
                    targets
                        .entry(c.unit_key)
                        .or_insert(example.sense_definition);
                }
            }
        }
        // Match other accepted exercise types by current sense identity. Never
        // resurrect a removed sense or display a historical answer snapshot.
        for source in &sources {
            for pos in &source.content.meanings.pos {
                for sense in &pos.senses {
                    let key = format!("{}:{}:{}", source.entry_id, pos.pos_id, sense.id);
                    let target = targets.remove(&key);

                    let eligible = target.is_some();
                    if let Some(definition) = target.or_else(|| {
                        sense
                            .definitions
                            .iter()
                            .find_map(question::definition_text)
                            .map(|(_, text)| text.to_owned())
                    }) {
                        projected.push((
                            source.entry_id,
                            source.membership_id,
                            key,
                            definition,
                            eligible,
                        ));
                    }
                }
            }
        }
    }
    // Count an answer against its first *visible* meaning. A republished
    // entry may retain only the second or third sense of a frozen question.
    let visible: Vec<_> = if text {
        projected
            .iter()
            .map(|(_, _, key, _, _)| key.as_str())
            .collect()
    } else {
        vec![]
    };
    let rows = answer_counts(
        &mut tx,
        auth.subject,
        id,
        generation,
        text,
        text && super::skills::dictation_capable(&client),
        &visible,
    )
    .await?;
    let mut results = HashMap::<_, Vec<_>>::new();
    let mut items = BTreeMap::new();
    for row in rows {
        let result = WordlistPracticeResult {
            shared_attempts: (row.shared_attempts > 0).then_some(row.shared_attempts),
            shared_correct: (row.shared_attempts > 0).then_some(row.shared_correct),
            skill_status: if super::skills::capable(&client) {
                row.skill_status
            } else {
                None
            },
            question_type: match row.grading_version.as_str() {
                follow_along::GRADING_VERSION => WordlistProgressKind::FollowAlong,
                translation::GRADING => WordlistProgressKind::Translation,
                mastery::SET_GRADING => WordlistProgressKind::MultiSelect,
                crate::question_bank::learning::GRADING => WordlistProgressKind::SingleChoice,
                "dictation" => WordlistProgressKind::Dictation,
                _ => WordlistProgressKind::Spelling,
            },
            answered: row.answered,
            graded: row.graded,
            correct: row.correct,
        };
        results
            .entry((row.membership, row.unit_key))
            .or_default()
            .push(result);
    }
    for (list, entry) in &members {
        let membership = access.members[&(*list, *entry)];
        if let Some(mut spoken) = results.remove(&(membership, None)) {
            items.insert(
                *entry,
                WordlistProgressItem {
                    item_id: *entry,
                    units: vec![],
                    read_aloud: spoken.pop(),
                },
            );
        }
    }
    let mut add = |item_id, definition, counts| {
        let item = items
            .entry(item_id)
            .or_insert_with(|| WordlistProgressItem {
                item_id,
                units: vec![],
                read_aloud: None,
            });
        item.units.push(WordlistProgressUnit {
            definition,
            results: counts,
        });
    };
    for source in &access.custom {
        if let Ok(candidate) = question::custom_candidate(source, revision, generation) {
            let counts = results
                .remove(&(source.learning_membership_id, Some(candidate.unit_key)))
                .unwrap_or_default();
            add(source.item_id, candidate.prompt.definition, counts);
        }
    }
    for (entry, membership, key, definition, eligible) in projected {
        let counts = results.remove(&(membership, Some(key)));
        if eligible || counts.is_some() {
            add(entry, definition, counts.unwrap_or_default());
        }
    }
    tx.commit().await.map_err(AppError::internal)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok((
        headers,
        Json(WordlistLearningProgress {
            revision,
            items: items.into_values().collect(),
        }),
    ))
}

async fn answer_counts(
    tx: &mut repository::Tx<'_>,
    user: Uuid,
    id: Uuid,
    generation: Option<i64>,
    text: bool,
    dictation: bool,
    visible: &[&str],
) -> Result<Vec<ResultRow>, AppError> {
    // Group before transferring history. A retry has its own question, an idempotent
    // replay has no extra answer. Each skill multi-select attests every target
    // sense. Mark secondary rows so totals can still count each question once.
    sqlx::query_as::<_, ResultRow>(
        r#"WITH attempts AS (
            SELECT q.source_membership_id AS membership, coalesce(split_part(k.goal,':list:',1),s.reward_key,q.unit_key) AS unit_key, CASE WHEN g.skill='dictation' THEN 'dictation' ELSE a.grading_version END AS grading_version,
                   row_number() OVER(PARTITION BY a.id ORDER BY k.ordinal)>1 AS shared,
                   CASE WHEN s.question_id IS NOT NULL THEN
                      CASE WHEN coalesce(rec.days,u.practice_success_days)=2 THEN 'mastered'
                           WHEN coalesce(rec.failed,g.failed) THEN 'weak' ELSE 'learning' END END AS skill_status,
                   a.accepted_at,
                   CASE WHEN a.grading_version=$4 AND a.normalized_answer='uncertain' THEN NULL
                        WHEN e.answer_id IS NOT NULL THEN CASE WHEN e.graded THEN a.is_correct END
                        WHEN a.grading_version=$5 AND COALESCE(q.translation_progress #>> '{first,assessment,meaning}', '') NOT IN ('correct','needs_work') THEN NULL
                        ELSE a.is_correct END AS correct
            FROM learning_tasks t JOIN learning_runs r ON r.task_id=t.id
            JOIN learning_questions q ON q.run_id=r.id
            LEFT JOIN learning_skill_slots s ON s.question_id=q.id
            LEFT JOIN learning_cycle_units u ON u.id=q.cycle_unit_id
            LEFT JOIN learning_skill_goals g ON g.unit_id=u.id
            JOIN learning_answers a ON a.question_id=q.id
            LEFT JOIN learning_skill_evidence e ON e.answer_id=a.id
            LEFT JOIN LATERAL unnest(g.recognition_keys) WITH ORDINALITY k(goal,ordinal)
              ON $8 AND g.skill='multi_select'
            LEFT JOIN unnest($9::text[]) visible(goal) ON visible.goal=split_part(k.goal,':list:',1)
            LEFT JOIN learning_skill_recognition rec ON rec.cycle_id=u.cycle_id AND rec.goal_key=k.goal
            WHERE t.user_id=$1 AND q.source_wordlist_id=$2
              AND ($10 OR g.skill IS DISTINCT FROM 'dictation')
              AND (k.goal IS NULL OR visible.goal IS NOT NULL)
              AND q.source_public_generation IS NOT DISTINCT FROM $3
              AND (q.custom_item_id IS NULL OR EXISTS (
                  SELECT 1 FROM wordlist_items i
                  WHERE i.wordlist_id=q.source_wordlist_id AND i.item_id=q.custom_item_id
                    AND i.learning_membership_id=q.source_membership_id
                    AND i.custom_word=q.answer_snapshot->'custom_word'
              ))
              AND NOT (a.grading_version=$4 AND a.normalized_answer='skipped')
              AND NOT (e.answer_id IS NULL AND a.grading_version=$5 AND a.submitted_answer='')
            UNION ALL
            SELECT s.membership,CASE WHEN a.question_type='follow_along' THEN NULL ELSE a.unit_key END,
                   CASE a.question_type WHEN 'choice' THEN $7 WHEN 'multi_select' THEN $6
                        WHEN 'follow_along' THEN $4 WHEN 'translation' THEN $5 ELSE 'spelling_exact_v1' END,false,NULL::text,NULL::timestamptz,a.correct
            FROM class_progress_sources s JOIN class_answers a ON a.id=s.answer_id
            JOIN class_works w ON w.id=a.work_id
            WHERE w.student_id=$1 AND s.wordlist_id=$2 AND s.public_generation IS NOT DISTINCT FROM $3 AND a.graded
              AND (s.custom_word IS NULL OR EXISTS (SELECT FROM wordlist_items i WHERE i.wordlist_id=$2
                AND i.learning_membership_id=s.membership AND i.custom_word=s.custom_word))
            UNION ALL
            SELECT q.membership_id, NULL, $4,false,NULL::text,NULL::timestamptz,
                   CASE WHEN q.disposition='confirmed' THEN true END
            FROM follow_along_runs r JOIN follow_along_questions q ON q.run_id=r.id
            JOIN private_practice.dictionary_publications p ON p.entry_id=q.entry_id
            WHERE r.user_id=$1 AND r.wordlist_id=$2
              AND r.public_generation IS NOT DISTINCT FROM $3
              AND q.disposition IN ('confirmed','uncertain')
        )
        SELECT membership,unit_key,grading_version,count(*) AS answered,
               count(*) FILTER(WHERE shared) AS shared_attempts,
               count(*) FILTER(WHERE shared AND correct) AS shared_correct,
               (array_agg(skill_status ORDER BY accepted_at DESC) FILTER(WHERE skill_status IS NOT NULL))[1] AS skill_status,
               count(correct) AS graded,count(*) FILTER (WHERE correct) AS correct
        FROM attempts GROUP BY membership,unit_key,grading_version ORDER BY grading_version"#
    )
    .bind(user)
    .bind(id)
    .bind(generation)
    .bind(follow_along::GRADING_VERSION)
    .bind(translation::GRADING)
    .bind(mastery::SET_GRADING)
    .bind(crate::question_bank::learning::GRADING)
    .bind(text)
    .bind(visible)
    .bind(dictation)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)
}
