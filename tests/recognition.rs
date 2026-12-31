//! Isolated PostgreSQL and authenticated app routes, no client-side mock.
mod account_deletion_support;
mod learning_tasks_support;
mod wordlists_support;

use account_deletion_support::call;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use wordlists_support::{admin, admin_call, next::published_entry};

const ROOT: &str = "/api/v1/admin/lexicon-next/recognition";
const HOME: &str = "/api/v1/me/free-practice";

async fn prepare(pool: &PgPool, state: &tsz_rust::state::AppState, editor: Uuid) -> Value {
    for (word, label) in [
        ("museum", "博物馆"),
        ("school", "学校"),
        ("hospital", "医院"),
        ("temple", "寺庙"),
        ("cinema", "电影院"),
    ] {
        published_entry(pool, word, &[label]).await;
    }
    let (code, scan) = admin_call(state, editor, "POST", &format!("{ROOT}/index"), json!({})).await;
    assert_eq!(code, 200, "{scan}");
    assert_eq!(scan["remaining"], 0);
    let cmd = json!({"request_id":Uuid::now_v7(),"level":"A1","limit":50,"use_ai":false});
    let (code, batch) = admin_call(
        state,
        editor,
        "POST",
        &format!("{ROOT}/batches"),
        cmd.clone(),
    )
    .await;
    assert_eq!(code, 200, "{batch}");
    assert_eq!(
        admin_call(state, editor, "POST", &format!("{ROOT}/batches"), cmd)
            .await
            .1["id"],
        batch["id"]
    );
    let id = batch["id"].as_str().unwrap();
    let (code, ready) = admin_call(
        state,
        editor,
        "POST",
        &format!("{ROOT}/batches/{id}/step"),
        json!({}),
    )
    .await;
    assert_eq!(code, 200, "{ready}");
    assert_eq!(ready["queued"], 0);
    let (code, page) = admin_call(
        state,
        editor,
        "GET",
        &format!("{ROOT}/items?batch_id={id}"),
        Value::Null,
    )
    .await;
    assert_eq!(code, 200, "{page}");
    page
}
fn approval(row: &Value) -> Value {
    json!({"item_id":row["id"],"revision":row["revision"],"draft":row["draft"],
           "usage_confirmed":true,"unique_confirmed":true,"locale_confirmed":true,
           "credible":[0,1,2]})
}

#[sqlx::test]
async fn material_is_reviewed_before_use_and_expires_with_any_source(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let page = prepare(&pool, &state, editor).await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["source"]["word"] == "museum")
        .unwrap();
    assert_eq!(row["draft"]["short_definition"], "博物馆");
    assert!(
        row["draft"]["us_sentence"]
            .as_str()
            .unwrap()
            .contains("museum")
    );
    assert_eq!(row["draft"]["distractors"].as_array().unwrap().len(), 3);
    let before = call(&state, &student, "POST", HOME, json!({})).await;
    assert_eq!(before.0, 200, "{}", before.1);
    assert!(before.1["question"].is_null());
    let mut item = approval(row);
    item["draft"]["us_sentence"] = json!("This sentence is missing the target.");
    let decision = |x: Value| json!({"request_id":Uuid::now_v7(),"action":"approve","items":[x]});
    let path = format!("{ROOT}/review");
    assert!(
        admin_call(&state, editor, "POST", &path, decision(item))
            .await
            .0
            .is_client_error()
    );
    let ok = decision(approval(row));
    let (code, v) = admin_call(&state, editor, "POST", &path, ok.clone()).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v, admin_call(&state, editor, "POST", &path, ok).await.1);
    assert_eq!(
        admin_call(&state, editor, "POST", &path, decision(approval(row)))
            .await
            .0,
        409
    );
    let after = call(&state, &student, "POST", HOME, json!({})).await;
    assert_eq!(after.1["question"]["word"], "museum", "{}", after.1);
    assert_eq!(after.1["total"], 1);
    assert!(after.1["question"].get("correct_id").is_none());
    let wrong: Uuid =
        serde_json::from_value(row["draft"]["distractors"][0]["entry_id"].clone()).unwrap();
    wordlists_support::next::republish(&pool, wrong, |_| {}).await;
    let now = call(&state, &student, "POST", HOME, json!({})).await;
    assert!(now.1["question"].is_null(), "{}", now.1);
}

