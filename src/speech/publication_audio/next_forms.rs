//! Resolve only the selected form readings into an in-memory publication snapshot.
use std::collections::{BTreeSet, HashSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::{
    admin::AdminAuth,
    error::AppError,
    lexicon::dto::{
        Dialect, PersistedWordStep, SharedFormsStepContentV3, V3DraftNodeLocation,
        V3DraftValidationIssue, V3ValidationIssueCode, VoiceProfileV3, VoiceSettingV3,
    },
    platform::storage::StorageSpace,
    speech::{
        dubbing::{self, PlaybackCatalogCache},
        generated::{self, GenerateVoiceAudioRequest, GeneratedAudioService},
        generated_source::{GeneratedSpeechSource, invalid, source_at_for_accent, voice_input},
        library::dto::DubbingGroup,
        locale::AccentGroup,
    },
    state::AppState,
};

struct Selection {
    path: String,
    side: &'static str,
    kind: &'static str,
    owner: Uuid,
    reading: Uuid,
    initial_speech: Option<Value>,
    initial_candidate: Option<Value>,
    spelling: String,
    reading_number: usize,
}

impl Selection {
    fn initialize(&mut self, forms: &mut Value) -> Result<(), AppError> {
        if let Some(speech) = self.initial_speech.take() {
            let (path, field) = self.path.rsplit_once('/').ok_or_else(invalid)?;
            if let Some(candidate) = self.initial_candidate.take() {
                let (parent, side) = path.rsplit_once('/').ok_or_else(invalid)?;
                forms.pointer_mut(parent).ok_or_else(invalid)?[side] = candidate;
            }
            forms.pointer_mut(path).ok_or_else(invalid)?[field] = speech;
        }
        Ok(())
    }

    fn accent(&self) -> AccentGroup {
        if self.side == "uk" {
            AccentGroup::Uk
        } else {
            AccentGroup::Us
        }
    }

    fn label(&self) -> String {
        let accent = if self.side == "uk" {
            "英式"
        } else {
            "美式"
        };
        let source = match self.kind {
            "spelling_speech" => "拼写",
            "ipa_speech" => "IPA",
            "ups_speech" => "UPS",
            _ => "朗读",
        };
        format!(
            "{} · 读法 {} · {accent}{source}",
            self.spelling, self.reading_number
        )
    }

    fn locate(&self, error: AppError) -> AppError {
        let message = format!("{}配音失败。{error}", self.label());
        error.with_v3_field_issues(vec![V3DraftValidationIssue {
            schema_version: 3,
            step: PersistedWordStep::Forms,
            node_id: self.reading,
            field: format!("synthesis.{}.{}", self.side, self.kind),
            code: V3ValidationIssueCode::VoiceProfileInvalid,
            message,
            node_location: V3DraftNodeLocation {
                content_id: None,
                content_slot_id: Some(self.reading),
                node_role: "pronunciation".into(),
                ancestor_node_ids: vec![],
                pos_id: None,
                form_group_id: None,
                membership_id: None,
                form_id: None,
                variant_id: None,
                pronunciation_id: Some(self.reading),
                form_type: None,
                dialect: Some(if self.side == "uk" {
                    Dialect::Uk
                } else {
                    Dialect::Us
                }),
            },
        }])
    }
}

fn selections(forms: &Value) -> Vec<Selection> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (index, content) in forms["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let regional = &content["regional_variants"];
        for region in ["common", "uk", "us"] {
            let path = format!("/contents/{index}/regional_variants/{region}");
            let mut visit = |variant: &Value, path: &str| {
                for (i, reading) in variant["pronunciations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    for side in ["uk", "us"]
                        .into_iter()
                        .filter(|side| region == "common" || region == *side)
                    {
                        if let Some(item) = selection(variant, path, reading, i, side, region)
                            && seen.insert((item.owner, item.side, item.kind))
                        {
                            result.push(item);
                        }
                    }
                }
            };
            if let Some(items) = regional[region].as_array() {
                for (i, variant) in items.iter().enumerate() {
                    visit(variant, &format!("{path}/{i}"));
                }
            } else if regional[region].is_object() {
                visit(&regional[region], &path);
            }
        }
    }
    result
}

