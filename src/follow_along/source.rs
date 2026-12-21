use super::dto::{FollowAlongLocale, FollowAlongMeaning, FollowAlongQuestion};
use crate::{
    dictionary::{
        dto::{DictionaryAudio, DictionaryEntry},
        service::{entries, frozen_form_audio},
    },
    error::AppError,
    learning_tasks::repository::Tx,
    lexicon::dto::{Dialect, WordEntryKindV3},
    speech::locale::AccentGroup,
    wordlists::{
        dto::{WordlistEntry, WordlistForm, WordlistFormVariant, WordlistPos},
        service::VISIBLE_OWNER,
    },
};
use serde::{Deserialize, Serialize};
use sqlx::{Acquire, types::Json};
use std::collections::HashMap;
use uuid::Uuid;

const MAX_QUESTIONS: usize = 10;
const CANDIDATE_BATCH_SIZE: i64 = 16;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Snapshot {
    pub word: String,
    part_of_speech: Option<String>,
    ipa: Option<String>,
    pub locale: FollowAlongLocale,
    meanings: Vec<FollowAlongMeaning>,
}

#[derive(sqlx::FromRow)]
pub struct Question {
    pub id: Uuid,
    pub position: i32,
    pub(crate) entry_id: Uuid,
    pub(crate) membership_id: Uuid,
    pub(crate) publication_id: Uuid,
    pub(crate) form_id: Uuid,
    pub(crate) asset_id: Uuid,
    pub snapshot: Json<Snapshot>,
}

impl Question {
    pub fn view(self, content_available: bool) -> FollowAlongQuestion {
        let Snapshot {
            word,
            part_of_speech,
            ipa,
            locale,
            meanings,
        } = self.snapshot.0;
        FollowAlongQuestion {
            id: self.id,
            position: self.position,
            word: if content_available {
                word
            } else {
                String::new()
            },
            part_of_speech: part_of_speech.filter(|_| content_available),
            ipa: ipa.filter(|_| content_available),
            locale,
            meanings: if content_available {
                meanings
            } else {
                Vec::new()
            },
            content_available,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct TaskPrompt {
    pub publication_id: Uuid,
    pub form_id: Uuid,
    pub asset_id: Uuid,
    pub snapshot: Snapshot,
}

impl TaskPrompt {
    pub fn question(
        &self,
        id: Uuid,
        position: i32,
        entry_id: Uuid,
        membership_id: Uuid,
    ) -> Question {
        Question {
            id,
            position,
            entry_id,
            membership_id,
            publication_id: self.publication_id,
            form_id: self.form_id,
            asset_id: self.asset_id,
            snapshot: Json(self.snapshot.clone()),
        }
    }
}

pub(crate) async fn task_prompts(
    tx: &mut Tx<'_>,
    ids: &[Uuid],
    locale: FollowAlongLocale,
    level: &str,
) -> Result<HashMap<Uuid, TaskPrompt>, AppError> {
    let eligible: Vec<Uuid> = sqlx::query_scalar(
        "SELECT p.entry_id FROM private_practice.dictionary_publications p
         WHERE p.entry_id=ANY($1) AND p.kind IN ('word','phrase') AND EXISTS (
             SELECT 1 FROM lexicon_next.publication_audio_references r
             JOIN lexicon.audio_assets a ON a.id=r.asset_id
             WHERE r.publication_id=p.publication_id
               AND a.locale=$2 AND a.reclamation_started_at IS NULL
         ) ORDER BY p.entry_id",
    )
    .bind(ids)
    .bind(locale.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut projection = tx.begin().await.map_err(AppError::internal)?;
    let published = entries(&mut projection, &eligible).await?;
    projection.rollback().await.map_err(AppError::internal)?;
    Ok(published
        .into_iter()
        .filter_map(|entry| snapshot(entry, Uuid::nil(), locale, level))
        .map(|q| {
            (
                q.entry_id,
                TaskPrompt {
                    publication_id: q.publication_id,
                    form_id: q.form_id,
                    asset_id: q.asset_id,
                    snapshot: q.snapshot.0,
                },
            )
        })
        .collect())
}

/// Owners can use private lists. Other learners can use the current public generation.
/// Writers hold account locks before taking the wordlist lock.
pub async fn list_generation(
    tx: &mut Tx<'_>,
    user: Uuid,
    list: Uuid,
    lock: bool,
) -> Result<Option<Option<i64>>, AppError> {
    let lock_clause = if lock { "FOR SHARE OF w" } else { "" };
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT CASE WHEN w.owner_user_id=$2 THEN NULL ELSE w.learning_public_generation END
         FROM wordlists w LEFT JOIN users u ON u.id=w.owner_user_id
         WHERE w.id=$1 AND w.deleted_at IS NULL AND (w.owner_user_id=$2 OR w.state='published')
           AND {VISIBLE_OWNER} {lock_clause}"
    )))
    .bind(list)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)
}