#[sqlx::test]
async fn free_practice_preserves_answer_and_loops_without_creating_tasks(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let page = prepare(&pool, &state, editor).await;
    let rows: Vec<_> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["draft"]["distractors"]
                .as_array()
                .is_some_and(|ds| ds.len() == 3)
        })
        .collect();
    assert!(rows.len() >= 4);
    let approve = json!({"request_id":Uuid::now_v7(),"action":"approve","items":rows.iter().map(|r|approval(r)).collect::<Vec<_>>()});
    let (status, receipt) =
        admin_call(&state, editor, "POST", &format!("{ROOT}/review"), approve).await;
    assert_eq!(status, 200, "{receipt}");
    let run = |endpoint: &'static str, data: Value| {
        let state = &state;
        let student = &student;
        async move { call(state, student, "POST", &format!("{HOME}{endpoint}"), data).await }
    };
    assert_eq!(run("", json!({"level":"B2"})).await.0, 422);
    let mut current = run("", json!({})).await.1;
    assert_eq!(current["practiced"], 0);
    let ipa = if current["profile"] == "BrE" {
        "sentə"
    } else {
        "sentər"
    };
    assert_eq!(current["question"]["ipa"], ipa);
    assert!(current["question"].get("correct_id").is_none());
    let total = current["total"].as_u64().unwrap();
    let mut seen = std::collections::HashSet::new();
    for round in 0..total + 4 {
        let q = &current["question"];
        assert_eq!(&run("", json!({})).await.1["question"], q);
        let key = q["entry_id"].to_string();
        if round < total {
            assert!(seen.insert(key));
        }
        let advance = json!({"question_id":q["id"]});
        assert_eq!(run("/next", advance.clone()).await.0, 409);
        let answer = json!({"question_id":q["id"],"option_id":q["options"][0]["id"]});
        let (a, b) = tokio::join!(run("/answer", answer.clone()), run("/answer", answer));
        assert_eq!(a, b);
        assert_eq!(a.0, 200);
        assert_eq!(a.1["practiced"], (round + 1).min(total));
        assert_eq!(a.1["feedback"]["chosen_id"], q["options"][0]["id"]);
        assert_eq!(a.1, run("", json!({})).await.1);
        let conflicting = json!({"question_id":q["id"],"option_id":q["options"][1]["id"]});
        assert_eq!(run("/answer", conflicting).await.0, 409);
        let (x, y) = tokio::join!(run("/next", advance.clone()), run("/next", advance));
        assert_eq!(x, y);
        assert_eq!(x.0, 200);
        assert_ne!(q["entry_id"], x.1["question"]["entry_id"]);
        current = x.1;
    }
    let attempts: i64 = sqlx::query_scalar(
        "SELECT sum(attempts)::bigint FROM recognition.progress WHERE user_id=$1",
    )
    .bind(student.subject)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attempts, total as i64 + 4);
}

#[sqlx::test]
async fn review_is_atomic_and_only_confirmed_material_remains_available(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let page = prepare(&pool, &state, editor).await;
    let rows = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["draft"]["distractors"]
                .as_array()
                .is_some_and(|d| d.len() == 3)
        })
        .collect::<Vec<_>>();
    let a = approval(rows[0]);
    let mut b = approval(rows[1]);
    b["credible"] = json!([1, 1]);
    let request =
        |items: Value| json!({"request_id":Uuid::now_v7(),"action":"approve","items":items});
    let path = format!("{ROOT}/review");
    let review = |body| admin_call(&state, editor, "POST", &path, body);
    assert_eq!(review(request(json!([a, b]))).await.0, 422);
    assert!(call(&state, &student, "POST", HOME, json!({})).await.1["question"].is_null());
    let mut altered = a.clone();
    altered["draft"]["distractors"][0]["definition"] = json!("错误释义");
    assert_eq!(review(request(json!([altered]))).await.0, 409);
    let mut invalid = a.clone();
    invalid["draft"]["us_sentence"] = json!("A sentence without a target.");
    assert_eq!(review(request(json!([invalid]))).await.0, 422);
    assert_eq!(review(request(json!([a]))).await.0, 200);
    let current = call(&state, &student, "POST", HOME, json!({})).await.1;
    let mut decision = json!({"request_id":Uuid::now_v7(),"action":"withdraw","items":[{"item_id":a["item_id"],"revision":a["revision"].as_i64().unwrap()+1}]});
    assert_eq!(review(decision.clone()).await.0, 422);
    decision["note"] = json!("需重新核实例句");
    assert_eq!(review(decision).await.0, 200);
    let q = &current["question"];
    assert_eq!(
        call(
            &state,
            &student,
            "POST",
            &format!("{HOME}/answer"),
            json!({"question_id":q["id"],"option_id":q["options"][0]["id"]})
        )
        .await
        .0,
        409
    );
    assert!(call(&state, &student, "POST", HOME, json!({})).await.1["question"].is_null());
}
#[sqlx::test]
async fn paused_work_resumes_with_permissions_and_varied_contexts(pool: PgPool) {
    let (state, _, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let reader = admin(&pool).await;
    sqlx::query("UPDATE admins SET role='admin' WHERE id=$1")
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES($1,'words.access',$2)").bind(reader).bind(editor).execute(&pool).await.unwrap();
    use tower::ServiceExt;
    let token = state.admin_token_manager.generate(reader, "admin").unwrap();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("{ROOT}/index"))
        .header("Authorization", format!("Bearer {token}"))
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(
        tsz_rust::router(state.clone())
            .oneshot(request)
            .await
            .unwrap()
            .status(),
        403
    );
    let page = prepare(&pool, &state, editor).await;
    let entry = &page["items"][0]["source"]["entry_id"];
    let row = &page["items"][0];
    let note = json!({"request_id":Uuid::now_v7(),"action":"reject","items":[{"item_id":row["id"],"revision":row["revision"]}],"note":"重做"});
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/review"), note)
            .await
            .0,
        200
    );
    let cmd = json!({"request_id":Uuid::now_v7(),"limit":2,"entry_id":entry,"use_ai":false});
    let (code, b) = admin_call(&state, editor, "POST", &format!("{ROOT}/batches"), cmd).await;
    assert_eq!(code, 200, "{b}");
    let prefix = format!("{ROOT}/batches/{}", b["id"].as_str().unwrap());
    let c = format!("{prefix}/control");
    let step = format!("{prefix}/step");
    for action in ["pause", "resume"] {
        let ctl = admin_call(&state, editor, "POST", &c, json!({"action":action})).await;
        assert_eq!(ctl.0, 200);
        let s = admin_call(&state, editor, "POST", &step, json!({})).await;
        assert_eq!(s.1["queued"], if action == "pause" { 1 } else { 0 });
    }
    let categories = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["source"]["word"] != "apple")
        .map(|r| r["draft"]["category"].as_str().unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert!(categories.len() > 1, "同类词不应全部使用首个模板");
}

