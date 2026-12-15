use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderValue, Request, Response, StatusCode},
    routing::post,
};

use crate::lexicon::dto::{
    RichTextAnnotation, RichTextEmphasisLevel, RichTextHighlightColor, RichTextPhonemeAlphabet,
    RichTextV2,
};

use super::*;

fn voice() -> Voice {
    Voice::new(
        "azure",
        "en-US-JennyNeural",
        "en-US",
        ["cheerful".to_owned()],
    )
    .unwrap()
}

fn request(content: RichTextV2) -> SynthesisRequest {
    let voice = voice();
    let options = SpeechOptions::new(&voice, Some("cheerful".to_owned()), 10, -2, 100).unwrap();
    SynthesisRequest::new(voice, options, content).unwrap()
}

fn plain(text: &str) -> RichTextV2 {
    RichTextV2 {
        version: 2,
        text: text.to_owned(),
        annotations: Vec::new(),
    }
}

#[test]
fn grammar_skips_round_parentheses_without_losing_words_or_speech_marks() {
    let original = request(plain("(be) superior to…"));
    let grammar = original.clone().with_grammar(true);
    assert!(
        build_ssml(&original)
            .unwrap()
            .contains(">(be) superior to…<")
    );
    assert!(build_ssml(&grammar).unwrap().contains(">be superior to…<"));
    assert_eq!(grammar.content().text, "(be) superior to…");
    assert_ne!(original.fingerprint(), grammar.fingerprint());

    let mut annotated = plain("（be） [superior]");
    annotated.annotations = vec![
        RichTextAnnotation::Phoneme {
            start: 0,
            end: 4,
            alphabet: RichTextPhonemeAlphabet::Ipa,
            phoneme: "biː".into(),
        },
        RichTextAnnotation::Pause {
            at: 5,
            duration_ms: 250,
        },
    ];
    assert!(
        build_ssml(&request(annotated).with_grammar(true))
            .unwrap()
            .contains(r#">be</phoneme> <break time="250ms"/>[superior]"#)
    );

    let plain = request(plain("be superior to…"));
    assert_eq!(
        plain.fingerprint(),
        plain.clone().with_grammar(true).fingerprint()
    );
}

#[test]
fn final_effect_hash_ignores_teaching_marks_and_tracks_provider_version_and_sound() {
    let baseline = request(plain("hello"));
    let mut content = plain("hello");
    content
        .annotations
        .push(RichTextAnnotation::Italic { start: 0, end: 5 });
    let decorated = request(content);
    let hash = generated::effect_hash(&baseline, "v1").unwrap();
    assert_eq!(hash, generated::effect_hash(&decorated, "v1").unwrap());
    assert_ne!(hash, generated::effect_hash(&baseline, "v2").unwrap());
    let changed = SynthesisRequest::new(
        voice(),
        SpeechOptions::new(&voice(), Some("cheerful".into()), -27, -2, 100).unwrap(),
        plain("hello"),
    )
    .unwrap();
    assert_ne!(hash, generated::effect_hash(&changed, "v1").unwrap());
}

#[test]
fn liaison_adjustments_preserve_ssml_and_preview_cache() {
    let with_offsets = |left_offset_pct, right_offset_pct| {
        let mut content = plain("pick it up");
        content.annotations.push(RichTextAnnotation::Liaison {
            start: 3,
            end: 6,
            start_len: 1,
            end_len: 1,
            left_offset_pct,
            right_offset_pct,
            bowl: (left_offset_pct != 0).then_some(crate::lexicon::dto::LiaisonBowl {
                curve_pct: 50,
                apex_pct: -75,
                left_tip_x_pct: -30,
                right_tip_x_pct: 50,
                left_tip_pct: -100,
                right_tip_pct: 30,
            }),
        });
        // A distinct arc with the same outer range must not reorder when the
        // first arc receives a display-only offset.
        content.annotations.push(RichTextAnnotation::Liaison {
            start: 3,
            end: 6,
            start_len: 2,
            end_len: 1,
            left_offset_pct: 0,
            right_offset_pct: 0,
            bowl: None,
        });
        request(content)
    };
    let baseline = with_offsets(0, 0);
    let adjusted = with_offsets(-25, 30);
    assert_eq!(
        build_ssml(&baseline).unwrap(),
        build_ssml(&adjusted).unwrap()
    );
    assert_eq!(baseline.fingerprint(), adjusted.fingerprint());
    assert_eq!(baseline.normalized_content(), adjusted.normalized_content());
}

#[test]
fn special_reading_ssml_escapes_alias_and_rejects_overlap_or_unknown_types() {
    let content = |annotations| RichTextV2 {
        version: 2,
        text: "12 API".into(),
        annotations,
    };
    let marks = vec![
        RichTextAnnotation::SayAs {
            start: 0,
            end: 2,
            interpret_as: "digits".into(),
        },
        RichTextAnnotation::Sub {
            start: 3,
            end: 6,
            alias: "A & B".into(),
        },
    ];
    let xml = build_ssml(&request(content(marks.clone()))).unwrap();
    assert!(xml.contains(r#"<say-as interpret-as="digits">12</say-as>"#));
    assert!(xml.contains(r#"<sub alias="A &amp; B">API</sub>"#));
    let mut overlap = marks;
    overlap.push(RichTextAnnotation::Phoneme {
        start: 0,
        end: 2,
        alphabet: RichTextPhonemeAlphabet::Ipa,
        phoneme: "a".into(),
    });
    assert!(
        SynthesisRequest::new(
            voice(),
            SpeechOptions::new(&voice(), None, 0, 0, 100).unwrap(),
            content(overlap)
        )
        .is_err()
    );
    assert!(
        SynthesisRequest::new(
            voice(),
            SpeechOptions::new(&voice(), None, 0, 0, 100).unwrap(),
            content(vec![RichTextAnnotation::SayAs {
                start: 0,
                end: 2,
                interpret_as: "unknown".into()
            }])
        )
        .is_err()
    );
}

#[test]
fn hd_flash_requires_defaults_and_preserves_full_identity_without_prosody() {
    let full_id = "en-US-Tiana:DragonHDFlashLatestNeural";
    let voice = Voice::new("azure", full_id, "en-US", []).unwrap();
    let options = SpeechOptions::new(&voice, None, 0, 0, 100).unwrap();
    let request =
        SynthesisRequest::new(voice.clone(), options.clone(), plain("Hello <world>")).unwrap();
    let ssml = build_ssml(&request).unwrap();
    assert!(ssml.contains(full_id));
    assert!(ssml.contains("Hello &lt;world&gt;"));
    assert!(!ssml.contains("prosody"));
    for (rate, pitch, volume, style) in [
        (1, 0, 100, None),
        (0, 1, 100, None),
        (0, 0, 99, None),
        (0, 0, 100, Some("cheerful".into())),
    ] {
        assert_eq!(
            SpeechOptions::new(&voice, style, rate, pitch, volume).unwrap_err(),
            SpeechModelError::UnsupportedModelCapability
        );
    }
    for annotation in [
        RichTextAnnotation::Pause {
            at: 5,
            duration_ms: 300,
        },
        RichTextAnnotation::Phoneme {
            start: 0,
            end: 5,
            alphabet: RichTextPhonemeAlphabet::Ipa,
            phoneme: "həˈləʊ".into(),
        },
    ] {
        let mut content = plain("hello world");
        content.annotations.push(annotation);
        assert_eq!(
            SynthesisRequest::new(voice.clone(), options.clone(), content).unwrap_err(),
            SpeechModelError::UnsupportedModelCapability
        );
    }
    let item = CatalogVoice {
        voice: voice.clone(),
        gender: "female".into(),
    };
    assert!(item.alias().starts_with("azure-hd-flash-"));
    assert!(!item.alias().contains(':'));
    assert_eq!(item.alias(), item.clone().alias());
    let other = Voice::new(
        "azure",
        "en-US-Tyler:DragonHDFlashLatestNeural",
        "en-US",
        [],
    )
    .unwrap();
    assert_ne!(
        request.fingerprint(),
        SynthesisRequest::new(other, options, plain("Hello <world>"))
            .unwrap()
            .fingerprint()
    );
    for invalid in [
        "en-US-Tiana:DragonHDLatestNeural",
        "en-US-Tiana:DragonHDOmniLatestNeural",
        "en-US-Tiana:Other",
        "en-US-Tiana:DragonHDFlashLatestNeural:bad",
    ] {
        assert!(Voice::new("azure", invalid, "en-US", []).is_err());
    }
}

#[test]
fn ssml_is_escaped_nested_and_deterministic() {
    let content = RichTextV2 {
        version: 2,
        text: "A<&😀B".to_owned(),
        annotations: vec![
            RichTextAnnotation::Highlight {
                start: 0,
                end: 1,
                color: RichTextHighlightColor::Blue,
            },
            RichTextAnnotation::Pause {
                at: 5,
                duration_ms: 250,
            },
            RichTextAnnotation::Phoneme {
                start: 3,
                end: 4,
                alphabet: RichTextPhonemeAlphabet::Ipa,
                phoneme: " a&b ".to_owned(),
            },
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 5,
                level: RichTextEmphasisLevel::Strong,
            },
        ],
    };
    let request = request(content);
    let once = build_ssml(&request).unwrap();
    let twice = build_ssml(&request).unwrap();
    assert_eq!(once, twice);
    assert!(
        once.contains("A&lt;&amp;<phoneme alphabet=\"ipa\" ph=\"a&amp;b\">😀</phoneme>B"),
        "{once}"
    );
    assert!(!once.contains("emphasis"));
    assert!(once.contains("B<break time=\"250ms\"/></prosody>"));
    assert!(!once.contains("highlight"));
    assert!(once.contains("rate=\"+10%\" pitch=\"-2st\""));
}

#[test]
fn sentence_visual_formats_preserve_ssml_and_pause() {
    let mut content = plain("😀 jobs today");
    content.annotations.push(RichTextAnnotation::Pause {
        at: 6,
        duration_ms: 750,
    });
    let baseline = request(content.clone());
    content.annotations.extend([
        RichTextAnnotation::Bold { start: 2, end: 6 },
        RichTextAnnotation::Italic { start: 3, end: 5 },
        RichTextAnnotation::Underline { start: 2, end: 6 },
    ]);
    let formatted = request(content);
    assert_eq!(
        build_ssml(&baseline).unwrap(),
        build_ssml(&formatted).unwrap()
    );
    assert!(
        build_ssml(&formatted)
            .unwrap()
            .contains("jobs<break time=\"750ms\"/>")
    );
}

#[test]
fn teaching_marks_do_not_split_words_or_change_spoken_text() {
    for text in ["jobs", "job something; someone jobs", "😀 jobs<&"] {
        let end = text.chars().count();
        let plain_ssml = build_ssml(&request(plain(text))).unwrap();
        for level in [
            RichTextEmphasisLevel::Function,
            RichTextEmphasisLevel::Core,
            RichTextEmphasisLevel::Strong,
        ] {
            for annotations in [
                vec![RichTextAnnotation::Italic { start: 1, end }],
                vec![
                    RichTextAnnotation::Italic { start: 1, end },
                    RichTextAnnotation::Emphasis {
                        start: 0,
                        end: 3,
                        level,
                    },
                ],
                vec![RichTextAnnotation::Emphasis {
                    start: 0,
                    end,
                    level,
                }],
                // 部分标注与普通正文的交界也不能切断单词。
                vec![RichTextAnnotation::Emphasis {
                    start: 0,
                    end: 3,
                    level,
                }],
                vec![
                    RichTextAnnotation::Emphasis {
                        start: 0,
                        end: 3,
                        level,
                    },
                    RichTextAnnotation::Emphasis {
                        start: 3,
                        end,
                        level: RichTextEmphasisLevel::Function,
                    },
                ],
            ] {
                let content = RichTextV2 {
                    version: 2,
                    text: text.to_owned(),
                    annotations,
                };
                assert_eq!(
                    build_ssml(&request(content)).unwrap(),
                    plain_ssml,
                    "{text}: {level:?}"
                );
            }
        }
    }
}

#[test]
fn teaching_marks_preserve_explicit_phonemes_and_pauses() {
    for (alphabet, phoneme, tag) in [
        (RichTextPhonemeAlphabet::Ipa, "dʒɒbz", "ipa"),
        (RichTextPhonemeAlphabet::Ups, "JH AA B Z", "ups"),
    ] {
        let mut content = RichTextV2 {
            version: 2,
            text: "jobs work".to_owned(),
            annotations: vec![
                RichTextAnnotation::Phoneme {
                    start: 0,
                    end: 4,
                    alphabet,
                    phoneme: phoneme.to_owned(),
                },
                RichTextAnnotation::Pause {
                    at: 4,
                    duration_ms: 250,
                },
            ],
        };
        let expected = build_ssml(&request(content.clone())).unwrap();
        content.annotations.extend([
            RichTextAnnotation::Italic { start: 1, end: 7 },
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 4,
                level: RichTextEmphasisLevel::Core,
            },
            RichTextAnnotation::Emphasis {
                start: 4,
                end: 9,
                level: RichTextEmphasisLevel::Function,
            },
        ]);
        let actual = build_ssml(&request(content)).unwrap();
        assert_eq!(actual, expected);
        assert!(actual.contains(&format!(
            "<phoneme alphabet=\"{tag}\" ph=\"{phoneme}\">jobs</phoneme><break time=\"250ms\"/> work"
        )), "{actual}");
    }
}

#[test]
fn part_of_speech_indicators_are_left_out_of_the_ssml() {
    // 「a job」里的 a 只指示词性，朗读时要当它不存在。
    let content = RichTextV2 {
        version: 2,
        text: "a job".to_owned(),
        annotations: vec![RichTextAnnotation::Emphasis {
            start: 0,
            end: 1,
            level: RichTextEmphasisLevel::Grammar,
        }],
    };
    let ssml = build_ssml(&request(content)).unwrap();
    assert!(ssml.contains("> job</prosody>"), "{ssml}");
    assert!(!ssml.contains("emphasis"), "{ssml}");

    // 挂在词性提示符上的音标会被整段吞掉，否则空标签里的 ph 会被当正文读出来。
    let with_phoneme = RichTextV2 {
        version: 2,
        text: "a job".to_owned(),
        annotations: vec![
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 1,
                level: RichTextEmphasisLevel::Grammar,
            },
            RichTextAnnotation::Phoneme {
                start: 0,
                end: 1,
                alphabet: RichTextPhonemeAlphabet::Ipa,
                phoneme: "eɪ".to_owned(),
            },
        ],
    };
    let ssml = build_ssml(&request(with_phoneme)).unwrap();
    assert!(!ssml.contains("phoneme"), "{ssml}");
    assert!(ssml.contains("> job</prosody>"), "{ssml}");
}

#[test]
fn dropping_an_indicator_keeps_the_words_apart_and_drops_its_pause() {
    // 「go to a school」把「 a 」整段标成提示符：空白要留下，否则读成一个词。
    let content = RichTextV2 {
        version: 2,
        text: "go to a school".to_owned(),
        annotations: vec![
            RichTextAnnotation::Emphasis {
                start: 5,
                end: 8,
                level: RichTextEmphasisLevel::Grammar,
            },
            RichTextAnnotation::Pause {
                at: 6,
                duration_ms: 500,
            },
        ],
    };
    let ssml = build_ssml(&request(content)).unwrap();
    assert!(ssml.contains("go to  school"), "{ssml}");
    assert!(!ssml.contains("<break"), "{ssml}");
}

#[test]
fn an_all_indicator_text_has_nothing_left_to_read() {
    let content = RichTextV2 {
        version: 2,
        text: "a".to_owned(),
        annotations: vec![RichTextAnnotation::Emphasis {
            start: 0,
            end: 1,
            level: RichTextEmphasisLevel::Grammar,
        }],
    };
    assert_eq!(
        build_ssml(&request(content)).unwrap_err(),
        SpeechModelError::NothingToSpeak
    );
}

#[test]
fn rich_text_boundaries_are_reused_and_v1_or_invalid_v2_are_impossible() {
    let voice = voice();
    let options = SpeechOptions::new(&voice, None, 0, 0, 100).unwrap();
    let too_long = "a".repeat(crate::lexicon::rich_text::MAX_RICH_TEXT_CODEPOINTS + 1);
    assert_eq!(
        SynthesisRequest::new(voice.clone(), options.clone(), plain(&too_long)).unwrap_err(),
        SpeechModelError::InvalidRichText
    );
    let invalid = RichTextV2 {
        version: 1,
        text: "text".to_owned(),
        annotations: Vec::new(),
    };
    assert_eq!(
        SynthesisRequest::new(voice, options, invalid).unwrap_err(),
        SpeechModelError::InvalidRichText
    );
}

#[test]
fn voice_style_rate_and_pitch_are_validated() {
    assert!(Voice::new("azure", "bad voice", "en-US", []).is_err());
    let voice = voice();
    assert_eq!(
        SpeechOptions::new(&voice, Some("sad".to_owned()), 0, 0, 100).unwrap_err(),
        SpeechModelError::UnsupportedStyle
    );
    assert_eq!(
        SpeechOptions::new(&voice, None, -51, 0, 100).unwrap_err(),
        SpeechModelError::InvalidRate
    );
    assert_eq!(
        SpeechOptions::new(&voice, None, 0, 13, 100).unwrap_err(),
        SpeechModelError::InvalidPitch
    );
    assert!(SpeechOptions::new(&voice, None, -50, -12, 100).is_ok());
    assert!(SpeechOptions::new(&voice, None, 100, 12, 100).is_ok());

    let cheerful_options =
        SpeechOptions::new(&voice, Some("cheerful".to_owned()), 0, 0, 100).unwrap();
    let plain_voice = Voice::new("azure", "voice-2", "en-US", []).unwrap();
    assert_eq!(
        SynthesisRequest::new(plain_voice, cheerful_options, plain("hello")).unwrap_err(),
        SpeechModelError::UnsupportedStyle
    );
}

#[test]
fn volume_is_validated_and_changes_ssml_and_cache_identity() {
    let voice = voice();
    for volume in [-1, 101] {
        assert_eq!(
            SpeechOptions::new(&voice, None, 0, 0, volume).unwrap_err(),
            SpeechModelError::InvalidVolume
        );
    }
    let synthesize = |volume| {
        SynthesisRequest::new(
            voice.clone(),
            SpeechOptions::new(&voice, None, 0, 0, volume).unwrap(),
            plain("hello"),
        )
        .unwrap()
    };
    let original = synthesize(100);
    assert!(!build_ssml(&original).unwrap().contains("volume="));
    for volume in [0, 65, 99] {
        let adjusted = synthesize(volume);
        assert!(
            build_ssml(&adjusted)
                .unwrap()
                .contains(&format!("volume=\"{volume}\""))
        );
        assert_ne!(original.fingerprint(), adjusted.fingerprint());
    }
}

#[test]
fn volume_wire_defaults_preserve_legacy_and_reject_null() {
    use super::{library::dto::VoiceParameters, preview::dto::CreatePreviewRequest};
    use serde_json::json;
    let legacy = json!({"rate_percent":0,"pitch_semitones":0,"style":null});
    let parsed: VoiceParameters = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(parsed.volume_percent.unwrap_or(100), 100);
    assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
    let preview =
        json!({"voice_alias":"sonia","content":{"version":2,"text":"hello","annotations":[]}});
    let parsed: CreatePreviewRequest = serde_json::from_value(preview.clone()).unwrap();
    assert_eq!(parsed.volume_percent.unwrap_or(100), 100);
    for value in [json!(null), json!("65"), json!(65.5)] {
        let mut input = legacy.clone();
        input["volume_percent"] = value.clone();
        assert!(serde_json::from_value::<VoiceParameters>(input).is_err());
        let mut input = preview.clone();
        input["volume_percent"] = value;
        assert!(serde_json::from_value::<CreatePreviewRequest>(input).is_err());
    }
}

#[test]
fn fingerprint_is_stable_for_equivalent_canonical_content_and_versions_options() {
    let first = request(RichTextV2 {
        version: 2,
        text: "test".to_owned(),
        annotations: vec![
            RichTextAnnotation::Emphasis {
                start: 2,
                end: 4,
                level: RichTextEmphasisLevel::Strong,
            },
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 2,
                level: RichTextEmphasisLevel::Strong,
            },
        ],
    });
    let second = request(RichTextV2 {
        version: 2,
        text: "test".to_owned(),
        annotations: vec![RichTextAnnotation::Emphasis {
            start: 0,
            end: 4,
            level: RichTextEmphasisLevel::Strong,
        }],
    });
    assert_eq!(first.normalized_content(), second.normalized_content());
    assert_eq!(first.fingerprint(), second.fingerprint());

    let voice = voice();
    let changed_options = SpeechOptions::new(&voice, None, 10, -2, 100).unwrap();
    let changed = SynthesisRequest::new(voice, changed_options, second.content().clone()).unwrap();
    assert_ne!(first.fingerprint(), changed.fingerprint());

    let other_voice = Voice::new(
        "other-provider",
        "en-US-JennyNeural",
        "en-US",
        ["cheerful".to_owned()],
    )
    .unwrap();
    let other_options =
        SpeechOptions::new(&other_voice, Some("cheerful".to_owned()), 10, -2, 100).unwrap();
    let other_provider =
        SynthesisRequest::new(other_voice, other_options, second.content().clone()).unwrap();
    assert_ne!(first.fingerprint(), other_provider.fingerprint());

    let other_locale_voice = Voice::new(
        "azure",
        "en-US-JennyNeural",
        "en-GB",
        ["cheerful".to_owned()],
    )
    .unwrap();
    let other_locale_options = SpeechOptions::new(
        &other_locale_voice,
        Some("cheerful".to_owned()),
        10,
        -2,
        100,
    )
    .unwrap();
    let other_locale = SynthesisRequest::new(
        other_locale_voice,
        other_locale_options,
        second.content().clone(),
    )
    .unwrap();
    assert_ne!(first.fingerprint(), other_locale.fingerprint());
    assert_eq!(CACHE_SCHEMA_VERSION, "speech-cache-v1");
    assert_eq!(SSML_BUILDER_VERSION, "rich-text-v2-ssml-v3");
}

#[test]
fn continuous_speech_uses_a_new_cache_fingerprint() {
    use sha2::{Digest, Sha256};

    let request = request(plain("jobs"));
    // 重建旧版与新版的公开指纹协议，确认版本确实进入哈希，而非只改常量。
    for (version, matches_current) in [
        (b"rich-text-v2-ssml-v2".as_slice(), false),
        (b"rich-text-v2-ssml-v3".as_slice(), true),
    ] {
        let mut hash = Sha256::new();
        let fields: &[&[u8]] = &[
            b"speech-cache-v1",
            version,
            b"azure",
            b"en-US-JennyNeural",
            b"en-US",
            b"some",
            b"cheerful",
            b"10",
            b"-2",
            b"audio-24khz-96kbitrate-mono-mp3",
            request.normalized_content(),
        ];
        for field in fields {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        let expected: [u8; 32] = hash.finalize().into();
        assert_eq!(
            *request.fingerprint().as_bytes() == expected,
            matches_current
        );
    }
}

#[derive(Clone)]
struct StubResponse {
    status: StatusCode,
    content_type: &'static str,
    body: Vec<u8>,
    delay: Duration,
}

async fn stub_handler(State(stub): State<StubResponse>, request: Request<Body>) -> Response<Body> {
    assert_eq!(
        request.headers().get("x-microsoft-outputformat").unwrap(),
        "audio-24khz-96kbitrate-mono-mp3"
    );
    assert_eq!(
        request.headers().get("ocp-apim-subscription-key").unwrap(),
        "test-key"
    );
    tokio::time::sleep(stub.delay).await;
    let mut response = Response::new(Body::from(stub.body));
    *response.status_mut() = stub.status;
    response
        .headers_mut()
        .insert("content-type", HeaderValue::from_static(stub.content_type));
    response
        .headers_mut()
        .insert("x-requestid", HeaderValue::from_static("safe-request-1"));
    response
}

async fn provider_for(stub: StubResponse, timeout: Duration, limit: usize) -> AzureSpeechProvider {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/cognitiveservices/v1", post(stub_handler))
                .with_state(stub),
        )
        .await
        .unwrap();
    });
    AzureSpeechProvider::for_test(
        format!("http://{address}/cognitiveservices/v1"),
        timeout,
        limit,
    )
}

