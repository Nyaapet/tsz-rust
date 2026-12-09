use super::ROOT;
use serde_json::{Value, json};
use std::{fs, process::Command};
use tsz_rust::lexicon_next::assistant_contract::{
    EntryAssistantConfirm, EntryAssistantConfirmed, EntryAssistantLatest, EntryAssistantRetry,
    EntryAssistantStart, EntryAssistantTask,
};
use utoipa::OpenApi;

#[test]
fn candidate_examples_round_trip_and_empty_task_is_explicit() {
    fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(input: &Value) {
        let value: T = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(serde_json::to_value(value).unwrap(), *input);
    }
    let fixtures: Value =
        serde_json::from_str(include_str!("entry_assistant_contract.json")).unwrap();
    round_trip::<EntryAssistantStart>(&fixtures["start_request"]);
    round_trip::<EntryAssistantRetry>(&fixtures["retry_request"]);
    round_trip::<EntryAssistantLatest>(&fixtures["empty_latest_task"]);
    round_trip::<EntryAssistantTask>(&fixtures["task_needs_review"]);
    round_trip::<EntryAssistantConfirm>(&fixtures["confirm_request"]);
    round_trip::<EntryAssistantConfirmed>(&fixtures["confirmed_review_item"]);
    assert!(serde_json::from_value::<EntryAssistantLatest>(json!({})).is_err());
}

#[test]
fn rejects_wire_requests_that_override_model_or_invent_locale_and_unknown_task_states() {
    let fixtures: Value =
        serde_json::from_str(include_str!("entry_assistant_contract.json")).unwrap();
    let mut request = fixtures["start_request"].clone();
    request["model"] = json!("arbitrary-model");
    assert!(serde_json::from_value::<EntryAssistantStart>(request).is_err());
    let mut request = fixtures["start_request"].clone();
    request["target_locale"] = json!("en");
    assert!(serde_json::from_value::<EntryAssistantStart>(request).is_err());
    let mut task = fixtures["task_needs_review"].clone();
    task["status"] = json!("unexpected_status");
    assert!(serde_json::from_value::<EntryAssistantTask>(task).is_err());
}

#[test]
fn exports_assistant_contract_without_changing_live_openapi() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("docs")).unwrap();
    let live_path = dir.path().join("docs/openapi.json");
    fs::write(&live_path, b"existing live spec").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_export_openapi"))
        .current_dir(dir.path())
        .arg("--entry-assistant-contract")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(&live_path).unwrap(), b"existing live spec");

    let spec: Value = serde_json::from_slice(&output.stdout).unwrap();
    let gates = &spec["paths"];
    let routes = [
        ("/assistant-tasks", "post", "EntryAssistantStart"),
        ("/assistant-tasks/latest", "get", ""),
        (
            "/assistant-tasks/{task_id}/retry",
            "post",
            "EntryAssistantRetry",
        ),
        (
            "/review-items/{review_item_id}/confirm",
            "post",
            "EntryAssistantConfirm",
        ),
    ];
    let live = serde_json::to_value(tsz_rust::openapi::ApiDoc::openapi()).unwrap();
    for (suffix, method, body) in routes {
        let path = format!("{ROOT}/entries/{{id}}{suffix}");
        let operation = &gates[&path][method];
        assert_eq!(
            operation["security"],
            json!([{"bearer_auth": []}]),
            "{path}"
        );
        assert_eq!(live["paths"][&path][method], *operation);
        if body.is_empty() {
            assert!(operation["requestBody"].is_null());
        } else {
            assert_eq!(
                operation["requestBody"]["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{body}")
            );
            assert_eq!(
                operation["responses"]["409"]["content"]["application/problem+json"]["schema"]["$ref"],
                "#/components/schemas/ProblemDetails"
            );
        }
    }
    let schemas = &spec["components"]["schemas"];
    assert_eq!(
        schemas["EntryAssistantStart"]["required"],
        json!([
            "request_id",
            "base_revision",
            "target_locale",
            "medium_locale"
        ])
    );
    assert_eq!(
        schemas["EntryAssistantStart"]["additionalProperties"],
        false
    );
    assert_eq!(
        schemas["EntryAssistantLocale"]["enum"],
        json!(["en-GB", "en-US"])
    );
    assert_eq!(
        schemas["EntryAssistantStatus"]["enum"],
        json!([
            "queued",
            "running",
            "needs_review",
            "needs_attention",
            "ready",
            "failed",
            "conflict"
        ])
    );
    assert_eq!(schemas["EntryAssistantLatest"]["required"], json!(["task"]));

    let capabilities = &schemas["EntryAssistantCapabilities"];
    assert_eq!(capabilities["additionalProperties"], false);
    assert_eq!(
        capabilities["required"],
        schemas["NextCapabilities"]["required"]
    );
    assert_eq!(capabilities["properties"]["publishing"]["type"], "boolean");
    assert_eq!(
        capabilities["properties"]["entry_assistant_tasks"]["type"],
        "boolean"
    );
    assert_eq!(
        capabilities["properties"]["sentence_review_items"]["type"],
        "boolean"
    );
    let preview = &schemas["EntryAssistantPublicationPreview"];
    assert_eq!(preview["additionalProperties"], false);
    assert_eq!(
        preview["required"],
        schemas["NextPublicationPreview"]["required"]
    );
    assert_eq!(
        preview["properties"]["issues"]["items"]["$ref"],
        "#/components/schemas/EntryAssistantIssue"
    );
    assert_eq!(
        preview["properties"]["warnings"]["items"]["$ref"],
        "#/components/schemas/EntryAssistantIssue"
    );

    let branches = schemas["EntryAssistantTask"]["oneOf"].as_array().unwrap();
    let only_status = |status| {
        branches
            .iter()
            .find(|branch| branch["properties"]["status"]["enum"] == json!([status]))
            .unwrap()
    };
    assert_eq!(only_status("ready")["properties"]["issues"]["maxItems"], 0);
    let review = &only_status("needs_review")["properties"]["issues"];
    assert_eq!(review["minItems"], 1);
    let required = review["items"]["required"].as_array().unwrap();
    assert!(required.contains(&json!("review_item_id")));
    assert!(required.contains(&json!("content_version")));
    assert_eq!(
        review["items"]["properties"]["content_version"]["minLength"],
        1
    );
}
