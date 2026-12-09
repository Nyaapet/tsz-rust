use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use tracing::Instrument;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{
    SpeechOptions, SpeechProvider, SynthesisRequest,
    generated_source::{GeneratedSpeechSource, invalid, voice_input},
    preview::PreviewRepository,
};
use crate::{
    admin::{AdminAuth, authorization::require_active_admin},
    api::ApiJson,
    error::{AppError, ErrorCode},
    lexicon::{
        audio_assets::dto::{AudioAsset, AudioAssetGender, AudioAssetLocale},
        dto::{
            DraftFormsStepContentV3, PronunciationSpeechSourceV3, SpellingSpeechV3, VoiceSettingV3,
        },
        shared_forms::serialized_variants,
    },
    platform::storage::{
        ObjectContentType, ObjectKey, ObjectStore, PutOptions, StorageError, StorageSpace,
    },
    state::AppState,
};

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerateVoiceAudioRequest {
    pub request_id: Uuid,
    pub source: GeneratedSpeechSource,
    pub setting: VoiceSettingV3,
    #[serde(default)]
    pub profile: Option<crate::lexicon::dto::VoiceProfileV3>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GenerateVoiceAudioResponse {
    pub asset: AudioAsset,
}

fn unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::SpeechProviderUnavailable,
        "正式音频生成暂不可用，请稍后重试",
    )
}
fn storage_error() -> AppError {
    AppError::unavailable(
        ErrorCode::SpeechStorageUnavailable,
        "音频存储暂不可用，请使用相同请求重试",
    )
}
/// Only proven unsupported sound controls are projected away. Stored settings remain intact;
/// unknown capabilities and content annotations still go through strict model validation.
pub(crate) fn effective_setting(setting: &VoiceSettingV3, voice: &super::Voice) -> VoiceSettingV3 {
    let mut effective = setting.clone();
    let evidence = super::capabilities::for_voice(voice.provider_voice_id());
    if voice.is_hd_flash() {
        effective.rate_percent = 0;
        effective.pitch_semitones = None;
        effective.volume_percent = None;
        effective.style = None;
        effective.style_degree = None;
        effective.role = None;
        return effective;
    }
    if effective
        .style
        .as_ref()
        .is_some_and(|style| !voice.supports_style(style))
    {
        effective.style = None;
        effective.style_degree = None;
        effective.role = None;
    }
    if evidence.is_some_and(|item| item.supports_style_degree == Some(false)) {
        effective.style_degree = None;
    }
    if let Some(roles) = evidence.and_then(|item| item.roles.as_ref())
        && effective
            .role
            .as_ref()
            .is_some_and(|role| !roles.contains(role))
    {
        effective.role = None;
    }
    effective
}

pub(crate) fn effective_setting_with_limits(
    setting: &VoiceSettingV3,
    voice: &super::Voice,
    rate: (i16, i16),
    pitch: (i16, i16),
) -> VoiceSettingV3 {
    let mut effective = effective_setting(setting, voice);
    if rate.0 == rate.1 {
        effective.rate_percent = rate.0;
    }
    if pitch.0 == pitch.1 {
        effective.pitch_semitones = (pitch.0 != 0).then_some(pitch.0 as i8);
    }
    effective
}

pub(crate) fn effect_hash(
    request: &SynthesisRequest,
    provider_version: &str,
) -> Result<Vec<u8>, AppError> {
    let ssml = super::build_ssml(request).map_err(|_| invalid())?;
    let value = serde_json::json!([
        request.voice().provider(),
        request.voice().provider_voice_id(),
        provider_version,
        request.options().output_format().azure_value(),
        ssml,
    ]);
    Ok(Sha256::digest(serde_json::to_vec(&value).map_err(AppError::internal)?).to_vec())
}

#[derive(PartialEq, Eq)]
pub(crate) enum StoredEffect {
    Current,
    LegacyGrammar,
    Mismatch,
}

pub(crate) fn compare_stored_effect(
    request: SynthesisRequest,
    provider_version: &str,
    stored: &[u8],
    grammar: bool,
) -> Result<StoredEffect, AppError> {
    let current = effect_hash(&request, provider_version);
    // Prefer the historical identity if both renders are identical, so existing
    // publication confirmations stay valid until the asset itself is replaced.
    if grammar
        && effect_hash(&request.with_grammar(false), provider_version)
            .is_ok_and(|legacy| stored == legacy)
    {
        return Ok(StoredEffect::LegacyGrammar);
    }
    Ok(if stored == current? {
        StoredEffect::Current
    } else {
        StoredEffect::Mismatch
    })
}

pub(crate) async fn prepare_effect(
    conn: &mut sqlx::PgConnection,
    source: &GeneratedSpeechSource,
    setting: &VoiceSettingV3,
) -> Result<Vec<u8>, AppError> {
    prepare_effect_with_forms(conn, source, setting, None, None).await
}

async fn prepare_effect_with_forms(
    conn: &mut sqlx::PgConnection,
    source: &GeneratedSpeechSource,
    setting: &VoiceSettingV3,
    current: Option<(Uuid, &crate::lexicon::dto::DraftFormsStepContentV3)>,
    batch: Option<&crate::lexicon::service::v3_publication::PublicationBatchContext>,
) -> Result<Vec<u8>, AppError> {
    let (request, version) = prepare_request(conn, source, setting, current, batch).await?;
    effect_hash(&request, &version)
}

