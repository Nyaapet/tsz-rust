use std::time::Duration;

use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, Url, header};
use serde::Deserialize;
use unicode_general_category::{GeneralCategory, get_general_category};

use super::config::{SpeechConfigError, valid_region};
use crate::{
    error::{AppError, ErrorCode},
    platform::text::key_v1,
};

const WAV_HEADER_BYTES: usize = 44;
const SAMPLE_RATE: usize = 16_000;
const PCM_BYTES_PER_SECOND: usize = SAMPLE_RATE * 2;
pub const MAX_WAV_BYTES: usize = WAV_HEADER_BYTES + 6 * PCM_BYTES_PER_SECOND;
/// Persisted with each assessment attempt. Bump when changing the assessment decision.
pub const ASSESSMENT_VERSION: &str = "azure_word_phrase_follow_along_v3";
const FRAME_BYTES: usize = PCM_BYTES_PER_SECOND / 100;
const PRE_ROLL_FRAMES: usize = 18;
// 10 ms of PCM at approximately -50 dBFS RMS.
const QUIET_FRAME_ENERGY: i64 = (FRAME_BYTES / 2) as i64 * 104 * 104;

const AUDIO_CONTENT_TYPE: &str = "audio/wav; codecs=audio/pcm; samplerate=16000";
const SUBSCRIPTION_KEY: &str = "ocp-apim-subscription-key";
const ASSESSMENT_HEADER: &str = "pronunciation-assessment";
const MAX_AZURE_RESPONSE_BYTES: usize = 256 * 1024;
// Ignore only extreme ASR uncertainty. This is neither a grade nor a fallback trigger.
const MIN_WORD_RECOGNITION_CONFIDENCE: f64 = 0.10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssessmentOutcome {
    Confirmed,
    Uncertain,
    NoSpeech,
}

impl AssessmentOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Uncertain => "uncertain",
            Self::NoSpeech => "no_speech",
        }
    }
}

/// Checks the canonical PCM WAV emitted by the Web recorder.
pub fn validate_wav(wav: &[u8]) -> Result<(), AppError> {
    let valid = (WAV_HEADER_BYTES + 2..=MAX_WAV_BYTES).contains(&wav.len())
        && wav.len().is_multiple_of(2)
        && wav[..4] == *b"RIFF"
        && wav[4..8] == ((wav.len() - 8) as u32).to_le_bytes()
        && wav[8..16] == *b"WAVEfmt "
        && wav[16..20] == 16_u32.to_le_bytes()
        && wav[20..22] == 1_u16.to_le_bytes()
        && wav[22..24] == 1_u16.to_le_bytes()
        && wav[24..28] == (SAMPLE_RATE as u32).to_le_bytes()
        && wav[28..32] == (PCM_BYTES_PER_SECOND as u32).to_le_bytes()
        && wav[32..34] == 2_u16.to_le_bytes()
        && wav[34..36] == 16_u16.to_le_bytes()
        && wav[36..40] == *b"data"
        && wav[40..44] == ((wav.len() - WAV_HEADER_BYTES) as u32).to_le_bytes();
    if valid {
        Ok(())
    } else {
        Err(AppError::bad_request(
            ErrorCode::InvalidRequestBody,
            "录音必须是 6 秒内的 16 kHz 单声道 PCM WAV",
        ))
    }
}

pub struct FollowAlongSpeech {
    client: Client,
    endpoint: Url,
    key: header::HeaderValue,
    max_response_bytes: usize,
}