fn reading_source<'a>(reading: &'a Value, side: &str) -> &'a str {
    let synthesis = &reading["synthesis"];
    synthesis[side]["source"].as_str().unwrap_or_else(|| {
        if synthesis.is_null() && reading["voice_profile"].is_object() {
            "legacy"
        } else if synthesis.is_null() || synthesis["use_spelling"] == true {
            "spelling"
        } else {
            synthesis["alphabet"].as_str().unwrap_or("ipa")
        }
    })
}

/// The published spelling asset can live on the variant rather than the reading.
/// Count that fallback only for sides which actually select it.
pub(crate) fn readings_with_shared_spelling_audio(forms: &Value) -> BTreeSet<Uuid> {
    let mut covered = BTreeSet::new();
    for content in forms["contents"].as_array().into_iter().flatten() {
        const UK: (&str, AccentGroup) = ("uk", AccentGroup::Uk);
        const US: (&str, AccentGroup) = ("us", AccentGroup::Us);
        for (region, sides) in [
            ("common", &[UK, US][..]),
            ("uk", &[UK][..]),
            ("us", &[US][..]),
        ] {
            let variants = &content["regional_variants"][region];
            for variant in variants
                .as_array()
                .into_iter()
                .flatten()
                .chain(variants.is_object().then_some(variants))
            {
                let speech = &variant["spelling_speech"];
                if !speech.is_object()
                    || !sides.iter().all(|(_, accent)| {
                        super::default_recording(speech, *accent).is_some()
                            || speech["voice_profile"]["voices"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|voice| {
                                    serde_json::from_value::<VoiceSettingV3>(voice.clone()).ok()
                                })
                                .any(|voice| {
                                    voice.enabled
                                        && voice.accent_group() == Some(*accent)
                                        && voice.audio_asset_id.is_some()
                                })
                    })
                {
                    continue;
                }
                for reading in variant["pronunciations"].as_array().into_iter().flatten() {
                    if sides.iter().all(|(side, _)| {
                        reading_source(reading, side) == "spelling"
                            && !reading["synthesis"][*side]["spelling_speech"].is_object()
                    }) && let Some(reading_id) = super::id(&reading["id"])
                    {
                        covered.insert(reading_id);
                    }
                }
            }
        }
    }
    covered
}

