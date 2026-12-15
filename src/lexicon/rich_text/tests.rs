use super::*;
use crate::lexicon::dto::{RichTextEmphasisLevel, RichTextHighlightColor, RichTextPhonemeAlphabet};

#[test]
fn sentence_formats_roundtrip_both_dtos_and_merge_independently() {
    for kind in ["bold", "underline"] {
        let json = serde_json::json!({
            "version": 2, "text": "😀 jobs", "annotations": [
                {"type":kind,"start":2,"end":4},
                {"type":kind,"start":4,"end":6},
                {"type":"italic","start":3,"end":5}
            ]
        });
        let native: RichTextV3 = serde_json::from_value(json.clone()).unwrap();
        assert!(is_valid_native(&native));
        let mut value: RichText = serde_json::from_value(json).unwrap();
        canonicalize(&mut value).unwrap();
        let saved = serde_json::to_value(&value).unwrap();
        assert_eq!(
            saved["annotations"],
            serde_json::json!([
                {"type":kind,"start":2,"end":6},
                {"type":"italic","start":3,"end":5}
            ])
        );
        let native: RichTextV3 = serde_json::from_value(saved.clone()).unwrap();
        assert!(is_valid_native(&native));
        assert_eq!(serde_json::to_value(native).unwrap(), saved);
        canonicalize(&mut value).unwrap();
        assert_eq!(serde_json::to_value(value).unwrap(), saved);
        for (start, end) in [(2, 2), (0, 9), (0, 6)] {
            let invalid: RichText = serde_json::from_value(serde_json::json!({
                "version":2,"text":"a\njobs","annotations":[{"type":kind,"start":start,"end":end}]
            }))
            .unwrap();
            assert!(!is_valid(&invalid));
        }
    }
}

#[test]
fn italic_merges_independently_of_speech_marks_and_uses_codepoints() {
    let mut value: RichText = serde_json::from_value(serde_json::json!({
        "version": 2, "text": "😀 jobs", "annotations": [
            {"type":"italic","start":2,"end":4},
            {"type":"italic","start":4,"end":6},
            {"type":"emphasis","start":2,"end":6,"level":"core"},
            {"type":"phoneme","start":2,"end":6,"alphabet":"ipa","phoneme":"dʒɒbz"}
        ]
    }))
    .unwrap();
    canonicalize(&mut value).unwrap();
    let expected = serde_json::to_value(&value).unwrap();
    assert_eq!(
        expected["annotations"],
        serde_json::json!([
            {"type":"emphasis","start":2,"end":6,"level":"core"},
            {"type":"phoneme","start":2,"end":6,"alphabet":"ipa","phoneme":"dʒɒbz"},
            {"type":"italic","start":2,"end":6}
        ])
    );
    canonicalize(&mut value).unwrap();
    assert_eq!(serde_json::to_value(value).unwrap(), expected);
    for (start, end) in [(2, 2), (0, 9), (0, 6)] {
        let invalid: RichText = serde_json::from_value(serde_json::json!({
            "version":2,"text":"a\njobs","annotations":[{"type":"italic","start":start,"end":end}]
        }))
        .unwrap();
        assert!(!is_valid(&invalid));
    }
}

#[test]
fn canonicalizes_ranges_and_last_pause_deterministically() {
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "test".to_owned(),
        annotations: vec![
            RichTextAnnotation::Emphasis {
                start: 2,
                end: 4,
                level: RichTextEmphasisLevel::Strong,
            },
            RichTextAnnotation::Highlight {
                start: 1,
                end: 3,
                color: RichTextHighlightColor::Green,
            },
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 2,
                level: RichTextEmphasisLevel::Strong,
            },
            RichTextAnnotation::Pause {
                at: 4,
                duration_ms: 200,
            },
            RichTextAnnotation::Pause {
                at: 4,
                duration_ms: 800,
            },
        ],
    });
    canonicalize(&mut value).unwrap();
    let RichText::V2(value) = value else {
        panic!("expected V2")
    };
    assert_eq!(value.annotations.len(), 3);
    assert!(matches!(
        value.annotations[0],
        RichTextAnnotation::Emphasis {
            start: 0,
            end: 4,
            ..
        }
    ));
    assert!(matches!(
        value.annotations[2],
        RichTextAnnotation::Pause {
            at: 4,
            duration_ms: 800
        }
    ));
}