impl FollowAlongSpeech {
    pub(super) fn new(
        region: &str,
        key: &str,
        connect_timeout: Duration,
        request_timeout: Duration,
        max_response_bytes: usize,
    ) -> Result<Self, SpeechConfigError> {
        if !valid_region(region) {
            return Err(SpeechConfigError::InvalidClient);
        }
        let endpoint = Url::parse(&format!(
            "https://{region}.stt.speech.microsoft.com/speech/recognition/conversation/cognitiveservices/v1"
        ))
        .map_err(|_| SpeechConfigError::InvalidClient)?;
        let mut key =
            header::HeaderValue::from_str(key).map_err(|_| SpeechConfigError::InvalidClient)?;
        key.set_sensitive(true);
        let client = Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| SpeechConfigError::InvalidClient)?;
        Ok(Self {
            client,
            endpoint,
            key,
            max_response_bytes: max_response_bytes.min(MAX_AZURE_RESPONSE_BYTES),
        })
    }

    pub async fn assess(
        &self,
        wav: Bytes,
        word: &str,
        locale: &str,
    ) -> Result<AssessmentOutcome, AppError> {
        validate_wav(&wav)?;
        if !matches!(locale, "en-US" | "en-GB") {
            return Err(AppError::bad_request(
                ErrorCode::UnsupportedLanguage,
                "跟读支持美式英语和英式英语",
            ));
        }

        let pcm = &wav[WAV_HEADER_BYTES..];
        if pcm.len() < FRAME_BYTES || pcm.iter().all(|byte| *byte == 0) {
            return Ok(AssessmentOutcome::NoSpeech);
        }
        let wav = trim_leading_quiet(wav);
        let mut endpoint = self.endpoint.clone();
        endpoint
            .query_pairs_mut()
            .append_pair("language", locale)
            .append_pair("format", "detailed");

        let settings = serde_json::json!({
            "ReferenceText": word,
            "GradingSystem": "HundredMark",
            "Granularity": "Phoneme",
            "Dimension": "Comprehensive",
            "EnableMiscue": "True",
            "PhonemeAlphabet": "IPA"
        });
        let reference = STANDARD.encode(settings.to_string());
        let (plain, scored) = tokio::try_join!(
            self.request(endpoint.clone(), wav.clone(), None),
            self.request(endpoint, wav, Some(reference))
        )?;
        Ok(decide(word, &plain, &scored))
    }

    /// Transcribe without supplying the expected sentence to the provider.
    pub(crate) async fn dictation_matches(
        &self,
        wav: Bytes,
        sentence: &str,
        locale: &str,
    ) -> Result<bool, AppError> {
        validate_wav(&wav)?;
        if !matches!(locale, "en-US" | "en-GB") {
            return Err(AppError::bad_request(
                ErrorCode::UnsupportedLanguage,
                "听写验音支持美式英语和英式英语",
            ));
        }
        let mut endpoint = self.endpoint.clone();
        endpoint
            .query_pairs_mut()
            .append_pair("language", locale)
            .append_pair("format", "detailed");
        let result = self.request(endpoint, wav, None).await?;
        Ok(dictation_transcript_matches(sentence, &result))
    }

    #[doc(hidden)]
    pub fn dictation_fixture(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        let mut recognizer = Self::new(
            "eastasia",
            "fixture",
            Duration::from_secs(2),
            Duration::from_secs(3),
            MAX_AZURE_RESPONSE_BYTES,
        )
        .expect("fixture config");
        recognizer.endpoint =
            Url::parse(&format!("http://{address}/speech")).expect("fixture endpoint");
        recognizer
    }

    async fn request(
        &self,
        endpoint: Url,
        wav: Bytes,
        reference: Option<String>,
    ) -> Result<AzureResult, AppError> {
        let mut request = self
            .client
            .post(endpoint)
            .header(SUBSCRIPTION_KEY, &self.key)
            .header(header::CONTENT_TYPE, AUDIO_CONTENT_TYPE)
            .header(header::ACCEPT, "application/json")
            .body(wav);
        if let Some(reference) = reference {
            request = request.header(ASSESSMENT_HEADER, reference);
        }
        let mut response = request.send().await.map_err(|_| provider_unavailable())?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|len| len > self.max_response_bytes as u64)
        {
            return Err(provider_unavailable());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| provider_unavailable())? {
            if body.len().saturating_add(chunk.len()) > self.max_response_bytes {
                return Err(provider_unavailable());
            }
            body.extend_from_slice(&chunk);
        }
        let result: AzureResult =
            serde_json::from_slice(&body).map_err(|_| provider_unavailable())?;
        if result.recognition_status == RecognitionStatus::Error {
            return Err(provider_unavailable());
        }
        Ok(result)
    }
}