fn selection(
    variant: &Value,
    path: &str,
    reading: &Value,
    index: usize,
    side: &'static str,
    region: &str,
) -> Option<Selection> {
    let reading_id = super::id(&reading["id"])?;
    let reading_path = format!("{path}/pronunciations/{index}");
    let accent = if side == "uk" {
        AccentGroup::Uk
    } else {
        AccentGroup::Us
    };
    let synthesis = &reading["synthesis"];
    let candidate = &synthesis[side];
    let explicit = candidate["source"].as_str();
    if explicit.is_none() && super::default_recording(reading, accent).is_some() {
        return None;
    }
    let selected = reading_source(reading, side);
    let (owner, owner_value, path, kind) = match selected {
        "legacy" => (reading_id, reading, reading_path, "voice_profile"),
        "spelling"
            if candidate["spelling_speech"].is_object()
                || (explicit.is_some() && variant["spelling_speech"].is_null()) =>
        {
            (
                reading_id,
                &candidate["spelling_speech"],
                format!("{reading_path}/synthesis/{side}/spelling_speech"),
                "spelling_speech",
            )
        }
        "spelling" => (
            super::id(&variant["id"])?,
            &variant["spelling_speech"],
            format!("{path}/spelling_speech"),
            "spelling_speech",
        ),
        "ipa" | "ups" => {
            let field = if selected == "ipa" {
                "ipa_speech"
            } else {
                "ups_speech"
            };
            (
                reading_id,
                &candidate[field],
                format!("{reading_path}/synthesis/{side}/{field}"),
                field,
            )
        }
        _ => return None,
    };
    // Historical side-specific phonemes use the same default profile as live preview.
    let locale = if side == "uk" { "en-GB" } else { "en-US" };
    let legacy_locale = synthesis[format!("{selected}_locale")]
        .as_str()
        .or_else(|| if region == side { Some(locale) } else { None });
    let top_phone = candidate.is_null()
        && matches!(selected, "ipa" | "ups")
        && legacy_locale == Some(locale)
        && synthesis[selected]
            .as_str()
            .is_some_and(|phone| !phone.trim().is_empty());
    let initial_candidate = top_phone.then(|| {
        let mut value = json!({"ipa": "", "ups": ""});
        for alphabet in ["ipa", "ups"] {
            let stored_locale = synthesis[format!("{alphabet}_locale")]
                .as_str()
                .or_else(|| if region == side { Some(locale) } else { None });
            if stored_locale == Some(locale) {
                value[alphabet] = synthesis[alphabet].clone();
                if alphabet == "ups" && synthesis["ups_words"].is_array() {
                    value["ups_words"] = synthesis["ups_words"].clone();
                }
            }
        }
        value
    });
    let effective_candidate = initial_candidate.as_ref().unwrap_or(candidate);
    let has_legacy_phoneme = explicit.is_none()
        && matches!(selected, "ipa" | "ups")
        && effective_candidate[selected]
            .as_str()
            .is_some_and(|phone| !phone.trim().is_empty());
    let initial_speech = if owner_value.is_null() && (explicit.is_some() || has_legacy_phoneme) {
        let spelling = variant["spelling"]
            .as_str()
            .filter(|text| !text.trim().is_empty())?;
        let profile = match selected {
            "spelling" => json!({"voices":[]}),
            "ipa" | "ups"
                if effective_candidate[selected]
                    .as_str()
                    .is_some_and(|phone| !phone.trim().is_empty()) =>
            {
                reading
                    .get("voice_profile")
                    .cloned()
                    .unwrap_or_else(|| json!({"voices":[]}))
            }
            _ => return None,
        };
        Some(
            json!({"content":{"version":2,"text":spelling,"annotations":[]},"voice_profile":profile}),
        )
    } else {
        None
    };
    let owner_value = initial_speech.as_ref().unwrap_or(owner_value);
    if !owner_value["voice_profile"].is_object()
        || selected == "spelling" && super::default_recording(owner_value, accent).is_some()
    {
        return None;
    }
    let profile = &owner_value["voice_profile"];
    let voices = profile["voices"].as_array()?;
    let enabled_for_side = |voice: &Value| {
        serde_json::from_value::<VoiceSettingV3>(voice.clone()).is_ok_and(|setting| {
            setting.enabled && setting.accent_group().is_none_or(|group| group == accent)
        })
    };
    if explicit.is_none()
        && !voices
            .iter()
            .any(|v| enabled_for_side(v) && v["audio_asset_id"].is_string())
        && (super::unmarked_recording(reading, accent).is_some()
            || super::unmarked_recording(owner_value, accent).is_some())
    {
        return None;
    }
    // Older profiles selected voices without recording a mode or even a native locale.
    if profile["dubbing"].is_null() && !voices.is_empty() && !voices.iter().any(enabled_for_side) {
        return None;
    }
    Some(Selection {
        path,
        side,
        kind,
        owner,
        reading: reading_id,
        initial_speech,
        initial_candidate,
        spelling: variant["spelling"].as_str()?.to_owned(),
        reading_number: index + 1,
    })
}

pub(crate) fn has_configured_audio(editor: &SharedFormsStepContentV3) -> bool {
    !selections(&json!(editor)).is_empty()
}

pub(crate) fn configured_readings(
    editor: &SharedFormsStepContentV3,
) -> HashSet<(Uuid, AccentGroup)> {
    selections(&json!(editor))
        .into_iter()
        .map(|selection| (selection.reading, selection.accent()))
        .collect()
}

// Use exactly the same profile interpretation for an actual render and a
// non-generating reuse check.
fn selection_profile(
    selection: &mut Selection,
    forms: &mut Value,
) -> Result<VoiceProfileV3, AppError> {
    selection.initialize(forms)?;
    let path = format!("{}/voice_profile", selection.path);
    let mut profile: VoiceProfileV3 =
        serde_json::from_value(forms.pointer(&path).cloned().ok_or_else(invalid)?)
            .map_err(AppError::internal)?;
    // The editor interprets an explicitly stored, legacy-empty speech profile as inherited.
    if profile.voices.is_empty() && profile.dubbing.is_none() {
        let area = if matches!(selection.kind, "ipa_speech" | "ups_speech") {
            "azure"
        } else {
            "word"
        };
        profile.dubbing = Some(
            serde_json::from_value(json!({
                "area":area,"uk":{"mode":"inherit"},"us":{"mode":"inherit"}
            }))
            .map_err(AppError::internal)?,
        );
    }
    Ok(profile)
}

