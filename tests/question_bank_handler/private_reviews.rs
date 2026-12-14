use super::*;
use wordlists_support::next::{draft_entry_in, enable_practice_admins, publish, scoped_command};

const BATCH: &str = "private-meaning-review";
const PREVIEW: &str = "/api/v1/me/learning-plans/preview";
const PLANS: &str = "/api/v1/me/learning-plans";

struct Practice {
    f: Fixture,
    owner: Uuid,
    reviewer: Uuid,
}

impl Practice {
    async fn command(&self, actor: Uuid, body: Value, status: u16) -> Value {
        let token = self
            .f
            .state
            .admin_token_manager
            .generate_with_version(actor, "super_admin", 0)
            .unwrap();
        let response = tsz_rust::router(self.f.state.clone())
            .oneshot(
                Request::post("/api/v1/admin/lexicon-next/test-resources/multi-select-reviews")
                    .header("Authorization", format!("Bearer {token}"))
                    .header("X-TSZ-Test-Run", BATCH)
                    .header("Content-Type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let code = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(code, status, "{body}: {}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn preview(&self) -> Value {
        structured_request(&self.f, "POST", PREVIEW, self.input()).await
    }

    fn input(&self) -> Value {
        json!({
            "task_type":"longterm",
            "wordlist_ids":[self.f.list],
            "question_type":"multi_select_en_to_zh",
            "choice_policy":"strict_tiered_v1"
        })
    }

    async fn start(&self, preview: &Value) -> (Value, Value) {
        let mut input = self.input();
        input["accept_partial_choice"] = json!(true);
        input["name"] = json!(Uuid::now_v7());
        input["idempotency_key"] = json!(Uuid::now_v7());
        input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
        let plan = structured_request(&self.f, "POST", PLANS, input).await;
        let path = format!("{PLANS}/{}/runs", plan["task"]["id"].as_str().unwrap());
        let run = structured_request(
            &self.f,
            "POST",
            &path,
            learning_tasks_support::start_body(None),
        )
        .await;
        let page = structured_request(&self.f, "GET", &questions_path(&run), Value::Null).await;
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        (run, page["items"][0].clone())
    }
}

fn questions_path(run: &Value) -> String {
    format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    )
}

async fn setup(pool: &PgPool) -> Practice {
    setup_with_extra(pool, false).await
}

async fn setup_with_extra(pool: &PgPool, extra: bool) -> Practice {
    let mut f = fixture(pool).await;
    let owner = wordlists_support::admin(pool).await;
    let reviewer = wordlists_support::admin(pool).await;
    let admins = format!("{owner},{reviewer}");
    enable_practice_admins(&mut f.state, &admins, f.auth.subject);
    f.state.private_recommendations_enabled = true;
    f.state.private_recommendations_run_id = Some(BATCH.into());
    f.state.pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with((*pool.connect_options()).clone().options([
            ("tsz.practice_users", f.auth.subject.to_string()),
            ("tsz.practice_admins", admins),
        ]))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE student_profiles SET english_variant='AmE',cefr_level='B1' WHERE user_id=$1",
    )
    .bind(f.auth.subject)
    .execute(pool)
    .await
    .unwrap();
    let mut releases = Vec::new();
    for (name, meanings) in [
        (
            "ruler",
            vec![
                ("尺子", "a graduated measuring device"),
                ("统治者", "a person who governs"),
            ],
        ),
        ("notebook", vec![("笔记本", "a book for writing notes")]),
        (
            "stapler",
            vec![("订书机", "an office device that staples sheets of paper")],
        ),
        (
            "crayon",
            vec![("蜡笔", "a coloured stick of wax used for drawing")],
        ),
    ] {
        if name == "crayon" && !extra {
            continue;
        }
        let senses: Vec<_> = meanings
            .iter()
            .map(|(zh, en)| json!({"translations":[{"word":zh,"code":"zh"}],"glosses":[en]}))
            .collect();
        sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator)
            SELECT id,$1,$1,'noun',$2,'private-review-fixture' FROM dictionary.datasets WHERE status='active'")
            .bind(name).bind(json!(senses)).execute(pool).await.unwrap();
        let labels: Vec<_> = meanings.iter().map(|m| m.0).collect();
        let (_, source, saved) = draft_entry_in(&f.state, name, &labels, None, |draft| {
            if name != "ruler" {
                return;
            }
            let structure = Uuid::now_v7();
            draft["grammar_structures"] = json!([{
                "id":structure,
                "part_of_speech":"noun",
                "sub_pos":draft["senses"][0]["sub_pos"],
                "variants":[{
                    "id":Uuid::now_v7(),
                    "locale":"en",
                    "content":{"version":2,"text":"a ruler","annotations":[]}
                }]
            }]);
            draft["senses"][1]["level"] = json!("B1");
            for sense in draft["senses"].as_array_mut().unwrap() {
                for definition in sense["definitions"].as_array_mut().unwrap() {
                    definition
                        .as_object_mut()
                        .unwrap()
                        .remove("grammar_unbound");
                    definition["grammar_structure_id"] = json!(structure);
                }
            }
        })
        .await;
        let copy = scoped_command(
            &f.state,
            owner,
            "POST",
            "/test-resources/copy-draft",
            json!({
                "entry_id":source, "revision":saved["revision"],
                "lifecycle_revision":1, "sentence_revisions":{}
            }),
            Some(BATCH),
        )
        .await;
        let path = format!("/entries/{}", copy["id"].as_str().unwrap());
        let saved = scoped_command(&f.state, owner, "GET", &path, Value::Null, Some(BATCH)).await;
        let release = publish(&f.state, owner, &path, &saved, Some(BATCH)).await;
        releases.push(release["id"].clone());
    }
    f.list = Uuid::now_v7();
    scoped_command(
        &f.state,
        owner,
        "POST",
        "/test-resources/practice",
        json!({
            "action":"open","student_id":f.auth.subject,"wordlist_id":f.list,
            "publication_ids":releases,
            "expires_at":chrono::Utc::now()+chrono::Duration::hours(1),
            "name":"整题审核"
        }),
        Some(BATCH),
    )
    .await;
    Practice { f, owner, reviewer }
}

