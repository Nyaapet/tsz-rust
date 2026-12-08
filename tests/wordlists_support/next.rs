use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use tsz_rust::state::AppState;
use uuid::Uuid;
pub fn form_editor(uk_spelling: &str, us_spelling: &str) -> Value {
    let pos = Uuid::now_v7();
    let content = Uuid::now_v7();
    let form = Uuid::now_v7();
    let uk = Uuid::now_v7();
    let us = Uuid::now_v7();
    let uk_pron = Uuid::now_v7();
    let us_pron = Uuid::now_v7();
    json!({"forms_format":"shared_v1","contents":[{
        "id":content,"dialect_rules":{"spelling_mode":"distinguish","phonetic_mode":"distinguish"},
        "regional_variants":{"mode":"uk_us",
            "uk":{"id":uk,"spelling":uk_spelling,"origin":"manual","pronunciations":[{"id":uk_pron,"dict_phonetic":"sentə","actual_pron":"sentə","style":"citation"}]},
            "us":{"id":us,"spelling":us_spelling,"origin":"manual","pronunciations":[{"id":us_pron,"dict_phonetic":"sentər","actual_pron":"sentər","style":"citation"}]}
        }}],"pos":[{"pos_id":pos,"pos":"noun","forms":[{
            "id":form,"form_type":"base","content_id":content,
            "regional_bindings":{"mode":"uk_us",
                "uk":{"id":Uuid::now_v7(),"content_slot_id":uk,"is_regular":true,"component_usages":[],"pronunciations":[{"id":Uuid::now_v7(),"content_slot_id":uk_pron}]},
                "us":{"id":Uuid::now_v7(),"content_slot_id":us,"is_regular":true,"component_usages":[],"pronunciations":[{"id":Uuid::now_v7(),"content_slot_id":us_pron}]}
            }}],"form_groups":[{"id":Uuid::now_v7(),"is_regular":true,"scope":"general","members":[{"id":Uuid::now_v7(),"form_id":form}]}]}]})
}

pub async fn command(
    state: &AppState,
    actor: Uuid,
    method: &str,
    path: &str,
    body: Value,
) -> Value {
    let token = state
        .admin_token_manager
        .generate_with_version(actor, "super_admin", 0)
        .unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/v1/admin/lexicon-next{path}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for capability in [
        "forms",
        "medium-ownership",
        "sense-groups",
        "grammar",
        "sense-metadata",
        "definitions",
        "sentences",
        "sentence-details",
        "sentence-associations",
        "published-sentence-texts",
        "sentence-drafts",
        "equivalents",
        "relations",
        "publications",
        "levels",
        "grammar-form-links",
        "dialect-pairs",
        "form-questions",
    ] {
        request = request.header(format!("x-tsz-next-{capability}"), "v1");
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let result: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(status.is_success(), "{method} {path}: {status} {result}");
    result
}

pub async fn published_entry(pool: &PgPool, label: &str, glosses: &[&str]) -> Uuid {
    published_entry_with_alias(pool, label, glosses, None).await
}

pub async fn published_entry_with_alias(
    pool: &PgPool,
    label: &str,
    glosses: &[&str],
    alias: Option<&str>,
) -> Uuid {
    published_entry_with_draft(pool, label, glosses, alias, |_| {}).await
}

pub async fn published_entry_with_draft(
    pool: &PgPool,
    label: &str,
    glosses: &[&str],
    alias: Option<&str>,
    edit: impl FnOnce(&mut Value),
) -> Uuid {
    let state = AppState::for_test(pool.clone());
    published_entry_in(&state, label, glosses, alias, edit).await
}

pub async fn published_entry_in(
    state: &AppState,
    label: &str,
    glosses: &[&str],
    alias: Option<&str>,
    edit: impl FnOnce(&mut Value),
) -> Uuid {
    let pool = &state.pool;
    let actor = super::admin(pool).await;
    let entry = command(
        state,
        actor,
        "POST",
        "/entries",
        json!({"target_language":"en","kind":"word","headword":label}),
    )
    .await;
    let id: Uuid = serde_json::from_value(entry["id"].clone()).unwrap();
    let path = format!("/entries/{id}");
    let group = Uuid::now_v7();
    let sub:String=sqlx::query_scalar("SELECT s.code FROM catalog.sub_parts_of_speech s JOIN catalog.parts_of_speech p ON p.id=s.part_of_speech_id WHERE p.code='noun' ORDER BY s.code LIMIT 1").fetch_one(pool).await.unwrap();
    let senses:Vec<_>=glosses.iter().enumerate().map(|(i,gloss)| json!({"id":Uuid::now_v7(),"part_of_speech":"noun","sub_pos":sub,"sense_group_id":group,"level":"A1","definitions":[
        {"id":Uuid::now_v7(),"locale":"zh-Hans","level":"A1","grammar_unbound":true,"style":"definition","text":gloss},
        {"id":Uuid::now_v7(),"locale":"en","level":"A1","grammar_unbound":true,"style":"definition","text":format!("meaning {label} {i}")}
        ],"equivalents":[{"id":Uuid::now_v7(),"locale":"zh-Hans","text":gloss}]})).collect();
    let mut editor = form_editor(label, label);
    if let Some(spelling) = alias {
        let mut alternate = form_editor(spelling, spelling);
        let form = alternate["pos"][0]["forms"][0].take();
        let id = form["id"].clone();
        editor["pos"][0]["forms"].as_array_mut().unwrap().push(form);
        editor["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":Uuid::now_v7(),"form_id":id}));
        editor["contents"]
            .as_array_mut()
            .unwrap()
            .push(alternate["contents"][0].take());
    }
    let mut draft = json!({"schema_version":1,"headword":label,"forms":[],"form_editor":editor,"grammar_structures":[],"sense_groups":[{"id":group,"name_zh":"语义","name_en":"meaning"}],"senses":senses});
    edit(&mut draft);
    let saved = command(
        state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":1,"draft":draft}),
    )
    .await;
    let preview = command(
        state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        json!({"base_revision":saved["revision"],"base_lifecycle_revision":1}),
    )
    .await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    command(state,actor,"POST",&format!("{path}/publications"),json!({"request_id":Uuid::now_v7(),"base_revision":saved["revision"],"base_lifecycle_revision":1,"preview_token":preview["preview_token"]})).await;
    id
}

