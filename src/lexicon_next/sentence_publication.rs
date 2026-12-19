//! Structural example requirements shared by publication preview and commit.
use super::{
    model::NextDraft,
    publication_model::NextPublicationIssue,
    sentence_model::{NextSentence, NextSentenceDraft, NextSentenceVariant},
};
use crate::{
    error::{AppError, ErrorCode},
    lexicon::audio_assets::dto::audio_extension,
    platform::storage::{ObjectKey, StorageError, StorageRegistry, StorageSpace},
    speech::generated,
};
use futures_util::{StreamExt, stream};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Record the text when an editor first attaches an uploaded recording. The
/// attachment is an editorial assertion, not speech recognition. Never rewrite
/// the origin when the draft changes or when the same asset is attached again.
pub(super) async fn remember_recordings(
    conn: &mut PgConnection,
    draft: &NextSentenceDraft,
    changed_locale: &str,
) -> Result<(), AppError> {
    let Some(variant) = draft
        .variants
        .iter()
        .find(|variant| variant.locale == changed_locale)
    else {
        return Ok(());
    };
    if variant.audio_assets.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = variant.audio_assets.iter().map(|asset| asset.id).collect();
    sqlx::query(
        "INSERT INTO lexicon_next.sentence_recording_origins (asset_id, source_text_hash)
         SELECT id, $2 FROM unnest($1::uuid[]) AS a(id)
         ON CONFLICT (asset_id) DO NOTHING",
    )
    .bind(&ids)
    .bind(Sha256::digest(variant.content.text().as_bytes()).as_slice())
    .execute(conn)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct ReadyAsset {
    id: Uuid,
    sentence_id: Uuid,
    locale: String,
    content_type: String,
    object_key: String,
    size_bytes: i64,
    generated: bool,
    source_text_hash: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RecordingObject {
    pub(super) variant_id: Uuid,
    pub(super) asset_id: Uuid,
    pub(super) generated: bool,
    locale: String,
    key: ObjectKey,
    size: u64,
}

pub(super) async fn prepare(
    conn: &mut PgConnection,
    draft: &NextDraft,
    sentences: &mut [NextSentence],
    medium: &str,
    issues: &mut Vec<NextPublicationIssue>,
) -> Result<Vec<RecordingObject>, AppError> {
    let with_original: HashSet<_> = sentences
        .iter()
        .filter(|sentence| {
            sentence
                .draft
                .variants
                .iter()
                .any(|variant| !variant.content.text().trim().is_empty())
        })
        .map(|sentence| sentence.id)
        .collect();
    let mut objects = Vec::new();
    for sense in &draft.senses {
        if !sense
            .sentence_ids
            .iter()
            .flatten()
            .any(|id| with_original.contains(id))
        {
            issues.push(issue(sense.id, "sentence_ids", "每个词义至少需要一条例句"));
        }
    }
    if sentences.is_empty() {
        return Ok(objects);
    }
    let ids: Vec<_> = sentences.iter().map(|sentence| sentence.id).collect();
    // The caller already locked these assets and the sentence versions through commit.
    let assets = ready_assets(conn, &ids).await?;

    for sentence in sentences {
        for variant in &mut sentence.draft.variants {
            let (region, dialect) = match variant.locale.as_str() {
                "en-GB" => ("英式", "uk"),
                "en-US" => ("美式", "us"),
                _ => return Err(super::language::invalid()),
            };
            if !variant
                .translations
                .iter()
                .any(|row| row.locale == medium && !row.content.text().trim().is_empty())
            {
                issues.push(issue(
                    variant.id,
                    "translations",
                    &format!("请补齐{region}例句对应媒介语言的译文"),
                ));
            }
            // Missing original text is already reported by publication preparation.
            if variant.content.text().trim().is_empty() {
                continue;
            }
            let before = objects.len();
            retain_ready_audio(conn, sentence.id, variant, dialect, &assets, &mut objects).await?;
            if objects.len() == before {
                issues.push(issue(
                    variant.id,
                    "audio_assets",
                    &format!("请补齐与当前原文匹配的{region}例句配音"),
                ));
            }
        }
    }
    Ok(objects)
}

async fn ready_assets(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<(Uuid, Uuid), ReadyAsset>, AppError> {
    Ok(sqlx::query_as::<_, ReadyAsset>(
        "SELECT a.id, r.sentence_id, a.locale, a.content_type, a.object_key, a.size_bytes,
                (g.asset_id IS NOT NULL) AS generated, o.source_text_hash
         FROM lexicon_next.sentence_audio_asset_references r
         JOIN lexicon.audio_assets a ON a.id = r.asset_id
         LEFT JOIN lexicon.audio_generations g ON g.asset_id = a.id
         LEFT JOIN lexicon_next.sentence_recording_origins o ON o.asset_id = a.id
         WHERE r.sentence_id = ANY($1)
           AND a.reclamation_started_at IS NULL AND a.size_bytes > 0
           AND (g.asset_id IS NULL OR g.state = 'ready')",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::internal)?
    .into_iter()
    .filter(|asset| audio_extension(&asset.content_type).is_some())
    .map(|asset| ((asset.sentence_id, asset.id), asset))
    .collect())
}

/// When ordinary publication permits incomplete examples, still verify the
/// assets added by this batch without imposing extra gates on other variants.
pub(super) async fn bound_recordings(
    conn: &mut PgConnection,
    sentences: &[NextSentence],
    targets: &std::collections::BTreeSet<Uuid>,
) -> Result<Vec<RecordingObject>, AppError> {
    let ids: Vec<_> = sentences
        .iter()
        .filter(|s| s.draft.variants.iter().any(|v| targets.contains(&v.id)))
        .map(|s| s.id)
        .collect();
    let assets = ready_assets(conn, &ids).await?;
    let mut objects = Vec::new();
    for sentence in sentences {
        for variant in sentence
            .draft
            .variants
            .iter()
            .filter(|v| targets.contains(&v.id))
        {
            let dialect = match variant.locale.as_str() {
                "en-GB" => "uk",
                "en-US" => "us",
                _ => return Err(super::language::invalid()),
            };
            retain_ready_audio(
                conn,
                sentence.id,
                &mut variant.clone(),
                dialect,
                &assets,
                &mut objects,
            )
            .await?;
        }
    }
    Ok(objects)
}

async fn retain_ready_audio(
    conn: &mut PgConnection,
    sentence: Uuid,
    variant: &mut NextSentenceVariant,
    dialect: &str,
    assets: &HashMap<(Uuid, Uuid), ReadyAsset>,
    objects: &mut Vec<RecordingObject>,
) -> Result<(), AppError> {
    let locale = &variant.locale;
    let matching = |id: Uuid| {
        assets
            .get(&(sentence, id))
            .filter(|asset| asset.locale == *locale)
    };
    let variant_id = variant.id;
    let text_hash = Sha256::digest(variant.content.text().as_bytes());
    let mut matched_assets = Vec::new();
    // Discard stale tracks only from the candidate snapshot. In particular, an
    // outdated upload with is_default=true must not override a new recording.
    variant.audio_assets.retain(|audio| {
        if let Some(asset) = matching(audio.id).filter(|asset| {
            !asset.generated && asset.source_text_hash.as_deref() == Some(text_hash.as_slice())
        }) {
            matched_assets.push(asset);
            true
        } else {
            false
        }
    });
    for voice in variant
        .voice_profile
        .iter_mut()
        .flat_map(|profile| &mut profile.voices)
    {
        let Some(asset) = voice
            .audio_asset_id
            .and_then(matching)
            .filter(|asset| voice.enabled && asset.generated)
        else {
            voice.audio_asset_id = None;
            continue;
        };
        let binding = json!({
            "content": variant.content, "locale": locale, "dialect": dialect,
            "voice_profile": { "voices": [voice] }
        });
        match generated::validate_bindings(conn, &binding).await {
            Ok(()) => matched_assets.push(asset),
            Err(error) if error.status_code().is_client_error() => voice.audio_asset_id = None,
            Err(error) => return Err(error),
        }
    }
    for asset in matched_assets {
        objects.push(RecordingObject {
            variant_id,
            asset_id: asset.id,
            generated: asset.generated,
            locale: locale.clone(),
            key: ObjectKey::parse(&asset.object_key).map_err(AppError::internal)?,
            size: asset.size_bytes as u64,
        });
    }
    Ok(())
}

pub(super) async fn missing_objects(
    storage: &StorageRegistry,
    objects: &[RecordingObject],
) -> Result<Vec<RecordingObject>, AppError> {
    if objects.is_empty() {
        return Ok(vec![]);
    }
    let unavailable = || {
        AppError::unavailable(
            ErrorCode::ServiceUnavailable,
            "无法读取例句音频，请稍后重试",
        )
    };
    let space = StorageSpace::parse("audio").expect("constant storage space");
    let store = storage.get(&space).map_err(|_| unavailable())?;
    // Only verify metadata. No download, network I/O under the publication
    // write lock, or probe outside the selected batch's storage policy.
    let work = stream::iter(objects.to_vec())
        .map(move |object| {
            let store = store.clone();
            async move {
                let missing = match store.stat(&object.key).await {
                    Ok(meta) => meta.content_length != object.size,
                    Err(StorageError::ObjectNotFound { .. }) => true,
                    Err(_) => return Err(unavailable()),
                };
                Ok(missing.then_some(object))
            }
        })
        .buffered(16);
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let mut work = work;
        let mut missing = Vec::new();
        while let Some(result) = work.next().await {
            if let Some(object) = result? {
                missing.push(object);
            }
        }
        Ok(missing)
    })
    .await
    .map_err(|_| unavailable())?
}

pub(super) async fn check_objects(
    storage: &StorageRegistry,
    objects: &[RecordingObject],
) -> Result<Vec<NextPublicationIssue>, AppError> {
    let mut variants = HashSet::new();
    Ok(missing_objects(storage, objects)
        .await?
        .into_iter()
        .filter(|object| variants.insert(object.variant_id))
        .map(|object| {
            let region = if object.locale == "en-GB" {
                "英式"
            } else {
                "美式"
            };
            issue(
                object.variant_id,
                "audio_assets",
                &format!("{region}例句录音无法读取，请重新配音"),
            )
        })
        .collect())
}

fn issue(node_id: Uuid, field: &str, message: &str) -> NextPublicationIssue {
    NextPublicationIssue::new(node_id, field, message)
}