#[sqlx::test]
async fn account_ceiling_list_selection_and_reviewed_gloss_reuse(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    wordlists_support::next::published_entry_with_draft(
        &pool,
        "stadium",
        &["体育场"],
        None,
        |v| {
            let sense = &mut v["senses"][0];
            sense["level"] = json!("A2");
            for d in sense["definitions"].as_array_mut().unwrap() {
                d["level"] = json!("A2");
            }
        },
    )
    .await;
    let page = prepare(&pool, &state, editor).await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["source"]["word"] == "school")
        .unwrap();
    let mut choice = approval(row);
    choice["draft"]["short_definition"] = json!("学校");
    choice["draft"]["standalone_gloss"] = json!(true);
    let approve = |c: Value| json!({"request_id":Uuid::now_v7(),"action":"approve","items":[c]});
    let path = format!("{ROOT}/review");
    assert_eq!(
        admin_call(&state, editor, "POST", &path, approve(choice))
            .await
            .0,
        200
    );
    sqlx::query("UPDATE student_profiles SET cefr_level='A2' WHERE user_id=$1")
        .bind(student.subject)
        .execute(&pool)
        .await
        .unwrap();
    let open = |data| call(&state, &student, "POST", HOME, data);
    let first = open(json!({})).await.1;
    assert_eq!(first["level"], "A1");
    assert_eq!(first["account_level"], "A2");
    let new = json!({"request_id":Uuid::now_v7(),"level":"A2","limit":5,"use_ai":false});
    let (code, batch) = admin_call(&state, editor, "POST", &format!("{ROOT}/batches"), new).await;
    assert_eq!(code, 200, "{batch}");
    let id = batch["id"].as_str().unwrap();
    let result = admin_call(
        &state,
        editor,
        "POST",
        &format!("{ROOT}/batches/{id}/step"),
        json!({}),
    )
    .await;
    assert_eq!(result.1["review"], 1);
    let (_, rows) = admin_call(
        &state,
        editor,
        "GET",
        &format!("{ROOT}/items?batch_id={id}"),
        Value::Null,
    )
    .await;
    let high = &rows["items"][0];
    let (code, res) = admin_call(&state, editor, "POST", &path, approve(approval(high))).await;
    assert_eq!(code, 200, "{res}");
    let automatically_selected = open(json!({})).await.1;
    assert_eq!(
        automatically_selected["level"], "A2",
        "自动回退不能覆盖后续可用的本级默认表"
    );
    assert_eq!(
        open(json!({"level":"A1"})).await.1["question"],
        first["question"]
    );
    assert_eq!(open(json!({})).await.1["level"], "A1");
    assert_eq!(
        open(json!({"level":"A2"})).await.1["question"],
        automatically_selected["question"]
    );
    sqlx::query("UPDATE student_profiles SET cefr_level='A1' WHERE user_id=$1")
        .bind(student.subject)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        open(json!({})).await.1["lists"].as_array().unwrap().len(),
        1
    );
    assert_eq!(open(json!({"level":"A2"})).await.0, 422);
}

