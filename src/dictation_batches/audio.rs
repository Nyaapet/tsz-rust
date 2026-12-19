use super::*;
use crate::{
    platform::storage::{ObjectKey, ObjectStore, StorageSpace},
    speech::{
        SpeechError, SpeechErrorKind, SpeechProvider, SynthesisRequest, SynthesizedAudio,
        generated::{GenerateVoiceAudioRequest, GeneratedAudioService},
    },
};
use std::{io::Cursor, sync::Arc, time::Duration};
use symphonia::core::{audio::SampleBuffer, errors::Error, io::MediaSourceStream, probe::Hint};
use worker::{Item, Job};

fn unavailable() -> AppError {
    conflict("缺少可用的正式音频或对象存储")
}

fn store(state: &AppState) -> Result<Arc<dyn ObjectStore>> {
    state
        .object_storage
        .get(&StorageSpace::parse("audio").expect("constant space"))
        .map_err(|_| unavailable())
}

// Charge only a provider attempt. A replay or a server-side copy never reaches this boundary.
// Unknown provider outcomes keep their reservation, including after process death.
struct Metered {
    provider: Arc<dyn SpeechProvider>,
    pool: sqlx::PgPool,
    job: Job,
    item: Uuid,
    hash: String,
    characters: i32,
    denial: Arc<std::sync::OnceLock<String>>,
}
impl Metered {
    async fn reserve(&self, request: &SynthesisRequest) -> Result<()> {
        let (hash, amount) = plan::quote(request)?;
        if hash != self.hash || amount != self.characters {
            return Err(conflict("合成输入已变化"));
        }
        let mut tx = self.pool.begin().await.map_err(AppError::internal)?;
        self.job.lock(&mut tx).await?;
        let reserved = sqlx::query(
            "UPDATE dictation_batches SET spent_characters=spent_characters+$2
             WHERE id=$1 AND spent_characters+$2<=max_characters",
        )
        .bind(self.job.id)
        .bind(i64::from(amount))
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if reserved.rows_affected() != 1 {
            return Err(conflict("预算不足"));
        }
        event(
            &mut tx,
            self.job.id,
            "reserved",
            json!({"item":self.item,"characters":amount}),
        )
        .await?;
        tx.commit().await.map_err(AppError::internal)
    }
}
#[async_trait::async_trait]
impl SpeechProvider for Metered {
    fn provider_name(&self) -> &'static str {
        self.provider.provider_name()
    }
    fn synthesis_timeout(&self) -> Duration {
        self.provider.synthesis_timeout()
    }
    async fn synthesize(
        &self,
        request: &SynthesisRequest,
    ) -> std::result::Result<SynthesizedAudio, SpeechError> {
        self.reserve(request).await.map_err(|error| {
            if error.status_code().is_client_error() {
                let _ = self.denial.set(error.to_string());
            }
            SpeechError::new(SpeechErrorKind::InvalidRequest, None)
        })?;
        self.provider.synthesize(request).await
    }
}

pub(super) async fn generate(
    state: &AppState,
    job: Job,
    security: i64,
    item: &Item,
    pin: &plan::Pin,
) -> Result<(Uuid, String)> {
    let denial = Arc::new(std::sync::OnceLock::new());
    let provider = Metered {
        denial: denial.clone(),
        provider: state.speech_provider.clone().ok_or_else(unavailable)?,
        pool: state.pool.clone(),
        job,
        item: item.id,
        hash: pin.ssml_hash.clone(),
        characters: pin.characters,
    };
    let service = GeneratedAudioService::new(
        state.pool.clone(),
        Some(Arc::new(provider)),
        Some(store(state)?),
    );
    let response = service
        .generate_background(
            job.actor_id,
            security,
            GenerateVoiceAudioRequest {
                request_id: item.id,
                source: plan::source(&item.candidate)?,
                setting: serde_json::from_value(pin.voice.clone()).map_err(AppError::internal)?,
                profile: Some(plan::profile()?),
            },
        )
        .await
        // The general service maps provider errors to 503. Keep our own
        // budget and grant refusal distinct from upstream availability.
        .map_err(|error| denial.get().map_or(error, |reason| conflict(reason)))?;
    let asset = response.asset.id;
    let hash = read(state, job.actor_id, item.id, asset).await?;
    Ok((asset, hash))
}

pub(super) async fn read(state: &AppState, actor: Uuid, item: Uuid, asset: Uuid) -> Result<String> {
    let (key,size):(String,i64) = sqlx::query_as(
        "SELECT a.object_key,a.size_bytes
         FROM lexicon.audio_assets a
         JOIN lexicon.audio_generations g ON g.asset_id=a.id
         WHERE a.id=$1 AND g.created_by_admin_id=$2 AND g.request_id=$3 AND a.reclamation_started_at IS
             NULL AND g.state='ready' AND g.test_run_id IS NULL",
    )
    .bind(asset)
    .bind(actor)
    .bind(item)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(unavailable)?;
    if !(1..=16 * 1024 * 1024).contains(&size) {
        return Err(unavailable());
    }
    let data = store(state)?
        .read(&ObjectKey::parse(key).map_err(|_| unavailable())?)
        .await
        .map_err(|_| unavailable())?;
    if data.len() != size as usize {
        return Err(unavailable());
    }
    tokio::task::spawn_blocking(move || inspect(data))
        .await
        .map_err(AppError::internal)?
}

fn inspect(data: Vec<u8>) -> Result<String> {
    let hash = digest(&data);
    let stream = MediaSourceStream::new(Box::new(Cursor::new(data)), Default::default());
    let bad = || conflict("音频解码失败、时长异常或静音");
    let mut reader = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            stream,
            &Default::default(),
            &Default::default(),
        )
        .map_err(|_| bad())?
        .format;
    let track = reader.default_track().ok_or_else(bad)?;
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &Default::default())
        .map_err(|_| bad())?;
    let (mut duration, mut active) = (0.0, 0.0);
    loop {
        let packet = match reader.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => return Err(bad()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(|_| bad())?;
        let spec = *decoded.spec();
        if !(8000..=48000).contains(&spec.rate)
            || spec.channels.count() != 1
            || decoded.capacity() > 48000 * 60
        {
            return Err(bad());
        }
        let mut pcm = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
        pcm.copy_interleaved_ref(decoded);
        let rate = f64::from(spec.rate);
        duration += pcm.samples().len() as f64 / rate;
        active += pcm
            .samples()
            .iter()
            .filter(|v| v.unsigned_abs() >= 64)
            .count() as f64
            / rate;
        if duration > 60.0 {
            return Err(bad());
        }
    }
    if duration < 0.25 || active < 0.1 {
        return Err(bad());
    }
    Ok(hash)
}