/// Resolve the live draft against the current voice catalog, but consume only
/// ready assets already referenced by this entry's current publication.
/// Work in a local copy so a partial match never enters the snapshot.
pub(crate) async fn reuse_published(
    conn: &mut PgConnection,
    entry: Uuid,
    editor: &mut SharedFormsStepContentV3,
    test_run: Option<&str>,
) -> Result<Option<Vec<Uuid>>, AppError> {
    let published: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.asset_id FROM lexicon_next.entries e
         JOIN LATERAL (
             SELECT id FROM lexicon_next.publications WHERE entry_id=e.id
             ORDER BY lifecycle_revision DESC LIMIT 1
         ) p ON true
         JOIN lexicon_next.publication_audio_references r ON r.publication_id=p.id
         WHERE e.id=$1 AND e.status='published' AND r.resource_id=$1 ORDER BY r.asset_id",
    )
    .bind(entry)
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?;
    if published.is_empty() {
        return Ok(None);
    }

    let groups: sqlx::types::Json<Vec<DubbingGroup>> =
        sqlx::query_scalar("SELECT groups FROM speech.dubbing_groups WHERE singleton")
            .fetch_one(&mut *conn)
            .await
            .map_err(AppError::internal)?;
    let catalog = Catalog {
        groups: groups.0,
        voices: PlaybackCatalogCache::new(),
    };
    let mut forms = serde_json::to_value(&*editor).map_err(AppError::internal)?;
    let mut assets = BTreeSet::new();
    for mut selection in selections(&forms) {
        let mut profile = selection_profile(&mut selection, &mut forms)?;
        let source = match source_at_for_accent(&forms, &selection.path, Some(selection.accent())) {
            Ok(source) => source,
            Err(_) => return Ok(None),
        };
        let planned = match plan_side(
            conn,
            entry,
            &selection,
            &profile,
            &source,
            &catalog,
            AssetScope {
                test_run,
                published: &published,
            },
        )
        .await
        {
            Ok(planned) => planned,
            Err(error) if error.status_code().is_client_error() => return Ok(None),
            Err(error) => return Err(error),
        };
        for (setting, _) in &planned {
            let Some(asset) = setting.audio_asset_id else {
                return Ok(None);
            };
            if published.binary_search(&asset).is_err() {
                return Ok(None);
            }
            assets.insert(asset);
        }
        freeze_side(
            &mut profile,
            selection.accent(),
            planned.into_iter().map(|(setting, _)| setting).collect(),
        );
        let path = format!("{}/voice_profile", selection.path);
        *forms.pointer_mut(&path).ok_or_else(invalid)? =
            serde_json::to_value(profile).map_err(AppError::internal)?;
    }
    if assets.is_empty() {
        return Ok(None);
    }
    *editor = serde_json::from_value(forms).map_err(AppError::internal)?;
    Ok(Some(assets.into_iter().collect()))
}