#[sqlx::test]
async fn ai_only_picks_up_unedited_rule_gaps_and_preserves_reviewed_work(pool: PgPool) {
    let (mut state, _, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    published_entry(&pool, "oak", &["橡树"]).await;
    let page = prepare(&pool, &state, editor).await;
    let gaps = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| !r["issues"].as_array().unwrap().is_empty())
        .collect::<Vec<_>>();
    assert!(gaps.len() >= 2);
    let manual = json!({"request_id":Uuid::now_v7(),"action":"save","items":[approval(gaps[0])]});
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/review"), manual)
            .await
            .0,
        200
    );
    let cmd = json!({"request_id":Uuid::now_v7(),"level":"A1","limit":40,"use_ai":true});
    let path = format!("{ROOT}/batches");
    assert_eq!(
        admin_call(&state, editor, "POST", &path, cmd.clone())
            .await
            .0,
        503
    );
    state.vocabulary_agent = Some(std::sync::Arc::new(
        tsz_rust::question_bank::worker::AgentConfig {
            base_url: "http://127.0.0.1:0".to_owned(),
            outbound_token: "disconnected".to_owned(),
            client: reqwest::Client::new(),
        },
    ));
    let (code, b) = admin_call(&state, editor, "POST", &path, cmd.clone()).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["queued"], gaps.len() - 1);
    assert_eq!(
        admin_call(&state, editor, "POST", &path, cmd).await.1["id"],
        b["id"]
    );
    let id = b["id"].as_str().unwrap();
    let updated = admin_call(
        &state,
        editor,
        "POST",
        &format!("{ROOT}/batches/{id}/step"),
        json!({}),
    )
    .await
    .1;
    assert_eq!(updated["failed"], 1);
    assert!(updated["paused"].as_bool().unwrap());
    let old = admin_call(
        &state,
        editor,
        "GET",
        &format!(
            "{ROOT}/items?batch_id={}",
            gaps[0]["batch_id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await
    .1;
    assert!(
        old["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == gaps[0]["id"] && i["status"] == "review")
    );
}

#[sqlx::test]
async fn ai_profiles_are_frozen_before_assembly_and_never_published_implicitly(pool: PgPool) {
    use axum::{Json, Router, routing::post};
    let (mut state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    for (w, g) in [
        ("hospital", "医院"),
        ("museum", "博物馆"),
        ("school", "学校"),
        ("temple", "寺庙"),
    ] {
        published_entry(&pool, w, &[g]).await;
    }
    let server=Router::new()
 .route("/v2/lexicon/recognition/profile",post(|Json(body):Json<Value>| async move {
  let label=if body["us"]=="temple"{json!("寺院")}else{body["definitions"][0].clone()};
  Json(json!({"short_definition":label,"topic":"公共场所","neighbors":["museum","school","temple","hospital"],"avoid":[],"independent":true,"requires_human_review":true}))
 }))
 .route("/v2/lexicon/recognition",post(|Json(body):Json<Value>| async move {
   let w=body["us"].as_str().unwrap();let s=format!("I walked past the {w} today.");
   Json(json!({"category":"urban_places","short_definition":body["profile"]["short_definition"],"us_sentence":s,"gb_sentence":s,"common_text":true,"warnings":[],"requires_human_review":true,"choices":[1,2,3],"assessment":{"route":"strict","dimension":"社区服务场所","attempts":[{"path":"strict","confirmed_label":body["profile"]["short_definition"],"cue":"none","cue_reason":"遮词后仍有多个地点成立","choices":[1,2,3],"reasons":[],"mask_possible":[0,1,2],"links":{"1":"服务场所","2":"公共建筑"}}]}}))
 }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
    state.vocabulary_agent = Some(std::sync::Arc::new(
        tsz_rust::question_bank::worker::AgentConfig {
            base_url: format!("http://{addr}"),
            outbound_token: "fixture".into(),
            client: reqwest::Client::new(),
        },
    ));
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/index"), json!({}))
            .await
            .0,
        200
    );
    let (_, batch) = admin_call(
        &state,
        editor,
        "POST",
        &format!("{ROOT}/batches"),
        json!({"request_id":Uuid::now_v7(),"limit":1500,"levels":["A1","A2"],"use_ai":true}),
    )
    .await;
    assert_eq!(batch["prepared"], 0, "{batch}");
    let id = batch["id"].as_str().unwrap();
    let step = format!("{ROOT}/batches/{id}/step");
    let total = batch["total"].as_u64().unwrap();
    assert_eq!(total, 6);
    for n in 1..=total {
        let (status, b) = admin_call(&state, editor, "POST", &step, json!({})).await;
        assert_eq!(status, 200, "{b}");
        assert_eq!(b["prepared"], n, "{b}");
        assert_eq!(b["review"], 0, "no early assembly");
    }
    for _ in 0..total {
        let (code, b) = admin_call(&state, editor, "POST", &step, json!({})).await;
        assert_eq!(code, 200, "{b}");
        assert_eq!(b["pool_ready"], true, "{b}");
    }
    let (_, page) = admin_call(
        &state,
        editor,
        "GET",
        &format!("{ROOT}/items?batch_id={id}"),
        Value::Null,
    )
    .await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["source"]["word"] == "museum")
        .unwrap();
    assert_eq!(row["issues"], json!([]), "{row}");
    assert_eq!(row["draft"]["distractors"].as_array().unwrap().len(), 3);
    let (code, candidates) = admin_call(
        &state,
        editor,
        "GET",
        &format!(
            "{ROOT}/options?source_id={}&q=temple",
            row["source"]["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(
        candidates[0]["definition"], "寺院",
        "reviewer and generator must see the same draft gloss"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT definition FROM recognition.peer_sources WHERE word='temple'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        "寺庙"
    );
    assert!(call(&state, &student, "POST", HOME, json!({})).await.1["question"].is_null());
    let (code, result) = admin_call(
        &state,
        editor,
        "POST",
        &format!("{ROOT}/review"),
        json!({"request_id":Uuid::now_v7(),"action":"approve","items":[approval(row)]}),
    )
    .await;
    assert_eq!(code, 200, "{result}");
    assert_eq!(
        call(&state, &student, "POST", HOME, json!({})).await.1["question"]["word"],
        "museum"
    );
    handle.abort();
}

#[sqlx::test]
async fn gaps_preserve_the_word_and_only_certified_edges_are_reusable(pool: PgPool) {
    let (state, _, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    for (w, d) in [
        ("school", "学校"),
        ("cinema", "电影院"),
        ("stadium", "体育场"),
        ("hospital", "医院"),
        ("temple", "寺庙"),
    ] {
        published_entry(&pool, w, &[d]).await;
    }
    let root = format!("{ROOT}/batches");
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/index"), json!({}))
            .await
            .0,
        200
    );
    let request = |limit| json!({"request_id":Uuid::now_v7(),"gap_only":true,"levels":["A1"],"limit":limit,"use_ai":false});
    let (code, b) = admin_call(&state, editor, "POST", &root, request(10)).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["total"], 6, "two apple meanings share one word");
    let id = b["id"].as_str().unwrap();
    assert_eq!(
        admin_call(
            &state,
            editor,
            "POST",
            &format!("{root}/{id}/step"),
            json!({})
        )
        .await
        .0,
        200
    );
    let (_, page) = admin_call(
        &state,
        editor,
        "GET",
        &format!("{ROOT}/items?batch_id={id}"),
        Value::Null,
    )
    .await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["source"]["word"] == "school")
        .unwrap();
    assert_eq!(row["issues"], json!([]), "{row}");
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM recognition.confirmed_relations")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(count().await, 0);
    let mut checked = approval(row);
    checked["credible"] = json!([0, 2]);
    let (status, r) = admin_call(
        &state,
        editor,
        "POST",
        &format!("{ROOT}/review"),
        json!({"request_id":Uuid::now_v7(),"action":"approve","items":[checked]}),
    )
    .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(count().await, 2, "only marked distractors");
    let mut again = request(10);
    again["entry_ids"] = json!([row["source"]["entry_id"]]);
    assert_eq!(
        admin_call(&state, editor, "POST", &root, again).await.0,
        409
    );
    let revoke = json!({"request_id":Uuid::now_v7(),"action":"withdraw","note":"回查","items":[{"item_id":row["id"],"revision":row["revision"].as_i64().unwrap()+1}]});
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/review"), revoke)
            .await
            .0,
        200
    );
    assert_eq!(count().await, 0);
}

#[sqlx::test]
async fn group_step_leases_a_family_once_then_checks_members_independently(pool: PgPool) {
    use axum::{Json, Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let (mut state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let mut scope = vec![];
    for (w, d) in [
        ("school", "学校"),
        ("cinema", "电影院"),
        ("museum", "博物馆"),
        ("hospital", "医院"),
        ("temple", "寺庙"),
    ] {
        scope.push(published_entry(&pool, w, &[d]).await);
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let server=Router::new()
 .route("/v2/lexicon/recognition/profile",post(|Json(body):Json<Value>|async move{
    Json(json!({"short_definition":body["definitions"][0],"topic":"服务场所","neighbors":[],"avoid":[],"independent":true,"requires_human_review":true}))
 }))
 .route("/v2/lexicon/recognition/group",post(move|Json(body):Json<Value>|{
    count.fetch_add(1,Ordering::SeqCst);
    async move{assert_eq!(body["targets"].as_array().unwrap().len(),5);
     Json(json!({"plans":[{"frame":"We met at the ____ after class.","members":[1,2,3,4,5]}],"requires_human_review":true}))}
 }))
 .route("/v2/lexicon/recognition",post(|Json(body):Json<Value>|async move{
    let w=body["us"].as_str().unwrap();
    assert!(body["syntax"]["sub_pos"].is_string());
    assert_eq!(body["substitution_policy"],"cascade");
    let evidence=body["peer_evidence"].as_array().unwrap();
    assert_eq!(evidence.len(),body["pool"].as_array().unwrap().len());
    for (i,entry) in evidence.iter().enumerate(){
      assert!(entry["glosses"].as_array().unwrap().contains(&body["pool"][i][2]));
    }
    assert_eq!(body["pool_syntax"].as_array().unwrap().len(),body["pool"].as_array().unwrap().len());
    let q=&body["patterns"][0];assert_eq!(q["frame"],"We met at the ____ after class.");
    let sentence=format!("We met at the {w} after class.");
    let flags=if w=="cinema"{vec!["同一语境中能成立的有效干扰项不足两个"]}else{vec![]};
    Json(json!({"category":"服务场所","short_definition":body["profile"]["short_definition"],"choices":q["choices"],"us_sentence":sentence,"gb_sentence":sentence,"common_text":true,"warnings":flags,"requires_human_review":true,"assessment":{"route":"strict","dimension":"社区服务场所","attempts":[{"path":"strict","confirmed_label":body["profile"]["short_definition"],"cue":"none","cue_reason":"遮词后仍有多个地点成立","choices":q["choices"],"reasons":[],"mask_possible":[0,q["choices"][0],q["choices"][1]],"links":{(q["choices"][0].to_string()):"公共场所",(q["choices"][1].to_string()):"常见建筑"}}]}}))
 }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
    state.vocabulary_agent = Some(Arc::new(tsz_rust::question_bank::worker::AgentConfig {
        base_url: format!("http://{addr}"),
        outbound_token: "fixture".into(),
        client: reqwest::Client::new(),
    }));
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/index"), json!({}))
            .await
            .0,
        200
    );
    let path = format!("{ROOT}/batches");
    let request = || json!({"request_id":Uuid::now_v7(),"gap_only":true,"entry_ids":scope,"level":"A1","limit":10,"use_ai":true});
    let (status, batch) = admin_call(&state, editor, "POST", &path, request()).await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["total"], 5);
    assert_eq!(
        admin_call(&state, editor, "POST", &path, request()).await.0,
        409
    );
    let job = format!("{path}/{}/step", batch["id"].as_str().unwrap());
    let step = || admin_call(&state, editor, "POST", &job, json!({}));
    for n in 1..=5 {
        let b = step().await.1;
        assert_eq!(b["prepared"], n);
        assert_eq!(b["group_total"], 0);
    }
    let (a, b) = tokio::join!(step(), step());
    assert_eq!(a.0, 200, "{a:?}");
    assert_eq!(b.0, 200, "{b:?}");
    for _ in 0..5 {
        assert_eq!(step().await.0, 200);
    }
    let b = step().await.1;
    assert_eq!(b["group_ready"], 1, "{b}");
    assert_eq!(b["review"], 5);
    assert_eq!(b["failed"], 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let counts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind,count(*) FROM recognition.distractor_relations GROUP BY kind ORDER BY kind",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        counts,
        vec![("checked".into(), 12), ("proposal".into(), 20)]
    );
    assert!(call(&state, &student, "POST", HOME, json!({})).await.1["question"].is_null());
    let next = admin_call(&state, editor, "POST", &path, request()).await.1;
    assert_eq!(next["total"], 1);
    assert_eq!(
        next["prepared"], 1,
        "weak-only diagnosis must freeze the original answer and sentence"
    );
    let anchor: serde_json::Value =
        sqlx::query_scalar("SELECT profile->'anchor' FROM recognition.items WHERE batch_id=$1")
            .bind(Uuid::parse_str(next["id"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(anchor["us_sentence"], "We met at the cinema after class.");
    assert_eq!(anchor["previous"].as_array().unwrap().len(), 3);
    let baseline: serde_json::Value =
        sqlx::query_scalar("SELECT baseline FROM recognition.items WHERE batch_id=$1")
            .bind(Uuid::parse_str(next["id"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(baseline["previous"], anchor["previous"]);
    assert_eq!(baseline["labels"].as_array().unwrap().len(), 3);
    // Simulate a later unedited machine failure on the same source. Keep its
    // classification but remove the obsolete hard sentence lock.
    sqlx::query("UPDATE recognition.items i SET status='review',draft=h.draft,peers=h.peers,
              issues=ARRAY['AI · 替换句的语法或词性不自然'],assembly='{}'::jsonb
              FROM recognition.items h WHERE i.source_id=h.source_id AND h.status='replaced' AND i.batch_id=$1")
        .bind(Uuid::parse_str(next["id"].as_str().unwrap()).unwrap()).execute(&pool).await.unwrap();
    let retry = admin_call(&state, editor, "POST", &path, request()).await.1;
    assert_eq!(retry["total"], 1);
    assert_eq!(retry["prepared"], 1);
    let prepared: serde_json::Value =
        sqlx::query_scalar("SELECT profile FROM recognition.items WHERE batch_id=$1")
            .bind(Uuid::parse_str(retry["id"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(prepared.get("anchor").is_none());
    let rotate: Option<bool> = sqlx::query_scalar(
        "SELECT (baseline->>'reframe')::boolean FROM recognition.items WHERE batch_id=$1",
    )
    .bind(Uuid::parse_str(retry["id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        rotate,
        Some(true),
        "a second failed option set on a fixed frame requires a fresh stem"
    );
    sqlx::query("UPDATE recognition.distractor_relations SET screen_id=gen_random_uuid() WHERE kind='checked'").execute(&pool).await.unwrap();
    let screened = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM recognition.screened_relations")
            .fetch_one(&pool)
    };
    assert_eq!(screened().await.unwrap(), 12);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM recognition.confirmed_relations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE recognition.items SET revision=revision+1 WHERE status='review'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(screened().await.unwrap(), 0);
    server.abort();
}

#[sqlx::test]
async fn grammar_pass_excludes_unbound_content_and_protects_general_drafts(pool: PgPool) {
    let (state, _, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let index = admin_call(&state, editor, "POST", &format!("{ROOT}/index"), json!({})).await;
    assert_eq!(index.0, 200);
    let body = json!({"request_id":Uuid::now_v7(),"gap_only":true,"grammar_only":true,"limit":500,"use_ai":true});
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/batches"), body)
            .await
            .0,
        503
    );
}

#[sqlx::test]
async fn cross_grade_distractors_require_explicit_review_and_never_reveal_the_english(
    pool: PgPool,
) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    for (word, zh) in [("teacher", "老师"), ("farmer", "农民"), ("doctor", "医生")] {
        published_entry(&pool, word, &[zh]).await;
    }
    for (word, zh) in [("lawyer", "律师"), ("mango", "芒果")] {
        wordlists_support::next::published_entry_with_draft(&pool, word, &[zh], None, |doc| {
            let s = &mut doc["senses"][0];
            s["level"] = json!("B2");
            for d in s["definitions"].as_array_mut().unwrap() {
                d["level"] = json!("B2");
            }
        })
        .await;
    }
    let data = prepare(&pool, &state, editor).await;
    let teacher = data["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["source"]["word"] == "teacher")
        .unwrap();
    let path = format!(
        "{ROOT}/options?source_id={}",
        teacher["source"]["id"].as_str().unwrap()
    );
    let (code, peers) = admin_call(&state, editor, "GET", &path, Value::Null).await;
    assert_eq!(code, 200, "{peers}");
    let peers = peers.as_array().unwrap();
    assert!(!peers.iter().any(|p| p["word"] == "mango"));
    let mut cmd = approval(teacher);
    let choices: Vec<_> = ["doctor", "farmer", "lawyer"]
        .into_iter()
        .map(|w| peers.iter().find(|p| p["word"] == w).unwrap())
        .collect();
    cmd["draft"] = json!({"short_definition":"老师","category":"职业","us_sentence":"She wants to be a teacher.","gb_sentence":"She wants to be a teacher.","common_text":true,"distractors":choices});
    let review =
        |record: Value| json!({"request_id":Uuid::now_v7(),"action":"approve","items":[record]});
    cmd["credible"] = json!([0, 1]);
    assert_eq!(
        admin_call(
            &state,
            editor,
            "POST",
            &format!("{ROOT}/review"),
            review(cmd.clone())
        )
        .await
        .0,
        422
    );
    cmd["credible"] = json!([0, 1, 2]);
    for (label, sentence) in [
        ("教练", "She wants to be a teacher."),
        ("老师", "A lawyer asked another lawyer about the teacher."),
        ("老师", "The teacher found the lawyer's hat."),
        ("老师", "A teacher spoke to a lawyer-turned-writer."),
        ("老师", "The teacher read the teacher's notes."),
    ] {
        let mut altered = cmd.clone();
        altered["draft"]["short_definition"] = json!(label);
        altered["draft"]["us_sentence"] = json!(sentence);
        altered["draft"]["gb_sentence"] = json!(sentence);
        let (code, err) = admin_call(
            &state,
            editor,
            "POST",
            &format!("{ROOT}/review"),
            review(altered),
        )
        .await;
        assert_eq!(code, 422, "{label} {sentence} {err}");
    }
    let (code, result) = admin_call(
        &state,
        editor,
        "POST",
        &format!("{ROOT}/review"),
        review(cmd),
    )
    .await;
    assert_eq!(code, 200, "{result}");
    let (code, view) = call(&state, &student, "POST", HOME, json!({})).await;
    assert_eq!(code, 200);
    assert_eq!(view["level"], "A1");
    assert_eq!(view["question"]["word"], "teacher");
    assert!(
        view["question"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["text"] == "律师")
    );
    assert!(!view.to_string().contains("lawyer"));
    assert_eq!(
        call(&state, &student, "POST", HOME, json!({"level":"B2"}))
            .await
            .0,
        422
    );
}

#[sqlx::test]
async fn saving_an_intermediate_draft_cannot_erase_a_generation_veto(pool: PgPool) {
    let (state, _, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let page = prepare(&pool, &state, editor).await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["issues"] == json!([])
                && r["draft"]["distractors"]
                    .as_array()
                    .is_some_and(|v| v.len() == 3)
        })
        .unwrap();
    let mut original = approval(row);
    sqlx::query("UPDATE recognition.items SET issues=ARRAY['AI · 存在多解'] WHERE id=$1")
        .bind(Uuid::parse_str(row["id"].as_str().unwrap()).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("{ROOT}/review");
    let review = |action: &str, item: Value| {
        admin_call(
            &state,
            editor,
            "POST",
            &path,
            json!({"request_id":Uuid::now_v7(),"action":action,"items":[item]}),
        )
    };
    let mut intermediate = original.clone();
    intermediate["draft"]["distractors"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert_eq!(review("save", intermediate).await.0, 200);
    original["revision"] = json!(row["revision"].as_i64().unwrap() + 1);
    original["draft"]["distractors"]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert_eq!(review("approve", original.clone()).await.0, 422);
    assert_eq!(review("save", original.clone()).await.0, 200);
    original["revision"] = json!(row["revision"].as_i64().unwrap() + 2);
    assert_eq!(review("approve", original.clone()).await.0, 422);
    let forced = json!({
        "request_id": Uuid::now_v7(),
        "action": "approve",
        "auto_publish": true,
        "items": [original],
    });
    assert_eq!(
        admin_call(&state, editor, "POST", &path, forced).await.0,
        200
    );
}

#[sqlx::test]
async fn restore_reindexes_the_same_publication_without_reviving_prior_approvals(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let page = prepare(&pool, &state, editor).await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["source"]["word"] == "museum")
        .unwrap();
    let cmd = json!({"request_id":Uuid::now_v7(),"action":"approve","items":[approval(row)]});
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/review"), cmd)
            .await
            .0,
        200
    );
    assert!(call(&state, &student, "POST", HOME, json!({})).await.1["question"].is_object());
    let id = serde_json::from_value(row["source"]["entry_id"].clone()).unwrap();
    wordlists_support::next::set_archived(&pool, id, true).await;
    wordlists_support::next::set_archived(&pool, id, false).await;
    let result = admin_call(&state, editor, "POST", &format!("{ROOT}/index"), json!({})).await;
    assert_eq!(result.1["indexed"], 1);
    let current: Uuid =
        sqlx::query_scalar("SELECT id FROM recognition.current_sources WHERE entry_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(json!(current), row["source"]["id"]);
    assert!(call(&state, &student, "POST", HOME, json!({})).await.1["question"].is_null());
}
#[sqlx::test]
async fn undo_never_discards_approved_or_answered_rule_material(pool: PgPool) {
    let (state, student, _) = learning_tasks_support::setup(&pool).await;
    let editor = admin(&pool).await;
    let page = prepare(&pool, &state, editor).await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["source"]["word"] == "museum")
        .unwrap();
    let cmd = json!({"request_id":Uuid::now_v7(),"action":"approve","items":[approval(row)]});
    assert_eq!(
        admin_call(&state, editor, "POST", &format!("{ROOT}/review"), cmd)
            .await
            .0,
        200
    );
    let opened = call(&state, &student, "POST", HOME, json!({})).await.1;
    let q = &opened["question"];
    let result = call(
        &state,
        &student,
        "POST",
        &format!("{HOME}/answer"),
        json!({"question_id":q["id"],"option_id":q["options"][0]["id"]}),
    )
    .await;
    assert_eq!(result.0, 200);
    // Model a pre-group rule-only installation. No later model or provisional
    // relation records remain to protect the original student tables.
    sqlx::query("DELETE FROM recognition.distractor_relations WHERE kind<>'confirmed'")
        .execute(&pool)
        .await
        .unwrap();
    let err = tsz_rust::deployment_migrations::undo(&pool, 20261221161003, 20261230220000)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("retained recognition activity"),
        "{err:#}"
    );
    assert_eq!(
        call(&state, &student, "POST", HOME, json!({})).await.1,
        result.1
    );
}
