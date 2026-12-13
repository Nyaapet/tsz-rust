//! Selection and durable intent for one example rendition.
use super::{
    assistant_contract::{EntryAssistantIssue, EntryAssistantLocale},
    model::NextEntry,
    sentence_model::{NextSentenceDraftChange, NextSentenceVariant},
    sentence_publication,
};
use crate::{
    admin::AdminAuth,
    error::{AppError, ErrorCode},
    lexicon::dto::{
        DubbingAreaV3, VoiceProfileDubbingV3, VoiceProfileModeV3, VoiceProfileV3,
        VoiceSideDubbingV3,
    },
    platform::storage::StorageSpace,
    speech::{
        dubbing,
        generated::{GenerateVoiceAudioRequest, GeneratedAudioService},
        generated_source::source_at_for_accent,
        locale::AccentGroup,
    },
    state::AppState,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub(super) struct AudioPlan {
    pub sentence: Uuid,
    pub variant: Uuid,
    pub locale: String,
    replaces: Vec<Uuid>,
    request: Option<GenerateVoiceAudioRequest>,
}

pub(super) struct Inventory {
    pub total: i32,
    pub ready: i32,
    pub first_missing: Option<AudioTarget>,
    pub verified: BTreeSet<String>,
}

pub(super) struct AudioTarget {
    sentence: Uuid,
    variant: Uuid,
    replaces: Vec<Uuid>,
    has_ready: bool,
}

impl AudioTarget {
    pub(super) fn sentence(&self) -> Uuid {
        self.sentence
    }
}

fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::SpeechProviderUnavailable,
        "例句配音暂不可用，请重试",
    )
}

fn versions(entry: &NextEntry) -> impl Iterator<Item = (Uuid, &NextSentenceVariant)> {
    entry
        .sentence_resources
        .iter()
        .flatten()
        .flat_map(|sentence| sentence.draft.variants.iter().map(|v| (sentence.id, v)))
}

pub(super) async fn inventory(
    state: &AppState,
    entry: &NextEntry,
    medium: &str,
    verified: Option<&BTreeSet<String>>,
) -> Result<Inventory, AppError> {
    // Only skip work when there is definitely another rendition to make.
    // As soon as all variants have possible tracks, check *every* binding
    // and every stored object before advancing to publication.
    let filling = versions(entry).any(|(_, v)| {
        !v.content.text().trim().is_empty()
            && v.audio_assets.is_empty()
            && !v
                .voice_profile
                .iter()
                .flat_map(|p| &p.voices)
                .any(|voice| voice.enabled && voice.audio_asset_id.is_some())
    });
    let mut sentences = Vec::new();
    let mut stamps = BTreeMap::new();
    let mut valid = BTreeSet::new();
    for sentence in entry.sentence_resources.iter().flatten() {
        if filling {
            let digest = crate::lexicon::normalization::sha256_json(&(
                sentence.id,
                sentence.revision,
                &sentence.draft.variants,
            ))
            .map_err(AppError::internal)?;
            let stamp = URL_SAFE_NO_PAD.encode(digest);
            let checked = verified.is_some_and(|known| known.contains(&stamp));
            stamps.insert(sentence.id, stamp);
            if checked {
                valid.extend(sentence.draft.variants.iter().map(|v| v.id));
                continue;
            }
        }
        sentences.push(sentence.clone());
    }
    let candidates = {
        let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
        sentence_publication::prepare(&mut conn, &entry.draft, &mut sentences, medium, &mut vec![])
            .await?
    };
    let lost = sentence_publication::missing_objects(&state.object_storage, &candidates).await?;
    let ids: BTreeSet<_> = lost.iter().map(|object| object.asset_id).collect();
    valid.extend(
        candidates
            .iter()
            .filter(|object| !ids.contains(&object.asset_id))
            .map(|object| object.variant_id),
    );
    let mut broken = BTreeMap::<Uuid, Vec<Uuid>>::new();
    let mut manual = BTreeSet::new();
    for object in lost {
        if object.generated {
            broken
                .entry(object.variant_id)
                .or_default()
                .push(object.asset_id);
        } else {
            manual.insert(object.variant_id);
        }
    }
    let ready = valid
        .iter()
        .filter(|id| !broken.contains_key(id) && !manual.contains(id))
        .count() as i32;
    // Cache only whole, healthy sentences. Never trust a partial set of
    // tracks when deciding whether to replace a missing generated object.
    let verified = entry
        .sentence_resources
        .iter()
        .flatten()
        .filter_map(|s| {
            if s.draft.variants.iter().all(|v| {
                valid.contains(&v.id) && !broken.contains_key(&v.id) && !manual.contains(&v.id)
            }) {
                stamps.remove(&s.id)
            } else {
                None
            }
        })
        .collect();
    let first_missing = versions(entry).find_map(|(sentence, variant)| {
        let has_ready = valid.contains(&variant.id);
        let mut replaces = broken.remove(&variant.id).unwrap_or_default();
        replaces.sort_unstable();
        replaces.dedup();
        (!manual.contains(&variant.id)
            && (!has_ready || !replaces.is_empty())
            && !variant.content.text().trim().is_empty())
        .then_some(AudioTarget {
            sentence,
            variant: variant.id,
            replaces,
            has_ready,
        })
    });
    Ok(Inventory {
        total: versions(entry).count() as i32,
        ready,
        first_missing,
        verified,
    })
}