#[tokio::test]
async fn azure_accepts_mp3_and_maps_http_statuses() {
    let ok = provider_for(
        StubResponse {
            status: StatusCode::OK,
            content_type: "audio/mpeg; codec=mp3",
            body: b"ID3-test-mp3".to_vec(),
            delay: Duration::ZERO,
        },
        Duration::from_secs(1),
        1024,
    )
    .await;
    let audio = ok.synthesize(&request(plain("hello"))).await.unwrap();
    assert_eq!(audio.bytes, b"ID3-test-mp3");
    assert_eq!(audio.provider_request_id.as_deref(), Some("safe-request-1"));

    for (status, kind) in [
        (StatusCode::BAD_REQUEST, SpeechErrorKind::InvalidRequest),
        (StatusCode::UNAUTHORIZED, SpeechErrorKind::Authentication),
        (StatusCode::TOO_MANY_REQUESTS, SpeechErrorKind::RateLimited),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            SpeechErrorKind::Unavailable,
        ),
    ] {
        let provider = provider_for(
            StubResponse {
                status,
                content_type: "text/plain",
                body: b"sensitive provider response".to_vec(),
                delay: Duration::ZERO,
            },
            Duration::from_secs(1),
            1024,
        )
        .await;
        let error = provider
            .synthesize(&request(plain("hello")))
            .await
            .unwrap_err();
        assert_eq!(error.kind, kind);
        assert_eq!(error.status, Some(status.as_u16()));
        assert!(!error.to_string().contains("sensitive"));
    }
}

