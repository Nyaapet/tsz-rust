use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use tsz_rust::{
    admin::{AdminRepository, AdminRole, NewAdmin},
    state::AppState,
};
use uuid::Uuid;
#[path = "shared_sentences/audio.rs"]
mod audio_tests;
#[sqlx::test]
async fn minimum_sentence_creation_grant_supports_owned_source_and_cascades_revocation(
    pool: PgPool,
) {
    use tsz_rust::admin::permissions::{catalog, model::*, service};
    let state = AppState::for_test(pool.clone());
    let super_id = admin(&pool).await;
    let actor = admin_with_role(&pool, AdminRole::Admin).await;
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id = $1")
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();
    let source = entry(&pool, actor, "wonderful").await;
    let grant = service::preview(
        &pool,
        super_id,
        PreviewRequest {
            catalog_version: catalog::catalog_version(),
            targets: vec![PreviewTarget {
                admin_id: actor,
                expected_version: Some(0),
            }],
            grant: vec!["sentences.create".into()],
            revoke: vec![],
        },
    )
    .await
    .unwrap();
    let change = &grant.targets[0];
    service::apply(
        &pool,
        super_id,
        Uuid::now_v7(),
        ChangeRequest {
            catalog_version: catalog::catalog_version(),
            targets: vec![ChangeTarget {
                admin_id: actor,
                expected_version: 0,
                grant: change.grant.clone(),
                revoke: change.revoke.clone(),
            }],
        },
    )
    .await
    .unwrap();
    let input = json!({"source_entry_id": source, "source_sense_id": sense_id(source), "content": content(source)});
    let (status, body) = call(&state, actor, Method::POST, ROOT, Some(input)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "minimum previewed grant must allow creation: {body}"
    );
    assert_eq!(body["revision"], 1);
    assert_eq!(body["entries"][0]["id"], source.to_string());
    let other_source = entry(&pool, super_id, "wonderful").await;
    let (status, body) = call(&state, actor, Method::POST, ROOT, Some(json!({"source_entry_id": other_source, "source_sense_id": sense_id(other_source), "content": content(other_source)}))).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "source ownership guard must remain: {body}"
    );
    let revoked = service::preview(
        &pool,
        super_id,
        PreviewRequest {
            catalog_version: catalog::catalog_version(),
            targets: vec![PreviewTarget {
                admin_id: actor,
                expected_version: Some(1),
            }],
            grant: vec![],
            revoke: vec!["words.edit".into()],
        },
    )
    .await
    .unwrap();
    let change = &revoked.targets[0];
    assert_eq!(change.dependency_revocations, vec!["sentences.create"]);
    let result = service::apply(
        &pool,
        super_id,
        Uuid::now_v7(),
        ChangeRequest {
            catalog_version: catalog::catalog_version(),
            targets: vec![ChangeTarget {
                admin_id: actor,
                expected_version: 1,
                grant: change.grant.clone(),
                revoke: change.revoke.clone(),
            }],
        },
    )
    .await
    .unwrap();
    assert_eq!(result.targets[0].permissions, change.after);
    let (status, body) = call(&state, actor, Method::POST, ROOT, Some(json!({"source_entry_id": source, "source_sense_id": sense_id(source), "content": content(source)}))).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "new request must observe revocation: {body}"
    );
}

#[sqlx::test]
async fn standalone_sentence_persists_retries_and_can_be_linked_later(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, actor, "wonderful").await;
    let mut linked = content(source);
    linked["annotations"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a["target"]["state"] == "linked");
    let mut standalone = linked.clone();
    standalone["annotations"] = json!([]);
    let input = json!({"content": standalone});
    let (status, created) = call(&state, actor, Method::POST, ROOT, Some(input.clone())).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["entries"], json!([]));
    let id = created["id"].as_str().unwrap();
    let origin: Option<Uuid> =
        sqlx::query_scalar("SELECT source_entry_id FROM lexicon.shared_sentences WHERE id=$1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(origin, None);
    let (status, retry) = call(&state, actor, Method::POST, ROOT, Some(input)).await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry["id"], created["id"]);
    assert_eq!(retry["revision"], 1);
    let (status, fetched) = call(&state, actor, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["content"], standalone);
    let (status, updated) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":linked})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (status, listed) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}&sense_id={}", sense_id(source)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["items"][0]["id"], created["id"]);
    assert_eq!(listed["items"][0]["content"], linked);
}

#[sqlx::test]
async fn standalone_creation_keeps_permission_context_and_target_validation(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, actor, "wonderful").await;
    let mut standalone = content(source);
    standalone["annotations"] = json!([]);
    for context in [
        json!({"source_entry_id":source}),
        json!({"source_sense_id":sense_id(source)}),
        json!({"source_entry_id":source,"source_sense_id":sense_id(source)}),
    ] {
        let mut input = context;
        input["content"] = standalone.clone();
        let (status, body) = call(&state, actor, Method::POST, ROOT, Some(input)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let mut invalid = content(source);
    invalid["annotations"][0]["target"]["target_sense_id"] = json!(Uuid::now_v7());
    let (status, body) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"content":invalid})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.create'")
        .bind(actor).execute(&pool).await.unwrap();
    let (status, body) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"content":standalone})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

const ROOT: &str = "/api/v1/admin/lexicon/sentences";

async fn audio_asset(pool: &PgPool, owner: Uuid) -> Value {
    let id = Uuid::now_v7();
    let created_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id) VALUES($1,$2,$3,'audio/wav',3,'en-GB','female','sentence.wav',$4) RETURNING created_at",
    )
    .bind(id)
    .bind(format!("assets/{id}.wav"))
    .bind(format!("uploads/{id}.wav"))
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    json!({"id":id,"locale":"en-GB","gender":"female","content_type":"audio/wav","size_bytes":3,"duration_ms":null,"original_name":"sentence.wav","created_at":created_at})
}

#[sqlx::test]
async fn sentence_audio_survives_create_and_independent_read(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let asset = audio_asset(&pool, actor).await;
    let mut input = content(source);
    input["sentence"]["en_text"]["common"]["audio_assets"] = json!([asset]);
    let id = input["sentence"]["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({
            "source_entry_id":source,"source_sense_id":sense_id(source),"content":input
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "uploaded audio must be writable: {body}"
    );
    let (status, saved) = call(&state, actor, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["content"]["sentence"]["en_text"]["common"]["audio_assets"],
        input["sentence"]["en_text"]["common"]["audio_assets"]
    );
}