fn unavailable_scope() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "例句版本已变化，请重新检查任务",
    )
}

pub(super) async fn plan(
    conn: &mut sqlx::PgConnection,
    entry: &NextEntry,
    target: AudioTarget,
) -> Result<AudioPlan, AppError> {
    let (sentence, variant) = versions(entry)
        .find(|(id, v)| *id == target.sentence && v.id == target.variant)
        .ok_or_else(unavailable_scope)?;
    if target.has_ready {
        // Remove only dangling generated references when another valid track
        // already satisfies this version; no provider call is needed.
        return Ok(AudioPlan {
            sentence,
            variant: variant.id,
            locale: variant.locale.clone(),
            replaces: target.replaces,
            request: None,
        });
    }
    let (accent, group) = match variant.locale.as_str() {
        "en-GB" => ("gb", AccentGroup::Uk),
        "en-US" => ("us", AccentGroup::Us),
        _ => return Err(super::language::invalid()),
    };
    let mut profile = variant.voice_profile.clone().unwrap_or(VoiceProfileV3 {
        legacy_dubbing: None,
        voices: vec![],
        dubbing: None,
    });
    let assistant_default = profile.dubbing.is_none() && profile.voices.is_empty();
    if assistant_default {
        let side = VoiceSideDubbingV3 {
            mode: VoiceProfileModeV3::Inherit,
            recommendations: None,
        };
        profile.dubbing = Some(Box::new(VoiceProfileDubbingV3 {
            area: DubbingAreaV3::Example,
            uk: side.clone(),
            us: side,
        }));
    }
    let source = source_at_for_accent(&json!(variant), "", Some(group))?;
    let content = source.resolve(conn, &variant.locale).await?;
    let mut setting = dubbing::resolve_in(
        conn,
        &profile,
        accent,
        &content,
        assistant_default.then_some(variant.locale.as_str()),
    )
    .await?
    .into_iter()
    .find(|voice| {
        voice
            .locale
            .is_some_and(|locale| locale.as_str() == variant.locale)
    })
    .ok_or_else(unavailable)?;
    // Retain the existing identity when the inherited recommendation resolves
    // to an alias already present in this provider pool.
    if profile.is_provider_pool()
        && let Some(previous) = profile
            .voices
            .iter()
            .find(|voice| voice.voice_id == setting.voice_id)
    {
        setting.version_id = previous.version_id;
        setting.version_name = previous.version_name.clone();
    }
    if setting.version_id.is_none() {
        setting.version_id = Some(Uuid::now_v7());
    }
    if setting.version_name.is_none() {
        setting.version_name = Some("词条助手配音".into());
    }
    // The selected settings are persisted before invoking the provider. The native
    // request ID makes an already-completed generation replayable after a crash.
    setting.audio_asset_id = None;
    if assistant_default && let Some(dubbing) = profile.dubbing.as_mut() {
        // This is a newly configured track: freeze the resolved exact-locale
        // voice as local. An inherited profile can resolve a different native
        // locale when the normal save/production validator resolves it again.
        let side = if accent == "gb" {
            &mut dubbing.uk
        } else {
            &mut dubbing.us
        };
        side.mode = VoiceProfileModeV3::Local;
        profile.voices.push(setting.clone());
    }
    Ok(AudioPlan {
        sentence,
        variant: variant.id,
        locale: variant.locale.clone(),
        replaces: target.replaces,
        request: Some(GenerateVoiceAudioRequest {
            request_id: Uuid::now_v7(),
            source,
            setting,
            profile: Some(profile),
        }),
    })
}

