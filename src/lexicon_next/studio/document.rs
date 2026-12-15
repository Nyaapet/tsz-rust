//! Mirrors the strict Admin v1/v2 document reader. Validate known shapes without
//! deserializing them into a lossy projection: a failed import must leave the
//! original legacy JSON accessible through the full-document endpoint.
use serde_json::Value;
use uuid::{Uuid, Variant};

fn only(value: &Value, common: &[&str], v2: &[&str], format: u8) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.keys().all(|key| {
            common.contains(&key.as_str()) || (format == 2 && v2.contains(&key.as_str()))
        })
    })
}

fn id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

fn text(value: &Value, min: usize, max: usize, trim: bool) -> bool {
    value.as_str().is_some_and(|s| {
        let s = if trim {
            s.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
        } else {
            s
        };
        (min..=max).contains(&s.encode_utf16().count())
    })
}

fn number(value: &Value, min: u64) -> bool {
    value
        .as_u64()
        .is_some_and(|n| (min..=9_007_199_254_740_991).contains(&n))
}

fn section(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some(
            "all"
                | "forms"
                | "senses"
                | "groups"
                | "grammar"
                | "definitions"
                | "equivalents"
                | "relations"
                | "dialect"
                | "examples"
                | "translations"
        )
    )
}

pub(super) fn reference(value: &Value) -> bool {
    only(value, &["name", "text"], &[], 1)
        && text(&value["name"], 1, 160, true)
        && text(&value["text"], 1, 12000, true)
}

fn version(value: &Value) -> bool {
    id(&value["id"])
        && text(&value["name"], 1, 80, false)
        && section(&value["section"])
        && number(&value["version"], 1)
}

fn version_ref(value: &Value) -> bool {
    only(
        value,
        &["id", "name", "section", "version", "seriesId"],
        &[],
        2,
    ) && version(value)
        && id(&value["seriesId"])
}

pub(super) fn template(value: &Value, format: u8) -> bool {
    only(
        value,
        &["id", "name", "section", "version", "text"],
        &["seriesId", "highest"],
        format,
    ) && version(value)
        && text(&value["text"], 1, 4000, false)
        && value.get("seriesId").is_none_or(id)
        && value.get("highest").is_none_or(|v| number(v, 1))
}

fn image(value: &Value) -> bool {
    only(value, &["id", "name"], &[], 1)
        && text(&value["name"], 1, 160, false)
        && value["id"].as_str().is_some_and(|s| {
            s.len() == 36
                && Uuid::parse_str(s).is_ok_and(|uuid| {
                    (uuid.get_variant() == Variant::RFC4122
                        && (1..=8).contains(&uuid.get_version_num()))
                        || uuid.is_nil()
                        || uuid.is_max()
                })
        })
}

fn context(value: &Value) -> bool {
    only(
        value,
        &["type", "input_tokens", "sent_tokens", "compressed"],
        &[],
        1,
    ) && value["type"] == "context"
        && number(&value["input_tokens"], 0)
        && number(&value["sent_tokens"], 0)
        && value["compressed"].is_boolean()
}

fn turn(value: &Value, format: u8) -> bool {
    only(
        value,
        &[
            "question",
            "answer",
            "sources",
            "images",
            "mode",
            "status",
            "error",
            "context",
            "remember",
            "graded",
            "referenceHash",
            "rating",
            "rules",
        ],
        &["scope", "instruction", "draftId", "runId", "versionRef"],
        format,
    ) && text(&value["question"], 1, 4000, false)
        && value["answer"].is_string()
        && value["sources"]
            .as_array()
            .is_some_and(|v| v.iter().all(Value::is_string))
        && matches!(
            value["mode"].as_str(),
            Some("chat" | "preview" | "template")
        )
        && matches!(
            value["status"].as_str(),
            Some("done" | "stopped" | "failed")
        )
        && value.get("images").is_none_or(|v| {
            v.as_array()
                .is_some_and(|a| a.len() <= 8 && a.iter().all(image))
        })
        && value.get("error").is_none_or(|v| {
            matches!(
                v.as_str(),
                Some(
                    "rateLimited"
                        | "invalidRequest"
                        | "outputLimit"
                        | "answerTooLong"
                        | "generationTimeout"
                        | "contextLimit"
                        | "incomplete"
                        | "providerFailed"
                        | "invalidOutput"
                        | "resultUnknown"
                        | "invalidPreview"
                )
            )
        })
        && value.get("context").is_none_or(context)
        && value.get("remember").is_none_or(Value::is_boolean)
        && value.get("graded").is_none_or(Value::is_boolean)
        && value.get("referenceHash").is_none_or(Value::is_string)
        && value
            .get("rating")
            .is_none_or(|v| matches!(v.as_str(), Some("good" | "bad")))
        && value.get("rules").is_none_or(|v| text(v, 0, 4000, false))
        && value
            .get("scope")
            .is_none_or(|v| matches!(v.as_str(), Some("history" | "fixed" | "exclude")))
        && value
            .get("instruction")
            .is_none_or(|v| text(v, 1, 4000, true))
        && value.get("draftId").is_none_or(id)
        && value.get("runId").is_none_or(id)
        && value.get("versionRef").is_none_or(version_ref)
}

pub(super) fn thread(value: &Value, format: u8) -> bool {
    only(
        value,
        &[
            "id",
            "title",
            "rules",
            "section",
            "name",
            "references",
            "graded",
            "turns",
        ],
        &["pinned", "archived", "parent", "draftId", "origin"],
        format,
    ) && id(&value["id"])
        && text(&value["title"], 0, 100, false)
        && text(&value["rules"], 0, 4000, false)
        && section(&value["section"])
        && text(&value["name"], 0, 80, false)
        && value["references"]
            .as_array()
            .is_some_and(|a| a.len() <= 8 && a.iter().all(reference))
        && value.get("graded").is_none_or(Value::is_boolean)
        && value.get("pinned").is_none_or(Value::is_boolean)
        && value.get("archived").is_none_or(Value::is_boolean)
        && value.get("parent").is_none_or(|v| {
            only(v, &["id", "count"], &[], 2) && id(&v["id"]) && number(&v["count"], 0)
        })
        && value.get("draftId").is_none_or(id)
        && value.get("origin").is_none_or(version_ref)
        && value["turns"]
            .as_array()
            .is_some_and(|a| a.iter().all(|row| turn(row, format)))
}