pub(crate) async fn prepare_request(
    conn: &mut sqlx::PgConnection,
    source: &GeneratedSpeechSource,
    setting: &VoiceSettingV3,
    current: Option<(Uuid, &crate::lexicon::dto::DraftFormsStepContentV3)>,
    batch: Option<&crate::lexicon::service::v3_publication::PublicationBatchContext>,
) -> Result<(SynthesisRequest, String), AppError> {
    let row = sqlx::query("SELECT provider,provider_voice_id,provider_version,locale,styles,min_rate_percent,max_rate_percent,min_pitch_semitones,max_pitch_semitones FROM speech.voices WHERE alias=$1 AND enabled")
        .bind(&setting.voice_id).fetch_optional(&mut *conn).await.map_err(AppError::internal)?.ok_or_else(invalid)?;
    let voice = super::Voice::new(
        row.get::<String, _>("provider"),
        row.get::<String, _>("provider_voice_id"),
        row.get::<String, _>("locale"),
        serde_json::from_value::<Vec<String>>(row.get("styles")).map_err(AppError::internal)?,
    )
    .map_err(|_| invalid())?;
    let effective = effective_setting_with_limits(
        setting,
        &voice,
        (row.get("min_rate_percent"), row.get("max_rate_percent")),
        (
            row.get("min_pitch_semitones"),
            row.get("max_pitch_semitones"),
        ),
    );
    let setting = &effective;
    if !super::capabilities::synthesis_available(voice.provider_voice_id(), voice.locale())
        || setting
            .locale
            .is_none_or(|locale| locale.as_str() != voice.locale())
        || setting.rate_percent < row.get("min_rate_percent")
        || setting.rate_percent > row.get("max_rate_percent")
        || i16::from(setting.pitch_semitones.unwrap_or(0)) < row.get("min_pitch_semitones")
        || i16::from(setting.pitch_semitones.unwrap_or(0)) > row.get("max_pitch_semitones")
    {
        return Err(invalid());
    }
    source.validate_locale(voice.locale())?;
    source.validate_model(&voice)?;
    let content = source
        .resolve_with_forms(conn, voice.locale(), current, batch)
        .await?;
    let options = SpeechOptions::new(
        &voice,
        setting.style.clone(),
        setting.rate_percent,
        setting.pitch_semitones.unwrap_or(0),
        setting.volume_percent.unwrap_or(100),
    )
    .and_then(|options| {
        options.with_expression(
            &voice,
            setting
                .style_degree
                .as_ref()
                .and_then(serde_json::Number::as_f64),
            setting.role.clone(),
        )
    })
    .map_err(|_| invalid())?
    .with_output_format(setting.output_format.unwrap_or_default());
    let request = SynthesisRequest::new(voice, options, content)
        .map_err(|_| invalid())?
        .with_grammar(source.is_grammar());
    Ok((request, row.get("provider_version")))
}

fn in_progress() -> AppError {
    AppError::conflict(
        ErrorCode::SpeechPreviewInProgress,
        None,
        "音频正在生成，请稍后重试",
    )
}

// Runtime DB pools have ten connections; leave capacity for authorization and saves
// while a bounded number of generated-audio requests hold their transaction leases.
static GENERATION_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Clone)]
pub struct GeneratedAudioService {
    pool: PgPool,
    provider: Option<Arc<dyn SpeechProvider>>,
    storage: Option<Arc<dyn ObjectStore>>,
    test_run: Option<String>,
    repair_missing_rendition: bool,
}

impl GeneratedAudioService {
    pub fn new(
        pool: PgPool,
        provider: Option<Arc<dyn SpeechProvider>>,
        storage: Option<Arc<dyn ObjectStore>>,
    ) -> Self {
        Self {
            pool,
            provider,
            storage,
            test_run: None,
            repair_missing_rendition: false,
        }
    }

    /// Opt in only after the caller has proved that the bound object is missing.
    /// Interactive requests still preserve their no-spend reuse-failure contract.
    pub(crate) fn repairing_missing_rendition(mut self) -> Self {
        self.repair_missing_rendition = true;
        self
    }

    pub(crate) fn with_test_run(mut self, run: Option<String>) -> Self {
        self.test_run = run;
        self
    }

    #[cfg(test)]
    pub(crate) fn test_run(&self) -> Option<&str> {
        self.test_run.as_deref()
    }

    async fn authorize(&self, actor: Uuid, security_version: i64) -> Result<(), AppError> {
        let mut tx = self.pool.begin().await.map_err(AppError::internal)?;
        let authorization = crate::admin::permissions::lock(&mut tx, actor).await?;
        let current: i64 = sqlx::query_scalar("SELECT security_version FROM admins WHERE id=$1")
            .bind(actor)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        if current != security_version {
            return Err(AppError::unauthorized(
                ErrorCode::InvalidToken,
                "invalid token",
            ));
        }
        authorization.require("speech.generate")?;
        if ![
            "words.create",
            "words.edit",
            "sentences.create",
            "sentences.edit",
        ]
        .iter()
        .any(|key| authorization.has(key))
        {
            return Err(AppError::forbidden(
                ErrorCode::Forbidden,
                "生成正式音频需要内容编辑权限",
            ));
        }
        tx.commit().await.map_err(AppError::internal)
    }