#[sqlx::test]
async fn generated_sentence_audio_is_bound_and_retained_by_version(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let asset = audio_asset(&pool, actor).await;
    let asset_id = Uuid::parse_str(asset["id"].as_str().unwrap()).unwrap();
    let mut input = content(source);
    let rich = json!({"version":2,"text":input["sentence"]["en_text"]["common"]["value"]["text"],"annotations":[]});
    input["sentence"]["en_text"]["common"]["value"] = rich.clone();
    let version = Uuid::now_v7();
    let setting = json!({"version_id":version,"version_name":"正式","locale":"en-GB","voice_id":"sonia","enabled":true,"rate_percent":0,"audio_asset_id":asset_id});
    sqlx::query("INSERT INTO lexicon.audio_generations(asset_id,request_id,created_by_admin_id,input_hash,source,voice,resolved_content,state) VALUES($1,$2,$3,$4,$5,$6,$7,'ready')")
        .bind(asset_id).bind(Uuid::now_v7()).bind(actor).bind(vec![0u8;32])
        .bind(json!({"kind":"text","content":rich,"form_links":[]}))
        .bind(json!({"version_id":version,"voice_id":"sonia","locale":"en-GB","rate_percent":0,"pitch_semitones":0,"volume_percent":100,"style":""}))
        .bind(&rich).execute(&pool).await.unwrap();
    input["sentence"]["en_text"]["common"]["voice_profile"] = json!({"voices":[setting]});
    let (status, created) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":input})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(
        created["content"]["sentence"]["en_text"]["common"]["voice_profile"]["voices"][0]["audio_asset_id"],
        json!(asset_id)
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.shared_sentence_audio_asset_references WHERE asset_id=$1",
    )
    .bind(asset_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    let mut changed = created["content"].clone();
    changed["sentence"]["en_text"]["common"]["voice_profile"]["voices"][0]["rate_percent"] =
        json!(-25);
    let (status, _) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{}", created["id"].as_str().unwrap()),
        Some(json!({"base_revision":created["revision"],"content":changed})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

async fn admin(pool: &PgPool) -> Uuid {
    admin_with_role(pool, AdminRole::SuperAdmin).await
}

async fn admin_with_role(pool: &PgPool, role: AdminRole) -> Uuid {
    let ordinary = role == AdminRole::Admin;
    let id = Uuid::now_v7();
    AdminRepository::new(pool.clone())
        .create(NewAdmin {
            id,
            phone: format!("shared-{id}"),
            display_name: "例句测试".into(),
            password_hash: "hashed".into(),
            role,
            must_change_password: false,
            created_by_admin_id: None,
        })
        .await
        .unwrap();
    if ordinary {
        sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) SELECT $1, unnest(ARRAY['words.access','words.create','words.edit','words.associate','words.publish','words.archive','words.restore','words.rollback','sentences.access','sentences.create','sentences.edit','sentences.associate','sentences.publish','sentences.withdraw','sentences.restore','sentences.rollback']), $1")
            .bind(id).execute(pool).await.unwrap();
    }
    id
}
fn node_id(entry: Uuid, tag: u8) -> Uuid {
    let mut bytes = *entry.as_bytes();
    bytes[0] ^= tag;
    Uuid::from_bytes(bytes)
}
fn sense_id(entry: Uuid) -> Uuid {
    node_id(entry, 4)
}
fn target_ref(entry: Uuid) -> Value {
    json!({"state":"linked","target_entry_id":entry,"target_pos_id":node_id(entry,1),"target_base_form_id":node_id(entry,2),"target_form_id":node_id(entry,2),"target_variant_id":node_id(entry,3),"target_sense_id":sense_id(entry)})
}
async fn entry(pool: &PgPool, owner: Uuid, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.entries(id,content_schema_version,language,kind,revision,detection_snapshot,created_by_admin_id,updated_by_admin_id) VALUES($1,3,'en','word',1,'{}',$2,$2)").bind(id).bind(owner).execute(pool).await.unwrap();
    let forms = json!({"pos":[{"pos_id":node_id(id,1),"pos":"verb","forms":[{"id":node_id(id,2),"form_type":"base","regional_variants":{"mode":"common","common":{"id":node_id(id,3),"dialect":"common","spelling":name,"origin":"manual","pronunciations":[]}}}],"form_groups":[{"id":node_id(id,5),"is_regular":true,"scope":"general","dialect_rules":{"spelling_mode":"unified","phonetic_mode":"unified"},"members":[{"id":node_id(id,9),"form_id":node_id(id,2)}]}]}]});
    let meanings = json!({"sense_groups":[],"pos":[{"pos_id":node_id(id,1),"grammar_structures":[],"senses":[{"id":sense_id(id),"sub_pos":"","level":"A1","depends_on_context":false,"definitions":[],"sentences":[],"relations":[]}]}]});
    sqlx::query("INSERT INTO lexicon.entry_editor_projection(entry_id,forms,meanings,rebuilt_revision) VALUES($1,$2,$3,1)").bind(id).bind(forms).bind(meanings).execute(pool).await.unwrap();
    for (tag, kind) in [
        (1, "pos"),
        (2, "concrete_form"),
        (3, "form_variant"),
        (4, "sense"),
    ] {
        sqlx::query("INSERT INTO lexicon.nodes(id,entry_id,node_type) VALUES($1,$2,$3)")
            .bind(node_id(id, tag))
            .bind(id)
            .bind(kind)
            .execute(pool)
            .await
            .unwrap();
    }
    for side in ["uk", "us"] {
        sqlx::query("INSERT INTO lexicon.surface_sources(entry_id,source_id,source_kind,source_node_id,language,entry_kind,dialect,dialect_scope,surface,normalized_surface,normalization_version,source_revision,content_scope,pos_id,pos,form_type,variant_id,form_id,group_ids,projection_version) VALUES($1,$2,'form_variant',$3,'en','word','common',$4,$5,$5,1,1,'draft',$6,'verb','base',$3,$7,ARRAY[$8]::uuid[],'test')")
            .bind(id).bind(format!("{id}-{side}")).bind(node_id(id,3)).bind(side).bind(name).bind(node_id(id,1)).bind(node_id(id,2)).bind(node_id(id,5)).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO lexicon.v3_entry_state(entry_id,origin,initial_headwords,initial_headword_keys) VALUES($1,'native',$2,$3)").bind(id).bind(json!({"mode":"unified","common":name})).bind(vec![format!("uk:{name}"),format!("us:{name}")]).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon.entry_presentation_projection(entry_id,content_schema_version,source_revision,label,matched_surfaces,strategy_version) VALUES($1,3,1,$2,ARRAY[$2]::text[],'test')").bind(id).bind(name).execute(pool).await.unwrap();
    id
}
async fn call(
    state: &AppState,
    actor: Uuid,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_with_key(state, actor, method, path, body, Uuid::now_v7()).await
}

async fn call_with_key(
    state: &AppState,
    actor: Uuid,
    method: Method,
    path: &str,
    body: Option<Value>,
    idempotency_key: Uuid,
) -> (StatusCode, Value) {
    let token = state
        .admin_token_manager
        .generate(actor, AdminRole::Admin.as_str())
        .unwrap();
    // Existing editing cases inspect the explicit draft view. Publication cases opt in below.
    let path = if method == Method::GET
        && path.starts_with(ROOT)
        && !path.contains("/targets")
        && !path.contains("/publications")
        && !path.contains("/withdrawal-impact")
        && !path.contains("view=")
    {
        format!(
            "{path}{}view=draft",
            if path.contains('?') { '&' } else { '?' }
        )
    } else {
        path.to_owned()
    };
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("Idempotency-Key", idempotency_key.to_string())
        .header("X-TSZ-Sentence-Formatting", "v1")
        .header("X-TSZ-Voice-Versions", "v2");
    let body = if let Some(body) = body {
        if body.pointer("/content/forms_format").is_some() {
            req = req.header("X-TSZ-Form-Contents", "v1");
        }
        req = req.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    let res = tsz_rust::router(state.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}
async fn remove_sentence_annotation(
    state: &AppState,
    actor: Uuid,
    id: &str,
    target: Uuid,
    base_revision: i64,
) -> (StatusCode, Value) {
    let (status, draft) = call(
        state,
        actor,
        Method::GET,
        &format!("{ROOT}/{id}?view=draft"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{draft}");
    let mut content = draft["content"].clone();
    content["annotations"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a["target"]["target_sense_id"] != json!(sense_id(target)));
    call(
        state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":base_revision,"content":content})),
    )
    .await
}

fn content(target: Uuid) -> Value {
    let translation = Uuid::now_v7();
    json!({"sentence":{"id":Uuid::now_v7(),"level":"B1","en_text":{"mode":"unified","common":{"id":Uuid::now_v7(),"origin":"manual","value":{"version":2,"text":"A wonderful flower.","annotations":[]}}},"zh_text_id":translation,"zh_text":{"version":2,"text":"一朵美丽的花。","annotations":[]},"zh_translations":[{"id":translation,"band":"balanced_fluency","language":"zh","content":{"version":2,"text":"一朵美丽的花。","annotations":[]}}],"links":[]},"annotations":[{"id":Uuid::now_v7(),"source_dialect":"common","source_segments":[{"start":2,"end":11,"surface":"wonderful"}],"target":target_ref(target)},{"id":Uuid::now_v7(),"source_dialect":"common","source_segments":[{"start":12,"end":18,"surface":"flower"}],"target":{"state":"pending","kind":"word","headword":"flower","gloss":"花"}}]})
}
/// `content(source)` 那条例句对 `source` 的标注在 `problem` / 影响预览里的样子：
/// 只此一条、已失效，目标节点与例句摘要都点得出来。
fn assert_single_stale_sentence_reference(references: &Value, source: Uuid, sentence_id: &str) {
    let references = references
        .as_array()
        .unwrap_or_else(|| panic!("引用清单应为数组：{references}"));
    assert_eq!(references.len(), 1, "{references:?}");
    let reference = &references[0];
    assert_eq!(reference["kind"], "shared_sentence", "{reference}");
    assert_eq!(reference["stale"], true, "{reference}");
    assert_eq!(reference["target"]["variant_id"], json!(node_id(source, 3)));
    assert_eq!(reference["target"]["sense_id"], json!(sense_id(source)));
    assert_eq!(reference["source"]["sentence_id"], sentence_id);
    assert_eq!(reference["source"]["sentence_text"], "A wonderful flower.");
    assert_eq!(reference["source"]["segments"][0]["surface"], "wonderful");
}
fn assert_inbound_reference_conflict(problem: &Value, source: Uuid, sentence_id: &str) {
    assert_eq!(problem["code"], "inbound_reference_conflict", "{problem}");
    assert_single_stale_sentence_reference(
        &problem["meta"]["inbound_references"],
        source,
        sentence_id,
    );
}

fn assert_sentence_creator(value: &Value, actor: Uuid) {
    assert_eq!(value["created_by_admin_id"], json!(actor), "{value}");
    assert_eq!(
        value["created_by"], "例句测试",
        "display name must stay unchanged"
    );
}

#[sqlx::test]
async fn sentence_creator_uuid_is_stable_across_read_write_and_publication_responses(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let publisher = admin(&pool).await;
    let flags = tsz_rust::config::SmartLexiconV3Flags {
        create: true,
        projection: true,
        publish: true,
        ..tsz_rust::config::SmartLexiconV3Flags::all_disabled()
    };
    let state = AppState::for_test_with_smart_lexicon_v3_flags(pool.clone(), flags);
    let input = json!({"source_entry_id": source, "source_sense_id": sense_id(source), "content": content(source)});
    let (status, created) = call(&state, actor, Method::POST, ROOT, Some(input.clone())).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_sentence_creator(&created, actor);
    let id = created["id"].as_str().unwrap();
    let (status, replay) = call(&state, actor, Method::POST, ROOT, Some(input)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_sentence_creator(&replay, actor);
    let mut changed = created["content"].clone();
    changed["annotations"] = json!([]);
    let (status, updated) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision": 1, "content": changed})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_sentence_creator(&updated, actor);
    for view in ["draft", "published"] {
        if view == "published" {
            let publish_key = Uuid::now_v7();
            let publish_input = json!({"base_revision": updated["revision"], "base_lifecycle_revision": updated["lifecycle_revision"]});
            let path = format!("{ROOT}/{id}/publications");
            let (status, published) = call_with_key(
                &state,
                publisher,
                Method::POST,
                &path,
                Some(publish_input.clone()),
                publish_key,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{published}");
            assert_sentence_creator(&published, actor);
            sqlx::query("UPDATE platform.idempotency_records SET response_body = response_body - 'created_by_admin_id' WHERE actor_id=$1 AND idempotency_key=$2")
                .bind(publisher).bind(publish_key).execute(&pool).await.unwrap();
            let (status, replay) = call_with_key(
                &state,
                publisher,
                Method::POST,
                &path,
                Some(publish_input),
                publish_key,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "old stored publication response must remain replayable: {replay}"
            );
            assert_eq!(
                replay, published,
                "only the creator field may be backfilled"
            );
        }
        let (status, detail) = call(
            &state,
            actor,
            Method::GET,
            &format!("{ROOT}/{id}?view={view}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_sentence_creator(&detail, actor);
        let (status, list) = call(
            &state,
            actor,
            Method::GET,
            &format!("{ROOT}?view={view}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_sentence_creator(&list["items"][0], actor);
    }
    let (status, history) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}/{id}/publications"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history[0]["created_by_admin_id"], json!(actor));
    assert_eq!(history[0]["published_by_admin_id"], json!(publisher));
    let publication_id = history[0]["id"].as_str().unwrap();
    let (status, historical) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}/{id}/publications/{publication_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{historical}");
    assert_eq!(historical["created_by_admin_id"], json!(actor));
    let (_, current) = call(&state, actor, Method::GET, &format!("{ROOT}/{id}"), None).await;
    let (status, second) = call(
        &state,
        publisher,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id": source, "source_sense_id": sense_id(source), "content": content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second_id = second["id"].as_str().unwrap();
    let mut second_content = second["content"].clone();
    second_content["annotations"] = json!([]);
    let (status, second) = call(
        &state,
        publisher,
        Method::PUT,
        &format!("{ROOT}/{second_id}"),
        Some(json!({"base_revision": 1, "content": second_content})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let batch_key = Uuid::now_v7();
    let batch_input = json!({"schema_version": 3, "items": [], "sentences": [
        {"sentence_id": id, "base_revision": current["revision"], "base_lifecycle_revision": current["lifecycle_revision"]},
        {"sentence_id": second["id"], "base_revision": second["revision"], "base_lifecycle_revision": second["lifecycle_revision"]}
    ]});
    let batch_path = "/api/v1/admin/lexicon/entries/publications/batch";
    let (status, batch) = call_with_key(
        &state,
        publisher,
        Method::POST,
        batch_path,
        Some(batch_input.clone()),
        batch_key,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    assert_sentence_creator(&batch["sentences"][0], actor);
    assert_sentence_creator(&batch["sentences"][1], publisher);
    sqlx::query("UPDATE platform.idempotency_records SET response_body=jsonb_set(response_body,'{sentences}',(SELECT jsonb_agg(item - 'created_by_admin_id') FROM jsonb_array_elements(response_body->'sentences') AS item)) WHERE actor_id=$1 AND idempotency_key=$2")
        .bind(publisher).bind(batch_key).execute(&pool).await.unwrap();
    let (status, replay) = call_with_key(
        &state,
        publisher,
        Method::POST,
        batch_path,
        Some(batch_input.clone()),
        batch_key,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "old stored batch response must remain replayable: {replay}"
    );
    assert_eq!(
        replay, batch,
        "backfilling owners must preserve the frozen result"
    );
    let unavailable = Uuid::now_v7();
    sqlx::query("UPDATE platform.idempotency_records SET response_body=jsonb_set(response_body,'{sentences,0,id}',to_jsonb($3::text)) WHERE actor_id=$1 AND idempotency_key=$2")
        .bind(publisher).bind(batch_key).bind(unavailable.to_string()).execute(&pool).await.unwrap();
    let (status, denied) = call_with_key(
        &state,
        publisher,
        Method::POST,
        batch_path,
        Some(batch_input),
        batch_key,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an unavailable creator cannot be guessed from publisher: {denied}"
    );
}

#[sqlx::test]
async fn annotations_define_membership_and_unlink_preserves_shared_content(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let flower = entry(&pool, actor, "flower").await;
    let homograph = entry(&pool, actor, "flower").await;
    let state = AppState::for_test(pool.clone());
    let mut proposed = content(source);
    proposed["annotations"][1]["target"] = json!(target_ref(flower));
    let input =
        json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed});
    let (status, saved) = call(&state, actor, Method::POST, ROOT, Some(input.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["id"].as_str().unwrap();
    assert_eq!(saved["entries"].as_array().unwrap().len(), 2);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentence_collections")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "creation must not create a second membership record"
    );
    for target in [source, flower] {
        let (_, view) = call(
            &state,
            actor,
            Method::GET,
            &format!("{ROOT}?entry_id={target}"),
            None,
        )
        .await;
        assert_eq!(view["total"], 1);
        assert_eq!(view["items"][0]["id"], saved["id"]);
    }
    // A legacy collection without a Linked annotation cannot make a sentence appear.
    sqlx::query(
        "INSERT INTO lexicon.shared_sentence_collections(sentence_id,entry_id) VALUES($1,$2)",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .bind(homograph)
    .execute(&pool)
    .await
    .unwrap();
    let (_, view) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={homograph}"),
        None,
    )
    .await;
    assert_eq!(view["total"], 0);
    let mut changed = saved["content"].clone();
    changed["sentence"]["level"] = json!("C1");
    let (status, updated) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"context_entry_id":source,"context_sense_id":sense_id(source),"content":changed})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (_, view) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(view["items"][0]["content"]["sentence"]["level"], "C1");
    let (status, _) = remove_sentence_annotation(&state, actor, id, source, 1).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = remove_sentence_annotation(&state, actor, id, source, 2).await;
    assert_eq!(status, StatusCode::OK);
    let (_, replay) = call(&state, actor, Method::POST, ROOT, Some(input.clone())).await;
    assert_eq!(replay["revision"], 3);
    assert_eq!(
        replay["entries"].as_array().unwrap().len(),
        1,
        "replay must not restore unlinked targets"
    );
    let (_, source_view) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}"),
        None,
    )
    .await;
    assert_eq!(source_view["total"], 0);
    let (_, flower_view) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(flower_view["total"], 1);
    let (status, _) = call(
        &state,
        actor,
        Method::DELETE,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":3})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&state, actor, Method::POST, ROOT, Some(input)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn rejects_invalid_targets_positions_and_foreign_draft_without_partial_writes(pool: PgPool) {
    let owner = admin(&pool).await;
    let other = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let original = content(source);
    let (status, _) = call(
        &state,
        other,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":original}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut bad = original.clone();
    bad["annotations"][0]["source_segments"][0]["end"] = json!(99);
    let (status, _) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":bad})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut missing = original.clone();
    missing["annotations"][0]["target"]["target_entry_id"] = json!(Uuid::now_v7());
    let (status, _) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":missing}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let input =
        json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":original});
    let (status, _) = call(&state, owner, Method::POST, ROOT, Some(input.clone())).await;
    assert_eq!(status, StatusCode::OK);
    let mut conflict = input;
    conflict["content"]["sentence"]["level"] = json!("C2");
    let (status, _) = call(&state, owner, Method::POST, ROOT, Some(conflict)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn named_voice_versions_survive_shared_sentence_save_and_protect_legacy_writes(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let mut state = AppState::for_test(pool.clone());
    state.interface_languages = tsz_rust::i18n::InterfaceLanguages::from_pairs(&[(
        "I18N_ADMIN_SUPPORTED_LOCALES".into(),
        "zh-Hans,zh-Hant,en-GB,en-US".into(),
    )])
    .unwrap();
    let mut proposed = content(source);
    let profile = json!({"voices":[
        {"voice_id":"sonia","enabled":false,"rate_percent":-25,"version_id":Uuid::now_v7(),"version_name":"慢读","locale":"en-GB"},
        {"voice_id":"sonia","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"自然","locale":"en-GB"}
    ]});
    proposed["sentence"]["en_text"]["common"]["voice_profile"] = profile.clone();
    let (status, created) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let (status, read) = call(&state, owner, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        read["content"]["sentence"]["en_text"]["common"]["voice_profile"],
        profile
    );
    let mut updated = read["content"].clone();
    updated["sentence"]["en_text"]["common"]["voice_profile"]["voices"][0]["version_name"] =
        json!("清晰慢读");
    let (status, saved) = call(
        &state,
        owner,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":read["revision"],"content":updated})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let token = state
        .admin_token_manager
        .generate(owner, AdminRole::Admin.as_str())
        .unwrap();
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{ROOT}/{id}?view=draft"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let legacy: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!legacy["content"].to_string().contains("version_id"));
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("{ROOT}/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"base_revision":saved["revision"],"content":legacy["content"]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let legacy_error: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        legacy_error["detail"]
            .as_str()
            .unwrap()
            .contains("保留本地输入")
    );
    let response = tsz_rust::router(state)
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("{ROOT}/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-tsz-localization", "v1")
                .header(header::ACCEPT_LANGUAGE, "en-US")
                .body(Body::from(
                    json!({"base_revision":saved["revision"],"content":legacy["content"]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let localized: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        localized["detail"]
            .as_str()
            .unwrap()
            .contains("Preserve your local input")
    );
}

#[sqlx::test]
async fn disabled_flash_without_audio_allows_sentence_neural_edits_and_preserves_versions(
    pool: PgPool,
) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    tsz_rust::speech::preview::PreviewRepository::new(pool.clone())
        .ensure_catalog_voices()
        .await
        .unwrap();
    let flash_alias: String = sqlx::query_scalar(
        "SELECT alias FROM speech.voices WHERE provider_voice_id='en-US-Tiana:DragonHDFlashLatestNeural'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let token = state
        .admin_token_manager
        .generate(actor, AdminRole::Admin.as_str())
        .unwrap();
    let request = |method: Method, path: &str, body: Value| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-TSZ-Voice-Versions", "v2")
            .header("X-TSZ-Voice-Models", "v1")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let mut proposed = content(source);
    let flash = json!({"version_id":Uuid::now_v7(),"version_name":"Flash 自然","locale":"en-US","voice_id":flash_alias,"enabled":true,"rate_percent":0});
    proposed["sentence"]["en_text"]["common"]["voice_profile"] = json!({"voices":[flash.clone()]});
    let response = tsz_rust::router(state.clone())
        .oneshot(request(
            Method::POST,
            ROOT,
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let created: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let path = format!("{ROOT}/{}", created["id"].as_str().unwrap());
    let mut disabled = flash;
    disabled["enabled"] = json!(false);
    let profile =
        json!({"voices":[disabled,{"voice_id":"en-us-aria","enabled":true,"rate_percent":0}]});
    proposed["sentence"]["en_text"]["common"]["voice_profile"] = profile.clone();
    proposed["sentence"]["en_text"]["common"]["value"]["annotations"] =
        json!([{"type":"pause","at":1,"duration_ms":300}]);
    let response = tsz_rust::router(state.clone())
        .oneshot(request(
            Method::PUT,
            &path,
            json!({"base_revision":created["revision"],"content":proposed}),
        ))
        .await
        .unwrap();
    let status = response.status();
    let saved: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "disabled Flash must not restrict Neural edits: {saved}"
    );
    let response = tsz_rust::router(state.clone())
        .oneshot(request(
            Method::GET,
            &format!("{path}?view=draft"),
            Value::Null,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let read: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        read["content"]["sentence"]["en_text"]["common"]["voice_profile"],
        profile
    );
    assert_eq!(
        read["content"]["sentence"]["en_text"]["common"]["value"],
        proposed["sentence"]["en_text"]["common"]["value"]
    );
    for bound in [false, true] {
        let mut invalid = proposed.clone();
        let voices = &mut invalid["sentence"]["en_text"]["common"]["voice_profile"]["voices"];
        if bound {
            voices[0]["audio_asset_id"] = json!(Uuid::now_v7());
        } else {
            voices[0]["enabled"] = json!(true);
            voices[1]["enabled"] = json!(false);
        }
        let response = tsz_rust::router(state.clone())
            .oneshot(request(
                Method::PUT,
                &path,
                json!({"base_revision":saved["revision"],"content":invalid}),
            ))
            .await
            .unwrap();
        let status = response.status();
        let problem: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
        assert_eq!(problem["code"], "invalid_speech_preview");
        assert_eq!(
            problem["detail"],
            tsz_rust::speech::SpeechModelError::UnsupportedModelCapability.to_string()
        );
    }
}

#[sqlx::test]
async fn native_sentence_versions_reopen_and_block_old_client_overwrites(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let token = state
        .admin_token_manager
        .generate(owner, AdminRole::Admin.as_str())
        .unwrap();
    let mut proposed = content(source);
    let voices = json!([{"voice_id":"natasha","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"自然","locale":"en-AU"},{"voice_id":"swara","enabled":true,"rate_percent":0,"version_id":Uuid::now_v7(),"version_name":"补充","locale":"en-IN"}]);
    proposed["sentence"]["en_text"]["common"]["voice_profile"] = json!({"voices":voices});
    let response=tsz_rust::router(state.clone()).oneshot(Request::builder().method(Method::POST).uri(ROOT).header(header::AUTHORIZATION,format!("Bearer {token}")).header(header::CONTENT_TYPE,"application/json").header("X-TSZ-Voice-Versions","v2").header("X-TSZ-Voice-Locales","v1").body(Body::from(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let saved: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        saved["content"]["sentence"]["en_text"]["common"]["voice_profile"]["voices"],
        voices
    );
    let id = saved["id"].as_str().unwrap();
    let (status, old) = call(&state, owner, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        old["content"]["sentence"]["en_text"]["common"]["voice_profile"]["voices"],
        json!([])
    );
    let (status, _) = call(
        &state,
        owner,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":saved["revision"],"content":old["content"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let stored: Value =
        sqlx::query_scalar("SELECT content FROM lexicon.shared_sentences WHERE id=$1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored["en_text"]["common"]["voice_profile"]["voices"],
        voices
    );
}

#[sqlx::test]
async fn rejects_voice_settings_and_noncanonical_translation_annotations(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let mut voice = content(source);
    voice["sentence"]["en_text"]["common"]["voice_profile"] =
        json!({"voices":[{"voice_id":"en-GB-SoniaNeural","enabled":true,"rate_percent":1000}]});
    let (status, _) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":voice})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut alias = content(source);
    alias["sentence"]["zh_text"]["annotations"] =
        json!([{"type":"emphasis","start":0,"end":999,"level":"strong"}]);
    let (status, _) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":alias})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn target_archive_race_rechecks_status_before_writing(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let target = entry(&pool, owner, "flower").await;
    let state = AppState::for_test(pool.clone());
    let mut archive = pool.begin().await.unwrap();
    sqlx::query("UPDATE lexicon.entries SET archived_at=now() WHERE id=$1")
        .bind(target)
        .execute(&mut *archive)
        .await
        .unwrap();
    let mut proposed = content(source);
    proposed["annotations"][1]["target"] = json!(target_ref(target));
    let request = tokio::spawn(async move {
        call(
            &state,
            owner,
            Method::POST,
            ROOT,
            Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed})),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE '%ORDER BY id FOR SHARE%')").fetch_one(&pool).await.unwrap();
            if waiting { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("target validation must hold a row lock");
    archive.commit().await.unwrap();
    let (status, _) = request.await.unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn origin_deletion_does_not_lock_or_remove_independently_published_sentence(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let proposed = content(source);
    let (status, saved) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap();
    let mut unlinked = saved["content"].clone();
    unlinked["annotations"] = json!([]);
    let (status, _) = call(
        &state,
        owner,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":unlinked})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut locked = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM lexicon.shared_sentences WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *locked)
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        sqlx::query("DELETE FROM lexicon.entries WHERE id=$1")
            .bind(source)
            .execute(&pool),
    )
    .await
    .expect("origin deletion must not wait on sentence lock")
    .unwrap();
    locked.rollback().await.unwrap();
    let (status, remaining) = call(&state, owner, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(remaining["entries"], json!([]));
}

#[sqlx::test]
async fn shared_schema_can_be_reverted_and_reapplied_in_isolation(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261128120000_dubbing_dependency_owners.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261029010000_publication_audio_reviews.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261018140000_shared_sentence_audio.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260923030000_shared_sentence_publications.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260912230000_shared_sentence_senses.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260912181500_shared_sentence_origin.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260912180000_shared_sentences.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260912180000_shared_sentences.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260912181500_shared_sentence_origin.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260912230000_shared_sentence_senses.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260913120000_shared_sentence_targets.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20260923030000_shared_sentence_publications.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::raw_sql(include_str!(
        "../migrations/20261018140000_shared_sentence_audio.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261029010000_publication_audio_reviews.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261128120000_dubbing_dependency_owners.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
}

#[sqlx::test]
async fn list_remains_consistent_while_sentences_are_deleted(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let mut ids = Vec::new();
    for _ in 0..12 {
        let (status, item) = call(
            &state,
            owner,
            Method::POST,
            ROOT,
            Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        ids.push(item["id"].as_str().unwrap().to_owned());
    }
    let reader_state = state.clone();
    let reader = tokio::spawn(async move {
        for _ in 0..20 {
            let (status, page) = call(
                &reader_state,
                owner,
                Method::GET,
                &format!("{ROOT}?page_size=50"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{page}");
            assert_eq!(
                page["total"].as_u64().unwrap() as usize,
                page["items"].as_array().unwrap().len()
            );
        }
    });
    for id in ids {
        let (status, _) = call(
            &state,
            owner,
            Method::DELETE,
            &format!("{ROOT}/{id}"),
            Some(json!({"base_revision":1})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    reader.await.unwrap();
}

#[sqlx::test]
async fn busy_entry_context_returns_retryable_conflict_without_writes(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let mut held = pool.begin().await.unwrap();
    tsz_rust::lexicon::repository::LexiconRepository::lock_surface_contexts(&mut held, &[source])
        .await
        .unwrap();
    let (status, problem) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "reference_conflict");
    held.rollback().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn rollback_refuses_to_erase_new_shared_content(pool: PgPool) {
    let owner = admin(&pool).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let (status, _) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let error = sqlx::raw_sql(include_str!(
        "../migrations/20260912180000_shared_sentences.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(error.to_string().contains("shared sentences exist"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test]
async fn shared_references_block_single_and_batch_archive_until_explicitly_unlinked(pool: PgPool) {
    let owner = admin(&pool).await;
    // Earlier rows would be archived first by the sorted batch if the transaction were not atomic.
    let plain = entry(&pool, owner, "plain").await;
    let source = entry(&pool, owner, "origin").await;
    let target = entry(&pool, owner, "wonderful").await;
    let redis_url = std::env::var("TEST_REDIS_URL")
        .or_else(|_| std::env::var("REDIS_URL"))
        .expect("isolated Redis URL");
    let redis = deadpool_redis::Config::from_url(redis_url)
        .create_pool(Some(deadpool_redis::Runtime::Tokio1))
        .unwrap();
    let state = AppState::for_test_with_redis(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(tsz_rust::config::SmartLexiconV3Flags::all_enabled());
    let (status, saved) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":target,"source_sense_id":sense_id(target),"content":content(target)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let sentence_id = saved["id"].as_str().unwrap();
    let archive_path = format!("/api/v1/admin/lexicon/entries/{target}/archive");
    let archive_input = json!({"base_revision":1,"base_lifecycle_revision":1});
    let (status, problem) = call(
        &state,
        owner,
        Method::POST,
        &archive_path,
        Some(archive_input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "reference_conflict");
    let (status, problem) = call(&state, owner, Method::POST, "/api/v1/admin/lexicon/entries/archive-batch", Some(json!({"entries":[{"id":plain,"base_revision":1,"base_lifecycle_revision":1},{"id":source,"base_revision":1,"base_lifecycle_revision":1},{"id":target,"base_revision":1,"base_lifecycle_revision":1}]}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    let archived: i64 =
        sqlx::query_scalar("SELECT count(*) FROM lexicon.entries WHERE archived_at IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        archived, 0,
        "batch including the source still cannot strand independently published sentences"
    );
    let mut updated_content = saved["content"].clone();
    updated_content["sentence"]["level"] = json!("C1");
    let (status, updated) = call(
        &state,
        owner,
        Method::PUT,
        &format!("{ROOT}/{sentence_id}"),
        Some(json!({"base_revision":1,"content":updated_content})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (status, _) = remove_sentence_annotation(&state, owner, sentence_id, target, 2).await;
    assert_eq!(status, StatusCode::OK);
    let (status, archived) = call(
        &state,
        owner,
        Method::POST,
        &archive_path,
        Some(archive_input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    let (status, retained) = call(
        &state,
        owner,
        Method::GET,
        &format!("{ROOT}/{sentence_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retained["content"]["sentence"]["level"], "C1");
}

fn linked(target: Uuid, segments: Value) -> Value {
    json!({"id":Uuid::now_v7(),"source_dialect":"common","source_segments":segments,"target":target_ref(target)})
}
fn sentence_body(text: &str, annotations: Value) -> Value {
    let mut body = content(Uuid::now_v7());
    body["sentence"]["en_text"]["common"]["value"]["text"] = json!(text);
    body["annotations"] = annotations;
    body
}
async fn registered_form(pool: &PgPool, id: Uuid, surface: &str, kind: &str, dialect: &str) {
    let mut forms: Value =
        sqlx::query_scalar("SELECT forms FROM lexicon.entry_editor_projection WHERE entry_id=$1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
    forms["pos"][0]["forms"].as_array_mut().unwrap().push(json!({"id":node_id(id,6),"form_type":"past_tense","regional_variants":{"mode":"uk_us","uk":{"id":node_id(id,7),"dialect":"uk","spelling":surface,"origin":"manual","pronunciations":[]},"us":{"id":node_id(id,8),"dialect":"us","spelling":"unused","origin":"manual","pronunciations":[]}}}));
    forms["pos"][0]["form_groups"] = json!([{"id":node_id(id,5),"is_regular":true,"scope":"general","dialect_rules":{"spelling_mode":"unified","phonetic_mode":"unified"},"members":[{"id":node_id(id,9),"form_id":node_id(id,2)},{"id":node_id(id,10),"form_id":node_id(id,6)}]}]);
    sqlx::query("UPDATE lexicon.entry_editor_projection SET forms=$2 WHERE entry_id=$1")
        .bind(id)
        .bind(forms)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO lexicon.surface_sources(entry_id,source_id,source_kind,source_node_id,language,entry_kind,dialect,dialect_scope,surface,normalized_surface,normalization_version,source_revision,content_scope,pos_id,pos,form_type,variant_id,form_id,group_ids,projection_version) VALUES($1,$2,'form_variant',$3,'en',$4,$5,$5,$6,$6,1,1,'draft',$7,'verb','past_tense',$3,$8,ARRAY[$7]::uuid[],'test')")
        .bind(id).bind(Uuid::now_v7().to_string()).bind(node_id(id,7)).bind(kind).bind(dialect).bind(surface).bind(node_id(id,1)).bind(node_id(id,6)).execute(pool).await.unwrap();
}

#[sqlx::test]
async fn context_requires_exact_entry_and_complete_registered_surface(pool: PgPool) {
    let actor = admin(&pool).await;
    let phrase = entry(&pool, actor, "make up").await;
    sqlx::query("UPDATE lexicon.entries SET kind='phrase' WHERE id=$1")
        .bind(phrase)
        .execute(&pool)
        .await
        .unwrap();
    let homograph = entry(&pool, actor, "make up").await;
    sqlx::query("UPDATE lexicon.entries SET kind='phrase' WHERE id=$1")
        .bind(homograph)
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::for_test(pool.clone());
    let segments =
        json!([{"start":3,"end":7,"surface":"make"},{"start":18,"end":20,"surface":"up"}]);
    let text = "We make the story up.";
    for annotations in [
        json!([]),
        json!([linked(homograph, segments.clone())]),
        json!([{"id":Uuid::now_v7(),"source_dialect":"common","source_segments":segments,"target":{"state":"pending","kind":"phrase","headword":"make up","gloss":null}}]),
    ] {
        let body = sentence_body(text, annotations);
        let (status, problem) = call(
            &state,
            actor,
            Method::POST,
            ROOT,
            Some(
                json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":body}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    }
    let body = sentence_body(text, json!([linked(phrase, segments.clone())]));
    let (status, saved) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":body})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "noncontiguous lemma must work: {saved}"
    );
    let id = saved["id"].as_str().unwrap();
    let mut removed = saved["content"].clone();
    removed["annotations"] = json!([]);
    let (status, _) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"context_entry_id":phrase,"context_sense_id":sense_id(phrase),"content":removed})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "contextual save cannot drop the last relation"
    );
    let (_, unchanged) = call(&state, actor, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(unchanged["revision"], 1, "failed save is atomic");
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id=$1")
        .bind(phrase)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        revision, 1,
        "independent sentence save must not save meanings"
    );
    let (status, _) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":removed})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "global editor may leave the sentence unlinked"
    );
    let mut substring = sentence_body(
        "We maker the story up.",
        json!([linked(
            phrase,
            json!([{"start":3,"end":7,"surface":"make"},{"start":19,"end":21,"surface":"up"}])
        )]),
    );
    let (status, _) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":substring})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "maker cannot be truncated to make"
    );
    substring = sentence_body(
        "We made the story up.",
        json!([linked(
            phrase,
            json!([{"start":3,"end":7,"surface":"made"},{"start":18,"end":20,"surface":"up"}])
        )]),
    );
    let (status, _) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":substring})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "do not guess unregistered inflections"
    );
    registered_form(&pool, phrase, "made up", "phrase", "uk").await;
    substring["annotations"][0]["target"]["target_form_id"] = json!(node_id(phrase, 6));
    substring["annotations"][0]["target"]["target_variant_id"] = json!(node_id(phrase, 7));
    let (status, saved_form) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":substring})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "registered form must work: {saved_form}"
    );
    let mut wrong_form = body.clone();
    wrong_form["sentence"]["id"] = json!(Uuid::now_v7());
    wrong_form["annotations"][0]["target"]["target_form_id"] = json!(node_id(phrase, 6));
    wrong_form["annotations"][0]["target"]["target_variant_id"] = json!(node_id(phrase, 7));
    let (status, _) = call(&state, actor, Method::POST, ROOT,
        Some(json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":wrong_form}))).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "lemma text cannot select the past-tense form"
    );
    substring["sentence"]["id"] = json!(Uuid::now_v7());
    substring["annotations"][0]["source_dialect"] = json!("us");
    let variant = substring["sentence"]["en_text"]["common"].clone();
    substring["sentence"]["en_text"] =
        json!({"mode":"uk_us","uk":{"state":"empty"},"us":{"state":"ready","variant":variant}});
    let (status, _) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":phrase,"source_sense_id":sense_id(phrase),"content":substring})),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "UK-only form must not validate a US annotation"
    );
}

#[sqlx::test]
async fn repeated_links_count_once_and_all_are_removed_by_explicit_unlink(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "make").await;
    let state = AppState::for_test(pool.clone());
    let proposed = sentence_body(
        "make make",
        json!([
            linked(source, json!([{"start":0,"end":4,"surface":"make"}])),
            linked(source, json!([{"start":5,"end":9,"surface":"make"}]))
        ]),
    );
    let (status, saved) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":proposed}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["id"].as_str().unwrap();
    let (_, list) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}&page_size=1"),
        None,
    )
    .await;
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let (status, _) = remove_sentence_annotation(&state, actor, id, source, 1).await;
    assert_eq!(status, StatusCode::OK);
    let (_, remaining) = call(&state, actor, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(remaining["content"]["annotations"], json!([]));
    assert_eq!(
        remaining["content"]["sentence"],
        saved["content"]["sentence"]
    );
    let (_, list) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}"),
        None,
    )
    .await;
    assert_eq!(list["total"], 0);
}

#[sqlx::test]
async fn exact_targets_are_paginated_and_use_the_same_forms_as_save(pool: PgPool) {
    let actor = admin(&pool).await;
    let other = admin(&pool).await;
    let context = entry(&pool, actor, "make").await;
    for _ in 0..51 {
        entry(&pool, actor, "make").await;
    }
    entry(&pool, actor, "maker").await;
    entry(&pool, other, "make").await;
    let state = AppState::for_test(pool.clone());
    let (status, page) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}/targets?q=make&kind=word&dialect=common&context_entry_id={context}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["total"], 53);
    assert_eq!(page["items"].as_array().unwrap().len(), 50);
    let (_, page2) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}/targets?q=make&kind=word&page=2"),
        None,
    )
    .await;
    assert_eq!(page2["total"], 53);
    assert_eq!(page2["items"].as_array().unwrap().len(), 3);
    let (_, target) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}/targets?entry_id={context}&context_entry_id={context}"),
        None,
    )
    .await;
    assert_eq!(target["items"][0]["id"], context.to_string());
    assert_eq!(target["items"][0]["surfaces"].as_array().unwrap().len(), 2);
    let mut tampered = content(context);
    tampered["annotations"][1]["target"]["headword"] = json!("make1");
    let (status, _) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":context,"source_sense_id":sense_id(context),"content":tampered})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "pending text cannot be changed independently of the selected fragment"
    );
}

#[sqlx::test]
async fn global_editor_can_repair_archived_legacy_targets(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let flower = entry(&pool, actor, "flower").await;
    let state = AppState::for_test(pool.clone());
    let mut body = content(source);
    body["annotations"][1]["target"] = json!(target_ref(flower));
    let (status, saved) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":body})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query("UPDATE lexicon.entries SET archived_at=now() WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    body["annotations"] = json!([body["annotations"][1].clone()]);
    let id = saved["id"].as_str().unwrap();
    let (status, repaired) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":body})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repaired}");
    assert_eq!(repaired["entries"].as_array().unwrap().len(), 1);
    assert_eq!(repaired["entries"][0]["id"], flower.to_string());
    assert_eq!(
        repaired["content"]["sentence"],
        saved["content"]["sentence"]
    );
}

#[sqlx::test]
async fn shared_draft_reads_do_not_grant_editing_ownership(pool: PgPool) {
    let owner = admin(&pool).await;
    let other = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, owner, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    let (status, saved) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, list) = call(
        &state,
        other,
        Method::GET,
        &format!("{ROOT}?entry_id={source}"),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a filtered shared-library read is not a word edit"
    );
    assert_eq!(list["items"][0]["id"], saved["id"]);
    let id = saved["id"].as_str().unwrap();
    let mut changed = saved["content"].clone();
    changed["sentence"]["level"] = json!("C1");
    let (status, updated) = call(
        &state,
        other,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":changed})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "reading a shared draft does not grant editing ownership: {updated}"
    );
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM lexicon.shared_sentences WHERE id=$1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(revision, 1);
    let (status, _) = call(
        &state,
        other,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":2,"context_entry_id":source,"context_sense_id":sense_id(source),"content":changed})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the contextual word editor still respects word write permission"
    );
}

#[sqlx::test]
async fn sense_membership_is_precise_and_unlink_preserves_other_senses(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "make").await;
    let second = node_id(source, 11);
    let mut meanings: Value = sqlx::query_scalar(
        "SELECT meanings FROM lexicon.entry_editor_projection WHERE entry_id=$1",
    )
    .bind(source)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut other = meanings["pos"][0]["senses"][0].clone();
    other["id"] = json!(second);
    meanings["pos"][0]["senses"]
        .as_array_mut()
        .unwrap()
        .push(other);
    sqlx::query("UPDATE lexicon.entry_editor_projection SET meanings=$2 WHERE entry_id=$1")
        .bind(source)
        .bind(meanings)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO lexicon.nodes(id,entry_id,node_type) VALUES($1,$2,'sense')")
        .bind(second)
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::for_test(pool.clone());
    let mut second_link = linked(source, json!([{"start":5,"end":9,"surface":"make"}]));
    second_link["target"]["target_sense_id"] = json!(second);
    let content = sentence_body(
        "make make",
        json!([
            linked(source, json!([{"start":0,"end":4,"surface":"make"}])),
            second_link
        ]),
    );
    let (status, saved) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["id"].as_str().unwrap();
    assert_eq!(saved["entries"][0]["senses"].as_array().unwrap().len(), 2);
    for sense in [sense_id(source), second] {
        let (_, list) = call(
            &state,
            actor,
            Method::GET,
            &format!("{ROOT}?entry_id={source}&sense_id={sense}"),
            None,
        )
        .await;
        assert_eq!(list["total"], 1);
        assert_eq!(list["items"][0]["id"], id);
    }
    let (status, _) = remove_sentence_annotation(&state, actor, id, source, 1).await;
    assert_eq!(status, StatusCode::OK);
    let (_, first) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}&sense_id={}", sense_id(source)),
        None,
    )
    .await;
    let (_, other) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}&sense_id={second}"),
        None,
    )
    .await;
    assert_eq!(first["total"], 0);
    assert_eq!(other["total"], 1);
    assert_eq!(
        other["items"][0]["content"]["sentence"],
        saved["content"]["sentence"]
    );
    let (status, _) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?sense_id={second}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status,_)=call(&state,actor,Method::PUT,&format!("{ROOT}/{id}"),Some(json!({"base_revision":2,"context_entry_id":source,"context_sense_id":sense_id(source),"content":other["items"][0]["content"]}))).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "another sense of the same entry cannot satisfy the editing context"
    );
}

#[sqlx::test]
async fn sense_identity_cannot_be_forged_and_legacy_links_require_repair(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let other = entry(&pool, actor, "wonderful").await;
    let state = AppState::for_test(pool.clone());
    // TASK#58：变体实例 id 不再是引用的有效性判据——绑定坐标是「词形 + 方言侧」，id 只作快速
    // 路径，所以它不在下面这份「身份」清单里（容忍范例见
    // form_changes_and_old_publications_cannot_strand_sentence_targets 里的 id 漂移用例）。
    // 其余四个目标节点仍是身份，冒用一律 400。
    for field in [
        "target_pos_id",
        "target_base_form_id",
        "target_form_id",
        "target_sense_id",
    ] {
        let mut body = content(source);
        body["annotations"][0]["target"][field] = target_ref(other)[field].clone();
        let (status, problem) = call(
            &state,
            actor,
            Method::POST,
            ROOT,
            Some(
                json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":body}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {problem}");
    }
    let mut body = content(source);
    body["annotations"][0]["target"]["target_publication_id"] = json!(Uuid::now_v7());
    let (status, _) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":body})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"content":content(source)})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a source entry without its sense cannot create a sentence"
    );
    let (status,saved)=call(&state,actor,Method::POST,ROOT,Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE lexicon.shared_sentence_annotations SET target_ref=NULL,target_sense_id=NULL WHERE sentence_id=$1 AND target_entry_id=$2").bind(id).bind(source).execute(&pool).await.unwrap();
    let (_, legacy) = call(&state, actor, Method::GET, &format!("{ROOT}/{id}"), None).await;
    assert_eq!(
        legacy["content"]["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["target"]["target_entry_id"] == source.to_string())
            .unwrap()["target"]["state"],
        "entry_only"
    );
    let (_, list) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={source}&sense_id={}", sense_id(source)),
        None,
    )
    .await;
    assert_eq!(
        list["total"], 0,
        "legacy entry links must not be assigned to a guessed sense"
    );
    let (status, _) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":legacy["content"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, repaired) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":saved["content"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repaired}");
    assert_eq!(repaired["id"], saved["id"]);
    let error = sqlx::raw_sql(include_str!(
        "../migrations/20260913120000_shared_sentence_targets.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(error.to_string().contains("sense targets"), "{error}");
}

#[sqlx::test]
async fn referenced_sense_draft_can_be_removed_and_stale_annotation_can_be_unlinked(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let state = AppState::for_test(pool.clone())
        .with_smart_lexicon_v3_flags_for_test(tsz_rust::config::SmartLexiconV3Flags::all_enabled());
    let (_,saved)=call(&state,actor,Method::POST,ROOT,Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    let id = saved["id"].as_str().unwrap();
    let path = format!("/api/v1/admin/lexicon/entries/{source}/steps/meanings");
    let input = json!({"schema_version":3,"base_revision":1,"intent":"save","content":{"sense_groups":[],"pos":[{"pos_id":node_id(source,1),"grammar_structures":[],"senses":[]}]}});
    let (status, problem) = call(&state, actor, Method::PUT, &path, Some(input.clone())).await;
    assert_eq!(status, StatusCode::OK, "{problem}");
    let (status, impact) = call(
        &state,
        actor,
        Method::GET,
        &format!("/api/v1/admin/lexicon/entries/{source}/inbound-references"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_single_stale_sentence_reference(&impact["items"], source, id);
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id=$1")
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(revision, 2);
    let (status, _) = remove_sentence_annotation(&state, actor, id, source, 1).await;
    assert_eq!(status, StatusCode::OK);
    let mut input = input;
    input["base_revision"] = json!(2);
    let (status, result) = call(&state, actor, Method::PUT, &path, Some(input)).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status,_)=call(&state,actor,Method::POST,ROOT,Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "retained node UUID does not make a removed sense valid"
    );
}

async fn bind_form_fixture(pool: &PgPool, source: Uuid) {
    // 词形影响与保存都验证稳定身份，夹具需要对应的关系行和父子绑定。
    sqlx::query("INSERT INTO lexicon.entry_pos(id,entry_id,part_of_speech_id,entry_kind,sort_order) SELECT $1,$2,id,'word',0 FROM catalog.parts_of_speech WHERE code='verb'")
        .bind(node_id(source, 1)).bind(source).execute(pool).await.unwrap();
    for (tag, parent, role, stable) in [
        (1, None, "forms.pos", false),
        (2, Some(1), "forms.concrete_form", false),
        (3, Some(2), "forms.form_variant:common", true),
        (4, Some(1), "meanings.sense", false),
    ] {
        sqlx::query(
            "UPDATE lexicon.nodes SET parent_node_id=$2,node_role=$3,stable_slot=$4 WHERE id=$1",
        )
        .bind(node_id(source, tag))
        .bind(parent.map(|tag| node_id(source, tag)))
        .bind(role)
        .bind(stable)
        .execute(pool)
        .await
        .unwrap();
    }
    // 直接写入的夹具需补齐共享内容迁移会建立的当前图与身份账本。
    let mut tx = pool.begin().await.unwrap();
    for (tag, kind, parent, role) in [
        (5, "form_group", 1, "forms.form_group"),
        (9, "group_membership", 5, "forms.group_membership"),
    ] {
        sqlx::query("INSERT INTO lexicon.nodes(id,entry_id,node_type,parent_node_id,node_role,stable_slot) VALUES($1,$2,$3,$4,$5,false)")
            .bind(node_id(source, tag)).bind(source).bind(kind).bind(node_id(source, parent)).bind(role).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("INSERT INTO lexicon.v3_form_groups(id,entry_id,entry_pos_id,is_regular,ordinal,scope,spelling_mode,phonetic_mode) VALUES($1,$2,$3,true,0,'general','unified','unified')")
        .bind(node_id(source, 5)).bind(source).bind(node_id(source, 1)).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_concrete_forms(id,entry_id,entry_pos_id,form_type,ordinal) VALUES($1,$2,$3,'base',0)")
        .bind(node_id(source, 2)).bind(source).bind(node_id(source, 1)).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_group_memberships(id,entry_id,entry_pos_id,form_group_id,form_id,ordinal) VALUES($1,$2,$3,$4,$5,0)")
        .bind(node_id(source, 9)).bind(source).bind(node_id(source, 1)).bind(node_id(source, 5)).bind(node_id(source, 2)).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_form_variants(id,entry_id,form_id,dialect,spelling,normalized_spelling,normalization_version,origin,is_regular) SELECT $1,$2,$3,'common',forms#>>'{pos,0,forms,0,regional_variants,common,spelling}',forms#>>'{pos,0,forms,0,regional_variants,common,spelling}',1,'manual',true FROM lexicon.entry_editor_projection WHERE entry_id=$2")
        .bind(node_id(source, 3)).bind(source).bind(node_id(source, 2)).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE lexicon.entry_editor_projection SET forms=lexicon.v3_legacy_forms_to_shared(forms) WHERE entry_id=$1")
        .bind(source).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_form_contents(id,entry_id,content) SELECT (content->>'id')::uuid,entry_id,content FROM lexicon.entry_editor_projection, jsonb_array_elements(forms->'contents') content WHERE entry_id=$1")
        .bind(source).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_form_content_bindings(form_id,entry_id,content_id,regional_bindings) SELECT (form->>'id')::uuid,entry_id,(form->>'content_id')::uuid,form->'regional_bindings' FROM lexicon.entry_editor_projection,jsonb_array_elements(forms->'pos') pos,jsonb_array_elements(pos->'forms') form WHERE entry_id=$1")
        .bind(source).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_form_content_slots(id,entry_id,content_id,role) SELECT id,entry_id,id,'content' FROM lexicon.v3_form_contents WHERE entry_id=$1")
        .bind(source).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_form_content_slots(id,entry_id,content_id,parent_slot_id,role) SELECT (region.value->>'id')::uuid,content.entry_id,content.id,content.id,region.key FROM lexicon.v3_form_contents content,jsonb_each(content.content->'regional_variants') region WHERE content.entry_id=$1 AND region.key IN ('common','uk','us')")
        .bind(source).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO lexicon.v3_form_content_node_slots(node_id,entry_id,content_id,content_slot_id) SELECT (region.value->>'id')::uuid,binding.entry_id,binding.content_id,(region.value->>'content_slot_id')::uuid FROM lexicon.v3_form_content_bindings binding,jsonb_each(binding.regional_bindings) region WHERE binding.entry_id=$1 AND region.key IN ('common','uk','us')")
        .bind(source).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn shared_forms_payload(pool: &PgPool, expanded: &Value) -> Value {
    sqlx::query_scalar("SELECT lexicon.v3_legacy_forms_to_shared($1)")
        .bind(expanded)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn form_changes_and_old_publications_cannot_strand_sentence_targets(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    bind_form_fixture(&pool, source).await;
    let redis_url = std::env::var("TEST_REDIS_URL")
        .or_else(|_| std::env::var("REDIS_URL"))
        .expect("isolated Redis URL");
    let redis = deadpool_redis::Config::from_url(redis_url)
        .create_pool(Some(deadpool_redis::Runtime::Tokio1))
        .unwrap();
    let state = AppState::for_test_with_redis(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(tsz_rust::config::SmartLexiconV3Flags::all_enabled());
    let (status, envelope) = call(
        &state,
        actor,
        Method::GET,
        &format!("/api/v1/admin/lexicon/entries/{source}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{envelope}");
    let mut snapshot = envelope["word"].clone();
    let publication = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.entry_publications(id,entry_id,publication_number,source_revision,content_schema_version,snapshot,snapshot_hash,published_by_admin_id) VALUES($1,$2,1,1,3,$3,$4,$5)").bind(publication).bind(source).bind(&snapshot).bind(vec![1u8;32]).bind(actor).execute(&pool).await.unwrap();
    let mut body = content(source);
    body["annotations"][0]["target"]["target_publication_id"] = json!(publication);
    let (status, saved) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":body})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["id"].as_str().unwrap();
    // 拼写改成与标注片段对不上：仍会失效（数据自洽底线不放宽）。
    let mut respelled = snapshot["forms"].clone();
    respelled["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"] =
        json!("wonderfully");
    let respelled = shared_forms_payload(&pool, &respelled).await;
    let (status, impact) = call(
        &state,
        actor,
        Method::POST,
        &format!("/api/v1/admin/lexicon/entries/{source}/steps/forms/impact"),
        Some(json!({"schema_version":3,"base_revision":1,"content":respelled})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    // 影响预览与保存同一判定：预览先把会被破坏的标注列出来。
    assert_single_stale_sentence_reference(&impact["blocked_references"], source, id);
    let (status, problem) = call(
        &state,
        actor,
        Method::PUT,
        &format!("/api/v1/admin/lexicon/entries/{source}/steps/forms"),
        Some(json!({"schema_version":3,"base_revision":1,"intent":"save","content":respelled,"confirmed_impact_token":impact["confirmation_token"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{problem}");
    let (_, affected) = call(
        &state,
        actor,
        Method::GET,
        &format!("/api/v1/admin/lexicon/entries/{source}/inbound-references"),
        None,
    )
    .await;
    assert_single_stale_sentence_reference(&affected["items"], source, id);

    // 同一地区不能替换稳定变体 ID；合法的 common ↔ uk_us 切换另行验证。
    let mut drifted = snapshot["forms"].clone();
    drifted["pos"][0]["forms"][0]["regional_variants"]["common"]["id"] = json!(Uuid::now_v7());
    let drifted = shared_forms_payload(&pool, &drifted).await;
    let (status, impact) = call(
        &state,
        actor,
        Method::POST,
        &format!("/api/v1/admin/lexicon/entries/{source}/steps/forms/impact"),
        Some(json!({"schema_version":3,"base_revision":2,"content":drifted})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{impact}");
    assert_eq!(impact["code"], "stable_node_id_changed");
    // A historical version without the referenced sense cannot become current.
    snapshot["meanings"]["pos"][0]["senses"] = json!([]);
    let empty_publication = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.entry_publications(id,entry_id,publication_number,source_revision,content_schema_version,snapshot,snapshot_hash,published_by_admin_id) VALUES($1,$2,2,2,3,$3,$4,$5)").bind(empty_publication).bind(source).bind(&snapshot).bind(vec![2u8;32]).bind(actor).execute(&pool).await.unwrap();
    let (status, problem) = call(
        &state,
        actor,
        Method::POST,
        &format!(
            "/api/v1/admin/lexicon/entries/{source}/publications/{empty_publication}/rollback"
        ),
        Some(json!({"schema_version":3,"base_revision":2,"base_lifecycle_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_inbound_reference_conflict(&problem, source, id);
    let (_, current) = call(
        &state,
        actor,
        Method::GET,
        &format!("/api/v1/admin/lexicon/entries/{source}"),
        None,
    )
    .await;
    assert_eq!(current["word"]["revision"], 2);
    let (status, _) = remove_sentence_annotation(&state, actor, id, source, 1).await;
    assert_eq!(status, StatusCode::OK);
    let (status,removed)=call(&state,actor,Method::PUT,&format!("/api/v1/admin/lexicon/entries/{source}/steps/meanings"),Some(json!({"schema_version":3,"base_revision":2,"intent":"save","content":snapshot["meanings"]}))).await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    // The old valid snapshot still contains the sense, but it no longer exists in saved draft.
    body["sentence"]["id"] = json!(Uuid::now_v7());
    let (status, problem) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":body})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "historical snapshot cannot resurrect a removed sense: {problem}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM lexicon.shared_sentences")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 1,
        "rejected reference must not create a partial sentence"
    );
}

#[sqlx::test]
async fn pending_candidates_are_paginated_and_claim_preserves_sentence(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let flower = entry(&pool, actor, "flower").await;
    let state = AppState::for_test(pool.clone());
    let mut first = content(source);
    first["sentence"]["en_text"]["common"]["value"]["text"] = json!("A wonderful flower flower.");
    let mut repeated = first["annotations"][1].clone();
    repeated["id"] = json!(Uuid::now_v7());
    repeated["source_segments"] = json!([{"start":19,"end":25,"surface":"flower"}]);
    first["annotations"].as_array_mut().unwrap().push(repeated);
    let mut saved = Vec::new();
    for body in [first, content(source)] {
        let (status, item) = call(
            &state,
            actor,
            Method::POST,
            ROOT,
            Some(
                json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":body}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{item}");
        saved.push(item);
    }
    for page in [1, 2] {
        let (status, items) = call(
            &state,
            actor,
            Method::GET,
            &format!("{ROOT}?pending_entry_id={flower}&page_size=1&page={page}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{items}");
        assert_eq!(
            items["total"], 2,
            "one sentence with repeated pending must count once"
        );
        assert_eq!(items["items"].as_array().unwrap().len(), 1);
    }
    let original = &saved[0];
    let id = original["id"].as_str().unwrap();
    let mut changed = original["content"].clone();
    for annotation in changed["annotations"].as_array_mut().unwrap() {
        if annotation["target"]["state"] == "pending" {
            annotation["target"] = target_ref(flower);
        }
    }
    let input = json!({"base_revision":1,"context_entry_id":flower,"context_sense_id":sense_id(flower),"content":changed});
    let (status, claimed) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["id"], original["id"]);
    assert_eq!(
        claimed["content"]["sentence"],
        original["content"]["sentence"]
    );
    assert_eq!(claimed["content"], changed);
    let (_, candidates) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?pending_entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(candidates["total"], 1);
    assert_eq!(candidates["items"][0]["id"], saved[1]["id"]);
    let (_, linked) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?entry_id={flower}&sense_id={}", sense_id(flower)),
        None,
    )
    .await;
    assert_eq!(linked["total"], 1);
    let (status, _) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(input),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Sorting uses updated_at rather than creation order.
    sqlx::query("UPDATE lexicon.shared_sentences SET updated_at='2099-01-01' WHERE id=$1")
        .bind(Uuid::parse_str(id).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let (_, sorted) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?sort=updated_at_desc&page_size=1"),
        None,
    )
    .await;
    assert_eq!(sorted["items"][0]["id"], original["id"]);
}

#[sqlx::test]
async fn sentence_status_filters_and_pending_scope_are_precise(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let flower = entry(&pool, actor, "flower").await;
    let state = AppState::for_test(pool.clone());
    let (_, original) = call(&state, actor, Method::POST, ROOT, Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    let id = original["id"].as_str().unwrap();
    for (status, total) in [("pending", 1), ("entry_only", 0), ("unlinked", 0)] {
        let (_, items) = call(
            &state,
            actor,
            Method::GET,
            &format!("{ROOT}?association_status={status}"),
            None,
        )
        .await;
        assert_eq!(items["total"], total, "{status}: {items}");
    }
    // A skeleton without senses may discover candidates, but cannot claim a made-up sense.
    sqlx::query("UPDATE lexicon.entry_editor_projection SET meanings=jsonb_set(meanings,'{pos,0,senses}','[]') WHERE entry_id=$1").bind(flower).execute(&pool).await.unwrap();
    let (_, items) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?pending_entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(items["total"], 1);
    let mut changed = original["content"].clone();
    changed["annotations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|a| a["target"]["state"] == "pending")
        .unwrap()["target"] = target_ref(flower);
    let (status, _) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"base_revision":1,"content":changed})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Current forms cannot resurrect the stale initial lemma after a rename.
    sqlx::query("UPDATE lexicon.surface_sources SET surface='flowers',normalized_surface='flowers' WHERE entry_id=$1").bind(flower).execute(&pool).await.unwrap();
    let (_, items) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?pending_entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(items["total"], 0);
    sqlx::query("UPDATE lexicon.surface_sources SET surface='flower',normalized_surface='flower',dialect_scope='us' WHERE entry_id=$1").bind(flower).execute(&pool).await.unwrap();
    sqlx::query("UPDATE lexicon.shared_sentence_annotations SET source_dialect='uk' WHERE sentence_id=$1 AND pending_kind IS NOT NULL").bind(Uuid::parse_str(id).unwrap()).execute(&pool).await.unwrap();
    let (_, items) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?pending_entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(
        items["total"], 0,
        "UK pending cannot match US-only spelling"
    );
    sqlx::query("UPDATE lexicon.shared_sentence_annotations SET source_dialect='common',pending_kind='phrase' WHERE sentence_id=$1 AND pending_kind IS NOT NULL").bind(Uuid::parse_str(id).unwrap()).execute(&pool).await.unwrap();
    let (_, items) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?pending_entry_id={flower}"),
        None,
    )
    .await;
    assert_eq!(items["total"], 0, "word and phrase must not cross-match");
    // Historical entry-only links have their own status, distinct from pending.
    sqlx::query("UPDATE lexicon.shared_sentence_annotations SET target_sense_id=NULL,target_ref=NULL WHERE sentence_id=$1 AND target_entry_id IS NOT NULL").bind(Uuid::parse_str(id).unwrap()).execute(&pool).await.unwrap();
    let (_, items) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?association_status=entry_only"),
        None,
    )
    .await;
    assert_eq!(items["total"], 1);
    sqlx::query("DELETE FROM lexicon.shared_sentence_annotations WHERE sentence_id=$1 AND target_entry_id IS NOT NULL").bind(Uuid::parse_str(id).unwrap()).execute(&pool).await.unwrap();
    let (_, items) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?association_status=unlinked"),
        None,
    )
    .await;
    assert_eq!(items["total"], 1, "pending-only sentence is unlinked");
    for query in [
        format!("entry_id={source}&pending_entry_id={flower}"),
        "association_status=unknown".into(),
        "sort=unknown".into(),
    ] {
        let (status, _) = call(&state, actor, Method::GET, &format!("{ROOT}?{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[test]
fn sentence_list_openapi_parameters_are_optional_queries() {
    use utoipa::OpenApi;
    let spec = serde_json::to_value(tsz_rust::openapi::ApiDoc::openapi()).unwrap();
    let parameters = spec["paths"][ROOT]["get"]["parameters"].as_array().unwrap();
    for name in [
        "association_status",
        "pending_entry_id",
        "sort",
        "entry_id",
        "meaning_id",
        "page",
        "page_size",
    ] {
        let parameter = parameters.iter().find(|p| p["name"] == name).unwrap();
        assert_eq!(parameter["in"], "query", "{name}: {parameter}");
        assert_eq!(parameter["required"], false, "{name}: {parameter}");
    }
}

/// `nodes` 里某个节点的 (node_type, total)。
fn node_total(body: &Value, node_id: Uuid) -> Option<(&str, u64)> {
    body["nodes"]
        .as_array()?
        .iter()
        .find(|node| node["node_id"] == json!(node_id))
        .map(|node| {
            (
                node["node_type"].as_str().unwrap(),
                node["total"].as_u64().unwrap(),
            )
        })
}

/// 例句里指向 `target` 的那条已关联标注的 id（另一条是待关联的 flower）。
fn linked_annotation_id(sentence: &Value, target: Uuid) -> Uuid {
    sentence["content"]["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|annotation| annotation["target"]["target_entry_id"] == json!(target))
        .and_then(|annotation| annotation["id"].as_str())
        .map(|id| Uuid::parse_str(id).unwrap())
        .unwrap_or_else(|| panic!("{sentence}"))
}

#[sqlx::test]
async fn inbound_references_list_sentence_targets_with_stale_first(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let state = AppState::for_test(pool.clone())
        .with_smart_lexicon_v3_flags_for_test(tsz_rust::config::SmartLexiconV3Flags::all_enabled());
    let path = format!("/api/v1/admin/lexicon/entries/{source}/inbound-references");
    let (status, missing) = call(
        &state,
        actor,
        Method::GET,
        &format!(
            "/api/v1/admin/lexicon/entries/{}/inbound-references",
            Uuid::now_v7()
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    let (status, empty) = call(&state, actor, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(
        empty,
        json!({"entry_id": source, "revision": 1, "nodes": [], "items": [], "truncated": false})
    );

    // 两条例句都标注了本词条；第二条随后被改成对不上的词面（模拟正文被改过）。
    let (status, first) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, second) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let fresh_annotation = linked_annotation_id(&first, source);
    let stale_annotation = linked_annotation_id(&second, source);
    assert!(
        fresh_annotation < stale_annotation,
        "后建的标注 id 更大，失效项排在前面才说明不是按 id 排的"
    );
    sqlx::query("UPDATE lexicon.shared_sentence_annotations SET source_segments=$2 WHERE id=$1")
        .bind(stale_annotation)
        .bind(json!([{"start":2,"end":8,"surface":"wonder"}]))
        .execute(&pool)
        .await
        .unwrap();

    let (status, body) = call(&state, actor, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entry_id"], json!(source));
    assert_eq!(body["revision"], 1);
    assert_eq!(body["truncated"], false);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{body}");
    let stale = &items[0];
    assert_eq!(
        stale["id"],
        json!(format!("shared_sentence:draft:{stale_annotation}"))
    );
    assert_eq!(stale["kind"], "shared_sentence");
    assert_eq!(stale["stale"], true, "{stale}");
    assert_eq!(stale["source"]["sentence_id"], second["id"]);
    assert_eq!(stale["source"]["segments"][0]["surface"], "wonder");
    let fresh = &items[1];
    assert_eq!(
        fresh["id"],
        json!(format!("shared_sentence:draft:{fresh_annotation}"))
    );
    assert_eq!(fresh["stale"], false, "{fresh}");
    assert_eq!(
        fresh["target"],
        json!({
            "pos_id": node_id(source, 1),
            "base_form_id": node_id(source, 2),
            "form_id": node_id(source, 2),
            "variant_id": node_id(source, 3),
            "sense_id": sense_id(source)
        })
    );
    assert_eq!(
        fresh["source"],
        json!({
            "sentence_id": first["id"],
            "sentence_revision": 1,
            "sentence_text": "A wonderful flower.",
            "source_dialect": "common",
            "segments": [{"start": 2, "end": 11, "surface": "wonderful"}]
        })
    );
    // 每条标注各计一次 pos / 原形 / 变体 / 词义；form_id 与 base_form_id 同一节点只计一次。
    assert_eq!(body["nodes"].as_array().unwrap().len(), 4, "{body}");
    assert_eq!(node_total(&body, node_id(source, 1)), Some(("pos", 2)));
    assert_eq!(node_total(&body, node_id(source, 2)), Some(("form", 2)));
    assert_eq!(node_total(&body, node_id(source, 3)), Some(("variant", 2)));
    assert_eq!(node_total(&body, sense_id(source)), Some(("sense", 2)));
}

#[sqlx::test]
async fn forms_impact_flags_only_changes_that_break_sentence_targets(pool: PgPool) {
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    bind_form_fixture(&pool, source).await;
    let redis_url = std::env::var("TEST_REDIS_URL")
        .or_else(|_| std::env::var("REDIS_URL"))
        .expect("isolated Redis URL");
    let redis = deadpool_redis::Config::from_url(redis_url)
        .create_pool(Some(deadpool_redis::Runtime::Tokio1))
        .unwrap();
    let state = AppState::for_test_with_redis(pool.clone(), redis)
        .with_smart_lexicon_v3_flags_for_test(tsz_rust::config::SmartLexiconV3Flags::all_enabled());
    let (status, saved) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["id"].as_str().unwrap();
    let (_, envelope) = call(
        &state,
        actor,
        Method::GET,
        &format!("/api/v1/admin/lexicon/entries/{source}"),
        None,
    )
    .await;
    let forms = envelope["word"]["forms"].clone();
    let impact_path = format!("/api/v1/admin/lexicon/entries/{source}/steps/forms/impact");

    // TASK#58：英美通用改成分列（变化组规则跟着改成两侧发音）：标注钉着的 common 变体 id
    // 消失，但绑定坐标是「词形 + 方言侧」，common ↔ uk_us 切换后引用自动跟随——不再算破坏。
    let mut split = forms.clone();
    split["pos"][0]["form_groups"][0]["dialect_rules"] =
        json!({"spelling_mode": "unified", "phonetic_mode": "distinguish"});
    split["pos"][0]["forms"][0]["regional_variants"] = json!({
        "mode": "uk_us",
        "uk": {"id": Uuid::now_v7(), "dialect": "uk", "spelling": "wonderful", "origin": "manual", "pronunciations": []},
        "us": {"id": Uuid::now_v7(), "dialect": "us", "spelling": "wonderful", "origin": "manual", "pronunciations": []}
    });
    let (status, impact) = call(
        &state,
        actor,
        Method::POST,
        &impact_path,
        Some(json!({"schema_version":3,"base_revision":1,"content":shared_forms_payload(&pool, &split).await})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert!(
        impact.get("blocked_references").is_none(),
        "结构漂移不该列出被破坏的引用：{impact}"
    );

    // 拼写改成与标注片段对不上：仍算破坏，预览点名它（预览只标真正破的改动）。
    let mut respelled = forms.clone();
    respelled["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"] =
        json!("wonderfully");
    let respelled = shared_forms_payload(&pool, &respelled).await;
    let (status, impact) = call(
        &state,
        actor,
        Method::POST,
        &impact_path,
        Some(json!({"schema_version":3,"base_revision":1,"content":respelled})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_single_stale_sentence_reference(&impact["blocked_references"], source, id);
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM lexicon.entries WHERE id=$1")
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(revision, 1);

    // 只补一条发音：引用照旧成立，预览不带 blocked_references。
    let mut harmless = forms.clone();
    harmless["pos"][0]["forms"][0]["regional_variants"]["common"]["pronunciations"] = json!([{
        "id": Uuid::now_v7(),
        "dict_phonetic": "/ˈwʌndəfʊl/",
        "actual_pron": "wʌndəfʊl",
        "style": "normal"
    }]);
    let (status, impact) = call(
        &state,
        actor,
        Method::POST,
        &impact_path,
        Some(json!({"schema_version":3,"base_revision":1,"content":shared_forms_payload(&pool, &harmless).await})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert!(
        impact.get("blocked_references").is_none(),
        "无关改动不该列出被破坏的引用：{impact}"
    );
}

#[sqlx::test]
async fn independent_sentence_association_permission_rejects_mixed_writes(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let owner = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, owner, "wonderful").await;
    let (status, created) = call(&state, owner, Method::POST, ROOT, Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let path = format!("{ROOT}/{id}");
    sqlx::query(
        "DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.edit'",
    )
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'sentences.associate',$1) ON CONFLICT DO NOTHING").bind(owner).execute(&pool).await.unwrap();
    let mut linked = created["content"].clone();
    linked["annotations"].as_array_mut().unwrap().pop();
    let mut forged = linked.clone();
    forged["sentence"]["level"] = json!("C2");
    let (status, error) = call(
        &state,
        owner,
        Method::PUT,
        &path,
        Some(json!({"base_revision":1,"content":forged})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    let (_, unchanged) = call(
        &state,
        owner,
        Method::GET,
        &format!("{path}?view=draft"),
        None,
    )
    .await;
    assert_eq!(unchanged["content"], created["content"]);
    assert_eq!(unchanged["revision"], 1);
    let (status, updated) = call(
        &state,
        owner,
        Method::PUT,
        &path,
        Some(json!({"base_revision":1,"content":linked})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (_, persisted) = call(
        &state,
        owner,
        Method::GET,
        &format!("{path}?view=draft"),
        None,
    )
    .await;
    assert_eq!(
        persisted["content"]["annotations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        persisted["content"]["sentence"],
        created["content"]["sentence"]
    );
    assert_eq!(persisted["revision"], 2);
}

#[sqlx::test]
async fn content_editor_can_save_both_dialects_when_annotations_only_reorder(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let owner = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, owner, "wonderful").await;
    let mut input = content(source);
    let uk = input["sentence"]["en_text"]["common"].clone();
    let mut us = uk.clone();
    us["id"] = json!(Uuid::now_v7());
    input["sentence"]["en_text"] = json!({"mode":"distinguish","source_dialect":"uk","uk":{"state":"ready","variant":uk},"us":{"state":"ready","variant":us}});
    let mut uk_annotation = input["annotations"][0].clone();
    uk_annotation["source_dialect"] = json!("uk");
    let mut us_annotation = uk_annotation.clone();
    us_annotation["id"] = json!(Uuid::now_v7());
    us_annotation["source_dialect"] = json!("us");
    input["annotations"] = json!([uk_annotation, us_annotation]);
    let (status, created) = call(
        &state,
        owner,
        Method::POST,
        ROOT,
        Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":input})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.associate'").bind(owner).execute(&pool).await.unwrap();
    let path = format!("{ROOT}/{}", created["id"].as_str().unwrap());
    let mut changed = created["content"].clone();
    changed["annotations"].as_array_mut().unwrap().reverse();
    changed["sentence"]["en_text"]["uk"]["variant"]["value"]["text"] = json!("A wonderful flower!");
    let (status, updated) = call(
        &state,
        owner,
        Method::PUT,
        &path,
        Some(json!({"base_revision":1,"content":changed})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (_, persisted) = call(
        &state,
        owner,
        Method::GET,
        &format!("{path}?view=draft"),
        None,
    )
    .await;
    assert_eq!(persisted["revision"], 2);
    assert_eq!(
        persisted["content"]["sentence"]["en_text"]["uk"]["variant"]["value"]["text"],
        "A wonderful flower!"
    );
    assert_eq!(
        persisted["content"]["annotations"],
        created["content"]["annotations"]
    );
}

#[sqlx::test]
async fn sentence_permission_migration_preserves_grants_and_tags(pool: PgPool) {
    let actor = admin_with_role(&pool, AdminRole::Admin).await;
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.publish'").bind(actor).execute(&pool).await.unwrap();
    let tag = Uuid::now_v7();
    sqlx::query("INSERT INTO permission_tags(id,name) VALUES($1,'task124')")
        .bind(tag)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO permission_tag_items(tag_id,permission_key) VALUES($1,'sentences.restore')",
    )
    .bind(tag)
    .execute(&pool)
    .await
    .unwrap();
    let up = include_str!("../migrations/20261013100000_sentence_permissions.up.sql");
    let down = include_str!("../migrations/20261013100000_sentence_permissions.down.sql");
    sqlx::raw_sql(up).execute(&pool).await.unwrap();
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT permission_key FROM admin_permission_grants WHERE admin_id=$1")
            .bind(actor)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(keys.contains(&"sentences.publish".into()));
    assert!(!keys.contains(&"sentences.restore".into()));
    let tag_keys: Vec<String> =
        sqlx::query_scalar("SELECT permission_key FROM permission_tag_items WHERE tag_id=$1")
            .bind(tag)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(tag_keys, vec!["sentences.publish"]);
    let version: i64 = sqlx::query_scalar("SELECT permission_version FROM admins WHERE id=$1")
        .bind(actor)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, 1);
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'sentences.read_published',$1)").bind(actor).execute(&pool).await.unwrap();
    sqlx::raw_sql(down).execute(&pool).await.unwrap();
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT permission_key FROM admin_permission_grants WHERE admin_id=$1")
            .bind(actor)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(keys.contains(&"sentences.restore".into()));
    assert!(keys.contains(&"sentences.publish".into()));
    assert!(!keys.contains(&"sentences.read_published".into()));
    sqlx::raw_sql(up).execute(&pool).await.unwrap();
    let tag_keys: Vec<String> =
        sqlx::query_scalar("SELECT permission_key FROM permission_tag_items WHERE tag_id=$1")
            .bind(tag)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(tag_keys, vec!["sentences.publish"]);
}

#[sqlx::test]
async fn trash_roundtrip_preserves_annotations_and_rejects_stale_versions(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin(&pool).await;
    let other = admin_with_role(&pool, AdminRole::Admin).await;
    let source = entry(&pool, actor, "wonderful").await;
    let (status, sentence) = call(&state, actor, Method::POST, ROOT, Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    assert_eq!(status, StatusCode::OK, "{sentence}");
    let id = sentence["id"].as_str().unwrap();
    let path = format!("{ROOT}/{id}");
    let revision = sentence["revision"].as_i64().unwrap();
    let input = json!({"base_revision":revision});
    assert_eq!(
        call(
            &state,
            other,
            Method::POST,
            &format!("{path}/trash"),
            Some(input.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/trash"),
            Some(json!({"base_revision":revision+1}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/trash"),
            Some(input.clone())
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&state, actor, Method::GET, &path, None).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, normal) = call(&state, actor, Method::GET, ROOT, None).await;
    assert_eq!(normal["total"], 0);
    let (_, trash) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?trash=true"),
        None,
    )
    .await;
    assert_eq!(trash["total"], 1, "{trash}");
    assert_eq!(trash["items"][0]["content"], sentence["content"]);
    assert_eq!(
        call(
            &state,
            actor,
            Method::PUT,
            &path,
            Some(json!({"base_revision":revision+1,"content":sentence["content"]}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/untrash"),
            Some(input)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/untrash"),
            Some(json!({"base_revision":revision+1}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (_, restored) = call(&state, actor, Method::GET, &path, None).await;
    assert_eq!(restored["content"], sentence["content"]);
    assert_eq!(restored["revision"], revision + 2);
    // Published-history drafts cannot enter trash, even after withdrawal.
    let publication = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.shared_sentence_publications(id,sentence_id,publication_number,source_revision,snapshot,published_by_admin_id) VALUES($1,$2,1,$3,$4,$5)")
        .bind(publication).bind(Uuid::parse_str(id).unwrap()).bind(revision+2).bind(&sentence["content"]).bind(actor).execute(&pool).await.unwrap();
    sqlx::query("UPDATE lexicon.shared_sentences SET current_publication_id=$2 WHERE id=$1")
        .bind(Uuid::parse_str(id).unwrap())
        .bind(publication)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/trash"),
            Some(json!({"base_revision":revision+2}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[sqlx::test]
async fn trash_refuses_invalid_targets_then_allows_permanent_delete(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    let (_, sentence) = call(&state, actor, Method::POST, ROOT, Some(json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content(source)}))).await;
    let id = sentence["id"].as_str().unwrap();
    let path = format!("{ROOT}/{id}");
    let revision = sentence["revision"].as_i64().unwrap();
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/trash"),
            Some(json!({"base_revision":revision}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    sqlx::query("UPDATE lexicon.entries SET archived_at=now() WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    let input = json!({"base_revision":revision+1});
    assert_eq!(
        call(
            &state,
            actor,
            Method::POST,
            &format!("{path}/untrash"),
            Some(input.clone())
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (_, trash) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?trash=true"),
        None,
    )
    .await;
    assert_eq!(trash["total"], 1);
    let rollback_error = sqlx::raw_sql(include_str!(
        "../migrations/20261030020000_sentence_trash.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        rollback_error
            .to_string()
            .contains("Restore or purge sentence trash before rollback")
    );
    let (_, after_rollback) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?trash=true"),
        None,
    )
    .await;
    assert_eq!(
        after_rollback, trash,
        "拒绝回退后，例句及其关联必须保持完整"
    );
    assert_eq!(
        call(&state, actor, Method::DELETE, &path, Some(input))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let (_, trash) = call(
        &state,
        actor,
        Method::GET,
        &format!("{ROOT}?trash=true"),
        None,
    )
    .await;
    assert_eq!(trash["total"], 0);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM lexicon.shared_sentence_annotations WHERE sentence_id=$1",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn empty_sentence_trash_migration_roundtrip(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261030020000_sentence_trash.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261030020000_sentence_trash.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
}

#[sqlx::test]
async fn legacy_sentence_read_is_nonmutating_and_v6_save_keeps_recordings_and_raw_origin(
    pool: PgPool,
) {
    let state = AppState::for_test(pool.clone());
    let actor = admin(&pool).await;
    let source = entry(&pool, actor, "wonderful").await;
    tsz_rust::speech::preview::PreviewRepository::new(pool.clone())
        .ensure_catalog_voices()
        .await
        .unwrap();
    let asset = audio_asset(&pool, actor).await;
    let mut content = content(source);
    content["sentence"]["en_text"]["common"]["audio_assets"] = json!([asset]);
    let (status, created) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(
            json!({"source_entry_id":source,"source_sense_id":sense_id(source),"content":content}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let mut stored = created["content"]["sentence"].clone();
    let legacy = json!({"mode":"inherit","area":"example"});
    stored["en_text"]["common"]["voice_profile"] = json!({"voices":[],"dubbing":legacy});
    sqlx::query("UPDATE lexicon.shared_sentences SET content=$2 WHERE id=$1")
        .bind(id)
        .bind(&stored)
        .execute(&pool)
        .await
        .unwrap();
    async fn negotiated(
        state: &AppState,
        actor: Uuid,
        id: Uuid,
        version: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let token = state
            .admin_token_manager
            .generate(actor, AdminRole::Admin.as_str())
            .unwrap();
        let request = Request::builder()
            .method(if body.is_some() {
                Method::PUT
            } else {
                Method::GET
            })
            .uri(format!("{ROOT}/{id}?view=draft"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-TSZ-Voice-Versions", version)
            .header("X-TSZ-Voice-Models", "v1")
            .header("X-TSZ-Voice-Locales", "v1")
            .header("X-TSZ-Sentence-Formatting", "v1")
            .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
            .unwrap();
        let r = tsz_rust::router(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = r.status();
        (
            status,
            serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap(),
        )
    }
    let (status, new) = negotiated(&state, actor, id, "v6", None).await;
    assert_eq!(status, StatusCode::OK, "{new}");
    let profile = &new["content"]["sentence"]["en_text"]["common"]["voice_profile"];
    assert_eq!(profile["legacy_dubbing"], legacy);
    assert_eq!(profile["dubbing"]["uk"]["mode"], "inherit");
    assert_eq!(profile["dubbing"]["us"]["mode"], "inherit");
    let raw: Value = sqlx::query_scalar("SELECT content FROM lexicon.shared_sentences WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(raw, stored);
    let (status, old) = negotiated(&state, actor, id, "v5", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        old["content"]["sentence"]["en_text"]["common"]["voice_profile"]
            .get("dubbing")
            .is_none()
    );
    let (status, _) = negotiated(
        &state,
        actor,
        id,
        "v5",
        Some(json!({"base_revision":old["revision"],"content":old["content"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut next = new["content"].clone();
    next["sentence"]["en_text"]["common"]["voice_profile"]
        .as_object_mut()
        .unwrap()
        .remove("legacy_dubbing");
    let (status, saved) = negotiated(
        &state,
        actor,
        id,
        "v6",
        Some(json!({"base_revision":new["revision"],"content":next})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["content"]["sentence"]["en_text"]["common"]["voice_profile"]["legacy_dubbing"],
        legacy
    );
    assert_eq!(
        saved["content"]["sentence"]["en_text"]["common"]["audio_assets"],
        json!([asset])
    );
}

#[sqlx::test]
async fn pre_a1_shared_sentence_rejects_legacy_replacement(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let actor = admin(&pool).await;
    let mut data = content(entry(&pool, actor, "wonderful").await);
    data["annotations"] = json!([]);
    let (status, created) = call(
        &state,
        actor,
        Method::POST,
        ROOT,
        Some(json!({"content":data})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE pre_a1_controls SET editing=true")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(r#"UPDATE lexicon.shared_sentences SET content=jsonb_set(content,'{level}','"Pre-A1"') WHERE id=$1"#).bind(id).execute(&pool).await.unwrap();
    let (status, problem) = call(
        &state,
        actor,
        Method::PUT,
        &format!("{ROOT}/{id}"),
        Some(json!({"content":data,"base_revision":1})),
    )
    .await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(problem["code"], "capability_unavailable");
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT content->>'level' FROM lexicon.shared_sentences WHERE id=$1"
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "Pre-A1"
    );
}