#[tokio::test]
async fn azure_rejects_timeout_oversize_and_wrong_content_type() {
    let timeout = provider_for(
        StubResponse {
            status: StatusCode::OK,
            content_type: "audio/mpeg",
            body: b"ID3-test-mp3".to_vec(),
            delay: Duration::from_millis(100),
        },
        Duration::from_millis(20),
        1024,
    )
    .await;
    assert_eq!(
        timeout
            .synthesize(&request(plain("hello")))
            .await
            .unwrap_err()
            .kind,
        SpeechErrorKind::Timeout
    );

    let oversize = provider_for(
        StubResponse {
            status: StatusCode::OK,
            content_type: "audio/mpeg",
            body: vec![1; 9],
            delay: Duration::ZERO,
        },
        Duration::from_secs(1),
        8,
    )
    .await;
    assert_eq!(
        oversize
            .synthesize(&request(plain("hello")))
            .await
            .unwrap_err()
            .kind,
        SpeechErrorKind::ResponseTooLarge
    );

    let wrong_type = provider_for(
        StubResponse {
            status: StatusCode::OK,
            content_type: "application/json",
            body: b"{}".to_vec(),
            delay: Duration::ZERO,
        },
        Duration::from_secs(1),
        1024,
    )
    .await;
    assert_eq!(
        wrong_type
            .synthesize(&request(plain("hello")))
            .await
            .unwrap_err()
            .kind,
        SpeechErrorKind::InvalidResponse
    );
}

