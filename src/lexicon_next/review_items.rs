//! Current example evidence and explicit, version-bound editorial confirmations.
use super::{
    assistant_contract::{EntryAssistantConfirm, EntryAssistantConfirmed, EntryAssistantLocale},
    example_review_agent::{self, Verdict},
    model::NextEntry,
    publication_model::NextPublicationIssue,
    sentence_model::NextSentence,
};
use crate::{
    admin::{AdminAuth, permissions},
    api::{ApiJson, ApiPath},
    error::{AppError, ErrorCode},
    state::AppState,
    test_resources,
};
use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) const HEADER: &str = "x-tsz-next-sentence-review-items";
const REVIEW_RULES: &str = "example-review-v1";

pub(super) fn required(state: &AppState) -> bool {
    state.lexicon_next_example_review_required || super::assistant_tasks::enabled(state)
}

pub(super) fn negotiated(headers: &HeaderMap) -> bool {
    headers.get(HEADER).is_some_and(|value| value == "v1")
}

fn hash(value: Value) -> String {
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn conflict() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "例句或词义已变化，请重新检查发布",
    )
}

pub(super) struct Check {
    key: String,
    family: String,
    inherits: Option<Uuid>,
    version: String,
    body: Value,
    sense: Uuid,
    sentence: Uuid,
    variant: Uuid,
    locale: EntryAssistantLocale,
    translation: Option<Uuid>,
}

fn checks(entry: &NextEntry, sentences: &[NextSentence]) -> BTreeMap<String, Check> {
    let draft = &entry.draft;
    let medium = entry.medium_locale.as_deref().unwrap_or("zh-Hans");
    let references: Vec<_> = entry
        .creation_detection
        .iter()
        .flat_map(|value| &value.matches)
        .take(4)
        .map(|row| {
            json!({
                "source": row.source_name.chars().take(120).collect::<String>(),
                "source_version": row.source_version.chars().take(120).collect::<String>(),
                "glosses": row.glosses.iter().filter(|text| !text.trim().is_empty()).take(3)
                    .map(|text| text.chars().take(300).collect::<String>()).collect::<Vec<_>>()
            })
        })
        .collect();
    let by_id: BTreeMap<_, _> = sentences.iter().map(|row| (row.id, row)).collect();
    let mut output = BTreeMap::new();
    for sense in &draft.senses {
        for id in sense.sentence_ids.iter().flatten() {
            let Some(sentence) = by_id.get(id) else {
                continue;
            };
            for variant in &sentence.draft.variants {
                let locale = match variant.locale.as_str() {
                    "en-GB" => EntryAssistantLocale::BritishEnglish,
                    "en-US" => EntryAssistantLocale::AmericanEnglish,
                    _ => continue,
                };
                if variant.content.text().trim().is_empty() {
                    continue;
                }
                let common = json!({"headword":draft.headword,"target_locale":variant.locale,"medium_locale":medium,"example":variant.content.text()});
                let mut add =
                    |translation: Option<Uuid>, body: Value, full_meanings: Option<&str>| {
                        let key = hash(json!([sense.id, id, variant.id, translation]));
                        let family = hash(json!([sense.id, id, variant.id, translation.is_some()]));
                        let version = hash(json!([
                            REVIEW_RULES,
                            example_review_agent::MODEL,
                            body,
                            full_meanings
                        ]));
                        output.insert(
                            key.clone(),
                            Check {
                                key,
                                family,
                                inherits: None,
                                version,
                                body,
                                sense: sense.id,
                                sentence: *id,
                                variant: variant.id,
                                locale,
                                translation,
                            },
                        );
                    };
                let meanings: Vec<_> = sense
                    .definitions
                    .iter()
                    .filter(|d| {
                        matches!(d.locale.as_str(), "en")
                            || d.locale == variant.locale
                            || d.locale == medium
                    })
                    .map(|d| d.text.as_str())
                    .chain(
                        sense
                            .equivalents
                            .iter()
                            .filter(|v| v.locale == medium)
                            .map(|v| v.text.as_str()),
                    )
                    .filter(|text| !text.trim().is_empty())
                    .collect();
                // Limit the model context, not the inputs to version invalidation.
                let full_meanings = hash(json!(meanings));
                let mut usage = common.clone();
                usage["kind"] = json!("usage");
                usage["meanings"] = json!(&meanings[..meanings.len().min(8)]);
                if !references.is_empty() {
                    usage["references"] = json!(references);
                }
                if let Some(pos) = &sense.part_of_speech {
                    usage["part_of_speech"] = json!(pos);
                }
                add(None, usage, Some(&full_meanings));
                for row in &variant.translations {
                    if row.locale != medium || row.content.text().trim().is_empty() {
                        continue;
                    }
                    let mut translation = common.clone();
                    translation["kind"] = json!("translation");
                    translation["translation"] = json!(row.content.text());
                    add(Some(row.id), translation, None);
                }
            }
        }
    }
    output
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    item_key: String,
    family_key: String,
    superseded: bool,
    checked_version: String,
    verdict: String,
    needs_confirmation: bool,
    confirmed_version: Option<String>,
}

