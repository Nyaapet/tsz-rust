use super::dto::*;
use crate::{
    error::{AppError, ErrorCode},
    lexicon::{
        audio_assets::dto::AudioAsset, dto::*, normalization::normalize_headword, published,
    },
    lexicon_next::{
        assessment_document, model, publication_model::NextPublicationSnapshot,
        sentence_model::NextSentence,
    },
    wordlists::{dto::*, service as reading},
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub async fn search(pool: &PgPool, query: DictionaryQuery) -> Result<DictionaryPage, AppError> {
    let (page, size, q) = reading::pagination(&WordlistQuery {
        q: Some(query.q),
        page: query.page,
        page_size: query.page_size,
    })?;
    let normalized = normalize_headword(&q).map_err(|_| {
        AppError::validation(ErrorCode::InvalidQuery, "q", "请输入有效的英文词条名称")
    })?;
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    // One read snapshot keeps counts, matching and publication content consistent.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    // Materialize only the sort keys and IDs so the count and page share one scan.
    let (total, selected): (i64, Vec<Uuid>) = sqlx::query_as(
        r#"WITH matches AS MATERIALIZED (
            SELECT p.entry_id,
                   lower(p.snapshot#>>'{draft,headword}') COLLATE "C" AS sort_headword,
                   CASE
                       WHEN lexicon_next.headword_key(p.snapshot#>>'{draft,headword}') = $1 THEN 0
                       WHEN EXISTS (SELECT FROM jsonb_array_elements(p.snapshot#>'{draft,forms}') f
                                    WHERE lexicon_next.headword_key(f->>'text') = $1)
                         OR EXISTS (SELECT FROM jsonb_path_query(p.snapshot,
                                    '$.draft.form_editor.contents[*].regional_variants.*.spelling') f
                                    WHERE lexicon_next.headword_key(f #>> '{}') = $1) THEN 1
                       ELSE 2
                   END AS match_rank
            FROM lexicon_next.dictionary_publications p
            WHERE strpos(lexicon_next.headword_key(p.snapshot#>>'{draft,headword}'), $1) > 0
               OR EXISTS (SELECT FROM jsonb_array_elements(p.snapshot#>'{draft,forms}') f
                          WHERE strpos(lexicon_next.headword_key(f->>'text'), $1) > 0)
               OR EXISTS (SELECT FROM jsonb_path_query(p.snapshot,
                          '$.draft.form_editor.contents[*].regional_variants.*.spelling') f
                          WHERE strpos(lexicon_next.headword_key(f #>> '{}'), $1) > 0)
        )
        SELECT (SELECT count(*) FROM matches), ARRAY(
            SELECT entry_id FROM matches
            ORDER BY match_rank, sort_headword, entry_id
            LIMIT $2 OFFSET $3
        )"#,
    )
    .bind(&normalized.key)
    .bind(i64::from(size))
    .bind(i64::from(page - 1) * i64::from(size))
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    let items = entries(&mut tx, &selected).await?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(DictionaryPage {
        items,
        pagination: crate::api::page_meta(page, size, total),
    })
}

pub async fn entries(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<Vec<DictionaryEntry>, AppError> {
    let publications = locked_publications(tx, ids).await?;
    if publications.is_empty() {
        return Ok(Vec::new());
    }
    let labels = reading::reading_labels(tx).await?;
    let mut result = Vec::with_capacity(publications.len());
    let mut catalog = None;
    for publication in publications {
        result.push(publication.project(tx, &labels, &mut catalog).await?);
    }
    Ok(result)
}

pub(crate) struct DictionaryPublication {
    pub id: Uuid,
    pub publication_id: Uuid,
    pub kind: WordEntryKindV3,
    pub medium: String,
    pub snapshot: NextPublicationSnapshot,
    pub assets: Vec<Uuid>,
}

impl DictionaryPublication {
    async fn project(
        self,
        tx: &mut Transaction<'_, Postgres>,
        labels: &crate::wordlists::projection::ReadingLabels,
        catalog: &mut Option<Vec<sqlx::postgres::PgRow>>,
    ) -> Result<DictionaryEntry, AppError> {
        let referenced = referenced_examples(&self.snapshot);
        let candidates = snapshot_audio(&self.snapshot, &referenced);
        let examples = frozen_examples(referenced, &self.medium);
        let doc =
            assessment_document::project(self.id, self.kind, &self.medium, self.snapshot, &[])?;
        let audio = publication_audio(tx, &doc.forms, candidates, self.assets, catalog).await?;
        let content = crate::wordlists::projection::project_content(
            self.id,
            self.publication_id,
            doc.presentation.label,
            doc.kind,
            &doc.forms,
            &doc.meanings,
            Some(labels),
        );
        Ok(DictionaryEntry {
            content,
            audio,
            examples,
        })
    }

    pub(crate) async fn project_preview(
        self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<DictionaryEntry, AppError> {
        let labels = reading::reading_labels(tx).await?;
        self.project(tx, &labels, &mut None).await
    }
}

async fn locked_publications(
    tx: &mut Transaction<'_, Postgres>,
    ids: &[Uuid],
) -> Result<Vec<DictionaryPublication>, AppError> {
    // A withdrawal or a replacement publication cannot race the audio signing check.
    sqlx::query("SELECT id FROM lexicon_next.entries WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let rows: Vec<(Uuid, Uuid, String, String, serde_json::Value, Vec<Uuid>)> = sqlx::query_as(
        "SELECT p.entry_id,p.publication_id,p.kind,p.medium_locale,p.snapshot,
            ARRAY(SELECT r.asset_id FROM lexicon_next.publication_audio_references r WHERE r.publication_id=p.publication_id)
         FROM private_practice.dictionary_publications p WHERE p.entry_id=ANY($1)
         ORDER BY array_position($1,p.entry_id)")
        .bind(ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    rows.into_iter()
        .map(|(id, publication_id, kind, medium, mut raw, assets)| {
            if let Some(draft) = raw.get_mut("draft") {
                model::strip_legacy_creation_detection(draft);
            }
            let snapshot = serde_json::from_value(raw).map_err(AppError::internal)?;
            let kind = match kind.as_str() {
                "word" => WordEntryKindV3::Word,
                "phrase" => WordEntryKindV3::Phrase,
                _ => {
                    return Err(AppError::internal(std::io::Error::other(
                        "unknown published entry kind",
                    )));
                }
            };
            Ok(DictionaryPublication {
                id,
                publication_id,
                kind,
                medium,
                snapshot,
                assets,
            })
        })
        .collect()
}

fn snapshot_audio(
    snapshot: &NextPublicationSnapshot,
    examples: &[(Uuid, &NextSentence)],
) -> Vec<DictionaryAudio> {
    let mut audio = Vec::new();
    for (_, sentence) in examples {
        for variant in &sentence.draft.variants {
            let side = dialect(&variant.locale);
            generated_audio(
                &mut audio,
                sentence.id,
                side,
                variant.voice_profile.as_ref(),
            );
            uploaded_audio(&mut audio, sentence.id, side, &variant.audio_assets);
        }
    }
    for g in snapshot.draft.grammar_structures.iter().flatten() {
        for variant in &g.variants {
            let side = dialect(&variant.locale);
            generated_audio(&mut audio, g.id, side, variant.voice_profile.as_ref());
            uploaded_audio(&mut audio, g.id, side, &variant.audio_assets);
        }
    }
    for sense in &snapshot.draft.senses {
        for definition in &sense.definitions {
            if matches!(definition.locale.as_str(), "en" | "en-GB" | "en-US") {
                let side = dialect(&definition.locale);
                generated_audio(
                    &mut audio,
                    definition.id,
                    side,
                    definition.voice_profile.as_ref(),
                );
                uploaded_audio(&mut audio, definition.id, side, &definition.audio_assets);
            }
        }
    }
    audio
}

// Keep publication references, active source selection and catalog readiness identical for reading and signing.
async fn publication_audio(
    tx: &mut Transaction<'_, Postgres>,
    forms: &DraftFormsStepContentV3,
    mut audio: Vec<DictionaryAudio>,
    assets: Vec<Uuid>,
    catalog: &mut Option<Vec<sqlx::postgres::PgRow>>,
) -> Result<Vec<DictionaryAudio>, AppError> {
    audio.extend(form_audio(forms));
    let assets: std::collections::HashSet<_> = assets.into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    audio.retain(|item| {
        assets.contains(&item.asset_id)
            && seen.insert((
                item.target_id,
                item.asset_id,
                item.locale.clone(),
                std::mem::discriminant(&item.source_dialect),
            ))
    });
    playable_audio_with_catalog(tx, audio, catalog).await
}

async fn frozen_audio_source(
    tx: &mut Transaction<'_, Postgres>,
    entry: Uuid,
    publication: Uuid,
) -> Result<Option<(NextPublicationSnapshot, Vec<Uuid>)>, AppError> {
    let row: Option<(serde_json::Value, Vec<Uuid>)> = sqlx::query_as(
        "SELECT p.snapshot, ARRAY(SELECT asset_id FROM lexicon_next.publication_audio_references WHERE publication_id=p.id)
         FROM lexicon_next.publications p WHERE p.id=$1 AND p.entry_id=$2",
    )
    .bind(publication)
    .bind(entry)
    .fetch_optional(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let Some((mut raw, assets)) = row else {
        return Ok(None);
    };
    if let Some(draft) = raw.get_mut("draft") {
        model::strip_legacy_creation_detection(draft);
    }
    let snapshot: NextPublicationSnapshot =
        serde_json::from_value(raw).map_err(AppError::internal)?;
    Ok(Some((snapshot, assets)))
}

/// Resolve the exact displayed structure and language variant in its retained release.
pub(crate) async fn frozen_structure_audio(
    tx: &mut Transaction<'_, Postgres>,
    entry: Uuid,
    publication: Uuid,
    structure_id: Uuid,
    prompt: &str,
    accent: crate::speech::locale::AccentGroup,
) -> Result<Vec<DictionaryAudio>, AppError> {
    let Some((snapshot, assets)) = frozen_audio_source(tx, entry, publication).await? else {
        return Ok(Vec::new());
    };
    let mut audio = Vec::new();
    for structure in snapshot
        .draft
        .grammar_structures
        .iter()
        .flatten()
        .filter(|g| g.id == structure_id)
    {
        for variant in &structure.variants {
            let side = dialect(&variant.locale);
            if variant.content.text().trim() == prompt
                && (side == Dialect::Common
                    || (side == Dialect::Uk && accent == crate::speech::locale::AccentGroup::Uk)
                    || (side == Dialect::Us && accent == crate::speech::locale::AccentGroup::Us))
            {
                generated_audio(
                    &mut audio,
                    structure_id,
                    side,
                    variant.voice_profile.as_ref(),
                );
                uploaded_audio(&mut audio, structure_id, side, &variant.audio_assets);
            }
        }
    }
    audio.retain(|a| assets.contains(&a.asset_id) && a.accent_group == accent);
    playable_audio(tx, audio).await
}

/// A learning question names the exact published release and word form it showed.
pub(crate) async fn frozen_form_audio(
    tx: &mut Transaction<'_, Postgres>,
    entry: Uuid,
    publication: Uuid,
    form: Uuid,
) -> Result<Vec<DictionaryAudio>, AppError> {
    let Some((snapshot, assets)) = frozen_audio_source(tx, entry, publication).await? else {
        return Ok(Vec::new());
    };
    let Some(editor) = snapshot.draft.form_editor else {
        return Ok(Vec::new());
    };
    let mut forms = editor.resolve().map_err(|error| error.into_app_error())?;
    for pos in &mut forms.pos {
        pos.forms.retain(|candidate| candidate.id == form);
    }
    publication_audio(tx, &forms, Vec::new(), assets, &mut None).await
}

fn dialect(locale: &str) -> Dialect {
    match locale {
        "en-GB" => Dialect::Uk,
        "en-US" => Dialect::Us,
        _ => Dialect::Common,
    }
}

fn referenced_examples(snapshot: &NextPublicationSnapshot) -> Vec<(Uuid, &NextSentence)> {
    let resources: std::collections::HashMap<_, _> = snapshot
        .sentence_resources
        .iter()
        .map(|s| (s.id, s))
        .collect();
    snapshot
        .draft
        .senses
        .iter()
        .flat_map(|sense| {
            sense
                .sentence_ids
                .iter()
                .flatten()
                .map(move |id| (sense.id, id))
        })
        .filter_map(move |(sense_id, id)| resources.get(id).map(|s| (sense_id, *s)))
        .collect()
}

fn frozen_examples(referenced: Vec<(Uuid, &NextSentence)>, medium: &str) -> Vec<DictionaryExample> {
    referenced
        .into_iter()
        .map(|(sense_id, sentence)| {
            let id = sentence.id;
            let sentence = &sentence.draft;
            let mut texts = Vec::new();
            for v in &sentence.variants {
                let side = dialect(&v.locale);
                texts.push(WordlistText {
                    dialect: side,
                    content: v.content.clone(),
                });
            }
            // The public example has one translation field. Keep the first translation
            // in the reader's medium, including its formatting and original text spans.
            let translation = sentence
                .variants
                .iter()
                .flat_map(|variant| &variant.translations)
                .find(|t| t.locale == medium)
                .map(|t| t.content.clone())
                .unwrap_or_else(|| {
                    RichTextV3::V2(RichTextV2V3 {
                        version: 2,
                        text: String::new(),
                        annotations: vec![],
                    })
                });
            DictionaryExample {
                id,
                sense_id,
                texts,
                translation,
            }
        })
        .collect()
}

fn form_audio(forms: &DraftFormsStepContentV3) -> Vec<DictionaryAudio> {
    let mut audio = Vec::new();
    for pos in &forms.pos {
        for form in &pos.forms {
            let variants = form
                .regional_variants
                .variants()
                .into_iter()
                .map(|v| (v.id, v.dialect, v.spelling_speech, v.pronunciations))
                .collect::<Vec<_>>();
            for (variant_id, source_dialect, spelling_speech, pronunciations) in variants {
                let explicit_sources = pronunciations.iter().any(|pronunciation| {
                    pronunciation.synthesis.as_ref().is_some_and(|synthesis| {
                        [&synthesis.uk, &synthesis.us].iter().any(|candidate| {
                            candidate
                                .as_ref()
                                .is_some_and(|candidate| candidate.source.is_some())
                        })
                    })
                });
                let legacy_uses_spelling = pronunciations.iter().any(|row| {
                    if let Some(synthesis) = &row.synthesis {
                        synthesis.use_spelling == Some(true)
                            && [&synthesis.uk, &synthesis.us].iter().all(|candidate| {
                                candidate
                                    .as_ref()
                                    .is_none_or(|candidate| candidate.source.is_none())
                            })
                    } else {
                        row.voice_profile.is_none() && row.audio_assets.is_empty()
                    }
                });
                if (!explicit_sources || legacy_uses_spelling)
                    && let Some(speech) = spelling_speech
                {
                    generated_audio(
                        &mut audio,
                        variant_id,
                        source_dialect,
                        Some(&speech.voice_profile),
                    );
                    uploaded_audio(&mut audio, variant_id, source_dialect, &speech.audio_assets);
                }
                for pronunciation in pronunciations {
                    if let Some(synthesis) = &pronunciation.synthesis
                        && [&synthesis.uk, &synthesis.us].iter().any(|candidate| {
                            candidate
                                .as_ref()
                                .is_some_and(|candidate| candidate.source.is_some())
                        })
                    {
                        use crate::lexicon::dto::{
                            PhonemeLocaleV3, PronunciationSpeechSourceV3 as Source,
                        };
                        for (side, locale, accent) in [
                            (
                                Dialect::Uk,
                                PhonemeLocaleV3::EnGb,
                                crate::speech::locale::AccentGroup::Uk,
                            ),
                            (
                                Dialect::Us,
                                PhonemeLocaleV3::EnUs,
                                crate::speech::locale::AccentGroup::Us,
                            ),
                        ] {
                            if source_dialect != Dialect::Common && source_dialect != side {
                                continue;
                            }
                            let selected = synthesis.for_locale(locale, source_dialect);
                            let explicit_source = synthesis.source_for(locale);
                            let source = explicit_source.unwrap_or(
                                if pronunciation.audio_assets.iter().any(|asset| {
                                    asset.locale.accent_group() == accent
                                        && asset.is_default == Some(true)
                                }) {
                                    Source::Upload
                                } else if selected.use_spelling == Some(true) {
                                    Source::Spelling
                                } else if selected.alphabet == RichTextPhonemeAlphabet::Ipa {
                                    Source::Ipa
                                } else {
                                    Source::Ups
                                },
                            );
                            let spelling = (source == Source::Spelling)
                                .then(|| {
                                    let candidate = if side == Dialect::Uk {
                                        &synthesis.uk
                                    } else {
                                        &synthesis.us
                                    };
                                    candidate
                                        .as_ref()
                                        .and_then(|candidate| candidate.spelling_speech.as_deref())
                                        .or(spelling_speech.as_deref())
                                })
                                .flatten();
                            let start = audio.len();
                            match source {
                                Source::None => continue,
                                Source::Upload => {
                                    let choice = pronunciation.audio_assets.iter().any(|asset| {
                                        asset.locale.accent_group() == accent
                                            && asset.is_default.is_some()
                                    });
                                    let selected: Vec<_> = pronunciation
                                        .audio_assets
                                        .iter()
                                        .filter(|asset| {
                                            asset.locale.accent_group() == accent
                                                && (!choice || asset.is_default == Some(true))
                                        })
                                        .cloned()
                                        .collect();
                                    uploaded_audio(&mut audio, pronunciation.id, side, &selected);
                                }
                                Source::Spelling => {
                                    if let Some(speech) = spelling {
                                        if let Some(recording) =
                                            speech.audio_assets.iter().find(|asset| {
                                                asset.locale.accent_group() == accent
                                                    && asset.is_default == Some(true)
                                            })
                                        {
                                            uploaded_audio(
                                                &mut audio,
                                                pronunciation.id,
                                                side,
                                                std::slice::from_ref(recording),
                                            );
                                        } else {
                                            generated_audio(
                                                &mut audio,
                                                pronunciation.id,
                                                side,
                                                Some(&speech.voice_profile),
                                            );
                                        }
                                    }
                                }
                                Source::Ipa | Source::Ups => {
                                    let candidate = if side == Dialect::Uk {
                                        &synthesis.uk
                                    } else {
                                        &synthesis.us
                                    };
                                    if let Some(candidate) = candidate {
                                        let speech = if source == Source::Ipa {
                                            &candidate.ipa_speech
                                        } else {
                                            &candidate.ups_speech
                                        };
                                        if let Some(speech) = speech {
                                            generated_audio(
                                                &mut audio,
                                                pronunciation.id,
                                                side,
                                                Some(&speech.voice_profile),
                                            );
                                        }
                                    }
                                }
                            }
                            if explicit_source.is_none()
                                && !audio[start..]
                                    .iter()
                                    .any(|item| item.accent_group == accent)
                                && let Some(recording) = spelling
                                    .and_then(|speech| {
                                        unmarked_recording(&speech.audio_assets, accent)
                                    })
                                    .or_else(|| {
                                        unmarked_recording(&pronunciation.audio_assets, accent)
                                    })
                            {
                                uploaded_audio(
                                    &mut audio,
                                    pronunciation.id,
                                    side,
                                    std::slice::from_ref(recording),
                                );
                            }
                            let selected = audio
                                .drain(start..)
                                .filter(|item| item.accent_group == accent)
                                .collect::<Vec<_>>();
                            audio.extend(selected);
                        }
                        continue;
                    }
                    let pronunciation_start = audio.len();
                    let selected_recordings: Vec<_> = pronunciation
                        .audio_assets
                        .iter()
                        .filter(|asset| asset.is_default == Some(true))
                        .cloned()
                        .collect();
                    uploaded_audio(
                        &mut audio,
                        pronunciation.id,
                        source_dialect,
                        &selected_recordings,
                    );
                    if pronunciation.synthesis.is_none() {
                        generated_audio(
                            &mut audio,
                            pronunciation.id,
                            source_dialect,
                            pronunciation.voice_profile.as_ref(),
                        );
                    }
                    if let Some(synthesis) = &pronunciation.synthesis {
                        if synthesis.use_spelling == Some(true) {
                            if let Some(speech) = spelling_speech {
                                generated_audio(
                                    &mut audio,
                                    pronunciation.id,
                                    source_dialect,
                                    Some(&speech.voice_profile),
                                );
                                uploaded_audio(
                                    &mut audio,
                                    pronunciation.id,
                                    source_dialect,
                                    &speech.audio_assets,
                                );
                            }
                        } else {
                            for (phoneme_dialect, candidate) in
                                [(Dialect::Uk, &synthesis.uk), (Dialect::Us, &synthesis.us)]
                                    .into_iter()
                                    .filter_map(|(dialect, value)| {
                                        value.as_ref().map(|value| (dialect, value))
                                    })
                            {
                                let speech = match synthesis.alphabet {
                                    RichTextPhonemeAlphabet::Ipa => &candidate.ipa_speech,
                                    RichTextPhonemeAlphabet::Ups => &candidate.ups_speech,
                                };
                                if let Some(speech) = speech {
                                    generated_audio(
                                        &mut audio,
                                        pronunciation.id,
                                        phoneme_dialect,
                                        Some(&speech.voice_profile),
                                    );
                                }
                            }
                        }
                    }
                    let recordings: Vec<_> = pronunciation
                        .audio_assets
                        .iter()
                        .filter(|asset| {
                            asset.is_default != Some(true)
                                && !pronunciation.audio_assets.iter().any(|choice| {
                                    choice.is_default.is_some()
                                        && choice.locale.accent_group()
                                            == asset.locale.accent_group()
                                })
                        })
                        .cloned()
                        .collect();
                    uploaded_audio(&mut audio, pronunciation.id, source_dialect, &recordings);
                    if pronunciation.synthesis.is_some() {
                        generated_audio(
                            &mut audio,
                            pronunciation.id,
                            source_dialect,
                            pronunciation.voice_profile.as_ref(),
                        );
                    }
                    // Learners sample the whole pool after the first occurrence.
                    audio
                        .extract_if(pronunciation_start.., |item| {
                            selected_recordings.iter().any(|asset| {
                                asset.locale.accent_group() == item.accent_group
                                    && asset.id != item.asset_id
                            })
                        })
                        .for_each(drop);
                }
            }
        }
    }
    audio
}

// The immutable publication is the authority for selectable owned audio. Sharing
// this collector with the reader keeps signing independent of display projection.
pub(crate) fn own_audio(native: &published::PublishedContentV3) -> Vec<DictionaryAudio> {
    let mut audio = form_audio(&native.forms);
    for pos in &native.meanings.pos {
        for grammar in &pos.grammar_structures {
            for variant in &grammar.variants {
                generated_audio(
                    &mut audio,
                    grammar.id,
                    variant.dialect,
                    variant.voice_profile.as_ref(),
                );
                uploaded_audio(
                    &mut audio,
                    grammar.id,
                    variant.dialect,
                    &variant.audio_assets,
                );
            }
        }
        for sense in &pos.senses {
            for definition in &sense.definitions {
                if let WordDefinitionV3::EnDefinition { id, content, .. }
                | WordDefinitionV3::EnSentence { id, content, .. } = definition
                {
                    for (source_dialect, variant) in sourced_english_variants(content) {
                        generated_audio(
                            &mut audio,
                            *id,
                            source_dialect,
                            variant.voice_profile.as_ref(),
                        );
                        uploaded_audio(&mut audio, *id, source_dialect, &variant.audio_assets);
                    }
                }
            }
            for sentence in &sense.sentences {
                for (source_dialect, variant) in sourced_english_variants(&sentence.en_text) {
                    generated_audio(
                        &mut audio,
                        sentence.id,
                        source_dialect,
                        variant.voice_profile.as_ref(),
                    );
                    uploaded_audio(
                        &mut audio,
                        sentence.id,
                        source_dialect,
                        &variant.audio_assets,
                    );
                }
            }
        }
    }
    audio
}

pub(crate) async fn audio_available(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    asset_id: Uuid,
    models_supported: bool,
) -> Result<bool, AppError> {
    let allowed = |audio: &DictionaryAudio| {
        audio.asset_id == asset_id && (models_supported || !audio.hd_flash)
    };
    let Some(publication) = locked_publications(tx, &[id]).await?.pop() else {
        return Ok(false);
    };
    let candidates = snapshot_audio(
        &publication.snapshot,
        &referenced_examples(&publication.snapshot),
    );
    let forms = publication
        .snapshot
        .draft
        .form_editor
        .ok_or_else(crate::lexicon_next::language::invalid)?
        .resolve()
        .map_err(|error| error.into_app_error())?;
    let audio = publication_audio(tx, &forms, candidates, publication.assets, &mut None).await?;
    Ok(audio.iter().any(allowed))
}

fn sourced_english_variants(
    content: &EnglishTextV3,
) -> Vec<(Dialect, &crate::lexicon::dto::RichTextVariantV3)> {
    match content {
        EnglishTextV3::Unified { common } => vec![(Dialect::Common, common)],
        EnglishTextV3::Distinguish { uk, us, .. } => [(Dialect::Uk, uk), (Dialect::Us, us)]
            .into_iter()
            .filter_map(|(dialect, slot)| match slot {
                DialectVariantRichTextSlotV3::Ready { variant } => {
                    Some((dialect, variant.as_ref()))
                }
                DialectVariantRichTextSlotV3::Missing => None,
            })
            .collect(),
    }
}

fn unmarked_recording(
    assets: &[AudioAsset],
    accent: crate::speech::locale::AccentGroup,
) -> Option<&AudioAsset> {
    let mut recordings = assets
        .iter()
        .filter(|asset| asset.locale.accent_group() == accent);
    let first = recordings.next()?;
    (first.is_default.is_none() && recordings.all(|asset| asset.is_default.is_none()))
        .then_some(first)
}

fn uploaded_audio(
    audio: &mut Vec<DictionaryAudio>,
    target_id: Uuid,
    source_dialect: Dialect,
    assets: &[AudioAsset],
) {
    for asset in assets {
        let item = DictionaryAudio {
            target_id,
            asset_id: asset.id,
            locale: asset.locale.as_str().into(),
            accent_group: asset.locale.accent_group(),
            source_dialect,
            hd_flash: false,
            setting: None,
            default_recording: asset.is_default == Some(true),
        };
        // Preserve the first preferred recording from the active source before
        // considering legacy pronunciation recordings or another text dialect.
        let has_default = audio.iter().any(|candidate| {
            candidate.default_recording
                && candidate.target_id == target_id
                && candidate.accent_group == item.accent_group
                && candidate.source_dialect == source_dialect
        });
        let index = (asset.is_default == Some(true) && !has_default)
            .then(|| {
                audio.iter().position(|candidate| {
                    candidate.target_id == target_id && candidate.accent_group == item.accent_group
                })
            })
            .flatten();
        if let Some(index) = index {
            audio.insert(index, item);
        } else {
            audio.push(item);
        }
    }
}

fn generated_audio(
    audio: &mut Vec<DictionaryAudio>,
    target_id: Uuid,
    source_dialect: Dialect,
    profile: Option<&VoiceProfileV3>,
) {
    let stable_side = profile.is_some_and(|profile| profile.dubbing.is_some());
    for setting in profile
        .into_iter()
        .flat_map(|profile| &profile.voices)
        .filter(|setting| setting.enabled)
    {
        if stable_side
            && match source_dialect {
                Dialect::Uk => {
                    setting.accent_group() != Some(crate::speech::locale::AccentGroup::Uk)
                }
                Dialect::Us => {
                    setting.accent_group() != Some(crate::speech::locale::AccentGroup::Us)
                }
                Dialect::Common => false,
            }
        {
            continue;
        }
        if let (Some(asset_id), Some(locale)) = (setting.audio_asset_id, setting.locale) {
            let mut setting = setting.clone();
            if stable_side && setting.accent.is_none() {
                setting.accent = match locale.accent_group() {
                    crate::speech::locale::AccentGroup::Uk => {
                        Some(crate::speech::locale::VoiceAccent::Gb)
                    }
                    crate::speech::locale::AccentGroup::Us => {
                        Some(crate::speech::locale::VoiceAccent::Us)
                    }
                    _ => None,
                };
            }
            audio.push(DictionaryAudio {
                target_id,
                asset_id,
                locale: locale.as_str().into(),
                accent_group: setting
                    .accent_group()
                    .unwrap_or_else(|| locale.accent_group()),
                source_dialect,
                hd_flash: setting.voice_id.starts_with("azure-hd-flash-"),
                setting: Some(setting.clone()),
                default_recording: false,
            });
        }
    }
}

/// Preserve publication selection order; current catalog capability and asset readiness
/// may remove candidates but never replace them with live recommendations.
pub(crate) async fn playable_audio(
    tx: &mut Transaction<'_, Postgres>,
    audio: Vec<DictionaryAudio>,
) -> Result<Vec<DictionaryAudio>, AppError> {
    playable_audio_with_catalog(tx, audio, &mut None).await
}

async fn playable_audio_with_catalog(
    tx: &mut Transaction<'_, Postgres>,
    audio: Vec<DictionaryAudio>,
    catalog: &mut Option<Vec<sqlx::postgres::PgRow>>,
) -> Result<Vec<DictionaryAudio>, AppError> {
    use sqlx::Row;
    if audio.is_empty() {
        return Ok(audio);
    }
    let ids: Vec<_> = audio.iter().map(|item| item.asset_id).collect();
    let assets = sqlx::query("SELECT a.id,a.locale,g.state,g.resolved_content,g.source FROM lexicon.audio_assets a LEFT JOIN lexicon.audio_generations g ON g.asset_id=a.id WHERE a.id=ANY($1) AND a.reclamation_started_at IS NULL ORDER BY a.id FOR SHARE OF a")
        .bind(&ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let mut result = Vec::new();
    for mut item in audio {
        let Some(asset) = assets
            .iter()
            .find(|row| row.get::<Uuid, _>("id") == item.asset_id)
        else {
            continue;
        };
        if asset.get::<String, _>("locale") != item.locale {
            continue;
        }
        if let Some(setting) = &item.setting {
            if asset.get::<Option<String>, _>("state").as_deref() != Some("ready") {
                continue;
            }
            let catalog = match catalog {
                Some(catalog) => catalog,
                None => catalog.insert(crate::speech::dubbing::playback_catalog(tx).await?),
            };
            let Some(voice) = catalog
                .iter()
                .find(|row| row.get::<String, _>("alias") == setting.voice_id)
            else {
                continue;
            };
            let accent: String = voice.get("accent");
            item.accent_group = match accent.as_str() {
                "gb" => crate::speech::locale::AccentGroup::Uk,
                "us" => crate::speech::locale::AccentGroup::Us,
                _ => crate::speech::locale::AccentGroup::Other,
            };
            let content = serde_json::from_value(asset.get("resolved_content"))
                .map_err(AppError::internal)?;
            let source: serde_json::Value = asset.get("source");
            if !crate::speech::dubbing::setting_available(
                catalog,
                setting,
                &accent,
                &content,
                (source["kind"] == "phoneme").then_some(item.locale.as_str()),
            ) {
                continue;
            }
        } else if asset.get::<Option<String>, _>("state").is_some() {
            continue; // Generated assets cannot enter via the recording path.
        }
        result.push(item);
    }
    Ok(result)
}

#[cfg(test)]
mod recording_default_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explicit_side_sources_hide_paused_and_inactive_cached_audio_from_lookup_and_learning() {
        let uploaded = Uuid::now_v7();
        let generated = Uuid::now_v7();
        let target = Uuid::now_v7();
        let speech = |locale| json!({"content":{"version":2,"text":"far","annotations":[]},"voice_profile":{"voices":[{"voice_id":"voice","locale":locale,"enabled":true,"rate_percent":0,"audio_asset_id":generated}]}});
        let mut value = json!({"pos":[{"pos_id":Uuid::now_v7(),"pos":"noun","form_groups":[],"forms":[{"id":Uuid::now_v7(),"form_type":"base","regional_variants":{"mode":"common","common":{"id":Uuid::now_v7(),"dialect":"common","spelling":"far","origin":"manual","spelling_speech":speech("en-GB"),"pronunciations":[{"id":target,"dict_phonetic":"far","actual_pron":"far","style":"normal","synthesis":{"alphabet":"ipa","ipa":"","ups":"","uk":{"source":"none","ipa":"fɑː","ups":"F AA","ipa_speech":speech("en-GB")},"us":{"source":"upload","ipa":"fɑɹ","ups":"F AA R","ipa_speech":speech("en-US")}},"audio_assets":[{"id":uploaded,"locale":"en-US","gender":"female","content_type":"audio/mpeg","size_bytes":1,"original_name":"fixture.mp3","created_at":"2026-11-12T00:00:00Z"}]}]}}}]}]});
        let forms = serde_json::from_value(value.clone()).unwrap();
        let meanings = serde_json::from_value(json!({"pos":[],"sense_groups":[]})).unwrap();
        let native = published::PublishedContentV3 {
            forms,
            meanings,
            excluded_form_ids: Default::default(),
        };
        let audio = own_audio(&native);
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].target_id, target);
        assert_eq!(audio[0].asset_id, uploaded);
        assert_eq!(
            audio[0].accent_group,
            crate::speech::locale::AccentGroup::Us
        );

        let recording_path =
            "/pos/0/forms/0/regional_variants/common/pronunciations/0/audio_assets";
        value.pointer_mut(recording_path).unwrap()[0]["is_default"] = json!(false);
        let mut cached = value.pointer(recording_path).unwrap()[0].clone();
        cached["id"] = json!(Uuid::now_v7());
        cached["locale"] = json!("en-GB");
        cached["is_default"] = json!(true);
        value
            .pointer_mut(recording_path)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(cached);
        let cancelled = published::PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: serde_json::from_value(value.clone()).unwrap(),
            meanings: Default::default(),
        };
        assert!(
            own_audio(&cancelled).is_empty(),
            "cancelled US upload cannot play a GB cache or a synthesized alternative"
        );
        value.pointer_mut(recording_path).unwrap()[0]
            .as_object_mut()
            .unwrap()
            .remove("is_default");
        value["pos"][0]["forms"][0]["regional_variants"]["common"]["pronunciations"][0]["synthesis"]
            ["us"]["source"] = json!("ipa");
        let next = published::PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: serde_json::from_value(value).unwrap(),
            meanings: native.meanings,
        };
        let audio = own_audio(&next);
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].asset_id, generated);
        assert!(audio[0].setting.is_some());
    }

    #[test]
    fn split_text_pool_does_not_consume_the_other_sides_retained_audio() {
        let uk = Uuid::now_v7();
        let us = Uuid::now_v7();
        let profile = serde_json::from_value(json!({"voices":[
            {"voice_id":"sonia","locale":"en-GB","enabled":true,"rate_percent":0,"audio_asset_id":uk},
            {"voice_id":"wayne","locale":"en-SG","accent":"us","enabled":true,"rate_percent":0,"audio_asset_id":us}
        ],"dubbing":{"area":"grammar","uk":{"mode":"local"},"us":{"mode":"inherit"}}})).unwrap();
        for (dialect, expected) in [(Dialect::Uk, uk), (Dialect::Us, us)] {
            let mut audio = vec![];
            generated_audio(&mut audio, Uuid::now_v7(), dialect, Some(&profile));
            assert_eq!(audio.len(), 1);
            assert_eq!(audio[0].asset_id, expected);
            assert_eq!(audio[0].source_dialect, dialect);
        }
    }

    #[test]
    fn owned_audio_honors_pronunciation_selection_before_spelling_and_round_trip_clear() {
        let target = Uuid::now_v7();
        let spelling_id = Uuid::now_v7();
        let recording_id = Uuid::now_v7();
        let generated_uk = Uuid::now_v7();
        let generated_us = Uuid::now_v7();
        let setting = |locale, id| json!({"voice_id":"fixture","enabled":true,"locale":locale,"rate_percent":0,"audio_asset_id":id});
        let asset = |id| {
            json!({
                "id":id,"is_default":true,"locale":"en-GB","gender":"female",
                "content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,
                "original_name":"fixture.mp3","created_at":"2026-11-12T00:00:00Z"
            })
        };
        let mut forms = json!({"pos":[{"pos_id":Uuid::now_v7(),"pos":"noun","form_groups":[],"forms":[{
            "id":Uuid::now_v7(),"form_type":"base","regional_variants":{"mode":"common","common":{
                "id":Uuid::now_v7(),"dialect":"common","spelling":"word","origin":"manual",
                "spelling_speech":{"content":{"version":2,"text":"word","annotations":[]},"voice_profile":{"voices":[setting("en-GB",generated_uk),setting("en-US",generated_us)]},"audio_assets":[asset(spelling_id)]},
                "pronunciations":[{"id":target,"dict_phonetic":"test","actual_pron":"test","style":"normal",
                    "synthesis":{"alphabet":"ipa","use_spelling":true,"ipa":"","ups":""},"voice_profile":{"voices":[setting("en-GB",Uuid::now_v7())]},"audio_assets":[asset(recording_id)]}]
            }}
        }]}]});
        let selected = |forms: &serde_json::Value| {
            let forms: crate::lexicon::dto::DraftFormsStepContentV3 =
                serde_json::from_value(forms.clone()).unwrap();
            // Explicit false survives the DTO round trip without becoming a legacy fallback.
            let forms = serde_json::from_value(serde_json::to_value(forms).unwrap()).unwrap();
            own_audio(&published::PublishedContentV3 {
                excluded_form_ids: Default::default(),
                forms,
                meanings: Default::default(),
            })
            .into_iter()
            .find(|item| item.target_id == target)
            .map(|item| item.asset_id)
        };
        let native = published::PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: serde_json::from_value(forms.clone()).unwrap(),
            meanings: Default::default(),
        };
        let pool = own_audio(&native);
        assert_eq!(
            pool.iter()
                .filter(|item| item.target_id == target
                    && item.accent_group == crate::speech::locale::AccentGroup::Uk)
                .map(|item| item.asset_id)
                .collect::<Vec<_>>(),
            vec![recording_id]
        );
        assert_eq!(
            pool.iter()
                .filter(|item| item.target_id == target
                    && item.accent_group == crate::speech::locale::AccentGroup::Us)
                .map(|item| item.asset_id)
                .collect::<Vec<_>>(),
            vec![generated_us]
        );
        assert_eq!(selected(&forms), Some(recording_id));
        forms["pos"][0]["forms"][0]["regional_variants"]["common"]["pronunciations"][0]["audio_assets"]
            [0]["is_default"] = json!(false);
        assert_eq!(selected(&forms), Some(spelling_id));

        let dedicated = Uuid::now_v7();
        let sibling_id = Uuid::now_v7();
        let rows = forms
            .pointer_mut("/pos/0/forms/0/regional_variants/common/pronunciations")
            .unwrap()
            .as_array_mut()
            .unwrap();
        rows[0]["synthesis"]["uk"] = json!({
            "source":"spelling", "ipa":"", "ups":"",
            "spelling_speech": {
                "content":{"version":2,"text":"word","annotations":[]},
                "voice_profile":{"voices":[setting("en-GB",dedicated)]}
            }
        });
        let mut sibling = rows[0].clone();
        sibling["id"] = json!(sibling_id);
        sibling["synthesis"]["uk"]
            .as_object_mut()
            .unwrap()
            .remove("spelling_speech");
        rows.push(sibling);
        let native = published::PublishedContentV3 {
            excluded_form_ids: Default::default(),
            forms: serde_json::from_value(forms.clone()).unwrap(),
            meanings: Default::default(),
        };
        let audio = own_audio(&native);
        assert!(
            audio
                .iter()
                .any(|item| item.target_id == target && item.asset_id == dedicated)
        );
        assert!(
            audio
                .iter()
                .any(|item| item.target_id == sibling_id && item.asset_id == spelling_id)
        );
        let shared_us = Uuid::now_v7();
        let row_us = Uuid::now_v7();
        let variant = forms
            .pointer_mut("/pos/0/forms/0/regional_variants/common")
            .unwrap();
        let unmarked_us = |asset_id| {
            let mut recording = asset(asset_id);
            recording["locale"] = json!("en-US");
            recording.as_object_mut().unwrap().remove("is_default");
            recording
        };
        variant["spelling_speech"]["voice_profile"]["voices"] = json!([]);
        variant["spelling_speech"]["audio_assets"] = json!([unmarked_us(shared_us)]);
        variant["pronunciations"][0]["audio_assets"] = json!([unmarked_us(row_us)]);
        let us_asset = |forms: &serde_json::Value| {
            own_audio(&published::PublishedContentV3 {
                excluded_form_ids: Default::default(),
                forms: serde_json::from_value(forms.clone()).unwrap(),
                meanings: Default::default(),
            })
            .into_iter()
            .find(|item| {
                item.target_id == target
                    && item.accent_group == crate::speech::locale::AccentGroup::Us
            })
            .map(|item| item.asset_id)
        };
        assert_eq!(us_asset(&forms), Some(shared_us));
        forms
            .pointer_mut("/pos/0/forms/0/regional_variants/common/spelling_speech/audio_assets/0")
            .unwrap()["is_default"] = json!(false);
        assert_eq!(us_asset(&forms), Some(row_us));
    }

    #[test]
    fn active_spelling_recording_default_precedes_legacy_pronunciation_default() {
        let target = Uuid::now_v7();
        let spelling: crate::lexicon::audio_assets::dto::AudioAsset =
            serde_json::from_value(json!({
                "id":Uuid::now_v7(),"is_default":true,"locale":"en-GB","gender":"female",
                "content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,
                "original_name":"spelling.mp3","created_at":"2026-11-10T00:00:00Z"
            }))
            .unwrap();
        let legacy = crate::lexicon::audio_assets::dto::AudioAsset {
            id: Uuid::now_v7(),
            original_name: "legacy.mp3".into(),
            ..spelling.clone()
        };
        let mut audio = vec![];
        uploaded_audio(
            &mut audio,
            target,
            Dialect::Common,
            std::slice::from_ref(&spelling),
        );
        uploaded_audio(
            &mut audio,
            target,
            Dialect::Common,
            std::slice::from_ref(&legacy),
        );
        assert_eq!(audio[0].asset_id, spelling.id);
        assert_eq!(audio[1].asset_id, legacy.id);
    }

    #[test]
    fn dictionary_recording_default_precedes_only_its_own_target_and_accent() {
        let target = Uuid::now_v7();
        let uk = Uuid::now_v7();
        let us = Uuid::now_v7();
        let profile = serde_json::from_value(json!({"voices":[
            {"voice_id":"sonia","enabled":true,"rate_percent":0,"locale":"en-GB","audio_asset_id":uk},
            {"voice_id":"jenny","enabled":true,"rate_percent":0,"locale":"en-US","audio_asset_id":us}
        ]})).unwrap();
        let mut audio = vec![];
        generated_audio(&mut audio, target, Dialect::Common, Some(&profile));
        let recording = serde_json::from_value(json!({
            "id":Uuid::now_v7(),"is_default":true,"locale":"en-GB","gender":"female",
            "content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,
            "original_name":"fixture.mp3","created_at":"2026-11-10T00:00:00Z"
        }))
        .unwrap();
        uploaded_audio(&mut audio, target, Dialect::Common, &[recording]);
        assert_ne!(audio[0].asset_id, uk);
        assert_eq!(
            audio[0].accent_group,
            crate::speech::locale::AccentGroup::Uk
        );
        assert_eq!(audio[1].asset_id, uk);
        assert_eq!(audio[2].asset_id, us);
    }
}