    pub async fn generate(
        &self,
        actor: Uuid,
        security_version: i64,
        input: GenerateVoiceAudioRequest,
    ) -> Result<GenerateVoiceAudioResponse, AppError> {
        self.authorize(actor, security_version).await?;
        let permit = GENERATION_SLOTS
            .acquire()
            .await
            .map_err(|_| in_progress())?;
        let mut lease = match crate::test_resources::start_run_write(
            &self.pool,
            actor,
            self.test_run.as_deref(),
        )
        .await?
        {
            Some(tx) => tx,
            None => self.pool.begin().await.map_err(AppError::internal)?,
        };
        let acquired: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,1))")
                .bind(format!("generated:{actor}:{}", input.request_id))
                .fetch_one(&mut *lease)
                .await
                .map_err(AppError::internal)?;
        if !acquired {
            return Err(in_progress());
        }
        // One generation per actor keeps the request lease from exhausting the small DB pool.
        let actor_slot: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,2))")
                .bind(format!("generated:{actor}"))
                .fetch_one(&mut *lease)
                .await
                .map_err(AppError::internal)?;
        if !actor_slot {
            return Err(in_progress());
        }
        let service = self.clone();
        tokio::spawn(
            async move {
                let _permit = permit;
                let result = service
                    .generate_locked(actor, security_version, input)
                    .await;
                lease.rollback().await.map_err(AppError::internal)?;
                result
            }
            .instrument(tracing::Span::current()),
        )
        .await
        .map_err(AppError::internal)?
    }

    pub(crate) async fn generate_background(
        &self,
        actor: Uuid,
        security_version: i64,
        input: GenerateVoiceAudioRequest,
    ) -> Result<GenerateVoiceAudioResponse, AppError> {
        // Interactive and background requests must share the actor lease so that
        // distinct requests cannot synthesize the same effect simultaneously.
        self.generate(actor, security_version, input).await
    }

    async fn generate_locked(
        &self,
        actor: Uuid,
        security_version: i64,
        mut input: GenerateVoiceAudioRequest,
    ) -> Result<GenerateVoiceAudioResponse, AppError> {
        self.authorize(actor, security_version).await?;
        if input.request_id.is_nil()
            || input.setting.version_id.is_none_or(|id| id.is_nil())
            || input.setting.locale.is_none()
            || input.setting.version_name.as_ref().is_none_or(|name| {
                name.trim().is_empty() || name.chars().count() > 40 || name.contains('\0')
            })
        {
            return Err(invalid());
        }
        if let GeneratedSpeechSource::Text { form_links, .. } = &input.source
            && !form_links.is_empty()
        {
            let mut tx = self.pool.begin().await.map_err(AppError::internal)?;
            crate::admin::permissions::lock(&mut tx, actor)
                .await?
                .require("words.access")?;
            tx.commit().await.map_err(AppError::internal)?;
        }
        let native_locale = input.setting.locale.ok_or_else(invalid)?;
        input.source.validate_locale(native_locale.as_str())?;
        let source = input.source.canonical()?;
        // Completed identical requests remain replayable after a voice is disabled.
        // A projected request needs catalog metadata to recover its effective hash.
        // Disabled voices may supply that metadata, but never authorize new synthesis.
        let raw_hash = Sha256::digest(
            serde_json::to_vec(&serde_json::json!([source, voice_input(&input.setting)]))
                .map_err(AppError::internal)?,
        );
        let replaying = match self.existing(actor, input.request_id, &raw_hash).await {
            Ok(Some(asset)) => return Ok(GenerateVoiceAudioResponse { asset }),
            Ok(None) => false,
            Err(error) if error.code() == ErrorCode::IdempotencyConflict => true,
            Err(error) => return Err(error),
        };
        let voice_unavailable =
            || AppError::not_found_with_code(ErrorCode::SpeechVoiceNotFound, "音色不可用");
        let (voice, enabled) = PreviewRepository::new(self.pool.clone())
            .lookup_voice(&input.setting.voice_id, replaying)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(voice_unavailable)?;
        input.setting = effective_setting_with_limits(
            &input.setting,
            &voice.voice,
            (voice.min_rate_percent, voice.max_rate_percent),
            (voice.min_pitch_semitones, voice.max_pitch_semitones),
        );
        let mut setting = voice_input(&input.setting);
        if voice.voice.is_hd_flash() {
            setting["provider_voice_id"] = voice.voice.provider_voice_id().into();
            setting["provider_version"] = voice.provider_version.clone().into();
            setting["builder_version"] = super::model::HD_FLASH_BUILDER_VERSION.into();
        }
        let identity = serde_json::json!([source, setting]);
        let hash =
            Sha256::digest(serde_json::to_vec(&identity).map_err(AppError::internal)?).to_vec();
        if let Some(asset) = self.existing(actor, input.request_id, &hash).await? {
            return Ok(GenerateVoiceAudioResponse { asset });
        }
        if !enabled {
            return Err(voice_unavailable());
        }
        if let Some(profile) = &input.profile {
            let mut conn = self.pool.acquire().await.map_err(AppError::internal)?;
            super::dubbing::validate_setting(
                &mut conn,
                profile,
                &input.source,
                &input.setting,
                None,
                None,
                None,
            )
            .await?;
        }
        if !crate::speech::capabilities::synthesis_available(
            voice.voice.provider_voice_id(),
            voice.voice.locale(),
        ) {
            return Err(AppError::bad_request(
                ErrorCode::InvalidSpeechPreview,
                "音色或模型能力未经当前资源确认，不能生成",
            ));
        }
        input.source.validate_model(&voice.voice)?;
        let locale = native_locale.as_str();
        let pitch = input.setting.pitch_semitones.unwrap_or(0);
        if voice.voice.locale() != locale
            || input.setting.rate_percent < voice.min_rate_percent
            || input.setting.rate_percent > voice.max_rate_percent
            || i16::from(pitch) < voice.min_pitch_semitones
            || i16::from(pitch) > voice.max_pitch_semitones
        {
            return Err(invalid());
        }
        let mut conn = self.pool.acquire().await.map_err(AppError::internal)?;
        let content = input.source.resolve(&mut conn, locale).await?;
        drop(conn);
        let resolved_content = serde_json::to_value(&content).map_err(AppError::internal)?;
        let options = SpeechOptions::new(
            &voice.voice,
            input.setting.style.clone(),
            input.setting.rate_percent,
            pitch,
            input.setting.volume_percent.unwrap_or(100),
        )
        .and_then(|options| {
            options.with_expression(
                &voice.voice,
                input
                    .setting
                    .style_degree
                    .as_ref()
                    .and_then(serde_json::Number::as_f64),
                input.setting.role.clone(),
            )
        })
        .map_err(|error| {
            crate::speech::model::model_error(ErrorCode::InvalidSpeechPreview, error)
        })?;
        let format = input.setting.output_format.unwrap_or_default();
        let options = options.with_output_format(format);
        let request = SynthesisRequest::new(voice.voice, options, content)
            .map_err(|error| {
                crate::speech::model::model_error(ErrorCode::InvalidSpeechPreview, error)
            })?
            .with_grammar(input.source.is_grammar());
        let effect_hash = effect_hash(&request, &voice.provider_version)?;
        let provider = self.provider.clone().ok_or_else(unavailable)?;
        if provider.provider_name() != request.voice().provider() {
            return Err(unavailable());
        }
        let storage = self.storage.clone().ok_or_else(|| {
            AppError::request_error(ErrorCode::AudioStorageNotConfigured, "音频存储尚未配置")
        })?;
        let gender = AudioAssetGender::parse(&voice.gender.to_lowercase()).ok_or_else(invalid)?;
        let asset_locale = AudioAssetLocale::parse(locale).ok_or_else(invalid)?;
        let mut tx = self.pool.begin().await.map_err(AppError::internal)?;
        let previous: Option<(Uuid,String)> = sqlx::query_as("SELECT a.id,a.object_key FROM lexicon.audio_generations g JOIN lexicon.audio_assets a ON a.id=g.asset_id WHERE g.created_by_admin_id=$1 AND g.request_id=$2 AND a.reclamation_started_at IS NULL FOR UPDATE OF a")
            .bind(actor).bind(input.request_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?;
        let id = previous
            .as_ref()
            .map(|value| value.0)
            .unwrap_or_else(Uuid::now_v7);
        let key = if let Some((_, key)) = &previous {
            ObjectKey::parse(key).map_err(AppError::internal)?
        } else {
            storage
                .qualify_key(
                    ObjectKey::parse(format!("assets/generated/{id}.{}", format.extension()))
                        .map_err(AppError::internal)?,
                )
                .map_err(AppError::internal)?
        };
        let name = format!(
            "voice-{}.{}",
            input.setting.version_id.unwrap(),
            format.extension()
        );
        // The pending asset is not readable until generation becomes ready. Its row makes
        // interrupted object writes discoverable by the normal zero-reference collector.
        if previous.is_none() {
            sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$3,$8,1,$4,$5,$6,$7)")
            .bind(id).bind(key.as_str()).bind(format!("generated/{actor}/{}",input.request_id)).bind(asset_locale.as_str()).bind(gender.as_str()).bind(&name).bind(actor).bind(format.content_type()).execute(&mut *tx).await.map_err(AppError::internal)?;
            sqlx::query("INSERT INTO lexicon.audio_generations(asset_id,request_id,created_by_admin_id,input_hash,source,voice,resolved_content,state,test_run_id) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8)")
            .bind(id).bind(input.request_id).bind(actor).bind(&hash).bind(&source).bind(&setting).bind(&resolved_content).bind(self.test_run.as_deref()).execute(&mut *tx).await.map_err(AppError::internal)?;
        } else {
            sqlx::query("UPDATE lexicon.audio_assets SET created_at=now() WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::internal)?;
            sqlx::query("UPDATE lexicon.audio_generations SET state='pending',resolved_content=$2 WHERE asset_id=$1").bind(id).bind(&resolved_content).execute(&mut *tx).await.map_err(AppError::internal)?;
        }
        sqlx::query("UPDATE lexicon.audio_generations SET effect_hash=$2 WHERE asset_id=$1")
            .bind(id)
            .bind(&effect_hash)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)?;
        let result = async {
            // An existing selection means the editor explicitly requested a new
            // rendition. Preserve that operation and its request-id retry semantics.
            if input.setting.audio_asset_id.is_none()
                && self
                    .reuse_owned_audio(actor, security_version, id, &key, &storage, &effect_hash)
                    .await?
            {
                return Ok(());
            }
            self.finish(actor, security_version, id, &key, storage.clone(), request)
                .await
        }
        .await;
        if let Err(error) = result {
            // A commit error may have committed successfully. Only compensate after proving
            // the row is still pending; unknown outcomes retain the registered object key.
            let failed = sqlx::query("UPDATE lexicon.audio_generations SET state='failed' WHERE asset_id=$1 AND state='pending'").bind(id).execute(&self.pool).await;
            if failed.is_ok_and(|row| row.rows_affected() == 1) {
                if let Err(error) = storage.delete(&key).await {
                    tracing::warn!(
                        error_kind = crate::safe_log::error_kind(&error),
                        "generated audio compensation failed"
                    );
                }
                return Err(error);
            }
            if self
                .existing(actor, input.request_id, &hash)
                .await?
                .is_none()
            {
                return Err(error);
            }
        }
        self.authorize(actor, security_version).await?;
        self.existing(actor, input.request_id, &hash)
            .await?
            .map(|asset| GenerateVoiceAudioResponse { asset })
            .ok_or_else(unavailable)
    }

    async fn reuse_owned_audio(
        &self,
        actor: Uuid,
        security_version: i64,
        id: Uuid,
        key: &ObjectKey,
        storage: &Arc<dyn ObjectStore>,
        effect: &[u8],
    ) -> Result<bool, AppError> {
        self.authorize(actor, security_version).await?;
        let prefix = format!("{}/", key.as_str().rsplit_once('/').ok_or_else(invalid)?.0);
        let mut tx = self.pool.begin().await.map_err(AppError::internal)?;
        // Ownership and the qualified storage prefix are part of the reuse boundary.
        // Keep the source locked until the bounded copy completes: reclamation must
        // not delete it between lookup and copying. Never share the business asset ID.
        let row = sqlx::query(
            "SELECT a.object_key,a.size_bytes FROM lexicon.audio_generations g
             JOIN lexicon.audio_assets a ON a.id=g.asset_id
             WHERE g.created_by_admin_id=$1 AND g.effect_hash=$2 AND g.state='ready'
               AND a.reclamation_started_at IS NULL AND starts_with(a.object_key,$3)
               AND a.id<>$4 ORDER BY a.created_at DESC,a.id DESC
             LIMIT 1 FOR SHARE OF a SKIP LOCKED",
        )
        .bind(actor)
        .bind(effect)
        .bind(prefix)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let source =
            ObjectKey::parse(row.get::<String, _>("object_key")).map_err(AppError::internal)?;
        let metadata = match storage.copy(&source, key).await {
            Ok(metadata) => metadata,
            // The registration can outlive a lost object. Synthesize a new
            // rendition instead of failing every retry against that source.
            Err(StorageError::ObjectNotFound { .. }) if self.repair_missing_rendition => {
                return Ok(false);
            }
            Err(_) => return Err(storage_error()),
        };
        let size = i64::try_from(metadata.content_length).map_err(|_| storage_error())?;
        if size <= 0 || size != row.get::<i64, _>("size_bytes") {
            return if self.repair_missing_rendition {
                Ok(false)
            } else {
                Err(storage_error())
            };
        }
        tx.commit().await.map_err(AppError::internal)?;
        self.authorize(actor, security_version).await?;
        self.mark_ready(id, size).await?;
        Ok(true)
    }

    async fn finish(
        &self,
        actor: Uuid,
        security_version: i64,
        id: Uuid,
        key: &ObjectKey,
        storage: Arc<dyn ObjectStore>,
        request: SynthesisRequest,
    ) -> Result<(), AppError> {
        self.authorize(actor, security_version).await?;
        let provider = self.provider.as_ref().ok_or_else(unavailable)?;
        let audio =
            tokio::time::timeout(provider.synthesis_timeout(), provider.synthesize(&request))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?;
        if audio.bytes.is_empty()
            || audio.content_type != request.options().output_format().content_type()
            || (request.options().output_format() == super::AudioOutputFormat::Wav24Khz16BitMono
                && !request.options().output_format().accepts(&audio.bytes))
            || audio.bytes.len() as u64 > storage.policy().max_object_size()
        {
            return Err(unavailable());
        }
        self.authorize(actor, security_version).await?;
        let size = i64::try_from(audio.bytes.len()).map_err(|_| invalid())?;
        storage
            .put(
                key,
                audio.bytes,
                PutOptions::new(Some(
                    ObjectContentType::parse(request.options().output_format().content_type())
                        .expect("constant MIME"),
                )),
            )
            .await
            .map_err(|_| storage_error())?;
        self.authorize(actor, security_version).await?;
        self.mark_ready(id, size).await
    }

    async fn mark_ready(&self, id: Uuid, size: i64) -> Result<(), AppError> {
        let mut tx = self.pool.begin().await.map_err(AppError::internal)?;
        sqlx::query("UPDATE lexicon.audio_assets SET size_bytes=$2 WHERE id=$1")
            .bind(id)
            .bind(size)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        sqlx::query("UPDATE lexicon.audio_generations SET state='ready' WHERE asset_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::internal)?;
        tx.commit().await.map_err(AppError::internal)
    }

    async fn existing(
        &self,
        actor: Uuid,
        request: Uuid,
        hash: &[u8],
    ) -> Result<Option<AudioAsset>, AppError> {
        let row = sqlx::query("SELECT a.*,g.state,g.input_hash,g.test_run_id FROM lexicon.audio_generations g JOIN lexicon.audio_assets a ON a.id=g.asset_id WHERE g.created_by_admin_id=$1 AND g.request_id=$2")
            .bind(actor).bind(request).fetch_optional(&self.pool).await.map_err(AppError::internal)?;
        let Some(row) = row else { return Ok(None) };
        let run: Option<&str> = row.get("test_run_id");
        let key: &str = row.get("object_key");
        let object_run = crate::platform::storage::test_key_parts(key).map(|(run, _, _)| run);
        if run != self.test_run.as_deref()
            || run != object_run
            || row
                .get::<Option<chrono::DateTime<chrono::Utc>>, _>("reclamation_started_at")
                .is_some()
        {
            return Err(crate::test_resources::scope_conflict());
        }
        if row.get::<Vec<u8>, _>("input_hash") != hash {
            return Err(AppError::conflict(
                ErrorCode::IdempotencyConflict,
                None,
                "请求编号已用于其他配音内容",
            ));
        }
        if row.get::<String, _>("state") != "ready" {
            return Ok(None);
        }
        Ok(Some(AudioAsset {
            is_default: None,
            id: row.get("id"),
            locale: AudioAssetLocale::parse(&row.get::<String, _>("locale")).ok_or_else(invalid)?,
            gender: AudioAssetGender::parse(&row.get::<String, _>("gender")).ok_or_else(invalid)?,
            content_type: row.get("content_type"),
            size_bytes: row.get("size_bytes"),
            duration_ms: row.get("duration_ms"),
            original_name: row.get("original_name"),
            created_at: row.get("created_at"),
        }))
    }
}