#[derive(Default)]
pub(super) struct Review {
    pub pending: Vec<Check>,
    pub issues: Vec<NextPublicationIssue>,
    pub evidence: Vec<(String, String, bool)>,
}

pub(super) async fn inspect(
    conn: &mut PgConnection,
    entry: &NextEntry,
    sentences: &[NextSentence],
) -> Result<Review, AppError> {
    let current = checks(entry, sentences);
    let entry = entry.id;
    let mut review = Review::default();
    if current.is_empty() {
        return Ok(review);
    }
    let keys: Vec<_> = current.keys().cloned().collect();
    let families: Vec<_> = current
        .values()
        .filter(|row| row.translation.is_some())
        .map(|row| row.family.clone())
        .collect();
    let stored: BTreeMap<_, _> = sqlx::query_as::<_,Stored>(
        "SELECT id,item_key,family_key,superseded,checked_version,verdict,needs_confirmation,confirmed_version
         FROM lexicon_next.example_review_items WHERE entry_id=$1
         AND (item_key=ANY($2) OR (family_key=ANY($3) AND needs_confirmation AND NOT superseded))",
    ).bind(entry).bind(&keys).bind(&families).fetch_all(conn).await.map_err(AppError::internal)?
        .into_iter().map(|row|(row.item_key.clone(),row)).collect();
    let mut replaced = BTreeMap::<&str, Vec<Uuid>>::new();
    for row in stored.values().filter(|row| {
        row.needs_confirmation && !row.superseded && !current.contains_key(&row.item_key)
    }) {
        replaced.entry(&row.family_key).or_default().push(row.id);
    }
    for (key, mut check) in current {
        let Some(row) = stored
            .get(&key)
            .filter(|row| row.checked_version == check.version)
        else {
            if check.translation.is_some()
                && stored.get(&key).is_none_or(|row| !row.needs_confirmation)
            {
                // Changed translations can inherit a dispute. An item that already
                // needs confirmation must leave the replacement obligation available.
                check.inherits = replaced.get_mut(check.family.as_str()).and_then(Vec::pop);
            }
            review.pending.push(check);
            continue;
        };
        let accepted =
            !row.needs_confirmation || row.confirmed_version.as_ref() == Some(&check.version);
        review.evidence.push((key, check.version.clone(), accepted));
        if !accepted {
            let (field, what) = if check.translation.is_some() {
                ("sentence_translation_review", "例句译文")
            } else {
                ("sentence_usage_review", "例句用法")
            };
            let message = match row.verdict.as_str() {
                "mismatch" => format!("{what}可能不准确，请核对并确认"),
                "unclear" => format!("无法确定{what}，请核对并确认"),
                _ => format!("{what}已重新检查，请核对当前内容并确认"),
            };
            let mut issue = NextPublicationIssue::new(
                check.translation.unwrap_or(check.variant),
                field,
                &message,
            );
            issue.sense_id = Some(check.sense);
            issue.sentence_id = Some(check.sentence);
            issue.variant_id = Some(check.variant);
            issue.target_locale = Some(check.locale);
            issue.translation_id = check.translation;
            issue.review_item_id = Some(row.id);
            issue.content_version = Some(check.version);
            review.issues.push(issue);
        }
    }
    if !review.pending.is_empty() {
        review.issues.push(NextPublicationIssue::new(
            entry,
            "sentence_review_pending",
            "例句语义检查尚未完成，请执行发布检查",
        ));
    }
    Ok(review)
}