pub(crate) async fn prepare(
    state: &AppState,
    auth: &AdminAuth,
    entry: Uuid,
    editor: &mut SharedFormsStepContentV3,
    test_run: Option<&str>,
    job: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let mut forms = serde_json::to_value(&*editor).map_err(AppError::internal)?;
    let selections = selections(&forms);
    if selections.is_empty() {
        return Ok(Vec::new());
    }
    let service = GeneratedAudioService::new(
        state.pool.clone(),
        state.speech_provider.clone(),
        state
            .object_storage
            .get(&StorageSpace::parse("audio").expect("constant space"))
            .ok(),
    )
    .with_test_run(test_run.map(str::to_owned));
    let groups: sqlx::types::Json<Vec<DubbingGroup>> =
        sqlx::query_scalar("SELECT groups FROM speech.dubbing_groups WHERE singleton")
            .fetch_one(&state.pool)
            .await
            .map_err(AppError::internal)?;
    let catalog = Catalog {
        groups: groups.0,
        voices: PlaybackCatalogCache::new(),
    };
    let mut assets = BTreeSet::new();
    let total = selections.len();
    for (i, mut selection) in selections.into_iter().enumerate() {
        let progress = format!("正在准备{}配音（{}/{}）", selection.label(), i + 1, total);
        record_progress(state, auth, entry, job, selection.reading, &progress).await?;
        let mut profile = selection_profile(&mut selection, &mut forms)?;
        let path = format!("{}/voice_profile", selection.path);
        let source = source_at_for_accent(&forms, &selection.path, Some(selection.accent()))
            .map_err(|e| selection.locate(e))?;
        let mut planned = {
            let mut conn = state.pool.acquire().await.map_err(AppError::internal)?;
            plan_side(
                &mut conn,
                entry,
                &selection,
                &profile,
                &source,
                &catalog,
                AssetScope {
                    test_run,
                    published: &[],
                },
            )
            .await
            .map_err(|e| selection.locate(e))?
        };
        for (voice_index, (setting, request_id)) in planned.iter_mut().enumerate() {
            let asset = if let Some(existing) = setting.audio_asset_id {
                existing
            } else {
                if voice_index > 0 {
                    record_progress(state, auth, entry, job, selection.reading, &progress).await?;
                }
                service
                    .generate(
                        auth.subject,
                        auth.security_version,
                        GenerateVoiceAudioRequest {
                            request_id: *request_id,
                            source: source.clone(),
                            setting: setting.clone(),
                            profile: Some(profile.clone()),
                        },
                    )
                    .await
                    .map_err(|e| selection.locate(e))?
                    .asset
                    .id
            };
            crate::lexicon_next::retain_prepared_form_audio(
                &state.pool,
                entry,
                job,
                asset,
                test_run,
            )
            .await
            .map_err(|error| selection.locate(error))?;
            setting.audio_asset_id = Some(asset);
            assets.insert(asset);
        }
        freeze_side(
            &mut profile,
            selection.accent(),
            planned.into_iter().map(|(v, _)| v).collect(),
        );
        *forms.pointer_mut(&path).ok_or_else(invalid)? =
            serde_json::to_value(profile).map_err(AppError::internal)?;
    }
    *editor = serde_json::from_value(forms).map_err(AppError::internal)?;
    Ok(assets.into_iter().collect())
}

async fn record_progress(
    state: &AppState,
    auth: &AdminAuth,
    entry: Uuid,
    job: Uuid,
    reading: Uuid,
    progress: &str,
) -> Result<(), AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    crate::admin::permissions::lock_session(&mut tx, auth, "words.publish").await?;
    let permissions = crate::admin::permissions::lock(&mut tx, auth.subject).await?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        "UPDATE lexicon_next.form_audio_preparations p
         SET progress_node_id=$3, progress=$4
         FROM lexicon_next.entries e
         WHERE p.entry_id=$1 AND p.job_id=$2 AND p.state='running' AND e.id=p.entry_id
           AND (e.revision,e.lifecycle_revision)=(p.revision,p.lifecycle_revision)
           AND e.status<>'archived' RETURNING e.owner_id",
    )
    .bind(entry)
    .bind(job)
    .bind(reading)
    .bind(progress)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let Some(owner) = owner else {
        return Err(AppError::conflict(
            crate::error::ErrorCode::RevisionConflict,
            None,
            "词条或配音任务已变化，请重新检查发布",
        ));
    };
    permissions.require_owned_action("words.publish", owner)?;
    tx.commit().await.map_err(AppError::internal)
}

struct Catalog {
    groups: Vec<DubbingGroup>,
    voices: PlaybackCatalogCache,
}

struct AssetScope<'a> {
    test_run: Option<&'a str>,
    published: &'a [Uuid],
}