fn provider_unavailable() -> AppError {
    AppError::unavailable(
        ErrorCode::SpeechProviderUnavailable,
        "语音评测暂不可用，请重试",
    )
}

fn trim_leading_quiet(wav: Bytes) -> Bytes {
    let (frames, _) = wav[WAV_HEADER_BYTES..].as_chunks::<FRAME_BYTES>();
    let trim_bytes = frames
        .iter()
        .position(|frame| {
            let (samples, _) = frame.as_chunks::<2>();
            let energy: i64 = samples
                .iter()
                .map(|sample| i64::from(i16::from_le_bytes(*sample)).pow(2))
                .sum();
            energy >= QUIET_FRAME_ENERGY
        })
        .map_or(0, |frame| {
            frame.saturating_sub(PRE_ROLL_FRAMES) * FRAME_BYTES
        });

    if trim_bytes == 0 {
        return wav;
    }

    let mut prepared = Vec::with_capacity(wav.len() - trim_bytes);
    prepared.extend_from_slice(&wav[..WAV_HEADER_BYTES]);
    prepared.extend_from_slice(&wav[WAV_HEADER_BYTES + trim_bytes..]);
    let riff_bytes = (prepared.len() - 8) as u32;
    let data_bytes = (prepared.len() - WAV_HEADER_BYTES) as u32;
    prepared[4..8].copy_from_slice(&riff_bytes.to_le_bytes());
    prepared[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    prepared.into()
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
enum RecognitionStatus {
    Success,
    NoMatch,
    InitialSilenceTimeout,
    BabbleTimeout,
    Error,
}

impl RecognitionStatus {
    fn no_speech(self) -> bool {
        matches!(self, Self::InitialSilenceTimeout | Self::BabbleTimeout)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AzureResult {
    recognition_status: RecognitionStatus,
    display_text: Option<String>,
    #[serde(rename = "NBest", default)]
    nbest: Vec<Hypothesis>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Hypothesis {
    lexical: Option<String>,
    display: Option<String>,
    confidence: Option<f64>,
    #[serde(default)]
    words: Vec<WordEvidence>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WordEvidence {
    word: Option<String>,
    pronunciation_assessment: Option<WordAssessment>,
    error_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WordAssessment {
    error_type: Option<String>,
}

impl AzureResult {
    fn recognized_word(&self) -> Option<String> {
        if self.recognition_status != RecognitionStatus::Success {
            return None;
        }
        let best = self.nbest.first();
        let transcript = [
            best.and_then(|best| best.lexical.as_deref()),
            self.display_text.as_deref(),
            best.and_then(|best| best.display.as_deref()),
        ]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())?;
        Some(normalize_word(transcript))
    }
}

pub(crate) fn dictation_supported_text(text: &str) -> bool {
    key_v1(text).chars().all(|c| {
        c.is_alphanumeric()
            || c.is_whitespace()
            || matches!(
                c,
                '.' | ','
                    | '?'
                    | '!'
                    | ':'
                    | ';'
                    | '\''
                    | '-'
                    | '"'
                    | '“'
                    | '”'
                    | '('
                    | ')'
                    | '['
                    | ']'
            )
    })
}

pub(crate) fn dictation_tokens(text: &str) -> Vec<String> {
    key_v1(text)
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '-'))
        .map(|token| token.trim_matches(['\'', '-']))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn dictation_transcript_matches(sentence: &str, result: &AzureResult) -> bool {
    let expected = dictation_tokens(sentence);
    result.recognition_status == RecognitionStatus::Success
        && dictation_supported_text(sentence)
        && !expected.is_empty()
        && result.nbest.first().is_some_and(|best| {
            best.confidence.is_some_and(|n| (0.85..=1.0).contains(&n))
                && best.lexical.as_deref().is_some_and(|text| {
                    dictation_supported_text(text) && dictation_tokens(text) == expected
                })
        })
}

fn normalize_word(value: &str) -> String {
    use GeneralCategory::*;
    let normalized = key_v1(value);
    let word = normalized.trim_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                get_general_category(character),
                ConnectorPunctuation
                    | DashPunctuation
                    | ClosePunctuation
                    | FinalPunctuation
                    | InitialPunctuation
                    | OtherPunctuation
                    | OpenPunctuation
            )
    });
    match word {
        "centre" => "center".to_owned(),
        _ => word.to_owned(),
    }
}

fn normalize_words(value: &str) -> Vec<String> {
    value
        .split_whitespace()
        .map(normalize_word)
        .filter(|word| !word.is_empty())
        .collect()
}

fn decide(word: &str, plain: &AzureResult, scored: &AzureResult) -> AssessmentOutcome {
    if plain.recognition_status.no_speech() && scored.recognition_status.no_speech() {
        return AssessmentOutcome::NoSpeech;
    }
    let target = normalize_words(word);
    let plain_confidence = plain.nbest.first().and_then(|best| best.confidence);
    if target.is_empty()
        || !plain_confidence
            .is_some_and(|confidence| (MIN_WORD_RECOGNITION_CONFIDENCE..=1.0).contains(&confidence))
        || plain
            .recognized_word()
            .is_none_or(|value| normalize_words(&value) != target)
        || scored
            .recognized_word()
            .is_none_or(|value| normalize_words(&value) != target)
    {
        return AssessmentOutcome::Uncertain;
    }
    let Some(best) = scored.nbest.first() else {
        return AssessmentOutcome::Uncertain;
    };
    let valid_word = |entry: &WordEvidence, expected: &str| {
        let error_type = entry
            .pronunciation_assessment
            .as_ref()
            .and_then(|assessment| assessment.error_type.as_deref())
            .or(entry.error_type.as_deref());
        matches!(error_type, Some("None" | "Mispronunciation"))
            && entry
                .word
                .as_deref()
                .is_some_and(|word| normalize_word(word) == expected)
    };
    let has_target_evidence = if target.len() == 1 {
        best.words.iter().any(|entry| valid_word(entry, &target[0]))
    } else {
        best.words.len() == target.len()
            && best
                .words
                .iter()
                .zip(&target)
                .all(|(entry, expected)| valid_word(entry, expected))
    };
    if has_target_evidence {
        AssessmentOutcome::Confirmed
    } else {
        AssessmentOutcome::Uncertain
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use axum::{
        Router,
        body::Body,
        extract::{RawQuery, State},
        http::{HeaderMap, StatusCode, header},
        response::IntoResponse,
        routing::post,
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    use tokio::{net::TcpListener, sync::Barrier, task::JoinHandle};

    use super::*;

    fn recording(mut samples: impl ExactSizeIterator<Item = i16>) -> Bytes {
        let pcm_bytes = u32::try_from(samples.len() * 2).unwrap();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + pcm_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&32_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&pcm_bytes.to_le_bytes());
        for sample in &mut samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav.into()
    }

    #[test]
    fn accepts_exactly_six_seconds_but_rejects_oversize_and_inconsistent_headers() {
        let six_seconds = recording(std::iter::repeat_n(1_000, 96_000));
        assert!(validate_wav(&six_seconds).is_ok());
        let oversize = recording(std::iter::repeat_n(1_000, 96_001));
        assert!(validate_wav(&oversize).is_err());
        let empty = recording(std::iter::empty());
        assert!(validate_wav(&empty).is_err());

        let wav = recording(std::iter::repeat_n(1_000, 160));
        assert!(validate_wav(&wav[..wav.len() - 1]).is_err());
        for (offset, replacement) in [
            (4, 0),
            (20, 3),
            (22, 2),
            (24, 0),
            (29, 0),
            (32, 4),
            (34, 24),
            (40, 0),
        ] {
            let mut malformed = wav.to_vec();
            malformed[offset] = replacement;
            assert!(validate_wav(&malformed).is_err(), "byte {offset}");
        }
    }

    fn plain_result(lexical: &str) -> Value {
        json!({
            "RecognitionStatus": "Success",
            "NBest": [{"Lexical": lexical, "Confidence": 0.94}]
        })
    }

    fn scored_result(word_evidence: Value) -> Value {
        json!({
            "RecognitionStatus": "Success",
            "NBest": [{
                "Lexical": "center",
                "AccuracyScore": 51,
                "Words": word_evidence
            }]
        })
    }

    fn outcome(plain: Value, scored: Value) -> AssessmentOutcome {
        decide(
            "center",
            &serde_json::from_value(plain).unwrap(),
            &serde_json::from_value(scored).unwrap(),
        )
    }

    fn phrase_outcome(plain: &str, assessed: &str, words: Value) -> AssessmentOutcome {
        let plain =
            json!({"RecognitionStatus":"Success","NBest":[{"Lexical":plain,"Confidence":0.94}]});
        let scored =
            json!({"RecognitionStatus":"Success","NBest":[{"Lexical":assessed,"Words":words}]});
        decide(
            "seed coat",
            &serde_json::from_value(plain).unwrap(),
            &serde_json::from_value(scored).unwrap(),
        )
    }

    #[test]
    fn confirms_a_phrase_only_when_both_transcripts_and_each_word_agree() {
        let words = json!([
            {"Word":"seed","PronunciationAssessment":{"ErrorType":"None"}},
            {"Word":"coat","PronunciationAssessment":{"ErrorType":"Mispronunciation"}}
        ]);
        assert_eq!(
            phrase_outcome("seed coat", "seed coat", words.clone()),
            AssessmentOutcome::Confirmed
        );
        assert_eq!(
            phrase_outcome("seed", "seed coat", words.clone()),
            AssessmentOutcome::Uncertain
        );
        assert_eq!(
            phrase_outcome("seed coat", "seed", words.clone()),
            AssessmentOutcome::Uncertain
        );
        assert_eq!(
            phrase_outcome(
                "seed coat",
                "seed coat",
                json!([{"Word":"seed","ErrorType":"None"}])
            ),
            AssessmentOutcome::Uncertain
        );
        assert_eq!(
            phrase_outcome(
                "seed coat",
                "seed coat",
                json!([{"Word":"coat","ErrorType":"None"},{"Word":"seed","ErrorType":"None"}])
            ),
            AssessmentOutcome::Uncertain
        );
        assert_eq!(
            phrase_outcome(
                "seed coat",
                "seed coat",
                json!([{"Word":"seed","ErrorType":"None"},{"Word":"coat","ErrorType":"Omission"}])
            ),
            AssessmentOutcome::Uncertain
        );
        assert_eq!(
            phrase_outcome(
                "seed coat",
                "seed coat",
                json!([{"Word":"seed","ErrorType":"None"},{"Word":"coat","ErrorType":"None"},{"Word":"extra","ErrorType":"Insertion"}])
            ),
            AssessmentOutcome::Uncertain
        );
    }

    #[test]
    fn confirms_agreed_spelling_variant() {
        let scored = scored_result(json!([{
            "Word": "center",
            "AccuracyScore": 51,
            "ErrorType": "Mispronunciation"
        }]));
        assert_eq!(
            outcome(plain_result("「Centre.」"), scored),
            AssessmentOutcome::Confirmed,
        );
    }

    #[test]
    fn pronunciation_scores_do_not_affect_word_confirmation() {
        let words = json!([{"Word": "center", "ErrorType": "Mispronunciation"}]);
        let scored = json!({
            "RecognitionStatus": "Success",
            "NBest": [{"Lexical": "center", "Words": words}]
        });
        assert_eq!(
            outcome(plain_result("center"), scored.clone()),
            AssessmentOutcome::Confirmed,
            "scores are optional"
        );

        for score in [json!(0), json!(100), json!(101), json!("unavailable")] {
            let mut scored = scored.clone();
            scored["NBest"][0]["AccuracyScore"] = score.clone();
            scored["NBest"][0]["PronunciationAssessment"] =
                json!({"AccuracyScore": score.clone(), "PronScore": score.clone()});
            scored["NBest"][0]["Words"][0]["PronunciationAssessment"] =
                json!({"AccuracyScore": score.clone(), "ErrorType": "Mispronunciation"});
            assert_eq!(
                outcome(plain_result("center"), scored),
                AssessmentOutcome::Confirmed,
                "ignored pronunciation score: {score}"
            );
        }

        let mut scored = scored;
        scored["NBest"][0]["Words"][0]["PronunciationAssessment"] = json!({"AccuracyScore": 51});
        assert_eq!(
            outcome(plain_result("center"), scored),
            AssessmentOutcome::Confirmed,
            "a nested score does not override flat word evidence"
        );
    }

    #[test]
    fn transcription_below_point_ten_is_unconfirmed_even_if_reference_agrees() {
        let mut plain = plain_result("center");
        let scored = scored_result(json!([{
            "Word": "center", "AccuracyScore": 98, "ErrorType": "None"
        }]));
        plain["NBest"][0]["Confidence"] = json!(0.099_794);
        assert_eq!(
            outcome(plain.clone(), scored.clone()),
            AssessmentOutcome::Uncertain
        );
        plain["NBest"][0]["Confidence"] = json!(0.10);
        assert_eq!(outcome(plain, scored), AssessmentOutcome::Confirmed);
    }

    #[test]
    fn disagreed_and_agreed_wrong_transcripts_cannot_confirm() {
        let mut scored = scored_result(json!([{
            "Word": "center",
            "AccuracyScore": 95,
            "ErrorType": "None"
        }]));
        assert_eq!(
            outcome(plain_result("sender"), scored.clone()),
            AssessmentOutcome::Uncertain,
        );
        scored["NBest"][0]["Lexical"] = json!("sender");
        assert_eq!(
            outcome(plain_result("sender"), scored),
            AssessmentOutcome::Uncertain,
        );
    }

    #[test]
    fn missing_invalid_or_nonmatching_word_evidence_cannot_confirm() {
        for words in [
            json!([]),
            json!([{"Word": "center", "AccuracyScore": 100}]),
            json!([{"Word": "center", "AccuracyScore": 100, "ErrorType": "Insertion"}]),
            json!([{"Word": "center", "AccuracyScore": 94, "ErrorType": "Omission"}]),
            json!([{"Word": "sender", "AccuracyScore": 94, "ErrorType": "None"}]),
        ] {
            assert_eq!(
                outcome(plain_result("center"), scored_result(words)),
                AssessmentOutcome::Uncertain,
            );
        }
    }

    #[test]
    fn distinguishes_both_routes_detecting_silence_from_disagreement_or_unmatched_speech() {
        let silence = json!({"RecognitionStatus": "InitialSilenceTimeout"});
        let no_match = json!({"RecognitionStatus": "NoMatch"});
        assert_eq!(
            outcome(silence.clone(), silence.clone()),
            AssessmentOutcome::NoSpeech,
        );
        assert_eq!(
            outcome(silence, no_match.clone()),
            AssessmentOutcome::Uncertain
        );
        assert_eq!(
            outcome(no_match.clone(), no_match),
            AssessmentOutcome::Uncertain
        );
    }

    async fn local_provider(
        router: Router,
        max_response_bytes: usize,
    ) -> (FollowAlongSpeech, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = FollowAlongSpeech::new(
            "eastasia",
            "test-key",
            Duration::from_secs(2),
            Duration::from_secs(2),
            max_response_bytes,
        )
        .unwrap();
        provider.endpoint =
            Url::parse(&format!("http://{}/speech", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (provider, server)
    }

    #[tokio::test]
    async fn sends_both_routes_concurrently_with_the_same_trimmed_wav_and_only_one_reference() {
        let wav = recording((0..16_000).map(|index| {
            if (5_280..6_880).contains(&index) {
                1_100
            } else {
                0
            }
        }));
        let expected = recording((0..13_600).map(|index| {
            if (2_880..4_480).contains(&index) {
                1_100
            } else {
                0
            }
        }));
        let router = Router::new().route("/speech", post(
            |State((barrier, expected)): State<(Arc<Barrier>, Bytes)>, RawQuery(query): RawQuery, headers: HeaderMap, bytes: Bytes| async move {
                assert_eq!(bytes, expected);
                assert_eq!(query.as_deref(), Some("language=en-GB&format=detailed"));
                assert_eq!(headers[header::CONTENT_TYPE], "audio/wav; codecs=audio/pcm; samplerate=16000");
                assert_eq!(headers["ocp-apim-subscription-key"], "test-key");
                barrier.wait().await;
                if let Some(assessment) = headers.get("pronunciation-assessment") {
                    let decoded = STANDARD.decode(assessment.as_bytes()).unwrap();
                    let settings: Value = serde_json::from_slice(&decoded).unwrap();
                    assert_eq!(settings["ReferenceText"], "centre");
                    axum::Json(scored_result(json!([{
                        "Word": "centre",
                        "PronunciationAssessment": {"AccuracyScore": 87, "ErrorType": "None"}
                    }])))
                } else {
                    axum::Json(plain_result("center"))
                }
            }
        )).with_state((Arc::new(Barrier::new(2)), expected));
        let (provider, server) = local_provider(router, 1024).await;
        assert_eq!(
            provider.assess(wav, "centre", "en-GB").await.unwrap(),
            AssessmentOutcome::Confirmed
        );
        server.abort();
    }

    #[tokio::test]
    async fn silent_or_subframe_recording_needs_no_upstream_request() {
        let router = Router::new().route("/speech", post(|| async { StatusCode::BAD_GATEWAY }));
        let (provider, server) = local_provider(router, 1024).await;
        for wav in [
            recording(std::iter::repeat_n(0, 16_000)),
            recording(std::iter::repeat_n(2_000, 159)),
        ] {
            assert_eq!(
                provider.assess(wav, "center", "en-US").await.unwrap(),
                AssessmentOutcome::NoSpeech
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn provider_error_or_oversize_stream_is_retryable_even_when_the_other_route_succeeds() {
        for invalid_body in [Some("Error"), None] {
            let router = Router::new().route(
                "/speech",
                post(move |headers: HeaderMap| async move {
                    if !headers.contains_key("pronunciation-assessment") {
                        return axum::Json(plain_result("center")).into_response();
                    }
                    if let Some(status) = invalid_body {
                        return axum::Json(json!({"RecognitionStatus": status})).into_response();
                    }
                    Body::from_stream(futures_util::stream::iter([
                        Ok::<_, std::io::Error>(Bytes::from(vec![b' '; 1024])),
                        Ok(Bytes::from_static(
                            br#"{"RecognitionStatus":"InitialSilenceTimeout"}"#,
                        )),
                    ]))
                    .into_response()
                }),
            );
            let (provider, server) = local_provider(router, 1024).await;
            let error = provider
                .assess(
                    recording(std::iter::repeat_n(2_000, 1600)),
                    "center",
                    "en-US",
                )
                .await
                .unwrap_err();
            assert_eq!(error.status_code(), StatusCode::SERVICE_UNAVAILABLE);
            server.abort();
        }
    }
}

#[cfg(test)]
mod dictation_policy_tests {
    use super::*;

    fn result(transcript: &str, confidence: f64) -> AzureResult {
        serde_json::from_value(serde_json::json!({
            "RecognitionStatus": "Success",
            "NBest": [{"Lexical": transcript, "Confidence": confidence}]
        }))
        .unwrap()
    }

    #[test]
    fn dictation_requires_high_confidence_and_the_entire_exact_sentence() {
        assert!(dictation_transcript_matches(
            "We’re at the centre!",
            &result("we're at the centre", 0.90)
        ));
        assert!(!dictation_transcript_matches(
            "Use C++ today.",
            &result("use c today", 0.99)
        ));
        for (text, confidence) in [
            ("we're at the center", 0.99),
            ("we're at centre", 0.99),
            ("we're now at the centre", 0.99),
            ("we're at the centre", 0.84),
            ("were at the centre", 0.99),
        ] {
            assert!(!dictation_transcript_matches(
                "We’re at the centre!",
                &result(text, confidence)
            ));
        }
    }
}