#[test]
fn rejects_invalid_speech_ranges_and_pause() {
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "test".to_owned(),
        annotations: vec![
            RichTextAnnotation::Phoneme {
                start: 0,
                end: 3,
                alphabet: RichTextPhonemeAlphabet::Ipa,
                phoneme: "a".to_owned(),
            },
            RichTextAnnotation::Emphasis {
                start: 1,
                end: 4,
                level: RichTextEmphasisLevel::Strong,
            },
            RichTextAnnotation::Pause {
                at: 2,
                duration_ms: 300,
            },
        ],
    });
    let codes = canonicalize(&mut value)
        .unwrap_err()
        .into_iter()
        .map(|issue| issue.code)
        .collect::<Vec<_>>();
    assert!(codes.contains(&"crossing_speech_marks"));
    assert!(codes.contains(&"pause_inside_phoneme"));
}

#[test]
fn canonicalization_is_idempotent_and_uses_frontend_type_order() {
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "abcdef".to_owned(),
        annotations: vec![
            RichTextAnnotation::Phoneme {
                start: 0,
                end: 1,
                alphabet: RichTextPhonemeAlphabet::Ipa,
                phoneme: "a".to_owned(),
            },
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 1,
                level: RichTextEmphasisLevel::Strong,
            },
            RichTextAnnotation::Liaison {
                start: 0,
                end: 1,
                start_len: 1,
                end_len: 1,
                left_offset_pct: 0,
                right_offset_pct: 0,
                bowl: None,
            },
            RichTextAnnotation::Highlight {
                start: 0,
                end: 1,
                color: RichTextHighlightColor::Blue,
            },
            RichTextAnnotation::Pause {
                at: 0,
                duration_ms: 1,
            },
        ],
    });
    canonicalize(&mut value).unwrap();
    let once = serde_json::to_value(&value).unwrap();
    canonicalize(&mut value).unwrap();
    assert_eq!(serde_json::to_value(&value).unwrap(), once);
    let RichText::V2(value) = value else {
        panic!("expected V2")
    };
    assert!(matches!(
        value.annotations[0],
        RichTextAnnotation::Pause { .. }
    ));
    assert!(matches!(
        value.annotations[1],
        RichTextAnnotation::Highlight { .. }
    ));
    assert!(matches!(
        value.annotations[2],
        RichTextAnnotation::Liaison { .. }
    ));
    assert!(matches!(
        value.annotations[3],
        RichTextAnnotation::Emphasis { .. }
    ));
    assert!(matches!(
        value.annotations[4],
        RichTextAnnotation::Phoneme { .. }
    ));
}

#[test]
fn validates_original_annotation_count_before_merging() {
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "ab".to_owned(),
        annotations: (0..=MAX_RICH_TEXT_ANNOTATIONS)
            .map(|_| RichTextAnnotation::Emphasis {
                start: 0,
                end: 1,
                level: RichTextEmphasisLevel::Strong,
            })
            .collect(),
    });
    assert!(
        canonicalize(&mut value)
            .unwrap_err()
            .iter()
            .any(|issue| issue.code == "too_many_annotations")
    );
}

#[test]
fn v1_liaison_uses_checked_codepoint_arithmetic() {
    let mut value = RichText::V1(RichTextV1 {
        version: 1,
        text: "ok".to_owned(),
        spans: Vec::new(),
        liaisons: vec![usize::MAX],
    });
    assert_eq!(
        canonicalize(&mut value).unwrap_err()[0].code,
        "invalid_range"
    );
}

#[test]
fn v1_missing_or_null_collections_are_read_as_empty() {
    for json in [
        r#"{"version":1,"text":"legacy"}"#,
        r#"{"version":1,"text":"legacy","spans":null,"liaisons":null}"#,
    ] {
        let value: RichText = serde_json::from_str(json).unwrap();
        let RichText::V1(value) = value else {
            panic!("expected V1")
        };
        assert!(value.spans.is_empty());
        assert!(value.liaisons.is_empty());
    }
}