#[tokio::test]
async fn azure_rejects_requests_for_another_provider_before_http() {
    let provider = AzureSpeechProvider::for_test(
        "http://127.0.0.1:1/cognitiveservices/v1".to_owned(),
        Duration::from_millis(50),
        1024,
    );
    let voice = Voice::new("other-provider", "voice-1", "en-US", []).unwrap();
    let options = SpeechOptions::new(&voice, None, 0, 0, 100).unwrap();
    let request = SynthesisRequest::new(voice, options, plain("hello")).unwrap();
    assert_eq!(
        provider.synthesize(&request).await.unwrap_err().kind,
        SpeechErrorKind::InvalidRequest
    );
}

#[test]
fn config_is_disabled_by_default_and_enabled_all_or_nothing() {
    assert_eq!(AzureSpeechConfig::from_pairs(Vec::new()).unwrap(), None);
    assert_eq!(
        AzureSpeechConfig::from_pairs([("AZURE_SPEECH_ENABLED".to_owned(), "false".to_owned())])
            .unwrap(),
        None
    );
    let missing =
        AzureSpeechConfig::from_pairs([("AZURE_SPEECH_ENABLED".to_owned(), "true".to_owned())])
            .unwrap_err();
    assert_eq!(missing, SpeechConfigError::MissingField { field: "REGION" });
    let configured = AzureSpeechConfig::from_pairs([
        ("AZURE_SPEECH_ENABLED".to_owned(), "true".to_owned()),
        ("AZURE_SPEECH_REGION".to_owned(), "eastasia".to_owned()),
        ("AZURE_SPEECH_KEY".to_owned(), "secret-key".to_owned()),
    ])
    .unwrap()
    .unwrap();
    let debug = format!("{configured:?}");
    assert!(!debug.contains("secret-key"));
    configured.build_provider().unwrap();
}