async fn plan_side(
    conn: &mut PgConnection,
    entry: Uuid,
    selection: &Selection,
    profile: &VoiceProfileV3,
    source: &GeneratedSpeechSource,
    catalog: &Catalog,
    scope: AssetScope<'_>,
) -> Result<Vec<(VoiceSettingV3, Uuid)>, AppError> {
    let AssetScope {
        test_run,
        published,
    } = scope;
    let (accent, locale) = if selection.side == "uk" {
        ("gb", "en-GB")
    } else {
        ("us", "en-US")
    };
    let rows = catalog
        .voices
        .get_or_try_init(|| dubbing::playback_catalog(conn))
        .await?;
    // Pre-version settings may omit locale. Resolve their side from the enabled catalog.
    if profile.dubbing.is_none()
        && !profile.voices.iter().any(|v| {
            v.enabled
                && rows
                    .iter()
                    .find(|row| row.get::<&str, _>("alias") == v.voice_id)
                    .is_none_or(|row| row.get::<&str, _>("accent") == accent)
        })
    {
        return Ok(Vec::new());
    }
    let content = source.resolve(conn, locale).await?;
    let native = matches!(source, GeneratedSpeechSource::Phoneme { .. }).then_some(locale);
    let voices = dubbing::resolve_in_groups(
        conn,
        profile,
        accent,
        &content,
        native,
        &catalog.groups,
        Some(&catalog.voices),
    )
    .await?;
    let saved = profile
        .voices
        .iter()
        .filter_map(|voice| voice.audio_asset_id)
        .chain(published.iter().copied())
        .collect::<Vec<_>>();
    let mut result = Vec::with_capacity(voices.len());
    for mut setting in voices {
        if setting.version_id.is_none() {
            setting.version_id = rows
                .iter()
                .find(|row| row.get::<&str, _>("alias") == setting.voice_id)
                .map(|row| row.get("id"));
        }
        setting
            .version_name
            .get_or_insert_with(|| "默认自然朗读".into());
        let effect = generated::prepare_effect(conn, source, &setting).await?;
        let request = request_id(entry, selection, source, &setting, &effect)?;
        // Saved IDs alone cannot confer ownership. The previous receipt also permits another
        // publisher to reuse an entry's completed rendering across draft revisions.
        let existing: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT a.id,a.object_key FROM lexicon.audio_generations g
             JOIN lexicon.audio_assets a ON a.id=g.asset_id
             WHERE (a.id=ANY($2) OR g.request_id=$3) AND g.effect_hash=$4
               AND (cardinality($6::uuid[])=0 OR a.id=ANY($6))
               AND g.test_run_id IS NOT DISTINCT FROM $5 AND g.state='ready'
               AND a.reclamation_started_at IS NULL AND (
                 EXISTS (SELECT 1 FROM lexicon_next.audio_asset_references r WHERE r.entry_id=$1 AND r.asset_id=a.id)
                 OR EXISTS (SELECT 1 FROM lexicon_next.form_audio_preparation_assets r WHERE r.entry_id=$1 AND r.asset_id=a.id)
                 OR EXISTS (SELECT 1 FROM lexicon_next.publication_audio_references r WHERE r.resource_id=$1 AND r.asset_id=a.id))
             ORDER BY (g.request_id=$3) DESC,a.id LIMIT 1",
        )
        .bind(entry)
        .bind(&saved)
        .bind(request)
        .bind(&effect)
        .bind(test_run)
        .bind(published)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AppError::internal)?;
        setting.audio_asset_id = match existing {
            Some((id, key)) => {
                crate::test_resources::require_same_run(
                    test_run,
                    crate::platform::storage::test_key_parts(&key).map(|(run, _, _)| run),
                )?;
                Some(id)
            }
            None => None,
        };
        result.push((setting, request));
    }
    Ok(result)
}

fn request_id(
    entry: Uuid,
    selection: &Selection,
    source: &GeneratedSpeechSource,
    setting: &VoiceSettingV3,
    effect: &[u8],
) -> Result<Uuid, AppError> {
    let data = json!([
        "next_form_publication",
        entry,
        selection.owner,
        selection.side,
        selection.kind,
        source.canonical()?,
        voice_input(setting),
        effect
    ]);
    let digest = Sha256::digest(serde_json::to_vec(&data).map_err(AppError::internal)?);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(Uuid::from_bytes(bytes))
}

fn freeze_side(profile: &mut VoiceProfileV3, accent: AccentGroup, resolved: Vec<VoiceSettingV3>) {
    profile.voices.retain(|old| {
        old.accent_group() != Some(accent)
            && !(old.accent_group().is_none()
                && resolved.iter().any(|new| old.voice_id == new.voice_id))
    });
    profile.voices.extend(resolved);
}

#[cfg(test)]
mod tests;