#[test]
fn rejects_nul_in_all_persisted_rich_text_strings() {
    for mut value in [
        RichText::V1(RichTextV1 {
            version: 1,
            text: "legacy\0text".to_owned(),
            spans: Vec::new(),
            liaisons: Vec::new(),
        }),
        RichText::V2(RichTextV2 {
            version: 2,
            text: "modern\0text".to_owned(),
            annotations: Vec::new(),
        }),
    ] {
        assert!(
            canonicalize(&mut value)
                .unwrap_err()
                .iter()
                .any(|issue| issue.code == "nul_character_not_allowed")
        );
    }

    let mut phoneme = RichText::V2(RichTextV2 {
        version: 2,
        text: "word".to_owned(),
        annotations: vec![RichTextAnnotation::Phoneme {
            start: 0,
            end: 4,
            alphabet: RichTextPhonemeAlphabet::Ipa,
            phoneme: "w\0d".to_owned(),
        }],
    });
    assert!(
        canonicalize(&mut phoneme)
            .unwrap_err()
            .iter()
            .any(|issue| issue.code == "nul_character_not_allowed")
    );
}

#[test]
fn liaison_bowl_requires_an_object_in_both_wire_formats() {
    use crate::lexicon::dto::RichTextAnnotationV3;
    use serde_json::json;

    for bowl in [
        json!([]),
        json!([10, 20, 30]),
        json!(null),
        json!({"apex_pct":101}),
        json!({"apex_pct":-101}),
        json!({"apex_pct":1.5}),
        json!({"left_tip_x_pct":-101}),
        json!({"left_tip_x_pct":101}),
        json!({"left_tip_x_pct":2.5}),
        json!({"left_tip_x_pct":null}),
        json!({"right_tip_x_pct":-101}),
        json!({"right_tip_x_pct":101}),
        json!({"right_tip_x_pct":2.5}),
        json!({"right_tip_x_pct":null}),
    ] {
        let mark = json!({"type": "liaison", "start": 0, "end": 2, "bowl": bowl});
        assert!(
            serde_json::from_value::<RichTextAnnotation>(mark.clone()).is_err(),
            "{mark}"
        );
        assert!(
            serde_json::from_value::<RichTextAnnotationV3>(mark.clone()).is_err(),
            "{mark}"
        );
    }
    for bowl in [
        json!({}),
        json!({"apex_pct":-100}),
        json!({"left_tip_x_pct":-100}),
        json!({"left_tip_x_pct":100,"right_tip_x_pct":-100}),
        json!({"right_tip_x_pct":-100}),
        json!({"right_tip_x_pct":100,"apex_pct":-7,"right_tip_pct":-37}),
        json!({"curve_pct": -100, "apex_pct":100,"right_tip_pct": 100}),
    ] {
        let mark = json!({"type": "liaison", "start": 0, "end": 2, "bowl": bowl});
        let v2: RichTextAnnotation = serde_json::from_value(mark.clone()).unwrap();
        let v3: RichTextAnnotationV3 = serde_json::from_value(mark.clone()).unwrap();
        assert_eq!(serde_json::to_value(v2).unwrap(), mark);
        assert_eq!(serde_json::to_value(v3).unwrap(), mark);
    }
}

#[test]
fn keeps_liaison_anchor_widths_and_leaves_defaults_off_the_wire() {
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "centre of".to_owned(),
        annotations: vec![RichTextAnnotation::Liaison {
            start: 4,
            end: 8,
            start_len: 2,
            end_len: 1,
            left_offset_pct: 0,
            right_offset_pct: 0,
            bowl: None,
        }],
    });
    canonicalize(&mut value).unwrap();
    assert_eq!(
        serde_json::to_value(&value).unwrap()["annotations"],
        serde_json::json!([{ "type": "liaison", "start": 4, "end": 8, "start_len": 2 }])
    );

    // 存量内容既读得进来（宽度补 1），重新序列化后也一个字节不多。
    let legacy = serde_json::json!({
        "version": 2,
        "text": "centre of",
        "annotations": [{ "type": "liaison", "start": 4, "end": 8 }],
    });
    let parsed: RichText = serde_json::from_value(legacy.clone()).unwrap();
    assert!(matches!(
        &parsed,
        RichText::V2(value)
            if matches!(
                value.annotations[0],
                RichTextAnnotation::Liaison {
                    start_len: 1,
                    end_len: 1,
                    ..
                }
            )
    ));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), legacy);
}