#[tokio::test]
async fn azure_catalog_filters_maps_and_caches_concurrent_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let app = Router::new().route("/cognitiveservices/voices/list", axum::routing::get(
        move |headers: axum::http::HeaderMap| {
            let calls = counted.clone();
            async move {
                assert_eq!(headers["ocp-apim-subscription-key"], "test-key");
                calls.fetch_add(1, Ordering::SeqCst);
                let base = serde_json::json!({"ShortName":"en-GB-RyanNeural", "Locale":"en-GB", "Gender":"Male", "Status":"GA", "VoiceType":"Neural"});
                let mut rows = vec![base.clone()];
                let mut styled = base.clone();
                styled["ShortName"] = "en-US-AriaNeural".into();
                styled["Locale"] = "en-US".into();
                styled["Gender"] = "Female".into();
                styled["StyleList"] = serde_json::json!(["sad", "cheerful", "sad"]);
                rows.push(styled);
                for (field, value) in [("Locale", "zh-CN"), ("Locale", "en-au"), ("Status", "Deprecated"), ("Status", "Preview"), ("Gender", "Unknown"), ("VoiceType", "Standard"), ("ShortName", "en-US-Multi:DragonHDLatestNeural")] {
                    let mut excluded = base.clone();
                    excluded[field] = value.into();
                    rows.push(excluded);
                }
                let mut hd = base.clone();
                hd["ShortName"] = "en-US-FutureNeural".into();
                hd["VoiceTag"] = serde_json::json!({"ModelSeries":["NeuralHD"]});
                rows.push(hd);
                let mut australian = base.clone();
                australian["Locale"] = "en-AU".into();
                australian["ShortName"] = "en-AU-NatashaNeural".into();
                rows.push(australian);
                axum::Json(rows)
            }
        }
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = AzureSpeechProvider::for_test(
        format!("http://{address}/cognitiveservices/v1"),
        Duration::from_secs(1),
        10000,
    );
    let (first, second) = tokio::join!(provider.list_voices(), provider.list_voices());
    let voices = first.unwrap().unwrap();
    assert_eq!(voices.len(), 3);
    assert_eq!(voices[2].voice.locale(), "en-AU");
    assert_eq!(voices[0].voice.provider_voice_id(), "en-GB-RyanNeural");
    assert_eq!(voices[0].gender, "male");
    assert_eq!(voices[0].voice.styles().count(), 0);
    assert_eq!(
        voices[1].voice.styles().collect::<Vec<_>>(),
        ["cheerful", "sad"]
    );
    assert_eq!(voices[1].gender, "female");
    assert_eq!(voices[1].version(), second.unwrap().unwrap()[1].version());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn azure_catalog_rejects_bad_responses_without_leaking_body() {
    for (status, body, limit, expected) in [
        (
            StatusCode::UNAUTHORIZED,
            "secret upstream detail",
            100,
            SpeechErrorKind::Authentication,
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit",
            100,
            SpeechErrorKind::RateLimited,
        ),
        (
            StatusCode::OK,
            "not-json",
            100,
            SpeechErrorKind::InvalidResponse,
        ),
        (
            StatusCode::OK,
            "[invalid-json-too-long]",
            4,
            SpeechErrorKind::ResponseTooLarge,
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/cognitiveservices/voices/list",
            axum::routing::get(move || async move { (status, body) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let provider = AzureSpeechProvider::for_test(
            format!("http://{address}/cognitiveservices/v1"),
            Duration::from_secs(1),
            limit,
        );
        let error = provider.list_voices().await.unwrap_err();
        assert_eq!(error.kind, expected);
        assert!(!error.to_string().contains(body));
        server.abort();
    }
}

#[test]
fn ups_preserves_spelling_and_has_independent_limits_and_cache_identity() {
    let phonetic = |alphabet, phoneme: String| RichTextV2 {
        version: 2,
        text: "cat<&😀".into(),
        annotations: vec![RichTextAnnotation::Phoneme {
            start: 0,
            end: 6,
            alphabet,
            phoneme,
        }],
    };
    let ups = request(phonetic(RichTextPhonemeAlphabet::Ups, "K AE T &\"".into()));
    assert!(
        build_ssml(&ups).unwrap().contains(
            "<phoneme alphabet=\"ups\" ph=\"K AE T &amp;&quot;\">cat&lt;&amp;😀</phoneme>"
        )
    );
    let ipa = request(phonetic(RichTextPhonemeAlphabet::Ipa, "K AE T &\"".into()));
    assert_ne!(ups.fingerprint(), ipa.fingerprint());
    for (alphabet, limit) in [
        (RichTextPhonemeAlphabet::Ipa, 200),
        (RichTextPhonemeAlphabet::Ups, 1600),
    ] {
        let voice = voice();
        let options = SpeechOptions::new(&voice, None, 0, 0, 100).unwrap();
        assert!(
            SynthesisRequest::new(
                voice.clone(),
                options.clone(),
                phonetic(alphabet, "A".repeat(limit))
            )
            .is_ok()
        );
        assert!(
            SynthesisRequest::new(voice, options, phonetic(alphabet, "A".repeat(limit + 1)))
                .is_err()
        );
    }
}