impl AudioPlan {
    pub(super) fn matches(&self, target: &AudioTarget) -> bool {
        self.sentence == target.sentence
            && self.variant == target.variant
            && self.replaces == target.replaces
            && self.request.is_none() == target.has_ready
    }

    pub(super) async fn generate(
        &self,
        scoped: &AppState,
        auth: &AdminAuth,
        run: Option<&str>,
    ) -> Result<Option<Uuid>, AppError> {
        let Some(pending) = &self.request else {
            return Ok(None);
        };
        let service = GeneratedAudioService::new(
            scoped.pool.clone(),
            scoped.speech_provider.clone(),
            scoped
                .object_storage
                .get(&StorageSpace::parse("audio").expect("constant storage space"))
                .ok(),
        )
        .with_test_run(run.map(str::to_owned))
        .repairing_missing_rendition();
        let request = GenerateVoiceAudioRequest {
            request_id: pending.request_id,
            source: pending.source.clone(),
            setting: pending.setting.clone(),
            profile: pending.profile.clone(),
        };
        let generated = service
            .generate_background(auth.subject, auth.security_version, request)
            .await?;
        if generated.asset.locale.as_str() != self.locale {
            return Err(unavailable());
        }
        Ok(Some(generated.asset.id))
    }

    pub(super) fn change(
        &self,
        entry: &NextEntry,
        medium: &str,
        asset: Option<Uuid>,
    ) -> Result<NextSentenceDraftChange, AppError> {
        let sentence = entry
            .sentence_resources
            .iter()
            .flatten()
            .find(|row| row.id == self.sentence)
            .ok_or_else(unavailable_scope)?;
        let mut variant = sentence
            .draft
            .variants
            .iter()
            .find(|row| row.id == self.variant && row.locale == self.locale)
            .cloned()
            .ok_or_else(unavailable_scope)?;
        let mut profile = self
            .request
            .as_ref()
            .and_then(|r| r.profile.clone())
            .or_else(|| variant.voice_profile.clone())
            .ok_or_else(unavailable)?;
        for voice in &mut profile.voices {
            if voice
                .audio_asset_id
                .is_some_and(|id| self.replaces.contains(&id))
            {
                voice.audio_asset_id = None;
            }
        }
        if let (Some(request), Some(asset)) = (&self.request, asset) {
            let mut selected = request.setting.clone();
            selected.audio_asset_id = Some(asset);
            if let Some(existing) = profile
                .voices
                .iter_mut()
                .find(|voice| voice.version_id == selected.version_id)
            {
                *existing = selected;
            } else {
                profile.voices.push(selected);
            }
        }
        variant.voice_profile = Some(profile);
        // The sentence save API expects only this medium and merges other
        // translations from the current revision under the same lock.
        variant.translations.retain(|value| value.locale == medium);
        Ok(NextSentenceDraftChange {
            id: sentence.id,
            expected_revision: Some(sentence.revision),
            target_locale: variant.locale.clone(),
            medium_locale: medium.into(),
            variant,
        })
    }
}

pub(super) fn issue(
    entry: &NextEntry,
    variant: Uuid,
    field: &str,
    message: &str,
) -> EntryAssistantIssue {
    let found = versions(entry).find(|(_, v)| v.id == variant);
    let sentence_id = found.map(|(sentence, _)| sentence);
    let sense_id = entry
        .draft
        .senses
        .iter()
        .find(|sense| {
            sense
                .sentence_ids
                .iter()
                .flatten()
                .any(|id| Some(*id) == sentence_id)
        })
        .map(|sense| sense.id);
    let target_locale = found.map(|(_, v)| {
        if v.locale == "en-GB" {
            EntryAssistantLocale::BritishEnglish
        } else {
            EntryAssistantLocale::AmericanEnglish
        }
    });
    EntryAssistantIssue {
        node_id: variant,
        field: field.into(),
        message: message.into(),
        sense_id,
        sentence_id,
        variant_id: found.map(|(_, v)| v.id),
        target_locale,
        translation_id: None,
        review_item_id: None,
        content_version: None,
    }
}