#[utoipa::path(post,path="/api/v1/admin/speech/audio",tag="admin-speech",security(("bearer_auth"=[])),request_body=GenerateVoiceAudioRequest,params(("X-TSZ-Test-Run"=Option<String>,Header,description="独占验收资源批次"),("X-TSZ-Voice-Models"=Option<String>,Header,description="v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"),("X-TSZ-Voice-Versions"=Option<String>,Header,description="v2 支持正式音频；v3 支持分组继承；v4 支持显式官方 ID 局部池与来源；v5 支持多选推荐来源，旧客户端读取兼容视图并拒绝覆盖已转换内容 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。"),("X-TSZ-Voice-Locales"=Option<String>,Header,description="v1 与版本 v2 组合支持原生英语地区；指定发音必须携带 phoneme_locale")),responses((status=201,body=GenerateVoiceAudioResponse),(status=400,description="内容或配音版本无效"),(status=401,description="未登录"),(status=403,description="没有生成和内容编辑权限"),(status=404,description="音色不可用"),(status=409,description="生成中或请求编号冲突"),(status=501,description="长期音频存储未配置"),(status=503,description="生成或存储失败")))]
pub async fn generate(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(input): ApiJson<GenerateVoiceAudioRequest>,
) -> Result<(StatusCode, HeaderMap, Json<GenerateVoiceAudioResponse>), AppError> {
    require_active_admin(&state, &auth).await?;
    if crate::lexicon::voice_versions::unsupported_dubbing(
        &headers,
        &serde_json::json!({"profile":input.profile,"source":input.source,"setting":input.setting}),
    ) {
        return Err(AppError::bad_request(
            ErrorCode::InvalidSpeechPreview,
            crate::lexicon::voice_versions::UPGRADE_MESSAGE,
        ));
    }
    if !crate::lexicon::voice_versions::models_supported(&headers) {
        let model: Option<String> = sqlx::query_scalar(
            "SELECT provider_voice_id FROM speech.voices WHERE alias=$1 AND enabled",
        )
        .bind(&input.setting.voice_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::internal)?;
        if model.is_some_and(|id| id.ends_with(":DragonHDFlashLatestNeural")) {
            return Err(AppError::bad_request(
                ErrorCode::InvalidSpeechPreview,
                "该模型需要新版配音能力，请刷新页面",
            ));
        }
    }
    if !crate::lexicon::voice_versions::extended_supported(&headers)
        && input
            .setting
            .locale
            .is_some_and(|locale| !locale.is_legacy())
    {
        return Err(invalid());
    }
    if crate::lexicon::voice_versions::extended_supported(&headers)
        && matches!(
            &input.source,
            GeneratedSpeechSource::Phoneme {
                phoneme_locale: None,
                ..
            }
        )
    {
        return Err(AppError::bad_request(
            ErrorCode::InvalidSpeechPreview,
            "指定发音必须提供源音素地区",
        ));
    }
    if !crate::lexicon::voice_versions::extended_supported(&headers) {
        let gender: Option<String> =
            sqlx::query_scalar("SELECT gender FROM speech.voices WHERE alias=$1 AND enabled")
                .bind(&input.setting.voice_id)
                .fetch_optional(&state.pool)
                .await
                .map_err(AppError::internal)?;
        if gender.as_deref() == Some("neutral") {
            return Err(AppError::bad_request(
                ErrorCode::InvalidSpeechPreview,
                "该音色需要新版配音能力，请刷新页面",
            ));
        }
    }
    let (state, run) = crate::test_resources::scoped_write(&state, &headers, auth.subject)?;
    let service = GeneratedAudioService::new(
        state.pool.clone(),
        state.speech_provider.clone(),
        state
            .object_storage
            .get(&StorageSpace::parse("audio").expect("constant space"))
            .ok(),
    )
    .with_test_run(run);
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        crate::lexicon::voice_versions::MODELS_HEADER,
        "v1".parse().unwrap(),
    );
    response_headers.insert(
        crate::lexicon::voice_versions::LOCALES_HEADER,
        "v1".parse().unwrap(),
    );
    response_headers.insert(
        axum::http::header::VARY,
        "x-tsz-voice-versions, x-tsz-voice-locales, x-tsz-voice-models"
            .parse()
            .unwrap(),
    );
    Ok((
        StatusCode::CREATED,
        response_headers,
        Json(
            service
                .generate(auth.subject, auth.security_version, input)
                .await?,
        ),
    ))
}