pub async fn entry(pool: &PgPool, label: &str) -> Uuid {
    published_entry(pool, label, &["测试中文"]).await
}
pub async fn full_entry(pool: &PgPool, label: &str) -> Uuid {
    published_entry(pool, label, &["测试中文", "专用词义"]).await
}

pub async fn set_archived(pool: &PgPool, id: Uuid, archived: bool) {
    let state = AppState::for_test(pool.clone());
    let actor = super::admin(pool).await;
    let entry = command(
        &state,
        actor,
        "GET",
        &format!("/workspace/entries/{id}"),
        Value::Null,
    )
    .await;
    let action = if archived { "archive" } else { "restore" };
    command(
        &state,
        actor,
        "POST",
        "/workspace/commands",
        json!({
            "request_id": Uuid::now_v7(),
            "action": action,
            "items": [{
                "entry_id": id,
                "base_revision": entry["revision"],
                "base_lifecycle_revision": entry["lifecycle_revision"]
            }]
        }),
    )
    .await;
}
pub async fn republish(pool: &PgPool, id: Uuid, edit: impl FnOnce(&mut Value)) {
    let state = AppState::for_test(pool.clone());
    let actor = super::admin(pool).await;
    let path = format!("/entries/{id}");
    let mut current = command(&state, actor, "GET", &path, Value::Null).await;
    let status = command(
        &state,
        actor,
        "GET",
        &format!("{path}/publication"),
        Value::Null,
    )
    .await;
    edit(&mut current["draft"]);
    let saved = command(
        &state,
        actor,
        "PUT",
        &path,
        json!({"expected_revision":current["revision"],"draft":current["draft"]}),
    )
    .await;
    let base = json!({"base_revision":saved["revision"],"base_lifecycle_revision":status["lifecycle_revision"]});
    let preview = command(
        &state,
        actor,
        "POST",
        &format!("{path}/publication-preview"),
        base.clone(),
    )
    .await;
    assert_eq!(preview["can_publish"], true, "{preview}");
    command(&state,actor,"POST",&format!("{path}/publications"),json!({"request_id":Uuid::now_v7(),"base_revision":base["base_revision"],"base_lifecycle_revision":base["base_lifecycle_revision"],"preview_token":preview["preview_token"]})).await;
}