pub(super) async fn claim(conn: &mut PgConnection, entry: Uuid) -> Result<Option<Uuid>, AppError> {
    sqlx::query_scalar("INSERT INTO lexicon_next.example_review_leases(entry_id,claim_id,expires_at) VALUES($1,$2,now()+interval '60 seconds')
        ON CONFLICT(entry_id) DO UPDATE SET claim_id=EXCLUDED.claim_id,expires_at=EXCLUDED.expires_at
        WHERE lexicon_next.example_review_leases.expires_at<=now() RETURNING claim_id")
        .bind(entry).bind(Uuid::now_v7()).fetch_optional(conn).await.map_err(AppError::internal)
}

async fn release(conn: &mut PgConnection, entry: Uuid, claim_id: Uuid) -> Result<bool, AppError> {
    let count = sqlx::query(
        "DELETE FROM lexicon_next.example_review_leases WHERE entry_id=$1 AND claim_id=$2",
    )
    .bind(entry)
    .bind(claim_id)
    .execute(conn)
    .await
    .map_err(AppError::internal)?
    .rows_affected();
    Ok(count == 1)
}

pub(super) async fn abandon(state: &AppState, entry: Uuid, claim_id: Uuid) -> Result<(), AppError> {
    let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
    release(&mut conn, entry, claim_id).await?;
    Ok(())
}

pub(super) async fn evaluate(
    state: &AppState,
    pending: Vec<Check>,
) -> Result<Vec<(Check, Verdict)>, AppError> {
    let pending: Vec<_> = pending
        .into_iter()
        .take(example_review_agent::BATCH_SIZE)
        .collect();
    let decisions = example_review_agent::review(
        state,
        pending.iter().map(|check| check.body.clone()).collect(),
    )
    .await?;
    Ok(pending.into_iter().zip(decisions).collect())
}

pub(super) async fn save(
    conn: &mut PgConnection,
    entry: Uuid,
    claim_id: Uuid,
    pending: &[Check],
    checks: Vec<(Check, Verdict)>,
) -> Result<bool, AppError> {
    if !release(conn, entry, claim_id).await?
        || !checks.iter().all(|(check, _)| {
            pending.iter().any(|v| {
                v.key == check.key && v.version == check.version && v.inherits == check.inherits
            })
        })
    {
        return Ok(false);
    }
    for (check, verdict) in checks {
        sqlx::query("INSERT INTO lexicon_next.example_review_items(id,entry_id,item_key,family_key,checked_version,verdict,needs_confirmation,model)
          VALUES($1,$2,$3,$4,$5,$6,$7,$8)
          ON CONFLICT(entry_id,item_key) DO UPDATE SET checked_version=EXCLUDED.checked_version,
          verdict=EXCLUDED.verdict,model=EXCLUDED.model,confirmed_version=NULL,superseded=false,
          needs_confirmation=lexicon_next.example_review_items.needs_confirmation OR EXCLUDED.needs_confirmation")
          .bind(Uuid::now_v7()).bind(entry).bind(&check.key).bind(&check.family).bind(&check.version).bind(verdict.code())
          .bind(check.inherits.is_some() || !matches!(verdict,Verdict::Consistent)).bind(example_review_agent::MODEL)
          .execute(&mut *conn).await.map_err(AppError::internal)?;
        if let Some(previous) = check.inherits {
            sqlx::query("UPDATE lexicon_next.example_review_items SET superseded=true WHERE entry_id=$1 AND id=$2")
                .bind(entry).bind(previous).execute(&mut *conn).await.map_err(AppError::internal)?;
        }
    }
    Ok(true)
}

#[utoipa::path(post, path="/api/v1/admin/lexicon-next/entries/{id}/review-items/{review_item_id}/confirm",
    tag="admin-lexicon-next", security(("bearer_auth"=[])), params(("id"=Uuid,Path),("review_item_id"=Uuid,Path)),
    request_body=EntryAssistantConfirm, responses((status=200,body=EntryAssistantConfirmed),(status=401),(status=403),(status=404),(status=409),(status=422),(status=503)))]