async fn review_sample(p: &Practice) -> Value {
    publish_sample(p, None).await
}

async fn publish_sample(p: &Practice, clear_block: Option<&Value>) -> Value {
    publish_combination(p, "stapler", &[], clear_block).await
}

async fn publish_combination(
    p: &Practice,
    other: &str,
    clear_blocks: &[Value],
    clear_block: Option<&Value>,
) -> Value {
    let workspace = p.command(p.owner, json!({"action":"workspace"}), 200).await;
    assert_eq!(workspace["owner"], true);
    assert_eq!(workspace["reviewers"].as_array().unwrap().len(), 1);
    assert_eq!(workspace["reviewers"][0]["id"], json!(p.reviewer));
    let catalog = p.command(p.owner, json!({"action":"catalog"}), 200).await;
    let options = catalog["candidates"].as_array().unwrap();
    assert!(options.iter().all(|o| o["spelling"] != "apple"));
    let pick = |name: &str| options.iter().find(|o| o["spelling"] == name).unwrap();
    let mut selection = json!({
        "target_entry_id":pick("ruler")["source"]["entry_id"],
        "structure_id":pick("ruler")["structure_id"],
        "distractor_definition_ids":[
            pick("notebook")["source"]["definition_id"],
            pick(other)["source"]["definition_id"]
        ]
    });
    let preview = p
        .command(
            p.owner,
            json!({"action":"inspect","selection":selection}),
            200,
        )
        .await;
    let packet = &preview["material"];
    assert_eq!(packet["prompt"], "a ruler");
    assert!(packet["correct"].as_array().unwrap().iter().all(|row| {
        row["dictionary_sense"]["source_key"].is_string()
            && row["source_locator"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && row["dataset_version"].is_string()
    }));
    let mut pairs = vec![];
    for correct in packet["correct"].as_array().unwrap() {
        for other in packet["distractors"].as_array().unwrap() {
            let left = correct["source"]["definition_id"].clone();
            let right = other["source"]["definition_id"].clone();
            let why = match (
                correct["spelling"].as_str(),
                correct["definition"].as_str().unwrap().contains("统治者"),
                other["spelling"].as_str().unwrap(),
            ) {
                (Some("ruler"), false, "notebook") => "记录笔记的本册与带刻度的测量工具用途不同。",
                (Some("ruler"), false, "stapler") => "装订纸张的器具不能解释用于测量的直尺义。",
                (Some("ruler"), true, "notebook") => "用来记笔记的本册无法指代行使统治权的人。",
                (Some("ruler"), true, "stapler") => "装订用器具无法指代掌握统治权的人。",
                (Some("ruler"), false, "crayon") => {
                    "蜡笔用于在纸上留下颜色，直尺用于测量或作直线参考。"
                }
                (Some("ruler"), true, "crayon") => "画画用的蜡笔不能指代执政者。",
                _ => panic!("unexpected option"),
            };
            pairs.push(
                json!({"target_definition_id":left,"distractor_definition_id":right,"reason":why}),
            );
        }
    }
    assert_eq!(pairs.len(), 4);
    let mut draft = json!({"action":"save","selection":selection,"material_hash":preview["material_hash"],"request_id":Uuid::now_v7(),
        "coverage":"当前名词结构覆盖量具及执政者两个独立义项，动词用法不适用于本结构。",
        "topic":"直尺、订书机和记事本都是书桌上的学习文具。","pairs":pairs});
    let saved = p.command(p.owner, draft.clone(), 200).await;
    assert_eq!(p.command(p.owner, draft.clone(), 200).await, saved);
    draft["pairs"].as_array_mut().unwrap().pop();
    p.command(p.owner, draft.clone(), 409).await;
    draft["request_id"] = json!(Uuid::now_v7());
    p.command(p.owner, draft, 400).await;
    selection["distractor_definition_ids"][0] = json!(Uuid::now_v7());
    p.command(
        p.owner,
        json!({"action":"inspect","selection":selection}),
        400,
    )
    .await;
    let id = &saved["id"];
    let mut again = json!({
        "action":"save","selection":packet["selection"],"material_hash":preview["material_hash"],
        "request_id":Uuid::now_v7(),"pairs":pairs,"coverage":saved["proposal"]["coverage"],
        "topic":saved["proposal"]["topic"]
    });
    assert_eq!(p.command(p.owner, again.clone(), 200).await["id"], *id);
    again["topic"] = json!("另一标签页的未保存修改");
    again["request_id"] = json!(Uuid::now_v7());
    p.command(p.owner, again, 409).await;
    let submit = json!({"action":"submit","id":id,"revision":1,"reviewer_id":p.reviewer,"request_id":Uuid::now_v7()});
    let mut self_approval = submit.clone();
    self_approval["reviewer_id"] = json!(p.owner);
    p.command(p.owner, self_approval, 403).await;
    p.command(p.reviewer, json!({"action":"read","id":id}), 403)
        .await;
    let inbox = p
        .command(p.reviewer, json!({"action":"workspace"}), 200)
        .await;
    assert_eq!(inbox["owner"], false);
    assert_eq!(inbox["items"], json!([]));
    assert_eq!(inbox["reviewers"], json!([]));
    p.command(p.owner, submit, 200).await;
    let inbox = p
        .command(p.reviewer, json!({"action":"workspace"}), 200)
        .await;
    assert_eq!(inbox["items"][0]["id"], *id);
    assert_eq!(inbox["items"][0]["prompt"], "a ruler");
    assert!(inbox["items"][0].get("material").is_none());
    let read = p
        .command(p.reviewer, json!({"action":"read","id":id}), 200)
        .await;
    let approve = json!({"action":"approve","id":id,"revision":2,"request_id":Uuid::now_v7(),
        "material_hash":preview["material_hash"],"confirmed_pairs":pairs,"comment":"已核对词典原文及四组释义，两个正确项互相独立。"});
    assert_eq!(read["material"], *packet);
    p.command(p.owner, approve.clone(), 403).await;
    let mut incomplete = approve.clone();
    incomplete["confirmed_pairs"].as_array_mut().unwrap().pop();
    p.command(p.reviewer, incomplete, 400).await;
    let (a, b) = tokio::join!(
        p.command(p.reviewer, approve.clone(), 200),
        p.command(p.reviewer, approve, 200)
    );
    assert_eq!(a, b);
    let inbox = p
        .command(p.reviewer, json!({"action":"workspace"}), 200)
        .await;
    assert_eq!(inbox["items"], json!([]));
    assert_eq!(p.preview().await["eligible_count"], 0);
    let mut release = json!({"action":"publish","id":id,"revision":3,"request_id":Uuid::now_v7()});
    p.command(p.reviewer, release.clone(), 403).await;
    if let Some(block) = clear_block {
        p.command(p.owner, release.clone(), 409).await;
        release["clear_block"] = block.clone();
        release["request_id"] = json!(Uuid::now_v7());
    }
    if !clear_blocks.is_empty() {
        release["clear_blocks"] = json!([clear_blocks[0]]);
        p.command(p.owner, release.clone(), 409).await;
        release["clear_blocks"] = json!(clear_blocks);
        release["request_id"] = json!(Uuid::now_v7());
    }
    let published = p.command(p.owner, release.clone(), 200).await;
    let mut stale = release;
    stale["request_id"] = json!(Uuid::now_v7());
    p.command(p.owner, stale, 409).await;
    published
}

#[sqlx::test]
async fn approved_private_question_grades_exact_sets_and_rechecks_withdrawal(pool: PgPool) {
    let p = setup(&pool).await;
    assert_eq!(p.preview().await["eligible_count"], 0);
    let active = review_sample(&p).await;
    let mut previously_answered = None;
    let preview = p.preview().await;
    assert_eq!(preview["eligible_count"], 2, "{preview}");
    for case in ["all", "omit", "extra", "wrong", "revoked"] {
        let (run, q) = p.start(&preview).await;
        assert_eq!(q["multi_select"]["text"], "a ruler");
        assert!(q["feedback"].is_null());
        let opts = q["multi_select"]["options"].as_array().unwrap();
        assert_eq!(opts.len(), 4);
        let option = |label: &str| {
            opts.iter().find(|o| o["definition"] == label).unwrap()["option_id"].clone()
        };
        let selected = match case {
            "omit" => vec![option("尺子")],
            "extra" => vec![option("统治者"), option("尺子"), option("订书机")],
            "wrong" => vec![option("笔记本")],
            _ => vec![option("统治者"), option("尺子")],
        };
        let body = json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":selected});
        let path = learning_tasks_support::answer_path(&run);
        if case == "revoked" {
            let (unopened, frozen) = p.start(&preview).await;
            let frozen_options: Vec<_> = frozen["multi_select"]["options"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| matches!(o["definition"].as_str(), Some("尺子" | "统治者")))
                .map(|o| o["option_id"].clone())
                .collect();
            p.command(
                p.owner,
                json!({
                    "action":"withdraw","id":active["id"],"revision":4,"request_id":Uuid::now_v7(),
                    "scope":"structure","reason":"暂停本结构后续投放及未答题"
                }),
                200,
            )
            .await;
            assert_eq!(p.preview().await["eligible_count"], 0);
            assert_eq!(
                call_with_capabilities(&p.f, "POST", &path, body, STRUCTURED_CAPS)
                    .await
                    .0,
                409
            );
            let withdrawn = p
                .command(p.owner, json!({"action":"read","id":active["id"]}), 200)
                .await;
            assert_eq!(withdrawn["withdrawal_reason"], "暂停本结构后续投放及未答题");
            let previous = previously_answered.as_ref().unwrap();
            let page =
                structured_request(&p.f, "GET", &questions_path(previous), Value::Null).await;
            assert_eq!(page["items"][0]["feedback"]["is_correct"], true);
            let corrected = publish_sample(&p, Some(&active["id"])).await;
            assert_ne!(corrected["id"], active["id"]);
            let old_answer = json!({"idempotency_key":Uuid::now_v7(),
                "question_id":frozen["id"],"selected_option_ids":frozen_options});
            assert_eq!(
                call_with_capabilities(
                    &p.f,
                    "POST",
                    &learning_tasks_support::answer_path(&unopened),
                    old_answer,
                    STRUCTURED_CAPS
                )
                .await
                .0,
                409
            );
            let restored = p.preview().await;
            assert_eq!(restored["eligible_count"], 2);
            let (fresh, question) = p.start(&restored).await;
            let options: Vec<_> = question["multi_select"]["options"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| matches!(o["definition"].as_str(), Some("尺子" | "统治者")))
                .map(|o| o["option_id"].clone())
                .collect();
            let fresh_answer = json!({"idempotency_key":Uuid::now_v7(),
                "question_id":question["id"],"selected_option_ids":options});
            assert_eq!(
                structured_request(
                    &p.f,
                    "POST",
                    &learning_tasks_support::answer_path(&fresh),
                    fresh_answer
                )
                .await["is_correct"],
                true
            );
            assert_ne!(
                restored["preview_fingerprint"],
                preview["preview_fingerprint"]
            );
            break;
        }
        let result = structured_request(&p.f, "POST", &path, body.clone()).await;
        assert_eq!(result["is_correct"], case == "all");
        if case == "all" {
            previously_answered = Some(run.clone());
        }
        let replay = structured_request(&p.f, "POST", &path, body).await;
        assert_eq!(replay["answer_id"], result["answer_id"]);
        let page = structured_request(&p.f, "GET", &questions_path(&run), Value::Null).await;
        assert_eq!(page["items"][0]["feedback"]["is_correct"], case == "all");
    }
    p.f.state.pool.close().await;
}

#[sqlx::test]
async fn ordinary_withdrawal_can_escalate_and_overlapping_blocks_require_all_ids(pool: PgPool) {
    let p = setup_with_extra(&pool, true).await;
    let combination = review_sample(&p).await;
    let withdraw = |item: &Value, scope| {
        json!({"action":"withdraw","id":item["id"],
        "revision":item["revision"],"request_id":Uuid::now_v7(),"scope":scope,
        "reason":format!("{} 撤题",scope)})
    };
    let ordinary = p
        .command(p.owner, withdraw(&combination, "ordinary"), 200)
        .await;
    assert_eq!(ordinary["can_escalate_withdrawal"], true);
    let emergency = p
        .command(p.owner, withdraw(&ordinary, "combination"), 200)
        .await;
    assert!(emergency.get("can_escalate_withdrawal").is_none());
    let alternate = publish_combination(&p, "crayon", &[], None).await;
    p.command(p.owner, withdraw(&alternate, "structure"), 200)
        .await;
    let corrected = publish_combination(
        &p,
        "stapler",
        &[combination["id"].clone(), alternate["id"].clone()],
        None,
    )
    .await;
    assert_ne!(corrected["id"], combination["id"]);
    assert_eq!(p.preview().await["eligible_count"], 2);
    p.f.state.pool.close().await;
}

#[sqlx::test]
async fn stale_or_incomplete_readings_stop_new_questions_without_regrading(pool: PgPool) {
    let p = setup(&pool).await;
    let live = review_sample(&p).await;
    let preview = p.preview().await;
    let (run, q) = p.start(&preview).await;
    let check = |level: &str, dialect: &str| {
        sqlx::query("UPDATE student_profiles SET cefr_level=$2,english_variant=$3 WHERE user_id=$1")
            .bind(p.f.auth.subject)
            .bind(level.to_owned())
            .bind(dialect.to_owned())
            .execute(&pool)
    };
    check("A2", "AmE").await.unwrap();
    assert_eq!(p.preview().await["eligible_count"], 0);
    check("B1", "BrE").await.unwrap();
    assert_eq!(p.preview().await["eligible_count"], 0);
    check("B1", "AmE").await.unwrap();
    let mut mixed = p.input();
    mixed["choice_policy"] = json!("mixed_tiered_v1");
    let mut mixed_preview = structured_request(&p.f, "POST", PREVIEW, mixed.clone()).await;
    mixed["accept_partial_choice"] = json!(true);
    mixed["name"] = json!("混合策略");
    mixed["idempotency_key"] = json!(Uuid::now_v7());
    mixed["preview_fingerprint"] = mixed_preview["preview_fingerprint"].take();
    let mixed_plan = structured_request(&p.f, "POST", PLANS, mixed).await;
    let mixed_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM learning_cycle_units
         WHERE cycle_id=$1 AND answer_snapshot->'multi_select' IS NOT NULL",
    )
    .bind(serde_json::from_value::<Uuid>(mixed_plan["current_cycle"]["id"].clone()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(mixed_count, 0);
    let snapshot: Value = sqlx::query_scalar(
        "SELECT answer_snapshot->'multi_select' FROM learning_questions WHERE run_id=$1",
    )
    .bind(serde_json::from_value::<Uuid>(run["id"].clone()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(snapshot["evidence"]["reviewed"]["id"], live["id"]);
    let options = snapshot["options"].as_array().unwrap();
    let pinned: Vec<Uuid> = sqlx::query_scalar(
        "SELECT publication_id FROM private_practice.members WHERE wordlist_id=$1",
    )
    .bind(p.f.list)
    .fetch_all(&pool)
    .await
    .unwrap();
    for o in options {
        assert!(pinned.contains(
            &serde_json::from_value::<Uuid>(o["source"]["publication_id"].clone()).unwrap()
        ));
    }
    sqlx::query("UPDATE dictionary.entry_contents SET senses=senses ||
        '[{\"glosses\":[\"another reading outside the published senses\"]}]'::jsonb WHERE normalized_term='ruler'")
        .execute(&pool).await.unwrap();
    assert_eq!(
        p.preview().await["eligible_count"],
        0,
        "an extra dictionary reading must veto the reviewed option set"
    );
    sqlx::query(
        "UPDATE dictionary.datasets SET version='changed-review-source' WHERE status='active'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(p.preview().await["eligible_count"], 0);
    let mut stale = p.input();
    stale["name"] = json!("旧预览");
    stale["preview_fingerprint"] = preview["preview_fingerprint"].clone();
    stale["idempotency_key"] = json!(Uuid::now_v7());
    stale["accept_partial_choice"] = json!(true);
    assert_eq!(
        call_with_capabilities(&p.f, "POST", PLANS, stale, STRUCTURED_CAPS)
            .await
            .0,
        409
    );
    p.command(
        p.owner,
        json!({"action":"withdraw","id":live["id"],"revision":4,"request_id":Uuid::now_v7(),
        "scope":"ordinary","reason":"停止新发，保留原有轮次"}),
        200,
    )
    .await;
    let right: Vec<_> = options
        .iter()
        .filter(|o| o["correct"] == true)
        .map(|o| o["option_id"].clone())
        .collect();
    let body =
        json!({"idempotency_key":Uuid::now_v7(),"question_id":q["id"],"selected_option_ids":right});
    let result = structured_request(
        &p.f,
        "POST",
        &learning_tasks_support::answer_path(&run),
        body,
    )
    .await;
    assert_eq!(result["is_correct"], true);
    scoped_command(
        &p.f.state,
        p.owner,
        "POST",
        "/test-resources/practice",
        json!({"action":"stop","wordlist_id":p.f.list}),
        Some(BATCH),
    )
    .await;
    p.command(p.owner, json!({"action":"read","id":live["id"]}), 404)
        .await;
    assert_eq!(
        call_with_capabilities(
            &p.f,
            "GET",
            &questions_path(&run),
            Value::Null,
            STRUCTURED_CAPS
        )
        .await
        .0,
        404
    );
    p.f.state.pool.close().await;
}

#[sqlx::test]
async fn require_unique_coverage_and_independent_options(pool: PgPool) {
    let p = setup(&pool).await;
    let catalog = p.command(p.owner, json!({"action":"catalog"}), 200).await;
    let candidates = catalog["candidates"].as_array().unwrap();
    let find = |word: &str| candidates.iter().find(|r| r["spelling"] == word).unwrap();
    let notebook = &find("notebook")["source"]["definition_id"];
    let query = |second: &Value| {
        json!({
            "action":"inspect",
            "selection":{
                "target_entry_id":find("ruler")["source"]["entry_id"],
                "structure_id":find("ruler")["structure_id"],
                "distractor_definition_ids":[notebook,second]
            }
        })
    };
    p.command(p.owner, query(notebook), 400).await;
    let public_definition: Uuid = sqlx::query_scalar(
        "SELECT definition_id FROM learning_source.next_choice_candidates LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    p.command(p.owner, query(&json!(public_definition)), 400)
        .await;
    let valid = query(&find("stapler")["source"]["definition_id"]);
    p.command(p.owner, valid.clone(), 200).await;
    sqlx::query("UPDATE dictionary.entry_contents SET senses=senses ||
        '[{\"glosses\":[\"another sense of stapler\"],\"translations\":[{\"code\":\"zh\",\"word\":\"订书机\"}]}]'::jsonb WHERE normalized_term='stapler'")
        .execute(&pool).await.unwrap();
    let invalid = p.command(p.owner, valid, 400).await;
    assert!(invalid["detail"].as_str().unwrap().contains("唯一"));
    p.f.state.pool.close().await;
}

#[sqlx::test]
async fn grant_cleanup_removes_the_review_and_command_history(pool: PgPool) {
    let p = setup(&pool).await;
    let scan = p.command(p.owner, json!({"action":"scan"}), 200).await;
    p.command(p.owner,json!({"action":"feedback","kind":"defer","target":scan["scan"]["tasks"][0]["target"],"request_id":Uuid::now_v7()}),200).await;
    let mut tx = pool.begin().await.unwrap();
    let rollback = sqlx::raw_sql(include_str!(
        "../../migrations/20261214060000_private_recommendations.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert!(
        rollback
            .to_string()
            .contains("purge scoped recommendation feedback")
    );
    tx.rollback().await.unwrap();
    review_sample(&p).await;
    let mut tx = pool.begin().await.unwrap();
    let rollback = sqlx::raw_sql(include_str!(
        "../../migrations/20261214050000_private_multiselect_reviews.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert!(rollback.to_string().contains("purged with their grants"));
    tx.rollback().await.unwrap();
    scoped_command(
        &p.f.state,
        p.owner,
        "POST",
        "/test-resources/practice",
        json!({"action":"stop","wordlist_id":p.f.list}),
        Some(BATCH),
    )
    .await;
    sqlx::query("DELETE FROM private_practice.grants WHERE run_id=$1 AND stopped_at IS NOT NULL")
        .bind(BATCH)
        .execute(&pool)
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM private_practice.multiselect_reviews) +
                (SELECT count(*) FROM private_practice.multiselect_commands) +
                (SELECT count(*) FROM private_practice.recommendation_feedback)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
    p.f.state.pool.close().await;
}

#[sqlx::test]
async fn recommendation_groups_by_structure_and_never_issues_a_draft(pool: PgPool) {
    let mut p = setup(&pool).await;
    p.f.state.private_recommendations_enabled = false;
    p.command(p.owner, json!({"action":"scan"}), 404).await;
    assert!(
        !p.command(p.owner, json!({"action":"catalog"}), 200).await["candidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    p.f.state.private_recommendations_enabled = true;
    p.f.state.private_recommendations_run_id = Some("another-grant".into());
    assert_eq!(
        p.command(p.owner, json!({"action":"workspace"}), 200).await["recommendations_enabled"],
        false
    );
    p.command(p.owner, json!({"action":"scan"}), 404).await;
    p.f.state.private_recommendations_run_id = Some(BATCH.into());
    p.command(p.reviewer, json!({"action":"scan"}), 403).await;
    let scan = p.command(p.owner, json!({"action":"scan"}), 200).await;
    assert_eq!(scan["scan"]["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(scan["scan"]["unit_count"], 4);
    let target = &scan["scan"]["tasks"][0];
    assert_eq!(target["prompt"], "a ruler");
    let query = json!({"action":"recommend","target":target["target"]});
    p.command(p.reviewer, query.clone(), 403).await;
    let result = p.command(p.owner, query.clone(), 200).await;
    assert_eq!(p.command(p.owner, query.clone(), 200).await, result);
    let picks = result["suggestions"].as_array().unwrap();
    assert_eq!(picks.len(), 1);
    assert!(picks[0]["topic"].is_null(), "no theme should be invented");
    let sheet = &picks[0]["material"];
    let mut words: Vec<_> = sheet["distractors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["spelling"].as_str().unwrap())
        .collect();
    words.sort();
    assert_eq!(words, ["notebook", "stapler"]);
    assert_eq!(p.preview().await["eligible_count"], 0);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM private_practice.multiselect_commands")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let mut swap = json!({"action":"replace","selection":sheet["selection"],"material_hash":picks[0]["material_hash"],
        "keep_definition_id":sheet["distractors"][0]["source"]["definition_id"],"excluded":[]});
    assert_eq!(
        p.command(p.owner, swap.clone(), 200).await["suggestions"],
        json!([])
    );
    swap["keep_definition_id"] = json!(Uuid::now_v7());
    p.command(p.owner, swap, 400).await;
    for (kind, n) in [("defer", 0), ("resume", 1)] {
        let action = json!({"action":"feedback","target":target["target"],"kind":kind,"request_id":Uuid::now_v7()});
        p.command(p.owner, action.clone(), 200).await;
        p.command(p.owner, action, 200).await;
        let next = p.command(p.owner, json!({"action":"scan"}), 200).await;
        assert_eq!(next["scan"]["tasks"].as_array().unwrap().len(), n);
    }
    let release = review_sample(&p).await;
    let ready = p.command(p.owner, json!({"action":"scan"}), 200).await;
    assert_eq!(ready["scan"]["tasks"], json!([]));
    assert_eq!(ready["scan"]["reviewed_count"], 1);
    let issue = json!({"action":"feedback","target":target["target"],"kind":"dispute","request_id":Uuid::now_v7(),
        "selection":sheet["selection"],"material_hash":picks[0]["material_hash"],"definition_id":sheet["distractors"][0]["source"]["definition_id"]});
    p.command(p.reviewer, issue.clone(), 403).await;
    p.command(p.owner, issue.clone(), 200).await;
    let mut weak = issue;
    weak["kind"] = json!("unrelated");
    weak["request_id"] = json!(Uuid::now_v7());
    p.command(p.owner, weak, 200).await;
    let ws = p.command(p.owner, json!({"action":"workspace"}), 200).await;
    assert_eq!(ws["items"][0]["disputed"], true);
    assert_eq!(p.preview().await["eligible_count"], 0);
    assert_eq!(
        p.command(p.owner, query, 200).await["suggestions"],
        json!([])
    );
    assert_eq!(
        p.command(p.owner, json!({"action":"read","id":release["id"]}), 200)
            .await["state"],
        "published"
    );
    p.f.state.pool.close().await;
}

#[sqlx::test]
async fn reviewer_can_raise_a_scoped_dispute_but_only_a_fresh_correction_can_clear_it(
    pool: PgPool,
) {
    let p = setup(&pool).await;
    let scan = p.command(p.owner, json!({"action":"scan"}), 200).await;
    let target = &scan["scan"]["tasks"][0]["target"];
    let result = p
        .command(p.owner, json!({"action":"recommend","target":target}), 200)
        .await;
    let pick = &result["suggestions"][0];
    let sheet = &pick["material"];
    let mut pairs = vec![];
    for positive in sheet["correct"].as_array().unwrap() {
        for wrong in sheet["distractors"].as_array().unwrap() {
            pairs.push(json!({
                "target_definition_id":positive["source"]["definition_id"],
                "distractor_definition_id":wrong["source"]["definition_id"],
                "reason":format!("{} 与 {} 指称不同",positive["definition"],wrong["definition"])
            }));
        }
    }
    let mut draft = json!({
        "action":"save","selection":sheet["selection"],"material_hash":pick["material_hash"],
        "request_id":Uuid::now_v7(),"coverage":pick["coverage"],"topic":"办公文具","pairs":pairs,
        "recommended":true,"work_seconds":42
    });
    let initial = p.command(p.owner, draft.clone(), 200).await;
    let send = |id: &Value| json!({"action":"submit","id":id,"revision":1,"reviewer_id":p.reviewer,"request_id":Uuid::now_v7()});
    p.command(p.owner, send(&initial["id"]), 200).await;
    let reject = json!({
        "action":"return","id":initial["id"],"revision":2,"request_id":Uuid::now_v7(),
        "comment":"核实第一项的具体用法","work_seconds":12,
        "dispute_definition_id":pairs[0]["distractor_definition_id"]
    });
    p.command(p.reviewer, reject.clone(), 200).await;
    p.command(p.reviewer, reject, 200).await;
    let report = p.command(p.owner, json!({"action":"scan"}), 200).await;
    assert_eq!(report["scan"]["work_seconds"], 54);
    assert_eq!(report["scan"]["tasks"], json!([]));
    draft["previous_id"] = initial["id"].clone();
    draft["request_id"] = json!(Uuid::now_v7());
    draft["pairs"][0]["reason"] = json!("已重新核对两条来源及各自的指称范围");
    let first_edit = p.command(p.owner, draft.clone(), 200).await;
    draft["previous_id"] = first_edit["id"].clone();
    draft["request_id"] = json!(Uuid::now_v7());
    draft["pairs"][1]["reason"] = json!("再次核实第二项的常见用法");
    let second_edit = p.command(p.owner, draft.clone(), 200).await;
    draft["previous_id"] = second_edit["id"].clone();
    draft["request_id"] = json!(Uuid::now_v7());
    draft["pairs"][2]["reason"] = json!("再次核实第三项的指称范围");
    let edited = p.command(p.owner, draft.clone(), 200).await;
    assert_ne!(edited["id"], second_edit["id"]);
    p.command(p.owner, send(&first_edit["id"]), 409).await;
    p.command(p.owner, send(&second_edit["id"]), 409).await;
    p.command(p.owner, send(&edited["id"]), 200).await;
    let view = p
        .command(p.reviewer, json!({"action":"read","id":edited["id"]}), 200)
        .await;
    assert_eq!(
        view["changes"],
        json!({"coverage":false,"topic":false,"pairs":[0,1,2]})
    );
    assert!(view.get("previous_id").is_none() && view.get("review_comment").is_none());
    p.command(p.reviewer, json!({"action":"read","id":initial["id"]}), 403)
        .await;
    p.command(p.reviewer,json!({
        "action":"approve","id":edited["id"],"revision":2,"request_id":Uuid::now_v7(),
        "material_hash":pick["material_hash"],"comment":"独立复核完成","confirmed_pairs":draft["pairs"]
    }),200).await;
    let mut publish =
        json!({"action":"publish","id":edited["id"],"revision":3,"request_id":Uuid::now_v7()});
    p.command(p.owner, publish.clone(), 409).await;
    assert_eq!(p.preview().await["eligible_count"], 0);
    publish["clear_disputes"] = json!(true);
    publish["request_id"] = json!(Uuid::now_v7());
    p.command(p.owner, publish, 200).await;
    assert_eq!(p.preview().await["eligible_count"], 2);
    p.f.state.pool.close().await;
}
