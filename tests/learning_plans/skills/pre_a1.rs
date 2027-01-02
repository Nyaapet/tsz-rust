//! Published five-word lessons in isolated SQLx databases. No production IDs or paid TTS.
use super::*;
use crate::wordlists_support::next::{command, draft_entry_in, publish};
use std::collections::HashSet;

async fn continue_phase(state: &AppState, auth: &AuthUser, run: &Value) -> Value {
    let phase = run["phases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|phase| phase["state"] == "awaiting_summary")
        .unwrap();
    api(
        state,
        auth,
        "POST",
        &format!(
            "/api/v1/me/learning-runs/{}/phases/{}/continue",
            run["id"].as_str().unwrap(),
            phase["id"].as_str().unwrap()
        ),
        Value::Null,
    )
    .await
}

fn lessons() -> Value {
    serde_json::from_str(include_str!("../../../ops/starter-course/lessons.json")).unwrap()
}

async fn materials(state: &AppState, count: usize) -> Vec<Vec<Uuid>> {
    let input = lessons();
    let pool = &state.pool;
    sqlx::query("UPDATE pre_a1_controls SET editing=true,publishing=true,admitting=true")
        .execute(pool)
        .await
        .unwrap();
    let dataset:i64=sqlx::query_scalar("INSERT INTO dictionary.datasets(version,source_name,source_version,rules_version,terms_sha256,regions_sha256,status) VALUES('pre-a1','Kaikki','fixture','fixture','hash','hash','active') RETURNING id").fetch_one(pool).await.unwrap();
    let mut groups = vec![];
    for lesson in input["groups"].as_array().unwrap().iter().take(count) {
        let mut entries = vec![];
        for row in lesson["words"].as_array().unwrap() {
            let word = row["word"].as_str().unwrap();
            let zh = row["zh"].as_str().unwrap();
            let en = row["english"].as_str().unwrap();
            let sub_pos = row["sub_pos"].as_str().unwrap();
            let sentence = Uuid::now_v7();
            let author = wordlists_support::admin(pool).await;
            let body = json!({"id":sentence,"target_language":"en","target_locale":"en-GB","medium_locale":"zh-Hans",
                "variant":{"id":Uuid::now_v7(),"locale":"en-GB","level":row["example_level"],
                  "content":{"version":2,"text":row["example"],"annotations":[]},
                  "translations":[{"id":Uuid::now_v7(),"locale":"zh-Hans","style":"word_for_word",
                    "content":{"version":2,"text":row["translation"],"annotations":[]}}],
                  "metadata":{"register_ids":[],"domain_ids":[],"sources":[]}}});
            command(state, author, "POST", "/sentences", body).await;
            let (actor, id, saved) = draft_entry_in(state, word, &[zh], None, |draft| {
                for dialect in ["uk", "us"] {
                    let pron = &mut draft["form_editor"]["contents"][0]["regional_variants"]
                        [dialect]["pronunciations"][0];
                    pron["dict_phonetic"] = row[dialect].clone();
                    pron["actual_pron"] = row[dialect].clone();
                }
                let sense = &mut draft["senses"][0];
                sense["sentence_ids"] = json!([sentence]);
                sense["sub_pos"] = json!(sub_pos);
                sense["level"] = json!("Pre-A1");
                sense["definitions"][0]["level"] = json!("Pre-A1");
                sense["definitions"][1]["text"] = json!(en);
                sense["definitions"][1]["level"] = row["english_level"].clone();
                if let Some(long) = row["bridge_zh"].as_str() {
                    let mut bridge = sense["definitions"][0].clone();
                    bridge["id"] = json!(Uuid::now_v7());
                    bridge["level"] = json!("A1");
                    bridge["text"] = json!(long);
                    sense["definitions"].as_array_mut().unwrap().push(bridge);
                }
            })
            .await;
            let path = format!("/entries/{id}");
            let read = command(state, actor, "GET", &path, Value::Null).await;
            let sense = &read["draft"]["senses"][0];
            assert_eq!(sense["sub_pos"], sub_pos);
            assert_eq!(sense["level"], "Pre-A1");
            assert_eq!(sense["definitions"][0]["level"], "Pre-A1");
            assert_eq!(sense["definitions"][0]["text"], zh);
            assert_eq!(sense["definitions"][1]["level"], row["english_level"]);
            assert_eq!(sense["sentence_ids"][0], json!(sentence));
            for dialect in ["uk", "us"] {
                assert_eq!(
                    read["draft"]["form_editor"]["contents"][0]["regional_variants"][dialect]["pronunciations"]
                        [0]["dict_phonetic"],
                    row[dialect]
                );
            }
            publish(state, actor, &path, &saved, None).await;
            let data = json!([{"id":row["source_sense_id"],"glosses":[en],"translations":[{"code":"zh","word":zh}]}]);
            sqlx::query("INSERT INTO dictionary.entry_contents(dataset_id,source_key,normalized_term,pos,senses,source_locator) VALUES($1,$2,$2,'noun',$3,'owned-fixture')").bind(dataset).bind(word).bind(data).execute(pool).await.unwrap();
            entries.push(id);
        }
        groups.push(entries);
    }
    groups
}

#[sqlx::test]
async fn pre_a1_twenty_lessons_both_profiles(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let groups = materials(&state, 20).await;
    let sample = lessons();
    assert_eq!(groups.len(), 20);
    let all = sample["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["words"].as_array().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        all.iter()
            .map(|w| w["word"].as_str().unwrap())
            .collect::<HashSet<_>>()
            .len(),
        100
    );
    register_groups(&state, &groups).await;
    for dialect in ["BrE", "AmE"] {
        let (_, auth) = account_deletion_support::setup_bound(&pool).await;
        sqlx::query("INSERT INTO pre_a1_pilot_students(user_id) VALUES($1)")
            .bind(auth.subject)
            .execute(&pool)
            .await
            .unwrap();
        let settings = json!({"cefr_level":"Pre-A1","english_variant":dialect});
        let me = api(&state, &auth, "GET", "/api/v1/me", Value::Null).await;
        assert_eq!(me["can_select_pre_a1"], true);
        let saved = api(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-settings",
            settings.clone(),
        )
        .await;
        assert_eq!(saved["learning_settings"], settings);
        let me = api(&state, &auth, "GET", "/api/v1/me", Value::Null).await;
        assert_eq!(me["learning_settings"], settings);
        for day in 1..=2 {
            for idx in 0..20 {
                let course = api(&state, &auth, "GET", COURSE, Value::Null).await;
                let lesson = &course[if day == 1 {
                    "next_group"
                } else {
                    "review_group"
                }];
                assert_eq!(lesson["position"], idx + 1, "day {day}, {course}");
                let rows = sample["groups"][idx]["words"].as_array().unwrap();
                let words = lesson["words"].as_array().unwrap();
                assert_eq!(words.len(), 5);
                for (w, expected) in words.iter().zip(rows) {
                    assert_eq!(w["spelling"], expected["word"]);
                    assert_eq!(w["meaning"], expected["zh"]);
                }
                let plan = api(
                    &state,
                    &auth,
                    "POST",
                    PRACTICE,
                    json!({"group_id":lesson["id"],"fingerprint":lesson["fingerprint"]}),
                )
                .await;
                let url = &format!("{PLANS}/{}/runs", plan["task_id"].as_str().unwrap());
                let start = json!({"idempotency_key":plan["start_key"],"expected_revision":plan["revision"],"after_run_id":plan["after_run_id"]});
                let run = api(&state, &auth, "POST", url, start.clone()).await;
                assert_eq!(
                    run["id"],
                    api(&state, &auth, "POST", url, start).await["id"]
                );
                assert_eq!(run["settings"], settings);
                let path = format!(
                    "/api/v1/me/learning-runs/{}/questions",
                    run["id"].as_str().unwrap()
                );
                let page = api(&state, &auth, "GET", &path, Value::Null).await;
                let mut seen = HashSet::new();
                let mut last_receipt = Value::Null;
                for q in page["items"].as_array().unwrap() {
                    let choice = &q["meaning_choice"];
                    let word = choice["spelling"].as_str().unwrap();
                    assert!(seen.insert(word));
                    let zh = rows.iter().find(|e| e["word"] == word).unwrap()["zh"]
                        .as_str()
                        .unwrap();
                    let options = choice["options"].as_array().unwrap();
                    assert_eq!(options.len(), 4);
                    assert_eq!(
                        options
                            .iter()
                            .map(|o| o["definition"].as_str().unwrap())
                            .collect::<HashSet<_>>()
                            .len(),
                        4
                    );
                    assert!(
                        options
                            .iter()
                            .all(|o| all.iter().any(|e| e["zh"] == o["definition"]))
                    );
                    let correct = options
                        .iter()
                        .filter(|o| o["definition"] == zh)
                        .collect::<Vec<_>>();
                    assert_eq!(correct.len(), 1);
                    let body = answer_body(q, correct[0]["option_id"].as_str().unwrap());
                    let result = api(&state, &auth, "POST", &answer_path(&run), body).await;
                    last_receipt = result.clone();
                    assert_eq!(result["is_correct"], true, "{result}");
                    if seen.len() == 1 {
                        let resumed = api(&state, &auth, "GET", COURSE, Value::Null).await;
                        assert_eq!(
                            resumed["next_group"]["active_run_id"], run["id"],
                            "{resumed}"
                        );
                        let reopened = api(&state, &auth, "GET", &path, Value::Null).await;
                        assert_eq!(reopened["items"][0]["answered"], true);
                    }
                }
                assert_eq!(seen.len(), 5);
                let phase_done = continue_phase(&state, &auth, &last_receipt["run"]).await;
                let finished = api(
                    &state,
                    &auth,
                    "GET",
                    &format!("/api/v1/me/learning-runs/{}", run["id"].as_str().unwrap()),
                    Value::Null,
                )
                .await;
                assert_eq!(phase_done["state"], "completed", "{phase_done}");
                assert_eq!(finished["state"], "completed", "{finished}");
                println!("{dialect} lesson {} day {day}: 5/5", idx + 1);
            }
            sqlx::query("UPDATE plan_clock.instant SET at=at+interval '1 day'")
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}

#[sqlx::test]
async fn pre_a1_preserves_existing_profiles(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let ids = materials(&state, 2).await;
    for level in ["A1", "A2", "B1", "B2", "C1", "C2"] {
        for dialect in ["BrE", "AmE"] {
            let (_, auth) = account_deletion_support::setup_bound(&pool).await;
            let settings = json!({"cefr_level":level,"english_variant":dialect});
            let saved = api(
                &state,
                &auth,
                "POST",
                "/api/v1/me/learning-settings",
                settings.clone(),
            )
            .await;
            assert_eq!(saved["learning_settings"], settings);
            let list = api(
                &state,
                &auth,
                "POST",
                "/api/v1/me/wordlists",
                wordlists_support::create_body(&ids[0]),
            )
            .await;
            let mut body = preview_body(serde_json::from_value(list["id"].clone()).unwrap(), None);
            body["practice_mode"] = json!("skill_v1");
            body["skill_config"] = json!({"entry":"plan","question_types":["single_choice"]});
            let preview = api(&state, &auth, "POST", &format!("{PLANS}/preview"), body).await;
            assert_eq!(preview["settings"], settings);
            assert_eq!(
                preview["skill_preview"]["main_count"], 5,
                "{level} {dialect}"
            );
        }
    }
}

#[sqlx::test]
async fn starter_course_default_off(pool: PgPool) {
    let (mut state, auth) = account_deletion_support::setup_bound(&pool).await;
    state.learning_skills_enabled = true;
    let status = api(
        &state,
        &auth,
        "GET",
        "/api/v1/me/starter-course",
        Value::Null,
    )
    .await;
    assert_eq!(status["can_select_pre_a1"], false);
    assert!(status["next_group"].is_null());
}

const COURSE: &str = "/api/v1/me/starter-course";
const PRACTICE: &str = "/api/v1/me/starter-course/practice";

async fn register_groups(state: &AppState, groups: &[Vec<Uuid>]) {
    let pool = &state.pool;
    let (_, editor) = account_deletion_support::setup_bound(pool).await;
    let reviewer = wordlists_support::admin(pool).await;
    for (index, ids) in groups.iter().enumerate() {
        let mut input = wordlists_support::create_body(ids);
        input["name"] = json!(format!("英语启蒙 {}", index + 1));
        let created = api(state, &editor, "POST", "/api/v1/me/wordlists", input).await;
        let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
        let submitted = api(
            state,
            &editor,
            "POST",
            &format!("/api/v1/me/wordlists/{id}/review-requests"),
            json!({"expected_revision":1,"idempotency_key":Uuid::now_v7()}),
        )
        .await;
        let request = submitted["id"].as_str().unwrap();
        let (status, published) = wordlists_support::admin_call(
            state,
            reviewer,
            "POST",
            &format!("/api/v1/admin/wordlists/{id}/review-requests/{request}/decision"),
            json!({"expected_revision":2,"approve":true,"reason":null}),
        )
        .await;
        assert_eq!(status, 200, "{published}");
        assert_eq!(published["state"], "published");
        let records:Vec<(Uuid,Uuid,Uuid)>=sqlx::query_as("SELECT i.entry_id,(p.snapshot#>>'{draft,senses,0,id}')::uuid,p.id
         FROM wordlist_items i JOIN learning_source.next_entries e ON e.id=i.entry_id
         JOIN lexicon_next.publications p ON p.id=e.current_publication_id WHERE i.wordlist_id=$1 ORDER BY i.position")
         .bind(id).fetch_all(pool).await.unwrap();
        assert_eq!(records.len(), 5);
        let title = lessons()["groups"][index]["title"]
            .as_str()
            .unwrap()
            .to_owned();
        sqlx::query("INSERT INTO starter_groups(position,title,level,wordlist_id,revision,public_generation,entry_ids,sense_ids,publication_ids,enabled,first_lesson,audio_checked)
          SELECT $2,$3,'Pre-A1',id,revision,learning_public_generation,$4,$5,$6,true,$7,true FROM wordlists WHERE id=$1")
          .bind(id).bind((index+1) as i16).bind(title)
          .bind(records.iter().map(|r|r.0).collect::<Vec<_>>()).bind(records.iter().map(|r|r.1).collect::<Vec<_>>())
          .bind(records.iter().map(|r|r.2).collect::<Vec<_>>()).bind(index<2).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO starter_groups(position,title,level,wordlist_id,revision,public_generation,entry_ids,sense_ids,publication_ids,enabled,first_lesson,audio_checked)
        SELECT 1,'入门衔接','A1',wordlist_id,revision,public_generation,entry_ids,sense_ids,publication_ids,true,true,true FROM starter_groups WHERE position=1 AND level='Pre-A1'")
        .execute(pool).await.unwrap();
}

async fn pilot(state: &AppState, variant: &str) -> AuthUser {
    let (_, auth) = account_deletion_support::setup_bound(&state.pool).await;
    sqlx::query("INSERT INTO pre_a1_pilot_students(user_id) VALUES($1)")
        .bind(auth.subject)
        .execute(&state.pool)
        .await
        .unwrap();
    let course = api(state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(course["can_select_pre_a1"], true, "{course}");
    api(
        state,
        &auth,
        "POST",
        "/api/v1/me/learning-settings",
        json!({"cefr_level":"Pre-A1","english_variant":variant}),
    )
    .await;
    auth
}

#[sqlx::test]
async fn starter_course_rechecks_publication_and_enrollment(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let groups = materials(&state, 2).await;
    register_groups(&state, &groups).await;
    let auth = pilot(&state, "AmE").await;
    let first = api(&state, &auth, "GET", COURSE, Value::Null).await;
    let group = &first["next_group"];
    assert_eq!(group["position"], 1, "{first}");
    let input = json!({"group_id":group["id"],"fingerprint":group["fingerprint"]});
    let (_, outsider) = account_deletion_support::setup_bound(&pool).await;
    api(
        &state,
        &outsider,
        "POST",
        "/api/v1/me/learning-settings",
        json!({"cefr_level":"Pre-A1","english_variant":"AmE"}),
    )
    .await;
    let blocked = api(&state, &outsider, "GET", COURSE, Value::Null).await;
    assert!(blocked["next_group"].is_null());
    assert_eq!(
        send(&state, &outsider, "POST", PRACTICE, input.clone(), true)
            .await
            .0,
        403
    );
    let (a, b) = tokio::join!(
        api(&state, &auth, "POST", PRACTICE, input.clone()),
        api(&state, &auth, "POST", PRACTICE, input.clone())
    );
    assert_eq!(a, b);
    let active = open_group(&state, &auth, &a).await;
    assert!(active["id"].is_string());
    sqlx::query("UPDATE starter_groups SET enabled=false WHERE position=1")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        send(&state, &auth, "POST", PRACTICE, input, true).await.0,
        409
    );
    let replacement = api(&state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(replacement["next_group"]["position"], 2);
    let (_, other) = account_deletion_support::setup_bound(&pool).await;
    sqlx::query("INSERT INTO pre_a1_pilot_students(user_id) VALUES($1)")
        .bind(other.subject)
        .execute(&pool)
        .await
        .unwrap();
    let closed = api(&state, &other, "GET", COURSE, Value::Null).await;
    assert_eq!(closed["can_select_pre_a1"], false, "no A1 bridge");
}

async fn prepare_group(state: &AppState, auth: &AuthUser, group: &Value) -> Value {
    api(
        state,
        auth,
        "POST",
        PRACTICE,
        json!({"group_id":group["id"],"fingerprint":group["fingerprint"]}),
    )
    .await
}

async fn open_group(state: &AppState, auth: &AuthUser, plan: &Value) -> Value {
    api(state,auth,"POST",&format!("{PLANS}/{}/runs",plan["task_id"].as_str().unwrap()),
        json!({"idempotency_key":plan["start_key"],"expected_revision":plan["revision"],"after_run_id":plan["after_run_id"]})).await
}

#[sqlx::test]
async fn starter_promotion_preserves_signed_work_and_rejects_old_preview(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let groups = materials(&state, 2).await;
    register_groups(&state, &groups).await;
    let auth = pilot(&state, "BrE").await;
    let course = api(&state, &auth, "GET", COURSE, Value::Null).await;
    let g = &course["next_group"];
    let p = prepare_group(&state, &auth, g).await;
    let run = open_group(&state, &auth, &p).await;
    let path = format!(
        "/api/v1/me/learning-runs/{}/questions",
        run["id"].as_str().unwrap()
    );
    let before = api(&state, &auth, "GET", &path, Value::Null).await;
    let first = &before["items"][0];
    let a = answer_body(
        first,
        first["meaning_choice"]["options"][0]["option_id"]
            .as_str()
            .unwrap(),
    );
    let receipt = api(&state, &auth, "POST", &answer_path(&run), a.clone()).await;
    let prior = api(&state, &auth, "GET", &path, Value::Null).await;
    let old = json!({"group_id":g["id"],"fingerprint":g["fingerprint"]});
    let key = Uuid::now_v7();
    let change = json!({"target_level":"A1","idempotency_key":key});
    let promote = "/api/v1/me/learning-settings/promote";
    let upgraded = api(&state, &auth, "POST", promote, change.clone()).await;
    assert_eq!(upgraded["learning_settings"]["cefr_level"], "A1");
    assert_eq!(api(&state, &auth, "POST", promote, change).await, upgraded);
    let replay = api(&state, &auth, "POST", &answer_path(&run), a).await;
    for field in ["answer_id", "accepted_at", "is_correct", "question"] {
        assert_eq!(replay[field], receipt[field]);
    }
    assert_eq!(replay["run"]["settings"]["cefr_level"], "Pre-A1");
    assert_eq!(
        api(&state, &auth, "GET", &path, Value::Null).await["items"],
        prior["items"]
    );
    let active = api(&state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(active["next_group"]["active_run_id"], run["id"]);
    assert_eq!(
        send(&state, &auth, "POST", PRACTICE, old, true).await.0,
        409
    );
}

#[sqlx::test]
async fn starter_approval_flags_and_revision_are_enforced(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let groups = materials(&state, 2).await;
    register_groups(&state, &groups).await;
    let auth = pilot(&state, "BrE").await;
    let first = api(&state, &auth, "GET", COURSE, Value::Null).await;
    let plan = prepare_group(&state, &auth, &first["next_group"]).await;
    sqlx::query("UPDATE pre_a1_controls SET admitting=false,editing=false,publishing=false")
        .execute(&pool)
        .await
        .unwrap();
    let current = api(&state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(current["next_group"]["id"], first["next_group"]["id"]);
    sqlx::query("UPDATE starter_groups SET enabled=false,audio_checked=false WHERE position=1 AND level='Pre-A1'").execute(&pool).await.unwrap();
    let next = api(&state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(next["next_group"]["position"], 2);
    let url = format!("{PLANS}/{}/runs", plan["task_id"].as_str().unwrap());
    let body = json!({"idempotency_key":plan["start_key"],"expected_revision":plan["revision"],"after_run_id":null});
    assert_eq!(send(&state, &auth, "POST", &url, body, true).await.0, 409);
}

#[sqlx::test]
async fn starter_rewards_memories_and_history_survive_promotion(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    sqlx::raw_sql(include_str!("../../../ops/enable-learning-rewards.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE plan_clock.instant SET at=at+interval '1 day'")
        .execute(&pool)
        .await
        .unwrap();
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    state.learning_memory_enabled = true;
    let groups = materials(&state, 2).await;
    register_groups(&state, &groups).await;
    let auth = pilot(&state, "BrE").await;
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled,enabled_at) VALUES($1,true,clock_timestamp())")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let mut draft =
        wordlists_support::create_body(&groups.into_iter().flatten().collect::<Vec<_>>());
    draft["name"] = json!("晋级前任务");
    let list = api(&state, &auth, "POST", "/api/v1/me/wordlists", draft).await;
    let list_id = serde_json::from_value(list["id"].clone()).unwrap();
    let mut body = crate::learning_tasks_support::create_body(list_id, "daily");
    body["daily_question_count"] = json!(10);
    let task = api(&state, &auth, "POST", "/api/v1/me/learning-tasks", body).await;
    let run = crate::learning_tasks_support::start(&state, &auth, &task).await;
    let page = crate::learning_tasks_support::questions(&state, &auth, &run).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 10);
    for q in page["items"].as_array().unwrap() {
        api(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(q, "wrong"),
        )
        .await;
    }
    let reward_path = "/api/v1/me/coins/learning-rewards";
    let before = api(&state, &auth, "GET", reward_path, Value::Null).await;
    assert_eq!(before["awarded_amount"], "5", "{before}");
    let facts = || {
        sqlx::query_scalar::<_,Value>("SELECT jsonb_build_object(
        'memory',(SELECT jsonb_agg(to_jsonb(m) ORDER BY id) FROM learning_memories m WHERE user_id=$1),
        'completions',(SELECT jsonb_agg(to_jsonb(c) ORDER BY id) FROM learning_completions c WHERE user_id=$1),
        'settlements',(SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM learning_reward_settlements s WHERE user_id=$1))")
        .bind(auth.subject).fetch_one(&pool)
    };
    let original = facts().await.unwrap();
    assert!(!original["memory"].as_array().unwrap().is_empty());
    assert_eq!(original["settlements"].as_array().unwrap().len(), 1);
    let change = json!({"target_level":"A1","idempotency_key":Uuid::now_v7()});
    for _ in 0..2 {
        api(
            &state,
            &auth,
            "POST",
            "/api/v1/me/learning-settings/promote",
            change.clone(),
        )
        .await;
        assert_eq!(original, facts().await.unwrap());
        let after = api(&state, &auth, "GET", reward_path, Value::Null).await;
        assert_eq!(after["operation_id"], before["operation_id"]);
    }
    let course = api(&state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(course["next_group"]["level"], "A1");
    assert_eq!(course["next_group"]["words"][0]["meaning"], "家猫");
    let p = prepare_group(&state, &auth, &course["next_group"]).await;
    let next = open_group(&state, &auth, &p).await;
    assert_eq!(next["settings"]["cefr_level"], "A1");
}

#[sqlx::test]
async fn starter_reuse_preserves_thirty_original_senses_and_versions(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    sqlx::query("UPDATE pre_a1_controls SET editing=true,publishing=true")
        .execute(&pool)
        .await
        .unwrap();
    let sample = lessons();
    let mut count = 0;
    for row in sample["groups"]
        .as_array()
        .unwrap()
        .iter()
        .take(6)
        .flat_map(|g| g["words"].as_array().unwrap())
    {
        let word = row["word"].as_str().unwrap();
        let zh = row["zh"].as_str().unwrap();
        let id = wordlists_support::next::published_entry(&pool, word, &[zh]).await;
        let actor = wordlists_support::admin(&pool).await;
        let path = format!("/entries/{id}");
        let old = command(&state, actor, "GET", &path, Value::Null).await;
        let sense = &old["draft"]["senses"][0];
        let old_pub: (Uuid, Value) =
            sqlx::query_as("SELECT id,snapshot FROM lexicon_next.publications WHERE entry_id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        wordlists_support::next::republish(&pool, id, |draft| {
            let s = &mut draft["senses"][0];
            s["level"] = json!("Pre-A1");
            let mut def = s["definitions"][0].clone();
            def["id"] = json!(Uuid::now_v7());
            def["level"] = json!("Pre-A1");
            s["definitions"].as_array_mut().unwrap().push(def);
        })
        .await;
        let new = command(&state, actor, "GET", &path, Value::Null).await;
        let now = &new["draft"]["senses"][0];
        assert_eq!(now["id"], sense["id"]);
        assert_eq!(now["definitions"][0], sense["definitions"][0]);
        assert_eq!(now["definitions"][2]["level"], "Pre-A1");
        let frozen: Value =
            sqlx::query_scalar("SELECT snapshot FROM lexicon_next.publications WHERE id=$1")
                .bind(old_pub.0)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(old_pub.1, frozen);
        count += 1;
    }
    assert_eq!(count, 30);
}

#[sqlx::test]
async fn pre_a1_daily_legacy_and_coverage_keep_level_after_promotion(pool: PgPool) {
    let pool = controlled_clock(&pool).await;
    sqlx::query("UPDATE plan_clock.instant SET at=statement_timestamp()")
        .execute(&pool)
        .await
        .unwrap();
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let groups = materials(&state, 2).await;
    register_groups(&state, &groups).await;
    let auth = pilot(&state, "BrE").await;
    let higher = wordlists_support::next::published_entry(&pool, "orange", &["橙子"]).await;
    let ids = [groups[0][0], groups[0][1], higher];
    let created = api(
        &state,
        &auth,
        "POST",
        "/api/v1/me/wordlists",
        wordlists_support::create_body(&ids),
    )
    .await;
    let list: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let legacy = crate::learning_tasks_support::create(&state, &auth, list, "daily").await;
    let first = crate::learning_tasks_support::start(&state, &auth, &legacy).await;
    assert_eq!(first["settings"]["cefr_level"], "Pre-A1");
    let (plan, _) = create_plan(&state, &auth, list, Some(2)).await;
    let run = open(&state, &auth, &plan).await;
    answer_n(&state, &auth, &run, 2).await;
    let (blocked, mut stale) = create_plan(&state, &auth, list, Some(2)).await;
    stale["idempotency_key"] = json!(Uuid::now_v7());
    let mut skill = preview_body(list, None);
    skill["practice_mode"] = json!("skill_v1");
    skill["skill_config"] = json!({"entry":"plan","question_types":["spelling"]});
    let before = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/preview"),
        skill.clone(),
    )
    .await;
    skill["name"] = json!("启蒙拼写");
    skill["idempotency_key"] = json!(Uuid::now_v7());
    skill["preview_fingerprint"] = before["preview_fingerprint"].clone();
    let retained = api(&state, &auth, "POST", PLANS, skill).await;
    let promote = json!({"target_level":"A1","idempotency_key":Uuid::now_v7()});
    let url = "/api/v1/me/learning-settings/promote";
    let (one, two, variant) = tokio::join!(
        api(&state, &auth, "POST", url, promote.clone()),
        api(&state, &auth, "POST", url, promote.clone()),
        api(
            &state,
            &auth,
            "PATCH",
            "/api/v1/me/learning-settings",
            json!({"english_variant":"AmE"})
        )
    );
    assert_eq!(one["learning_settings"]["cefr_level"], "A1");
    assert_eq!(two["learning_settings"]["cefr_level"], "A1");
    assert_eq!(variant["learning_settings"]["english_variant"], "AmE");
    let me = api(&state, &auth, "GET", "/api/v1/me", Value::Null).await;
    assert_eq!(
        me["learning_settings"],
        json!({"cefr_level":"A1","english_variant":"AmE"})
    );
    assert_eq!(send(&state, &auth, "POST", PLANS, stale, true).await.0, 409);
    let skill_path = format!("{PLANS}/{}", retained["task"]["id"].as_str().unwrap());
    reconfirm(&state, &auth, &skill_path).await;
    let refreshed = api(
        &state,
        &auth,
        "POST",
        &format!("{skill_path}/runs"),
        start_body(None),
    )
    .await;
    assert_eq!(refreshed["settings"], first["settings"]);
    sqlx::query("UPDATE plan_clock.instant SET at=at+interval '1 day'")
        .execute(&pool)
        .await
        .unwrap();
    let id = legacy["id"].as_str().unwrap();
    let path = format!("/api/v1/me/learning-tasks/{id}/runs");
    let start = start_body(first["id"].as_str());
    let (a, b) = tokio::join!(
        api(&state, &auth, "POST", &path, start.clone()),
        api(&state, &auth, "POST", &path, start.clone())
    );
    assert_ne!(a["id"], first["id"]);
    assert_eq!(a["id"], b["id"]);
    assert_eq!(
        a["settings"],
        json!({"cefr_level":"Pre-A1","english_variant":"AmE"})
    );
    for (operation, target, count) in [("next", &plan, 2), ("restart_blocked", &blocked, 1)] {
        if operation == "restart_blocked" {
            sqlx::query("DELETE FROM wordlist_items WHERE wordlist_id=$1 AND entry_id=$2")
                .bind(list)
                .bind(ids[1])
                .execute(&pool)
                .await
                .unwrap();
            // Normal membership edits advance the list revision, which drives the deferred quota trigger.
            sqlx::query("UPDATE wordlists SET revision=revision+1 WHERE id=$1")
                .bind(list)
                .execute(&pool)
                .await
                .unwrap();
        }
        let path = format!("{PLANS}/{}/cycles", target["task"]["id"].as_str().unwrap());
        let mut request = json!({"operation":operation,"expected_revision":1,"after_cycle_id":target["current_cycle"]["id"]});
        let preview = api(
            &state,
            &auth,
            "POST",
            &format!("{path}/preview"),
            request.clone(),
        )
        .await;
        assert_eq!(preview["preview"]["settings"], a["settings"]);
        assert_eq!(preview["preview"]["eligible_count"], count);
        request["idempotency_key"] = json!(Uuid::now_v7());
        request["preview_fingerprint"] = preview["preview"]["preview_fingerprint"].clone();
        let (x, y) = tokio::join!(
            api(&state, &auth, "POST", &path, request.clone()),
            api(&state, &auth, "POST", &path, request.clone())
        );
        assert_eq!(x["id"], y["id"]);
        assert_eq!(x["total_count"], count);
        let batch = open(&state, &auth, target).await;
        assert_eq!(batch["settings"], a["settings"]);
    }
    let tomorrow:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM check_in_slots WHERE task_id=$1 AND ends_before>check_in_day(clock_timestamp())+1)").bind(Uuid::parse_str(id).unwrap()).fetch_one(&pool).await.unwrap();
    assert!(!tomorrow, "A1-only supply must not refill the legacy quota");
    let fresh = api(
        &state,
        &auth,
        "POST",
        &format!("{PLANS}/preview"),
        preview_body(list, Some(2)),
    )
    .await;
    assert_eq!(fresh["settings"], me["learning_settings"]);
    assert_eq!(fresh["eligible_count"], 2);
}

#[sqlx::test]
async fn pre_a1_null_legacy_snapshot_uses_current_variant_through_both_routes(pool: PgPool) {
    let (state, auth, list) = fixture(&pool, 2).await;
    let legacy = crate::learning_tasks_support::create(&state, &auth, list, "daily").await;
    sqlx::query("UPDATE learning_tasks SET settings_snapshot=NULL WHERE user_id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    api(
        &state,
        &auth,
        "PATCH",
        "/api/v1/me/learning-settings",
        json!({"english_variant":"AmE"}),
    )
    .await;
    let path = format!("{PLANS}/{}/runs", legacy["id"].as_str().unwrap());
    let run = api(&state, &auth, "POST", &path, start_body(None)).await;
    assert_eq!(
        run["settings"],
        json!({"cefr_level":"A1","english_variant":"AmE"})
    );
    let same = crate::learning_tasks_support::start(&state, &auth, &legacy).await;
    assert_eq!(same["id"], run["id"]);
}

#[sqlx::test]
async fn pre_a1_registration_rejects_wrong_order_and_bridge_without_a1(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = true;
    let groups = materials(&state, 3).await;
    register_groups(&state, &groups).await;
    let auth = pilot(&state, "BrE").await;
    sqlx::query("UPDATE starter_groups SET entry_ids=ARRAY(SELECT x FROM unnest(entry_ids) WITH ORDINALITY t(x,n) ORDER BY n DESC),sense_ids=ARRAY(SELECT x FROM unnest(sense_ids) WITH ORDINALITY t(x,n) ORDER BY n DESC),publication_ids=ARRAY(SELECT x FROM unnest(publication_ids) WITH ORDINALITY t(x,n) ORDER BY n DESC) WHERE level='Pre-A1' AND position=1").execute(&pool).await.unwrap();
    let course = api(&state, &auth, "GET", COURSE, Value::Null).await;
    assert_eq!(course["next_group"]["position"], 2);
    sqlx::query("UPDATE starter_groups a SET wordlist_id=g.wordlist_id,revision=g.revision,public_generation=g.public_generation,entry_ids=g.entry_ids,sense_ids=g.sense_ids,publication_ids=g.publication_ids FROM starter_groups g WHERE a.level='A1' AND g.level='Pre-A1' AND g.position=3").execute(&pool).await.unwrap();
    let (_, new) = account_deletion_support::setup_bound(&pool).await;
    sqlx::query("INSERT INTO pre_a1_pilot_students(user_id) VALUES($1)")
        .bind(new.subject)
        .execute(&pool)
        .await
        .unwrap();
    let admission = api(&state, &new, "GET", COURSE, Value::Null).await;
    assert_eq!(admission["can_select_pre_a1"], false);
}