pub(crate) async fn validate_bindings(
    conn: &mut sqlx::PgConnection,
    value: &Value,
) -> Result<(), AppError> {
    validate_bindings_with_forms(conn, value, None, None).await
}

pub(crate) async fn validate_bindings_with_forms(
    conn: &mut sqlx::PgConnection,
    value: &Value,
    current: Option<(Uuid, &crate::lexicon::dto::DraftFormsStepContentV3)>,
    batch: Option<&crate::lexicon::service::v3_publication::PublicationBatchContext>,
) -> Result<(), AppError> {
    validate_bindings_inner(conn, value, current, batch, None).await
}

fn spelling_variants(
    forms: &DraftFormsStepContentV3,
) -> impl Iterator<Item = ((Uuid, Uuid, Uuid), Value)> {
    forms.pos.iter().flat_map(|pos| {
        pos.forms.iter().flat_map(move |form| {
            serialized_variants(&form.regional_variants)
                .into_iter()
                .filter_map(move |(_, id, mut variant)| {
                    variant.get("spelling_speech")?;
                    // Dictionary phonetics are independent of the spelling source. Keep
                    // the pronunciation source selections in the comparison.
                    let pronunciations = variant["pronunciations"]
                        .as_array_mut()
                        .expect("serialized pronunciations");
                    for pronunciation in pronunciations {
                        let fields = pronunciation
                            .as_object_mut()
                            .expect("serialized pronunciation");
                        fields.remove("dict_phonetic");
                        fields.remove("dict_phonetic_rich");
                    }
                    Some(((pos.pos_id, form.id, id), variant))
                })
        })
    })
}

