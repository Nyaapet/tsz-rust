//! Playback of public English prompts and answered questions.
use super::{
    dto::{LearningRunState, LearningTaskState},
    question::AnswerSnapshot,
    repository::*,
};
use crate::{
    api::{ApiPath, ApiQuery},
    auth::extract::AuthUser,
    dictionary::{
        dto::DictionaryAudio,
        service::{frozen_form_playback, own_audio, playable_audio},
    },
    error::{AppError, ErrorCode},
    lexicon::{dto::AdminWordV3, published::PublishedContentV3},
    platform::storage::{ObjectKey, StorageSpace},
    question_bank::learning::{CHOICE_EN_TO_ZH, FORM_SPELLING, MULTI_SELECT},
    speech::{locale::AccentGroup, playback},
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, header},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningAudioAccent {
    Uk,
    Us,
}
impl LearningAudioAccent {
    fn as_str(self) -> &'static str {
        match self {
            Self::Uk => "uk",
            Self::Us => "us",
        }
    }
    fn group(self) -> AccentGroup {
        match self {
            Self::Uk => AccentGroup::Uk,
            Self::Us => AccentGroup::Us,
        }
    }
}
#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub struct LearningAudioQuery {
    pub accent: LearningAudioAccent,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningAudioSelection {
    pub publication_id: Uuid,
    pub target_id: Uuid,
    pub asset_id: Uuid,
    pub locale: String,
    pub accent_group: LearningAudioAccent,
    pub source_dialect: crate::lexicon::dto::Dialect,
    #[schema(minimum = 1)]
    pub effective_rank: i32,
    #[schema(minimum = 1)]
    pub candidate_count: i32,
    pub url: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningReading {
    pub style: crate::lexicon::dto::PronunciationStyle,
    pub phonetic: String,
    #[schema(required = true)]
    pub audio: Option<LearningAudioSelection>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LearningQuestionAudio {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub readings: Vec<LearningReading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub phonetic: Option<String>,
    pub policy_version: String,
    #[schema(minimum = 1)]
    pub occurrence: i64,
    /// Null means the fixed publication has no usable formal audio. Never synthesize.
    #[schema(required = true)]
    pub audio: Option<LearningAudioSelection>,
}

#[utoipa::path(get,path="/api/v1/me/learning-runs/{id}/questions/{question_id}/audio",tag="learning_tasks",security(("bearer_auth"=[])),
    params(("id"=Uuid,Path),("question_id"=Uuid,Path),LearningAudioQuery),
    responses((status=200,body=LearningQuestionAudio),(status=400),(status=401),(status=403,description="未作答且题干不支持播放"),(status=404,description="非本人轮次或来源不可用"),(status=409,description="学习设置或账号状态不可用"),(status=503)))]
pub async fn read(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, question_id)): ApiPath<(Uuid, Uuid)>,
    ApiQuery(query): ApiQuery<LearningAudioQuery>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<LearningQuestionAudio>), AppError> {
    let value = read_in(&state, &auth, id, question_id, query.accent, &headers).await?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    Ok((headers, Json(value)))
}

fn dictation_allowed(
    capable: bool,
    profile: Option<&str>,
    recorded: &str,
    accent: LearningAudioAccent,
) -> bool {
    capable
        && recorded == accent.as_str()
        && matches!(
            (profile, accent),
            (Some("BrE"), LearningAudioAccent::Uk) | (Some("AmE"), LearningAudioAccent::Us)
        )
}