/// Continue after the last handled membership, ignoring rounds finished without progress. UUIDv7 run
/// IDs are allocated under the learner account lock in the order rounds are created.
pub async fn resume_position(
    tx: &mut Tx<'_>,
    user: Uuid,
    list: Uuid,
    generation: Option<i64>,
) -> Result<i32, AppError> {
    let position = sqlx::query_scalar(
        "SELECT i.position FROM (
            SELECT q.entry_id,q.membership_id FROM follow_along_runs r
            JOIN follow_along_questions q ON q.run_id=r.id
            WHERE r.user_id=$1 AND r.wordlist_id=$2 AND r.completed
              AND r.public_generation IS NOT DISTINCT FROM $3 AND q.disposition IS NOT NULL
            ORDER BY r.id DESC,q.position DESC LIMIT 1
         ) last_handled
         JOIN wordlist_items i ON i.wordlist_id=$2 AND i.entry_id=last_handled.entry_id
           AND i.learning_membership_id=last_handled.membership_id",
    )
    .bind(user)
    .bind(list)
    .bind(generation)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(position.unwrap_or(-1))
}

pub async fn candidates(
    tx: &mut Tx<'_>,
    list: Uuid,
    locale: FollowAlongLocale,
    level: &str,
    resume_after: Option<i32>,
) -> Result<Vec<Question>, AppError> {
    let mut candidates = Vec::with_capacity(MAX_QUESTIONS);
    let anchor = resume_after.unwrap_or(-1);
    for (mut after, through) in [(anchor, i32::MAX), (-1, anchor)] {
        while after < through {
            // The current publication must retain a playable asset in the requested locale. The
            // dictionary projection confirms its form, accent and active voice policy.
            let members: Vec<(i32, Uuid, Uuid)> = sqlx::query_as(
                "SELECT i.position,i.entry_id,i.learning_membership_id FROM wordlist_items i
                 JOIN lexicon_next.dictionary_publications p ON p.entry_id=i.entry_id
                 WHERE i.wordlist_id=$1 AND i.position>$2 AND i.position<=$3 AND p.kind IN ('word','phrase')
                   AND EXISTS (
                       SELECT 1 FROM lexicon_next.publication_audio_references r
                       JOIN lexicon.audio_assets a ON a.id=r.asset_id
                       LEFT JOIN lexicon.audio_generations g ON g.asset_id=a.id
                       WHERE r.publication_id=p.publication_id
                         AND a.locale=$4 AND a.reclamation_started_at IS NULL
                         AND (g.asset_id IS NULL OR g.state='ready')
                   )
                 ORDER BY i.position LIMIT $5",
            )
            .bind(list)
            .bind(after)
            .bind(through)
            .bind(locale.as_str())
            .bind(CANDIDATE_BATCH_SIZE)
            .fetch_all(&mut **tx)
            .await
            .map_err(AppError::internal)?;
            let Some((last_position, _, _)) = members.last() else {
                break;
            };
            after = *last_position;
            let ids: Vec<_> = members.iter().map(|&(_, entry, _)| entry).collect();
            let mut batch = tx.begin().await.map_err(AppError::internal)?;
            let published = entries(&mut batch, &ids).await?;
            let memberships: HashMap<_, _> = members
                .into_iter()
                .map(|(_, entry, member)| (entry, member))
                .collect();
            for entry in published {
                let Some(&membership) = memberships.get(&entry.content.entry_id) else {
                    continue;
                };
                if let Some(mut question) = snapshot(entry, membership, locale, level) {
                    question.position = candidates.len() as i32 + 1;
                    candidates.push(question);
                    if candidates.len() == MAX_QUESTIONS {
                        break;
                    }
                }
            }
            // Drop this batch's dictionary locks before taking any later entry lock.
            // A publisher locks its entry before shared audio that can appear in both batches.
            // The copied snapshots refer to immutable releases and are rechecked when served.
            batch.rollback().await.map_err(AppError::internal)?;
            if candidates.len() == MAX_QUESTIONS {
                return Ok(candidates);
            }
        }
    }
    Ok(candidates)
}

fn matches_locale(audio: &DictionaryAudio, locale: FollowAlongLocale) -> bool {
    let accent = match locale {
        FollowAlongLocale::EnGb => AccentGroup::Uk,
        FollowAlongLocale::EnUs => AccentGroup::Us,
    };
    audio.locale == locale.as_str() && audio.accent_group == accent
}

pub(crate) fn base_variants(
    entry: &WordlistEntry,
    locale: FollowAlongLocale,
) -> impl Iterator<Item = (&WordlistPos, &WordlistForm, &WordlistFormVariant)> {
    let dialect = match locale {
        FollowAlongLocale::EnGb => Dialect::Uk,
        FollowAlongLocale::EnUs => Dialect::Us,
    };
    entry.pos.iter().flat_map(move |pos| {
        pos.forms
            .iter()
            .flatten()
            .filter(|form| form.form_type == "base")
            .filter_map(move |form| {
                let variant = form.variants.iter().find(|variant| {
                    variant.dialect == dialect || variant.dialect == Dialect::Common
                })?;
                if variant.spelling.trim().is_empty()
                    || (entry.kind == WordEntryKindV3::Phrase
                        && !(2..=6).contains(&variant.spelling.split_whitespace().count()))
                {
                    return None;
                }
                Some((pos, form, variant))
            })
    })
}