#[derive(PartialEq, Eq, Hash)]
enum SpellingOwner {
    Variant(Uuid),
    Reading(Uuid, &'static str),
}

impl SpellingOwner {
    fn at(value: &Value, path: &str) -> Option<Self> {
        let parent = path.strip_suffix("/spelling_speech")?;
        let id_at = |path| {
            value
                .pointer(path)?
                .get("id")?
                .as_str()?
                .parse::<Uuid>()
                .ok()
        };
        if let Some((reading, side)) = parent.rsplit_once("/synthesis/") {
            let side = match side {
                "uk" => "uk",
                "us" => "us",
                _ => return None,
            };
            return Some(Self::Reading(id_at(reading)?, side));
        }
        Some(Self::Variant(id_at(parent)?))
    }
}

type ReadingSpellingKey = (Uuid, Uuid, Uuid, Uuid, &'static str);
type ReadingSpelling<'a> = (
    &'a str,
    Option<PronunciationSpeechSourceV3>,
    &'a SpellingSpeechV3,
);

fn reading_spellings(
    forms: &DraftFormsStepContentV3,
) -> HashMap<ReadingSpellingKey, ReadingSpelling<'_>> {
    let mut spellings = HashMap::new();
    for pos in &forms.pos {
        for form in &pos.forms {
            for variant in form.regional_variants.variants() {
                for reading in variant.pronunciations {
                    let Some(synthesis) = &reading.synthesis else {
                        continue;
                    };
                    for (side, candidate) in [("uk", &synthesis.uk), ("us", &synthesis.us)] {
                        if let Some(candidate) = candidate
                            && let Some(speech) = &candidate.spelling_speech
                        {
                            spellings.insert(
                                (pos.pos_id, form.id, variant.id, reading.id, side),
                                (variant.spelling.as_str(), candidate.source, speech.as_ref()),
                            );
                        }
                    }
                }
            }
        }
    }
    spellings
}

