//! Resolve the exact published variant and the same inherited voice used by generation.
use super::*;
use crate::{
    learning_tasks::skills::dictation::supports_answer,
    lexicon::dto::{Dialect, RichTextV2, VoiceProfileV3, VoiceSettingV3},
    lexicon_next::assessment_document::StudentDocument,
    speech::{self, generated_source::GeneratedSpeechSource},
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Pin {
    pub revision: i64,
    pub variant_id: Uuid,
    pub voice: Value,
    pub provider_version: String,
    pub ssml_hash: String,
    pub characters: i32,
}

pub(super) fn profile() -> Result<VoiceProfileV3> {
    serde_json::from_value(json!({"voices":[],"dubbing":{"area":"example","uk":{"mode":"inherit"},"us":{"mode":"inherit"}}})).map_err(AppError::internal)
}
pub(super) fn source(c: &DictationCandidate) -> Result<GeneratedSpeechSource> {
    serde_json::from_value(
        json!({"kind":"text","content":{"version":2,"text":c.sentence,"annotations":[]}}),
    )
    .map_err(|_| invalid())
}

pub(super) fn quote(request: &speech::SynthesisRequest) -> Result<(String, i32)> {
    if request.voice().provider() != "azure" || request.voice().is_hd_flash() {
        return Err(conflict("仅支持标准 Azure 神经语音"));
    }
    let ssml = speech::build_ssml(request).map_err(|_| invalid())?;
    // The SSML builder emits a single voice. Azure excludes only speak and voice.
    let body = ssml
        .split_once("<voice ")
        .and_then(|(_, v)| v.split_once('>'))
        .and_then(|(_, v)| v.strip_suffix("</voice></speak>"))
        .ok_or_else(invalid)?;
    let characters = body
        .chars()
        .map(|ch| match ch as u32 {
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af => 2,
            _ => 1,
        })
        .sum();
    Ok((digest(ssml.as_bytes()), characters))
}

pub(super) async fn resolve(tx: &mut Tx<'_>, c: &DictationCandidate) -> Result<Pin> {
    let row: Option<(i64, Uuid, Value, sqlx::types::Json<StudentDocument>)> = sqlx::query_as(
        "SELECT s.revision,(v->>'id')::uuid,v->'content',doc.snapshot
         FROM learning_source.next_entries n
         JOIN lexicon_next.publications p ON p.id=n.current_publication_id
         JOIN learning_source.reviewed_publications doc ON doc.id=p.id AND doc.entry_id=n.id
         JOIN lexicon_next.entries e ON e.id=n.id AND p.revision=e.revision AND
             p.lifecycle_revision=e.lifecycle_revision
         JOIN lexicon_next.sentences s ON s.id=$4
         CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'sentence_resources') sr
         CROSS JOIN LATERAL jsonb_array_elements(sr#>'{draft,variants}') v
         WHERE n.id=$1 AND n.teaching_eligible AND p.id=$2 AND e.medium_locale='zh-Hans'
         AND sr->>'id'=s.id::text AND (sr->>'revision')::bigint=s.revision
         AND v->>'locale'=$5 AND v#>>'{content,text}'=$6
         AND COALESCE(v->'voice_profile','null')='null'::jsonb
         AND COALESCE(jsonb_array_length(v->'audio_assets'),0)=0
         AND EXISTS(SELECT
         FROM jsonb_array_elements(p.snapshot#>'{draft,senses}') sense
         WHERE sense->>'id'=$3 AND sense->'sentence_ids' ? s.id::text)",
    )
    .bind(c.entry_id)
    .bind(c.publication_id)
    .bind(c.sense_id.to_string())
    .bind(c.sentence_id)
    .bind(c.accent.locale())
    .bind(&c.sentence)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let (revision, variant_id, content, sqlx::types::Json(document)) =
        row.ok_or_else(|| conflict("发布、词义、例句、口音或已有录音不符合清单"))?;
    let (profile_name, dialect) = match c.accent {
        DictationAccent::Uk => ("BrE", Dialect::Uk),
        DictationAccent::Us => ("AmE", Dialect::Us),
    };
    if document.id != c.entry_id
        || !supports_answer(
            &document.for_questions(Some(profile_name)),
            c.sense_id,
            dialect,
            &c.sentence,
            &c.answer,
        )
    {
        return Err(conflict(
            "答案必须是当前词义和口音的可用词形，并能在例句中唯一挖空",
        ));
    }
    let text = RichTextV2 {
        version: 2,
        text: c.sentence.clone(),
        annotations: vec![],
    };
    if ["annotations", "spans", "liaisons"]
        .iter()
        .any(|key| content[key].as_array().is_some_and(|a| !a.is_empty()))
    {
        return Err(conflict("已标注的例句不支持自动补音"));
    }
    let setting: VoiceSettingV3 =
        speech::dubbing::resolve_in(tx, &profile()?, c.accent.speech(), &text, None)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| conflict("未找到可用配音"))?;
    if !setting.enabled
        || setting.audio_asset_id.is_some()
        || setting.version_id.is_none()
        || setting
            .locale
            .is_none_or(|l| l.as_str() != c.accent.locale())
    {
        return Err(conflict("配音地区或版本不匹配"));
    }
    let (request, provider_version) =
        speech::generated::prepare_request(tx, &source(c)?, &setting, None, None).await?;
    let (ssml_hash, characters) = quote(&request)?;
    Ok(Pin {
        revision,
        variant_id,
        voice: json!(setting),
        provider_version,
        ssml_hash,
        characters,
    })
}
