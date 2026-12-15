use super::*;
use crate::{
    deployment_workers::{Workers, next},
    question_bank::worker::AgentConfig,
};
use sqlx::PgPool;
use std::{collections::HashSet, time::Duration};

use super::super::review_evidence::{examples_for, recall_candidates};

#[derive(sqlx::FromRow)]
struct Claim {
    cache_key: Vec<u8>,
    context: Json<Context>,
    lease_token: Uuid,
    attempts: i16,
}

#[derive(Serialize)]
struct Prompt<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'static str>,
    word: &'a str,
    prompt: &'a str,
    part_of_speech: &'a str,
    positives: Vec<PromptPositive<'a>>,
    other_meanings: &'a [String],
}

#[derive(Serialize)]
struct PromptPositive<'a> {
    id: String,
    definition: &'a str,
    example: Option<&'a str>,
    visible: bool,
}

#[derive(Serialize)]
struct PromptCandidate<'a> {
    id: String,
    word: &'a str,
    definition: &'a str,
    example: Option<&'a str>,
}

#[derive(Serialize)]
struct ReviewRequest<'a> {
    #[serde(flatten)]
    prompt: &'a Prompt<'a>,
    candidates: Vec<PromptCandidate<'a>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expansion {
    queries: Vec<Queries>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Queries {
    positive_id: String,
    terms: Vec<Term>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Term {
    en: String,
    zh: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    pause: bool,
    reviews: Vec<CandidateReview>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateReview {
    id: String,
    verdict: Verdict,
    checks: Vec<Check>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Eligible,
    Reject,
    Uncertain,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    positive_id: String,
    verdict: Relation,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Relation {
    Distinct,
    Overlap,
    Uncertain,
}

fn invalid_review() -> AppError {
    AppError::internal(std::io::Error::other("invalid multiselect review response"))
}

impl Expansion {
    fn terms(
        self,
        expected: &[PromptPositive<'_>],
    ) -> Result<Vec<Vec<(String, String)>>, AppError> {
        let mut found = HashMap::new();
        for query in self.queries {
            if !(1..=8).contains(&query.terms.len())
                || query
                    .terms
                    .iter()
                    .any(|term| !within(&term.en, 80) || !within(&term.zh, 80))
                || found.insert(query.positive_id, query.terms).is_some()
            {
                return Err(invalid_review());
            }
        }
        if found.len() != expected.len() {
            return Err(invalid_review());
        }
        expected
            .iter()
            .map(|row| {
                Ok(found
                    .remove(&row.id)
                    .ok_or_else(invalid_review)?
                    .into_iter()
                    .map(|term| (term.en, term.zh))
                    .collect())
            })
            .collect()
    }
}

impl Review {
    fn approved(
        self,
        positives: &[PromptPositive<'_>],
        candidates: &[PromptCandidate<'_>],
    ) -> Result<Option<HashSet<String>>, AppError> {
        if self.pause && self.reviews.is_empty() {
            return Ok(None);
        }
        let expected: HashSet<_> = positives.iter().map(|row| row.id.as_str()).collect();
        let mut ids: HashSet<_> = candidates.iter().map(|row| row.id.as_str()).collect();
        let mut allowed = HashSet::new();
        for result in self.reviews {
            let covered: HashSet<_> = result
                .checks
                .iter()
                .map(|row| row.positive_id.as_str())
                .collect();
            let distinct = result
                .checks
                .iter()
                .all(|check| check.verdict == Relation::Distinct);
            if !ids.remove(result.id.as_str())
                || result.checks.len() != expected.len()
                || covered != expected
                || (result.verdict == Verdict::Eligible && (!distinct || self.pause))
            {
                return Err(invalid_review());
            }
            if result.verdict == Verdict::Eligible {
                allowed.insert(result.id);
            }
        }
        if !ids.is_empty() {
            return Err(invalid_review());
        }
        Ok((!self.pause).then_some(allowed))
    }
}

async fn call<T: serde::de::DeserializeOwned>(
    agent: &AgentConfig,
    phase: &str,
    input: &impl Serialize,
) -> Result<T, AppError> {
    let response = agent
        .client
        .post(format!(
            "{}/v2/learning/multiselect/{phase}",
            agent.base_url
        ))
        .bearer_auth(&agent.outbound_token)
        .timeout(Duration::from_secs(35))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(input).map_err(AppError::internal)?)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(AppError::internal)?;
    let mut response = response;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(AppError::internal)? {
        if body.len().saturating_add(chunk.len()) > 64 * 1024 {
            return Err(invalid_review());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| invalid_review())
}

fn example<'a>(
    examples: &'a HashMap<(Uuid, Uuid), String>,
    source: &QuestionSource,
) -> Option<&'a str> {
    examples
        .get(&(source.publication_id, source.sense_id))
        .map(String::as_str)
}

#[derive(Serialize)]
struct RankRequest<'a> {
    #[serde(flatten)]
    prompt: &'a Prompt<'a>,
    level: &'a str,
    direction: &'static str,
    candidates: Vec<PromptCandidate<'a>>,
}

async fn rank_shortlist(
    pool: &PgPool,
    agent: &AgentConfig,
    context: &Context,
    rank: &RankInput,
    prompt: &Prompt<'_>,
) -> Result<Outcome, AppError> {
    use crate::question_bank::source;
    let mut ids: Vec<_> = rank.candidates.iter().map(|r| r.source.entry_id).collect();
    ids.sort_unstable();
    ids.dedup();
    if !(2..=12).contains(&ids.len())
        || ids.len() != rank.candidates.len()
        || ids.contains(&context.entry_id)
        || !context.wordlist
    {
        return Err(invalid_review());
    }
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    let rows = source::candidates(&mut tx, &ids, &context.level, &context.profile).await?;
    let mut candidates = Vec::with_capacity(ids.len());
    for (i, reference) in rank.candidates.iter().enumerate() {
        let Some(row) = rows.iter().find(|row| {
            row.teaching_eligible
                && row.source == reference.source
                && row.content_fingerprint == reference.fingerprint
        }) else {
            return Ok(Outcome::default());
        };
        candidates.push(PromptCandidate {
            id: format!("C{:02}", i + 1),
            word: &row.spelling,
            definition: &row.definition,
            example: None,
        });
    }
    tx.commit().await.map_err(AppError::internal)?;
    let mut request = RankRequest {
        prompt,
        level: &context.level,
        direction: if rank.reverse { "zh_to_en" } else { "en_to_zh" },
        candidates,
    };
    let first: RankOrder = call(agent, "rank", &request).await?;
    if !first.valid(ids.len()) {
        return Err(invalid_review());
    }
    request.candidates.reverse();
    let second: RankOrder = call(agent, "rank", &request).await?;
    let ranking = RankOrder::consensus(first, second, ids.len()).ok_or_else(invalid_review)?;
    Ok(Outcome {
        ranking: Some(ranking),
        ..Outcome::default()
    })
}

async fn process(
    pool: &PgPool,
    agent: &AgentConfig,
    context: &Context,
) -> Result<Outcome, AppError> {
    // Drain pre-upgrade wordlist expansion jobs without a paid call. The old
    // version is still live for grammar frames, never for wordlist selections.
    if !matches!(
        (context.version.as_str(), context.wordlist),
        (VERSION, false) | (RANK_VERSION, true)
    ) {
        return Ok(Outcome::default());
    }
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM learning_source.next_entries
         WHERE id=$1 AND current_publication_id=$2 AND wordlist_archive_generation=$3 AND teaching_eligible)",
    )
    .bind(context.entry_id)
    .bind(context.publication_id)
    .bind(context.archive_generation)
    .fetch_one(pool)
    .await
    .map_err(AppError::internal)?;
    if !current {
        // Retire withdrawn frames without calling the Agent.
        return Ok(Outcome::default());
    }

    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    let contrast = super::super::contrast::Contrast::open(&mut tx).await?;
    if evidence_revision(&mut tx, contrast.revision()).await? != context.evidence_revision {
        return Ok(Outcome::default());
    }
    let refs: Vec<_> = context.positives.iter().map(|p| p.source.clone()).collect();
    let positive_examples = examples_for(&mut tx, &refs, &context.profile).await?;
    tx.commit().await.map_err(AppError::internal)?;
    let minimum = if context.wordlist { 1 } else { 2 };
    let prompt = Prompt {
        scope: context.wordlist.then_some("wordlist"),
        word: &context.word,
        prompt: &context.prompt,
        part_of_speech: &context.part_of_speech,
        positives: context
            .positives
            .iter()
            .enumerate()
            .map(|(i, row)| PromptPositive {
                id: format!("P{:02}", i + 1),
                definition: &row.definition,
                example: example(&positive_examples, &row.source),
                visible: row.visible,
            })
            .collect(),
        other_meanings: &context.other_meanings,
    };

    if context.version == RANK_VERSION {
        let rank = context.ranking.as_ref().ok_or_else(invalid_review)?;
        return rank_shortlist(pool, agent, context, rank, &prompt).await;
    }
    let expansion: Expansion = call(agent, "expand", &prompt).await?;
    let terms = expansion.terms(&prompt.positives)?;
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    let candidates: Vec<_> = recall_candidates(
        &mut tx,
        &context.profile,
        &context.level,
        &context.part_of_speech,
        context.entry_id,
        &terms,
    )
    .await?
    .into_iter()
    .filter(|row| within(&row.spelling, 255) && within(&row.definition, 1000))
    .take(12)
    .collect();
    if candidates.len() < minimum {
        return Ok(Outcome::default());
    }
    let refs: Vec<_> = candidates.iter().map(|c| c.source.clone()).collect();
    let candidate_examples = examples_for(&mut tx, &refs, &context.profile).await?;
    tx.commit().await.map_err(AppError::internal)?;
    let mut request = ReviewRequest {
        prompt: &prompt,
        candidates: candidates
            .iter()
            .enumerate()
            .map(|(i, row)| PromptCandidate {
                id: format!("C{:02}", i + 1),
                word: &row.spelling,
                definition: &row.definition,
                example: example(&candidate_examples, &row.source),
            })
            .collect(),
    };
    let first: Review = call(agent, "review", &request).await?;
    let Some(first) = first.approved(&prompt.positives, &request.candidates)? else {
        return Ok(Outcome {
            ranking: None,
            paused: true,
            approved: vec![],
        });
    };
    if first.len() < minimum {
        return Ok(Outcome::default());
    }
    request.candidates.reverse();
    let second: Review = call(agent, "review", &request).await?;
    let Some(second) = second.approved(&prompt.positives, &request.candidates)? else {
        return Ok(Outcome {
            ranking: None,
            paused: true,
            approved: vec![],
        });
    };

    let approved = candidates
        .into_iter()
        .enumerate()
        .filter_map(|(i, row)| {
            let id = format!("C{:02}", i + 1);
            (first.contains(&id) && second.contains(&id)).then_some(Approval {
                source: row.source,
                fingerprint: row.content_fingerprint,
            })
        })
        .collect();
    Ok(Outcome {
        paused: false,
        ranking: None,
        approved,
    })
}

/// Process at most one queued frame without holding a database transaction across network calls.
/// Reserve the cooldown on the final claim, including when the worker crashes before committing.
pub async fn run_once(pool: &PgPool, agent: &AgentConfig) -> Result<bool, AppError> {
    let Some(job) = sqlx::query_as::<_, Claim>(
        "WITH next AS (
            SELECT j.cache_key FROM learning_source.multiselect_review_jobs j
            WHERE j.pending AND j.attempts<$2 AND j.available_at<=statement_timestamp()
              AND j.context->>'version' IN ($3,$4)
              AND (j.leased_until IS NULL OR j.leased_until<=statement_timestamp())
            ORDER BY j.available_at, j.cache_key LIMIT 1 FOR UPDATE OF j SKIP LOCKED
         )
         UPDATE learning_source.multiselect_review_jobs j
         SET lease_token=$1, leased_until=clock_timestamp()+interval '150 seconds',
             attempts=j.attempts+1,
             available_at=CASE WHEN j.attempts+1=$2
                 THEN clock_timestamp()+interval '1 day 150 seconds' ELSE j.available_at END
         FROM next WHERE j.cache_key=next.cache_key
         RETURNING j.cache_key,j.context,j.lease_token,j.attempts",
    )
    .bind(Uuid::now_v7())
    .bind(MAX_ATTEMPTS)
    .bind(VERSION)
    .bind(RANK_VERSION)
    .fetch_optional(pool)
    .await
    .map_err(AppError::internal)?
    else {
        return Ok(false);
    };

    // Leave time to persist or release the job within the 90-second worker drain.
    let context = &job.context.0;
    let result = tokio::time::timeout(Duration::from_secs(80), process(pool, agent, context)).await;
    match result {
        Ok(Ok(outcome)) => {
            sqlx::query(
                "UPDATE learning_source.multiselect_review_jobs
                 SET result=(SELECT $3::jsonb FROM learning_source.next_entries e
                             WHERE e.id=$4 AND e.current_publication_id=$5
                               AND e.wordlist_archive_generation=$6),
                     pending=false,lease_token=NULL,leased_until=NULL,
                     available_at=clock_timestamp()+interval '1 day'
                 WHERE cache_key=$1 AND lease_token=$2 AND leased_until>clock_timestamp()",
            )
            .bind(job.cache_key)
            .bind(job.lease_token)
            .bind(Json(outcome))
            .bind(context.entry_id)
            .bind(context.publication_id)
            .bind(context.archive_generation)
            .execute(pool)
            .await
            .map_err(AppError::internal)?;
        }
        Ok(Err(_)) | Err(_) => {
            sqlx::query(
                "UPDATE learning_source.multiselect_review_jobs
                 SET lease_token=NULL,leased_until=NULL,
                     available_at=clock_timestamp()+($3::bigint * interval '1 second')
                 WHERE cache_key=$1 AND lease_token=$2 AND leased_until>clock_timestamp()",
            )
            .bind(job.cache_key)
            .bind(job.lease_token)
            .bind(if job.attempts >= MAX_ATTEMPTS {
                86_400_i64
            } else {
                300
            })
            .execute(pool)
            .await
            .map_err(AppError::internal)?;
            tracing::warn!(event = "multiselect_review_failed", attempt = job.attempts);
        }
    }
    Ok(true)
}

pub(crate) fn run_worker(state: crate::state::AppState, workers: &mut Workers) {
    if !state.multiselect_review_enabled {
        return;
    }
    let Some(agent) = state.vocabulary_agent else {
        return;
    };
    workers.spawn("multiselect_review", |mut stop| async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while next(&mut stop, interval.tick()).await {
            if publication::prepare_once(&state.pool).await.is_err() {
                tracing::warn!(event = "multiselect_publish_preparation_failed");
            }
            if run_once(&state.pool, &agent).await.is_err() {
                tracing::warn!(event = "multiselect_review_queue_failed");
            }
        }
    });
}