async fn read_in(
    state: &AppState,
    auth: &AuthUser,
    id: Uuid,
    question_id: Uuid,
    accent: LearningAudioAccent,
    headers: &HeaderMap,
) -> Result<LearningQuestionAudio, AppError> {
    let extended = super::presentation::capable(headers);
    let task_id = run_task(&state.pool, auth, id).await?;
    let lists = task_lists(&state.pool, auth, task_id).await?;
    let mut tx = begin(&state.pool, auth, &lists).await?;
    let task = task(&mut tx, auth, task_id).await?;
    // Same lock order as answers; serializes concurrent first reads and new retries.
    let run = run(&mut tx, auth, id).await?;
    let qs = questions(&mut tx, id).await?;
    let q = qs
        .iter()
        .find(|q| q.id == question_id)
        .ok_or_else(unavailable)?;
    let answers = answers(&mut tx, id).await?;
    let answered = answers.contains_key(&question_id);
    if answered && q.feedback_pending {
        return Err(unavailable());
    }
    let snapshot: AnswerSnapshot =
        serde_json::from_value(q.answer_snapshot.clone()).map_err(AppError::internal)?;
    let structured = matches!(run.question_type.as_str(), MULTI_SELECT | FORM_SPELLING)
        || matches!(
            run.practice_mode.as_deref(),
            Some(super::adaptive::MODE | super::skills::MODE)
        );
    let dictation = snapshot.dictation.as_ref();
    if let Some(sound) = dictation
        && (run.practice_mode.as_deref() != Some(super::skills::MODE)
            || !dictation_allowed(
                super::skills::dictation_capable(headers),
                run.settings_snapshot
                    .get("english_variant")
                    .and_then(|v| v.as_str()),
                &sound.accent,
                accent,
            ))
    {
        return Err(unavailable());
    }
    let form_spelling = structured
        && (snapshot.form_spelling || (answered && snapshot.post_answer_form))
        && snapshot.choice.is_none()
        && snapshot.multi_select.is_none();
    let meaning_choice =
        (run.question_type == CHOICE_EN_TO_ZH || structured) && snapshot.choice.is_some();
    if !answered
        && (!(dictation.is_some()
            || form_spelling
            || meaning_choice
            || snapshot.multi_select.is_some())
            || run.state != LearningRunState::Active
            || task.state != LearningTaskState::Active
            || (structured
                && run.practice_mode.is_some()
                && qs
                    .iter()
                    .find(|row| !answers.contains_key(&row.id))
                    .is_none_or(|row| row.id != question_id)))
    {
        return Err(AppError::forbidden(ErrorCode::Forbidden, "请先完成作答"));
    }
    // An answered recording depends on its own frozen sources. An unanswered
    // prompt still requires checking the whole run before revealing a hint.
    let checked = if answered {
        std::slice::from_ref(q)
    } else {
        &qs
    };
    let access = sources_for_questions(&mut tx, auth, &lists, &run, checked).await?;
    if !(if answered {
        access.available(q)
    } else {
        access.can_practice(q)
    }) {
        return Err(unavailable());
    }
    if !answered
        && effective_run_state(&run, &qs, &access, now(&mut tx).await?) != LearningRunState::Active
    {
        return Err(AppError::forbidden(ErrorCode::Forbidden, "请先完成作答"));
    }
    let (publication, form_ids): (Option<Uuid>, Vec<Uuid>) =
        sqlx::query_as("SELECT publication_id,form_ids FROM learning_questions WHERE id=$1")
            .bind(question_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
    let mut response = LearningQuestionAudio {
        readings: Vec::new(),
        phonetic: None,
        policy_version: playback::POLICY.into(),
        occurrence: 1,
        audio: None,
    };
    // The recording is the task itself. Never return phonetics, use a fallback
    // word recording, or mark a spelling hint when replaying a sentence.
    if let Some(sound) = dictation {
        let publication = publication.ok_or_else(unavailable)?;
        // SourceAccess has already checked this exact snapshot in the batch.
        if access.practice_run.is_some() {
            return Err(unavailable());
        }
        let (key,locale):(String,String) = sqlx::query_as(
            "SELECT object_key,locale FROM lexicon.audio_assets WHERE id=$1 AND reclamation_started_at IS NULL")
            .bind(sound.asset_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(unavailable)?;
        learner(&mut tx, auth).await?;
        tx.commit().await.map_err(AppError::internal)?;
        let (url, expires_at) = sign(state, &key).await?;
        if !answered {
            sqlx::query("INSERT INTO learning_dictation_playbacks(question_id) VALUES ($1) ON CONFLICT DO NOTHING")
                .bind(question_id)
                .execute(&state.pool)
                .await
                .map_err(AppError::internal)?;
        }
        response.policy_version = "dictation_v1".into();
        response.audio = Some(LearningAudioSelection {
            publication_id: publication,
            target_id: sound.sentence_id,
            asset_id: sound.asset_id,
            locale,
            accent_group: accent,
            source_dialect: match accent {
                LearningAudioAccent::Uk => crate::lexicon::dto::Dialect::Uk,
                LearningAudioAccent::Us => crate::lexicon::dto::Dialect::Us,
            },
            effective_rank: 1,
            candidate_count: 1,
            url,
            expires_at,
        });
        return Ok(response);
    }
    let next = q
        .entry_id
        .and_then(|entry| access.entries.get(&entry))
        .is_some_and(|source| source.is_next);
    if next
        && (meaning_choice || structured)
        && let (Some(entry), Some(publication)) = (q.entry_id, publication)
    {
        let matching_profile = matches!(
            (
                run.settings_snapshot
                    .get("english_variant")
                    .and_then(|v| v.as_str()),
                accent
            ),
            (Some("BrE"), LearningAudioAccent::Uk) | (Some("AmE"), LearningAudioAccent::Us)
        );
        if form_spelling && matching_profile {
            response.phonetic.clone_from(&snapshot.spelling_phonetic);
        }
        let mut reading_ids = Vec::new();
        let mut usage_playback = false;
        let mut audio = if let Some(multi) = &snapshot.multi_select {
            if matching_profile {
                crate::dictionary::service::frozen_structure_audio(
                    &mut tx,
                    entry,
                    publication,
                    multi.structure_id,
                    &multi.prompt,
                    accent.group(),
                )
                .await?
            } else {
                Vec::new()
            }
        } else {
            let target = snapshot
                .choice
                .as_ref()
                .map(|c| c.content.target.source.form_id)
                .filter(|id| form_ids.contains(id))
                .or_else(|| {
                    (form_spelling && matching_profile && form_ids.len() == 1).then(|| form_ids[0])
                });
            match target {
                Some(form) => {
                    let playback = frozen_form_playback(&mut tx, entry, publication, form).await?;
                    if extended && matching_profile && form_spelling {
                        use crate::lexicon::dto::{Dialect, PronunciationStyle as Style};
                        let side = match accent {
                            LearningAudioAccent::Uk => Dialect::Uk,
                            LearningAudioAccent::Us => Dialect::Us,
                        };
                        for style in [Style::Strong, Style::Weak] {
                            let mut matches = playback.readings.iter().filter(|(_, d, s, _)| {
                                (*d == side || *d == Dialect::Common) && *s == style
                            });
                            if let Some((id, _, _, ipa)) = matches.next()
                                && matches.next().is_none()
                            {
                                reading_ids.push(*id);
                                response.readings.push(LearningReading {
                                    style,
                                    phonetic: ipa.clone(),
                                    audio: None,
                                });
                            }
                        }
                        if let Some(first) = response.readings.first() {
                            response.phonetic = Some(first.phonetic.clone());
                        }
                    }
                    let mut audio = playback.audio;
                    if extended
                        && matching_profile
                        && meaning_choice
                        && let Some(choice) = &snapshot.choice
                        && !choice
                            .usage
                            .as_ref()
                            .is_some_and(|u| u.is_sentence == Some(true))
                        && let Some((structure, usage)) =
                            super::presentation::audio_usage(&mut tx, &choice.content.target)
                                .await?
                    {
                        let recorded = crate::dictionary::service::frozen_structure_audio(
                            &mut tx,
                            entry,
                            publication,
                            structure,
                            &usage.text,
                            accent.group(),
                        )
                        .await?;
                        if !recorded.is_empty() {
                            audio = recorded;
                            usage_playback = true;
                        }
                    }
                    audio
                }
                None => Vec::new(),
            }
        };
        audio.retain(|candidate| candidate.accent_group == accent.group());
        if !reading_ids.is_empty() {
            audio.sort_by_key(|a| {
                reading_ids
                    .iter()
                    .position(|id| *id == a.target_id)
                    .unwrap_or(usize::MAX)
            });
        }
        let has_phonetic = response.phonetic.is_some();
        let key: Option<String> = if let Some(chosen) = audio.first() {
            let key = sqlx::query_scalar("SELECT object_key FROM lexicon.audio_assets WHERE id=$1 AND reclamation_started_at IS NULL")
                .bind(chosen.asset_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
            if key.is_none() && !has_phonetic {
                return Err(unavailable());
            }
            response.occurrence = sqlx::query_scalar("SELECT count(*) FROM learning_questions WHERE run_id=$1 AND entry_id=$2 AND position<=$3")
                .bind(id).bind(entry).bind(q.position).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
            key
        } else {
            None
        };
        let mut extra_keys = Vec::new();
        for target in &reading_ids {
            let Some(chosen) = audio.iter().find(|a| a.target_id == *target) else {
                continue;
            };
            let object:Option<String>=sqlx::query_scalar("SELECT object_key FROM lexicon.audio_assets WHERE id=$1 AND reclamation_started_at IS NULL").bind(chosen.asset_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
            if let Some(object) = object {
                extra_keys.push((chosen, object));
            }
        }
        // Only audio-only spelling prompts must obtain a playable URL before recording the hint.
        // Sign other assets after committing so slow storage cannot block another answer.
        let signed = match &key {
            Some(key) if form_spelling && !answered && !has_phonetic => Some(
                task_link(
                    state,
                    key,
                    access.practice_run.as_deref(),
                    id,
                    question_id,
                    accent.as_str(),
                )
                .await?,
            ),
            _ => None,
        };
        if !answered && form_spelling && (has_phonetic || signed.is_some()) {
            sqlx::query("INSERT INTO learning_question_spelling_hints(question_id) VALUES($1) ON CONFLICT DO NOTHING")
                .bind(question_id).execute(&mut *tx).await.map_err(AppError::internal)?;
        }
        learner(&mut tx, auth).await?;
        tx.commit().await.map_err(AppError::internal)?;
        for (row, target) in response.readings.iter_mut().zip(&reading_ids) {
            let Some((chosen, object)) = extra_keys.iter().find(|(c, _)| c.target_id == *target)
            else {
                continue;
            };
            let suffix = if row.style == crate::lexicon::dto::PronunciationStyle::Strong {
                "strong"
            } else {
                "weak"
            };
            let kind = format!("{}-{suffix}", accent.as_str());
            if let Ok((url, expires_at)) = task_link(
                state,
                object,
                access.practice_run.as_deref(),
                id,
                question_id,
                &kind,
            )
            .await
            {
                row.audio = Some(LearningAudioSelection {
                    publication_id: publication,
                    target_id: chosen.target_id,
                    asset_id: chosen.asset_id,
                    locale: chosen.locale.clone(),
                    accent_group: accent,
                    source_dialect: chosen.source_dialect,
                    effective_rank: 1,
                    candidate_count: audio.iter().filter(|a| a.target_id == *target).count() as i32,
                    url,
                    expires_at,
                });
            }
        }
        if let Some((key, chosen)) = key.as_deref().zip(audio.first()) {
            let (url, expires_at) = match signed {
                Some(value) => value,
                None => match task_link(
                    state,
                    key,
                    access.practice_run.as_deref(),
                    id,
                    question_id,
                    accent.as_str(),
                )
                .await
                {
                    Ok(value) => value,
                    Err(_) if has_phonetic => return Ok(response),
                    Err(error) => return Err(error),
                },
            };
            response.policy_version = if snapshot.multi_select.is_some() || usage_playback {
                "next_structure_v1"
            } else {
                "next_form_primary_v1"
            }
            .into();
            response.audio = Some(LearningAudioSelection {
                publication_id: publication,
                target_id: chosen.target_id,
                asset_id: chosen.asset_id,
                locale: chosen.locale.clone(),
                accent_group: accent,
                source_dialect: chosen.source_dialect,
                effective_rank: 1,
                candidate_count: audio.len() as i32,
                url,
                expires_at,
            });
        }
        return Ok(response);
    }
    if let (Some(entry), Some(publication)) = (q.entry_id, publication)
        && !next
    {
        let snapshot: serde_json::Value = sqlx::query_scalar("SELECT snapshot FROM lexicon.entry_publications WHERE id=$1 AND entry_id=$2 AND content_schema_version=3")
            .bind(publication).bind(entry).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(unavailable)?;
        let word: AdminWordV3 = serde_json::from_value(snapshot).map_err(AppError::internal)?;
        let native = PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: word.forms,
            meanings: word.meanings,
        };
        // The entry is the stable vocabulary target; a sense/form change never resets its occurrence.
        if let Some(form) = native
            .forms
            .pos
            .iter()
            .flat_map(|p| &p.forms)
            .find(|f| form_ids.contains(&f.id))
        {
            response.occurrence = sqlx::query_scalar("SELECT count(*) FROM learning_questions WHERE run_id=$1 AND entry_id=$2 AND position<=$3")
                .bind(id).bind(entry).bind(q.position).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
            let (variant, pronunciations) = form
                .regional_variants
                .variants()
                .into_iter()
                .find(|v| {
                    v.dialect == crate::lexicon::dto::Dialect::Common
                        || v.dialect.as_str() == accent.as_str()
                })
                .map(|v| (v.id, v.pronunciations))
                .ok_or_else(unavailable)?;
            let targets: Vec<_> = std::iter::once(variant)
                .chain(pronunciations.iter().map(|p| p.id))
                .collect();
            let all = playable_audio(&mut tx, own_audio(&native)).await?;
            let saved = sqlx::query("SELECT target_id,asset_id,occurrence,effective_rank,candidate_count FROM learning_question_audio WHERE question_id=$1 AND accent=$2")
                .bind(question_id).bind(accent.as_str()).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
            let pool: Vec<DictionaryAudio> = targets
                .iter()
                .filter(|target| {
                    saved
                        .as_ref()
                        .is_none_or(|row| row.get::<Uuid, _>("target_id") == **target)
                })
                .find_map(|target| {
                    let candidates: Vec<_> = all
                        .iter()
                        .filter(|a| {
                            a.target_id == *target
                                && a.accent_group == accent.group()
                                && matches!(
                                    (a.source_dialect, accent),
                                    (crate::lexicon::dto::Dialect::Common, _)
                                        | (
                                            crate::lexicon::dto::Dialect::Uk,
                                            LearningAudioAccent::Uk
                                        )
                                        | (
                                            crate::lexicon::dto::Dialect::Us,
                                            LearningAudioAccent::Us
                                        )
                                )
                        })
                        .cloned()
                        .collect();
                    (!candidates.is_empty()).then_some(candidates)
                })
                .unwrap_or_default();
            let selected = if let Some(saved) = saved {
                response.occurrence = saved.get("occurrence");
                pool.iter()
                    .find(|a| {
                        a.target_id == saved.get::<Uuid, _>("target_id")
                            && a.asset_id == saved.get::<Uuid, _>("asset_id")
                    })
                    .map(|a| {
                        (
                            a.clone(),
                            saved.get::<i32, _>("effective_rank"),
                            saved.get::<i32, _>("candidate_count"),
                        )
                    })
            } else if let Some(index) =
                playback::select(pool.len(), response.occurrence, rand::random::<f64>())
            {
                let chosen = &pool[index];
                sqlx::query("INSERT INTO learning_question_audio(question_id,accent,publication_id,target_id,asset_id,policy_version,occurrence,effective_rank,candidate_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(question_id,accent) DO NOTHING")
                    .bind(question_id).bind(accent.as_str()).bind(publication).bind(chosen.target_id).bind(chosen.asset_id).bind(playback::POLICY).bind(response.occurrence).bind(index as i32+1).bind(pool.len() as i32).execute(&mut *tx).await.map_err(AppError::internal)?;
                Some((chosen.clone(), index as i32 + 1, pool.len() as i32))
            } else {
                None
            };
            if let Some((chosen, rank, count)) = selected {
                let key: String = sqlx::query_scalar("SELECT object_key FROM lexicon.audio_assets WHERE id=$1 AND reclamation_started_at IS NULL")
                    .bind(chosen.asset_id).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
                // Persist before signing: an object-store failure must not resample.
                learner(&mut tx, auth).await?;
                tx.commit().await.map_err(AppError::internal)?;
                let (url, expires_at) = sign(state, &key).await?;
                response.audio = Some(LearningAudioSelection {
                    publication_id: publication,
                    target_id: chosen.target_id,
                    asset_id: chosen.asset_id,
                    locale: chosen.locale,
                    accent_group: accent,
                    source_dialect: chosen.source_dialect,
                    effective_rank: rank,
                    candidate_count: count,
                    url,
                    expires_at,
                });
                return Ok(response);
            }
        }
    }
    learner(&mut tx, auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(response)
}
pub(crate) async fn sign(
    state: &AppState,
    key: &str,
) -> Result<(String, chrono::DateTime<chrono::Utc>), AppError> {
    if key.starts_with("temporary-tests/") {
        return Err(unavailable());
    }
    let storage = state
        .object_storage
        .get(&StorageSpace::parse("audio").expect("constant space"))
        .map_err(|_| {
            AppError::unavailable(ErrorCode::AudioStorageNotConfigured, "正式音频存储暂不可用")
        })?;
    let key = ObjectKey::parse(key).map_err(AppError::internal)?;
    storage.stat(&key).await.map_err(|_| unavailable())?;
    let signed = storage.presign_read(&key).await.map_err(|_| {
        AppError::unavailable(ErrorCode::SpeechStorageUnavailable, "音频服务暂不可用")
    })?;
    Ok((
        signed.url().into(),
        chrono::DateTime::from(std::time::SystemTime::now() + signed.expires_in()),
    ))
}

fn unavailable() -> AppError {
    AppError::not_found("该题正式音频暂不可用")
}
pub(crate) async fn task_link(
    state: &AppState,
    key: &str,
    practice_run: Option<&str>,
    run: Uuid,
    question: Uuid,
    kind: &str,
) -> Result<(String, chrono::DateTime<chrono::Utc>), AppError> {
    let Some(batch) = practice_run else {
        return sign(state, key).await;
    };
    let Some((owner, "audio", inner)) = crate::platform::storage::test_key_parts(key) else {
        return Err(unavailable());
    };
    if owner != batch || !inner.starts_with("assets/generated/") {
        return Err(unavailable());
    }
    // Never release an OSS capability for a temporary object.
    Ok((
        format!("/me/learning-runs/{run}/questions/{question}/practice-audio/{kind}"),
        chrono::Utc::now() + chrono::Duration::seconds(30),
    ))
}

#[utoipa::path(get,path="/api/v1/me/learning-runs/{run_id}/questions/{question_id}/practice-audio/{kind}",tag="learning_tasks",
    security(("bearer_auth"=[])),params(("run_id"=Uuid,Path),("question_id"=Uuid,Path),("kind"=String,Path,description="follow, uk, us, uk-strong, uk-weak, us-strong or us-weak")),
    responses((status=200,content_type="application/octet-stream",body=Vec<u8>),(status=401),(status=403),(status=404),(status=409),(status=503)))]
pub async fn practice_audio(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: AuthUser,
    ApiPath((id, question, kind)): ApiPath<(Uuid, Uuid, String)>,
) -> Result<(HeaderMap, Vec<u8>), AppError> {
    use super::follow_along;
    let config = state
        .test_resources
        .as_ref()
        .filter(|c| state.test_resource_purge_enabled && c.users.contains(&auth.subject))
        .ok_or_else(unavailable)?;
    // Re-evaluate the question on every playback. Asset IDs, keys and the
    // practice batch are derived exclusively from the authenticated question.
    let task = run_task(&state.pool, &auth, id).await?;
    let lists = task_lists(&state.pool, &auth, task).await?;
    let mut tx = begin(&state.pool, &auth, &lists).await?;
    let batch = crate::private_practice::authorize(&mut tx, auth.subject, &lists)
        .await?
        .ok_or_else(unavailable)?;
    tx.commit().await.map_err(AppError::internal)?;
    let (asset, publication) = if kind == "follow" {
        let (mut tx, run) = follow_along::begin_run(&state.pool, &auth, id).await?;
        let q = follow_along::require_current(&mut tx, &auth, &run, question).await?;
        q.practice_run.ok_or_else(unavailable)?;
        tx.commit().await.map_err(AppError::internal)?;
        (q.question.asset_id, q.question.publication_id)
    } else {
        use crate::lexicon::dto::PronunciationStyle as Style;
        let (accent, style) = kind.split_once('-').unwrap_or((&kind, ""));
        let accent = match accent {
            "uk" => LearningAudioAccent::Uk,
            "us" => LearningAudioAccent::Us,
            _ => return Err(unavailable()),
        };
        let requested = match style {
            "" => None,
            "strong" => Some(Style::Strong),
            "weak" => Some(Style::Weak),
            _ => return Err(unavailable()),
        };
        // Match the selection policy used by the metadata request, including
        // clients that only know word audio.
        let response = read_in(&state, &auth, id, question, accent, &headers).await?;
        let a = match requested {
            Some(style) => response
                .readings
                .into_iter()
                .find(|r| r.style == style)
                .and_then(|r| r.audio),
            None => response.audio,
        }
        .ok_or_else(unavailable)?;
        (a.asset_id, a.publication_id)
    };
    let mut tx = begin(&state.pool, &auth, &lists).await?;
    if crate::private_practice::authorize(&mut tx, auth.subject, &lists)
        .await?
        .as_ref()
        != Some(&batch)
    {
        return Err(unavailable());
    }
    let (key,mime,size):(String,String,i64)=sqlx::query_as(
        "SELECT a.object_key,a.content_type,a.size_bytes FROM private_practice.visible v
         JOIN lexicon_next.publication_audio_references r ON r.publication_id=v.publication_id
         JOIN lexicon.audio_assets a ON a.id=r.asset_id
         JOIN lexicon.audio_generations g ON g.asset_id=a.id
         JOIN lexicon_next.test_resource_runs b ON b.run_id=g.test_run_id
         WHERE v.publication_id=$1 AND a.id=$2 AND g.test_run_id=$3
           AND g.state='ready' AND a.reclamation_started_at IS NULL
           AND g.created_by_admin_id=b.actor_id AND a.created_by_admin_id=b.actor_id FOR SHARE OF a")
        .bind(publication).bind(asset).bind(&batch).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(unavailable)?;
    if !key.starts_with(&format!("temporary-tests/{batch}/audio/assets/generated/"))
        || crate::lexicon::audio_assets::dto::audio_extension(&mime).is_none()
    {
        return Err(unavailable());
    }
    let storage = config
        .registry(Some(&batch))
        .map_err(|_| unavailable())?
        .get(&StorageSpace::parse("audio").expect("constant space"))
        .map_err(|_| unavailable())?;
    if size <= 0 || size as u64 > storage.policy().max_object_size() {
        return Err(unavailable());
    }
    let key = ObjectKey::parse(&key).map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    let data = storage.read(&key).await.map_err(|_| unavailable())?;
    if data.len() as i64 != size {
        return Err(unavailable());
    }
    // Recheck eligibility after storage I/O, including concurrent advances.
    if kind == "follow" {
        let (mut tx, run) = follow_along::begin_run(&state.pool, &auth, id).await?;
        let q = follow_along::require_current(&mut tx, &auth, &run, question).await?;
        if q.question.asset_id != asset
            || q.key != key.as_str()
            || q.practice_run.as_ref() != Some(&batch)
        {
            return Err(unavailable());
        }
        tx.commit().await.map_err(AppError::internal)?;
    } else {
        let mut tx = begin(&state.pool, &auth, &lists).await?;
        let run = run(&mut tx, &auth, id).await?;
        let qs = questions(&mut tx, id).await?;
        let access = sources_for_questions(&mut tx, &auth, &lists, &run, &qs).await?;
        if access.practice_run.as_deref() != Some(&batch)
            || !qs.iter().any(|q| q.id == question && access.available(q))
        {
            return Err(unavailable());
        }
        tx.commit().await.map_err(AppError::internal)?;
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    headers.insert(
        header::CONTENT_TYPE,
        mime.parse().map_err(|_| unavailable())?,
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    Ok((headers, data))
}

#[cfg(test)]
mod dictation_tests {
    use super::*;

    #[test]
    fn dictation_requires_negotiation_and_frozen_accent() {
        let uk = LearningAudioAccent::Uk;
        assert!(dictation_allowed(true, Some("BrE"), "uk", uk));
        assert!(!dictation_allowed(false, Some("BrE"), "uk", uk));
        assert!(!dictation_allowed(true, Some("AmE"), "uk", uk));
        assert!(!dictation_allowed(true, Some("BrE"), "us", uk));
        assert!(!dictation_allowed(true, None, "uk", uk));
        assert!(dictation_allowed(
            true,
            Some("AmE"),
            "us",
            LearningAudioAccent::Us
        ));
    }
}