pub(crate) async fn validate_draft_form_bindings(
    conn: &mut sqlx::PgConnection,
    entry: Uuid,
    forms: &crate::lexicon::dto::DraftFormsStepContentV3,
    previous: Option<&crate::lexicon::dto::DraftFormsStepContentV3>,
) -> Result<(), AppError> {
    let value = serde_json::json!({"pos": forms.pos});
    let mut retained = HashSet::new();
    if let Some(previous) = previous {
        let before: HashMap<_, _> = spelling_variants(previous).collect();
        for (key @ (_, _, variant_id), variant) in spelling_variants(forms) {
            if before.get(&key) == Some(&variant) {
                retained.insert(SpellingOwner::Variant(variant_id));
            }
        }
        let before = reading_spellings(previous);
        for (key @ (_, _, _, reading, side), spelling) in reading_spellings(forms) {
            if before.get(&key) == Some(&spelling) {
                retained.insert(SpellingOwner::Reading(reading, side));
            }
        }
    }
    validate_bindings_inner(conn, &value, Some((entry, forms)), None, Some(&retained)).await
}

async fn validate_bindings_inner(
    conn: &mut sqlx::PgConnection,
    value: &Value,
    current: Option<(Uuid, &crate::lexicon::dto::DraftFormsStepContentV3)>,
    batch: Option<&crate::lexicon::service::v3_publication::PublicationBatchContext>,
    retained_spelling: Option<&HashSet<SpellingOwner>>,
) -> Result<(), AppError> {
    fn profiles(
        value: &Value,
        out: &mut Vec<crate::lexicon::dto::VoiceProfileV3>,
    ) -> Result<(), AppError> {
        if value.get("voices").is_some() && value.get("dubbing").is_some() {
            out.push(serde_json::from_value(value.clone()).map_err(|_| invalid())?);
            return Ok(());
        }
        match value {
            Value::Object(fields) => {
                for child in fields.values() {
                    profiles(child, out)?;
                }
            }
            Value::Array(items) => {
                for child in items {
                    profiles(child, out)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let form_catalog = retained_spelling.map(|_| super::dubbing::PlaybackCatalogCache::new());
    let mut pools = vec![];
    profiles(value, &mut pools)?;
    for pool in &pools {
        super::dubbing::validate_pool_identities(conn, pool).await?;
    }
    // Validate active business sources only; inactive IPA/UPS caches and uploaded recordings
    // do not require voices. Resolution checks real catalog/markup capability without TTS.
    let mut checked = std::collections::HashSet::new();
    let requirements = super::publication_audio::collect(value)?;
    let active_sources: std::collections::HashSet<_> = requirements
        .iter()
        .filter(|requirement| requirement.profile.is_some())
        .flat_map(|requirement| {
            let mut accents = requirement.default_for.clone();
            if let Some(accent) = requirement
                .setting
                .as_ref()
                .and_then(VoiceSettingV3::accent_group)
            {
                accents.push(accent);
            } else if accents.is_empty() {
                // Older enabled settings may omit locale; their active owner still
                // scopes capability validation, including disabled versions with assets.
                accents.extend(
                    super::dubbing::active_accents(
                        &requirement.source_path,
                        requirement.source_dialect.map(|dialect| match dialect {
                            crate::lexicon::dto::Dialect::Uk => "uk",
                            crate::lexicon::dto::Dialect::Us => "us",
                            _ => "common",
                        }),
                    )
                    .into_iter()
                    .map(|accent| {
                        if accent == "gb" {
                            super::locale::AccentGroup::Uk
                        } else {
                            super::locale::AccentGroup::Us
                        }
                    }),
                );
            }
            accents
                .into_iter()
                .map(|accent| (requirement.source_path.as_str(), accent))
        })
        .collect();
    let is_active = |reference: &super::generated_source::GeneratedReference| {
        reference
            .setting
            .accent_group()
            .is_some_and(|accent| active_sources.contains(&(reference.path.as_str(), accent)))
    };
    for requirement in &requirements {
        let Some(profile) = &requirement.profile else {
            continue;
        };
        if requirement.source.is_none()
            || profile.dubbing.is_none()
            || !checked.insert((requirement.source_path.clone(), requirement.source_dialect))
        {
            continue;
        }
        for accent in super::dubbing::active_accents(
            &requirement.source_path,
            requirement.source_dialect.map(|d| match d {
                crate::lexicon::dto::Dialect::Uk => "uk",
                crate::lexicon::dto::Dialect::Us => "us",
                _ => "common",
            }),
        ) {
            let locale = if accent == "gb" {
                super::locale::EnglishLocale::Uk
            } else {
                super::locale::EnglishLocale::Us
            };
            let source = requirement
                .profile_source(locale.accent_group())
                .ok_or_else(invalid)?;
            let locale = locale.as_str();
            let content = source
                .resolve_with_forms(conn, locale, current, batch)
                .await?;
            super::dubbing::resolve_with_catalog(
                conn,
                profile,
                accent,
                &content,
                matches!(
                    source,
                    super::generated_source::GeneratedSpeechSource::Phoneme { .. }
                )
                .then_some(locale),
                form_catalog.as_ref(),
            )
            .await?;
        }
    }
    for configuration in super::generated_source::configurations(value)? {
        if !is_active(&configuration)
            || !configuration
                .setting
                .voice_id
                .starts_with("azure-hd-flash-")
        {
            continue;
        }
        let row =
            sqlx::query("SELECT provider_voice_id,locale,styles,min_rate_percent,max_rate_percent,min_pitch_semitones,max_pitch_semitones FROM speech.voices WHERE alias=$1")
                .bind(&configuration.setting.voice_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(AppError::internal)?
                .ok_or_else(invalid)?;
        let model = super::Voice::new(
            "azure",
            row.get::<String, _>("provider_voice_id"),
            row.get::<String, _>("locale"),
            serde_json::from_value::<Vec<String>>(row.get("styles")).map_err(AppError::internal)?,
        )
        .map_err(|_| invalid())?;
        let effective = effective_setting_with_limits(
            &configuration.setting,
            &model,
            (row.get("min_rate_percent"), row.get("max_rate_percent")),
            (
                row.get("min_pitch_semitones"),
                row.get("max_pitch_semitones"),
            ),
        );
        let setting = &effective;
        let active = setting.enabled || setting.audio_asset_id.is_some();
        if active {
            configuration.source.validate_model(&model)?;
        }
        if setting
            .locale
            .is_none_or(|locale| locale.as_str() != model.locale())
        {
            return Err(invalid());
        }
        if !active {
            continue;
        }
        let content = configuration
            .source
            .resolve_with_forms(conn, model.locale(), current, batch)
            .await?;
        let options = SpeechOptions::new(
            &model,
            setting.style.clone(),
            setting.rate_percent,
            setting.pitch_semitones.unwrap_or(0),
            setting.volume_percent.unwrap_or(100),
        )
        .and_then(|options| {
            options.with_expression(
                &model,
                setting
                    .style_degree
                    .as_ref()
                    .and_then(serde_json::Number::as_f64),
                setting.role.clone(),
            )
        })
        .map_err(|error| {
            crate::speech::model::model_error(ErrorCode::InvalidSpeechPreview, error)
        })?;
        SynthesisRequest::new(model, options, content).map_err(|error| {
            crate::speech::model::model_error(ErrorCode::InvalidSpeechPreview, error)
        })?;
    }
    fn uploaded_ids(value: &Value, ids: &mut Vec<Uuid>) {
        if let Some(items) = value.get("audio_assets").and_then(Value::as_array) {
            ids.extend(items.iter().filter_map(|item| {
                item.get("id")
                    .and_then(Value::as_str)
                    .and_then(|id| Uuid::parse_str(id).ok())
            }));
        }
        match value {
            Value::Object(fields) => fields.values().for_each(|value| uploaded_ids(value, ids)),
            Value::Array(items) => items.iter().for_each(|value| uploaded_ids(value, ids)),
            _ => {}
        }
    }
    let mut uploads = vec![];
    uploaded_ids(value, &mut uploads);
    if !uploads.is_empty()
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM lexicon.audio_generations WHERE asset_id=ANY($1))",
        )
        .bind(&uploads)
        .fetch_one(&mut *conn)
        .await
        .map_err(AppError::internal)?
    {
        return Err(AppError::bad_request(
            ErrorCode::InvalidSpeechPreview,
            "生成音频须绑定配音版本，不能作为上传录音保存",
        ));
    }
    for reference in super::generated_source::references(value)? {
        if reference.setting.enabled
            && is_active(&reference)
            && let Some(profile) = &reference.profile
        {
            let retained_spelling = retained_spelling.is_some_and(|owners| {
                SpellingOwner::at(value, &reference.path)
                    .is_some_and(|owner| owners.contains(&owner))
            });
            super::dubbing::validate_setting(
                conn,
                profile,
                &reference.source,
                &reference.setting,
                current,
                batch,
                form_catalog
                    .as_ref()
                    .map(|catalog| super::dubbing::DraftFormCheck {
                        catalog,
                        retained_spelling,
                    }),
            )
            .await?;
        }
        let row = sqlx::query("SELECT source,voice,resolved_content,state,effect_hash FROM lexicon.audio_generations WHERE asset_id=$1").bind(reference.asset).fetch_optional(&mut *conn).await.map_err(AppError::internal)?.ok_or_else(invalid)?;
        let native_locale = reference.setting.locale.ok_or_else(invalid)?;
        let locale = native_locale.as_str();
        if let Some(effect) = row.get::<Option<Vec<u8>>, _>("effect_hash") {
            let (request, version) =
                prepare_request(conn, &reference.source, &reference.setting, current, batch)
                    .await?;
            if row.get::<String, _>("state") != "ready"
                || compare_stored_effect(request, &version, &effect, reference.source.is_grammar())?
                    == StoredEffect::Mismatch
            {
                return Err(AppError::bad_request(
                    ErrorCode::InvalidSpeechPreview,
                    "正式音频与当前声音效果不一致，请重新生成或移除音频",
                ));
            }
            continue;
        }
        let mut expected_voice = voice_input(&reference.setting);
        if reference.setting.voice_id.starts_with("azure-hd-flash-") {
            let catalog = sqlx::query("SELECT provider_voice_id,provider_version,locale,styles FROM speech.voices WHERE alias=$1")
                .bind(&reference.setting.voice_id).fetch_optional(&mut *conn).await.map_err(AppError::internal)?.ok_or_else(invalid)?;
            let model = super::Voice::new(
                "azure",
                catalog.get::<String, _>("provider_voice_id"),
                catalog.get::<String, _>("locale"),
                serde_json::from_value::<Vec<String>>(catalog.get("styles"))
                    .map_err(AppError::internal)?,
            )
            .map_err(|_| invalid())?;
            reference.source.validate_model(&model)?;
            SpeechOptions::new(
                &model,
                reference.setting.style.clone(),
                reference.setting.rate_percent,
                reference.setting.pitch_semitones.unwrap_or(0),
                reference.setting.volume_percent.unwrap_or(100),
            )
            .map_err(|_| invalid())?;
            expected_voice["provider_voice_id"] =
                catalog.get::<String, _>("provider_voice_id").into();
            expected_voice["provider_version"] =
                catalog.get::<String, _>("provider_version").into();
            expected_voice["builder_version"] = super::model::HD_FLASH_BUILDER_VERSION.into();
        }
        let resolved = serde_json::to_value(
            reference
                .source
                .resolve_with_forms(conn, locale, current, batch)
                .await?,
        )
        .map_err(AppError::internal)?;
        let mut expected_source = reference.source.canonical()?;
        // Assets created before effect hashes were recorded used the unscoped source.
        if reference.source.is_grammar()
            && let Some(fields) = expected_source.as_object_mut()
        {
            fields.remove("grammar");
        }
        if row.get::<String, _>("state") != "ready"
            || row.get::<Value, _>("source") != expected_source
            || row.get::<Value, _>("voice") != expected_voice
            || row.get::<Value, _>("resolved_content") != resolved
        {
            return Err(AppError::bad_request(
                ErrorCode::InvalidSpeechPreview,
                "正式音频与当前正文、读法或参数不一致，请重新生成或移除音频",
            ));
        }
    }
    Ok(())
}