pub(crate) fn base_audio(
    entry: &DictionaryEntry,
    locale: FollowAlongLocale,
) -> Option<(
    &WordlistPos,
    &WordlistForm,
    &WordlistFormVariant,
    &DictionaryAudio,
)> {
    base_variants(&entry.content, locale).find_map(|(pos, form, variant)| {
        let audio = entry.audio.iter().find(|audio| {
            matches_locale(audio, locale)
                && (audio.target_id == variant.id
                    || variant
                        .pronunciations
                        .iter()
                        .any(|row| row.id == audio.target_id))
        })?;
        Some((pos, form, variant, audio))
    })
}

fn snapshot(
    entry: DictionaryEntry,
    membership_id: Uuid,
    locale: FollowAlongLocale,
    level: &str,
) -> Option<Question> {
    let (pos, form, variant, audio) = base_audio(&entry, locale)?;
    let ipa = variant
        .pronunciations
        .iter()
        .find(|row| row.id == audio.target_id)
        .or_else(|| variant.pronunciations.first())
        .map(|row| row.dict_phonetic.clone());
    let mut meanings: Vec<FollowAlongMeaning> = Vec::new();
    for definition in pos
        .senses
        .iter()
        .filter(|sense| form.sense_ids.contains(&sense.id))
        .filter(|s| level != "Pre-A1" || s.level == "Pre-A1")
        .flat_map(|sense| &sense.definitions)
        .filter(|d| level != "Pre-A1" || d.level == "Pre-A1")
        .filter(|definition| definition.definition_mode == "zh_definition")
    {
        for row in &definition.texts {
            let text = row.content.text().trim();
            if !text.is_empty() && !meanings.iter().any(|meaning| meaning.text == text) {
                meanings.push(FollowAlongMeaning {
                    text: text.to_owned(),
                    cefr: (!definition.level.is_empty()).then(|| definition.level.clone()),
                });
            }
        }
    }
    if level == "Pre-A1" && meanings.is_empty() {
        return None;
    }
    Some(Question {
        id: Uuid::now_v7(),
        position: 0,
        entry_id: entry.content.entry_id,
        membership_id,
        publication_id: entry.content.publication_id,
        form_id: form.id,
        asset_id: audio.asset_id,
        snapshot: Json(Snapshot {
            word: variant.spelling.clone(),
            part_of_speech: pos.label.clone().or_else(|| Some(pos.pos.clone())),
            ipa: ipa.filter(|text| !text.is_empty()),
            locale,
            meanings,
        }),
    })
}

pub async fn insert(tx: &mut Tx<'_>, run: Uuid, question: Question) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO follow_along_questions(id,run_id,position,entry_id,membership_id,publication_id,form_id,asset_id,snapshot)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(question.id)
    .bind(run)
    .bind(question.position)
    .bind(question.entry_id)
    .bind(question.membership_id)
    .bind(question.publication_id)
    .bind(question.form_id)
    .bind(question.asset_id)
    .bind(question.snapshot)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

/// A republish can change the dictionary's latest content. The frozen release
/// still supplies the prompt and asset while its entry and list membership remain visible.
pub async fn audio_key(
    tx: &mut Tx<'_>,
    user: Uuid,
    wordlist: Uuid,
    generation: Option<i64>,
    q: &Question,
) -> Result<Option<String>, AppError> {
    if list_generation(tx, user, wordlist, true).await? != Some(generation) {
        return Ok(None);
    }
    let public_entry =
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM lexicon_next.entries WHERE id=$1 FOR SHARE")
            .bind(q.entry_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    if public_entry.is_none() {
        return Ok(None);
    }
    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM wordlist_items i
           JOIN lexicon_next.dictionary_publications p ON p.entry_id=i.entry_id
           WHERE i.wordlist_id=$1 AND i.entry_id=$2 AND i.learning_membership_id=$3)",
    )
    .bind(wordlist)
    .bind(q.entry_id)
    .bind(q.membership_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if !member {
        return Ok(None);
    }
    frozen_audio_key(tx, q).await
}

/// Task callers have already checked membership, source visibility and deletion grace.
pub(crate) async fn frozen_audio_key(
    tx: &mut Tx<'_>,
    q: &Question,
) -> Result<Option<String>, AppError> {
    if !frozen_form_audio(tx, q.entry_id, q.publication_id, q.form_id)
        .await?
        .iter()
        .any(|a| a.asset_id == q.asset_id && matches_locale(a, q.snapshot.locale))
    {
        return Ok(None);
    }
    sqlx::query_scalar("SELECT object_key FROM lexicon.audio_assets WHERE id=$1 AND reclamation_started_at IS NULL FOR SHARE")
        .bind(q.asset_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)
}