pub async fn confirm(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath((entry, id)): ApiPath<(Uuid, Uuid)>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<EntryAssistantConfirm>,
) -> Result<Json<EntryAssistantConfirmed>, AppError> {
    if !required(&state) {
        return Err(AppError::unavailable(
            ErrorCode::ServiceUnavailable,
            "例句复核尚未启用",
        ));
    }
    if input.request_id.is_nil()
        || input.base_revision < 1
        || input.content_version.len() != 64
        || !input.content_version.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(super::language::invalid());
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.edit").await?;
    let access = permissions::lock(&mut tx, auth.subject).await?;
    super::repository::lock_list_writers(&mut tx).await?;
    let (owner, revision, status): (Uuid, i64, String) = sqlx::query_as(
        "SELECT owner_id,revision,status FROM lexicon_next.entries WHERE id=$1 FOR UPDATE",
    )
    .bind(entry)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("entry not found"))?;
    access.require_owned_action("words.edit", owner)?;
    access.require("sentences.access")?;
    let (_, run) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let registered = test_resources::entry_run(&mut tx, entry).await?;
    test_resources::require_same_run(run.as_deref(), registered.as_deref())?;
    if let Some(run) = run.as_deref() {
        test_resources::lock_run(&mut tx, auth.subject, run).await?;
    }
    if revision != input.base_revision || status == "archived" {
        return Err(conflict());
    }
    let stored:Stored=sqlx::query_as("SELECT id,item_key,family_key,superseded,checked_version,verdict,needs_confirmation,confirmed_version FROM lexicon_next.example_review_items WHERE entry_id=$1 AND id=$2")
        .bind(entry).bind(id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(||AppError::not_found("review item not found"))?;
    let draft = super::repository::get_on(&mut tx, entry).await?;
    super::sentence_drafts::lock_resources(&mut tx, &draft.draft).await?;
    let resources = super::sentence_drafts::resources(&mut tx, &draft.draft).await?;
    let current = checks(&draft, &resources);
    if !stored.needs_confirmation
        || stored.checked_version != input.content_version
        || current
            .get(&stored.item_key)
            .is_none_or(|check| check.version != input.content_version)
    {
        return Err(conflict());
    }
    let old: (Uuid,i64,String) = sqlx::query_as("INSERT INTO lexicon_next.example_review_confirmations AS c(actor_id,request_id,item_id,base_revision,content_version)
      VALUES($1,$2,$3,$4,$5) ON CONFLICT(actor_id,request_id) DO UPDATE SET request_id=c.request_id RETURNING item_id,base_revision,content_version")
        .bind(auth.subject).bind(input.request_id).bind(id).bind(input.base_revision).bind(&input.content_version).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
    if old.0 != id || old.1 != input.base_revision || old.2 != input.content_version {
        return Err(AppError::conflict(
            ErrorCode::IdempotencyConflict,
            None,
            "请求标识已用于另一项确认",
        ));
    }
    let confirmed = sqlx::query("UPDATE lexicon_next.example_review_items SET confirmed_version=$2 WHERE id=$1 AND confirmed_version IS DISTINCT FROM $2")
        .bind(id).bind(&input.content_version).execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
    if confirmed > 0 && super::assistant_tasks::enabled(&state) {
        super::assistant_tasks::wake_after_confirmation(&mut tx, entry, input.base_revision)
            .await?;
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(EntryAssistantConfirmed {
        review_item_id: id,
        content_version: input.content_version,
        confirmed: true,
    }))
}