#[test]
fn rejects_liaison_anchors_outside_the_span() {
    for (start_len, end_len) in [(0, 1), (1, 0), (5, 1), (1, 5)] {
        let mut value = RichText::V2(RichTextV2 {
            version: 2,
            text: "abcd".to_owned(),
            annotations: vec![RichTextAnnotation::Liaison {
                start: 0,
                end: 4,
                start_len,
                end_len,
                left_offset_pct: 0,
                right_offset_pct: 0,
                bowl: None,
            }],
        });
        assert!(
            canonicalize(&mut value)
                .unwrap_err()
                .iter()
                .any(|issue| issue.code == "invalid_liaison_anchor"),
            "{start_len}/{end_len} 应被拒绝"
        );
    }
}

#[test]
fn liaisons_stay_apart_and_only_exact_duplicates_collapse() {
    let liaison = |start, end, start_len, end_len| RichTextAnnotation::Liaison {
        start,
        end,
        start_len,
        end_len,
        left_offset_pct: 0,
        right_offset_pct: 0,
        bowl: None,
    };
    // [0,3) 与 [3,6) 首尾相接、与 [1,5) 交叠、同区间换了起点宽度，都是各自的弧；
    // 只有四个字段全同的那条是重复。
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "abcdef".to_owned(),
        annotations: vec![
            liaison(3, 6, 1, 2),
            liaison(0, 3, 2, 1),
            liaison(1, 5, 1, 1),
            liaison(0, 3, 1, 1),
            liaison(0, 3, 2, 1),
        ],
    });
    canonicalize(&mut value).unwrap();
    let once = serde_json::to_value(&value).unwrap();
    assert_eq!(
        once["annotations"],
        serde_json::json!([
            { "type": "liaison", "start": 0, "end": 3, "start_len": 2 },
            { "type": "liaison", "start": 0, "end": 3 },
            { "type": "liaison", "start": 1, "end": 5 },
            { "type": "liaison", "start": 3, "end": 6, "end_len": 2 },
        ])
    );
    canonicalize(&mut value).unwrap();
    assert_eq!(serde_json::to_value(&value).unwrap(), once);
}

#[test]
fn liaison_adjustments_do_not_override_the_first_arc_with_the_same_anchors() {
    let first = serde_json::json!({"type":"liaison","start":2,"end":6});
    let mut duplicate = first.clone();
    duplicate["left_offset_pct"] = serde_json::json!(10);
    let mut value: RichText = serde_json::from_value(serde_json::json!({
        "version":2,"text":"abcdef","annotations":[first,duplicate]
    }))
    .unwrap();
    canonicalize(&mut value).unwrap();
    assert_eq!(
        serde_json::to_value(value).unwrap()["annotations"],
        serde_json::json!([first])
    );
}

#[test]
fn adjacent_emphases_of_different_levels_stay_apart() {
    let mut value = RichText::V2(RichTextV2 {
        version: 2,
        text: "ab".to_owned(),
        annotations: vec![
            RichTextAnnotation::Emphasis {
                start: 0,
                end: 1,
                level: RichTextEmphasisLevel::Function,
            },
            RichTextAnnotation::Emphasis {
                start: 1,
                end: 2,
                level: RichTextEmphasisLevel::Core,
            },
        ],
    });
    canonicalize(&mut value).unwrap();
    let RichText::V2(value) = value else {
        panic!("expected V2")
    };
    assert!(matches!(
        value.annotations[..],
        [
            RichTextAnnotation::Emphasis {
                level: RichTextEmphasisLevel::Function,
                ..
            },
            RichTextAnnotation::Emphasis {
                level: RichTextEmphasisLevel::Core,
                ..
            },
        ]
    ));
}

#[test]
fn word_internal_liaison_keeps_part_time_anchors() {
    let raw = serde_json::json!({"version":2,"text":"part-time","annotations":[{"type":"liaison","start":3,"end":6,"start_len":1,"end_len":1}]});
    let mut content: RichText = serde_json::from_value(raw).unwrap();
    assert!(is_valid(&content));
    canonicalize(&mut content).unwrap();
    let saved = serde_json::to_value(&content).unwrap();
    assert_eq!(saved["annotations"][0]["start"], 3);
    assert_eq!(saved["annotations"][0]["end"], 6);
    assert!(is_valid(&serde_json::from_value(saved).unwrap()));
}
