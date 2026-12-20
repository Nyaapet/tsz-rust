use super::*;

async fn request(
    state: &AppState,
    learner: &str,
    path: &str,
    input: Option<Value>,
    expected: u16,
) -> Value {
    let request = Request::builder()
        .uri(path)
        .method(if input.is_some() { "POST" } else { "GET" })
        .header(header::AUTHORIZATION, format!("Bearer {learner}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-tsz-class-task-types", "v2")
        .body(input.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    let res = tsz_rust::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, expected, "{path} {body}");
    body
}

async fn fixture(pool: &PgPool, count: i32) -> (AppState, String, Uuid) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    for n in 1..count {
        let suffix = char::from(b'a' + n as u8);
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word) VALUES($1,gen_random_uuid(),$2,$3)")
            .bind(list).bind(n).bind(json!({"word":format!("word{suffix}"),"definition": format!("词{suffix}")})).execute(pool).await.unwrap();
    }
    let mut draft = json!({"class_ids":[class],"name":"听写与订正","kind":"longterm","question_type":"configured","question_types":["spelling"],"wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":null});
    let (status, preview) = send(
        &state,
        "POST",
        "/api/v1/teacher/tasks/preview",
        &teacher,
        draft.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["max_questions"], count, "{preview}");
    draft["fingerprint"] = preview["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    let (status, task) = send(&state, "POST", "/api/v1/teacher/tasks", &teacher, draft).await;
    assert_eq!(status, 201, "{task}");
    let task: Uuid = serde_json::from_value(task["id"].clone()).unwrap();
    let work = sqlx::query_scalar("SELECT id FROM class_works WHERE task_id=$1")
        .bind(task)
        .fetch_one(pool)
        .await
        .unwrap();
    let issue = format!("/api/v1/me/class-tasks/{work}/remedies/next");
    request(
        &state,
        &student,
        &issue,
        Some(json!({"idempotency_key":Uuid::now_v7()})),
        409,
    )
    .await;
    sqlx::query("UPDATE class_tasks SET assignment_version=2 WHERE id=$1")
        .bind(task)
        .execute(pool)
        .await
        .unwrap();
    (state, student, work)
}

#[sqlx::test]
async fn skill_class_remedy_never_changes_grade(pool: PgPool) {
    let (state, student, work) = fixture(&pool, 21).await;
    let prefix = format!("/api/v1/me/class-tasks/{work}");
    let issue = format!("{prefix}/remedies/next");
    let next = format!("{prefix}/next");
    assert_eq!(
        get(state.clone(), &next, Some(student.clone())).await.0,
        409
    );
    for query in ["", "?history=false"] {
        let legacy =
            student_read(&state, &student, &format!("/api/v1/me/class-tasks{query}")).await;
        assert_eq!(legacy["total"], 0, "{legacy}");
    }
    let mut first = Value::Null;
    for i in 0..21 {
        let turn = request(&state, &student, &next, None, 200).await;
        assert_eq!(turn["work"]["batch_total"], if i < 20 { 20 } else { 1 });
        assert_eq!(turn["work"]["batch_answered"], i % 20);
        assert_eq!(turn["work"]["can_remedy"], i == 20);
        if i == 0 {
            first = turn["question"]["id"].clone();
        }
        let answer = json!({"question_id":turn["question"]["id"],"answer":"wrong","idempotency_key":Uuid::now_v7()});
        let saved = request(
            &state,
            &student,
            &format!("{prefix}/answers"),
            Some(answer),
            200,
        )
        .await;
        assert_eq!(saved["correct"], false);
    }
    let before = request(&state, &student, &next, None, 200).await;
    assert_eq!(before["work"]["status"], "completed");
    assert_eq!(before["work"]["progress"]["answered"], 21);
    let key = json!({"idempotency_key":Uuid::now_v7()});
    let turn = request(&state, &student, &issue, Some(key.clone()), 200).await;
    assert_eq!(turn["status"], "ready");
    assert_eq!(turn["remedy_id"], turn["question"]["id"]);
    assert_ne!(turn["remedy_id"], first);
    assert_eq!(
        turn,
        request(&state, &student, &issue, Some(key), 200).await
    );
    let answer_path = format!(
        "{prefix}/remedies/{}/answers",
        turn["remedy_id"].as_str().unwrap()
    );
    let prompt = turn["question"]["definition"].as_str().unwrap();
    let input = json!({"idempotency_key":Uuid::now_v7(),"question_id":turn["remedy_id"],"answer":if prompt=="一" {"one".to_string()} else {prompt.replace("词","word")}});
    request(
        &state,
        &student,
        &format!("{prefix}/answers"),
        Some(input.clone()),
        409,
    )
    .await;
    for _ in 0..2 {
        let saved = request(&state, &student, &answer_path, Some(input.clone()), 200).await;
        assert_eq!(saved["correct"], true);
    }
    let after = request(&state, &student, &next, None, 200).await;
    assert_eq!(before["work"]["progress"], after["work"]["progress"]);
    let totals:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM class_answers WHERE work_id=$1),(SELECT count(*) FROM class_remedies WHERE work_id=$1 AND correct)").bind(work).fetch_one(&pool).await.unwrap();
    assert_eq!(totals, (21, 1));
    let mut downgrade = pool.begin().await.unwrap();
    let error = sqlx::raw_sql(include_str!(
        "../../migrations/20261220110003_class_skill_practice.down.sql"
    ))
    .execute(&mut *downgrade)
    .await
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("class corrections or playback authorizations")
    );
    downgrade.rollback().await.unwrap();
    let saved = request(&state, &student, &answer_path, Some(input), 200).await;
    assert_eq!(saved["correct"], true);
}

#[sqlx::test]
async fn remedy_window_and_source_are_rechecked(pool: PgPool) {
    let (state, student, work) = fixture(&pool, 1).await;
    let prefix = format!("/api/v1/me/class-tasks/{work}");
    let turn = request(&state, &student, &format!("{prefix}/next"), None, 200).await;
    let input = json!({"question_id":turn["question"]["id"],"answer":"wrong","idempotency_key":Uuid::now_v7()});
    request(
        &state,
        &student,
        &format!("{prefix}/answers"),
        Some(input),
        200,
    )
    .await;
    let issue = format!("{prefix}/remedies/next");
    let key = json!({"idempotency_key":Uuid::now_v7()});
    assert_eq!(
        request(&state, &student, &issue, Some(key.clone()), 200).await["status"],
        "waiting"
    );
    sqlx::query(
        "UPDATE class_answers SET accepted_at=accepted_at-interval '11 minutes' WHERE work_id=$1",
    )
    .bind(work)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE class_works SET completed_day=completed_day-7 WHERE id=$1")
        .bind(work)
        .execute(&pool)
        .await
        .unwrap();
    let turn = request(&state, &student, &issue, Some(key.clone()), 200).await;
    assert_eq!(turn["status"], "ready");
    sqlx::query("UPDATE class_works SET completed_day=completed_day-1 WHERE id=$1")
        .bind(work)
        .execute(&pool)
        .await
        .unwrap();
    request(&state, &student, &issue, Some(key.clone()), 409).await;
    sqlx::query("UPDATE class_works SET completed_day=completed_day+8 WHERE id=$1")
        .bind(work)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE class_sources SET grant_generation=grant_generation+1 WHERE task_id=(SELECT task_id FROM class_works WHERE id=$1)").bind(work).execute(&pool).await.unwrap();
    request(&state, &student, &issue, Some(key), 409).await;
}

#[sqlx::test]
async fn daily_quota_remedy_and_end_are_independent(pool: PgPool) {
    let (state, student, work) = fixture(&pool, 3).await;
    let prefix = format!("/api/v1/me/class-tasks/{work}");
    let next = format!("{prefix}/next");
    sqlx::query(
        "UPDATE class_tasks SET kind='daily',daily_count=2,
        start_date=check_in_day(clock_timestamp())-1,end_date=check_in_day(clock_timestamp())
        WHERE id=(SELECT task_id FROM class_works WHERE id=$1)",
    )
    .bind(work)
    .execute(&pool)
    .await
    .unwrap();
    for n in 0..2 {
        let turn = request(&state, &student, &next, None, 200).await;
        assert_eq!(turn["work"]["shortfall"], 1, "{turn}");
        assert_eq!(turn["work"]["batch_answered"], n);
        assert_eq!(turn["work"]["batch_total"], 2);
        assert_eq!(turn["work"]["can_remedy"], false);
        let input = json!({"question_id":turn["question"]["id"],"answer":"wrong","idempotency_key":Uuid::now_v7()});
        request(
            &state,
            &student,
            &format!("{prefix}/answers"),
            Some(input),
            200,
        )
        .await;
    }
    let turn = request(&state, &student, &next, None, 200).await;
    assert_eq!(turn["work"]["status"], "today_completed");
    assert_eq!(turn["work"]["can_remedy"], true);
    assert_eq!(turn["work"]["batch_answered"], 2);
    assert!(turn["question"].is_null());
    sqlx::query(
        "UPDATE class_answers SET accepted_at=accepted_at-interval '11 minutes' WHERE work_id=$1",
    )
    .bind(work)
    .execute(&pool)
    .await
    .unwrap();
    let issue = format!("{prefix}/remedies/next");
    let key = json!({"idempotency_key":Uuid::now_v7()});
    let turn = request(&state, &student, &issue, Some(key.clone()), 200).await;
    let path = format!(
        "{prefix}/remedies/{}/answers",
        turn["remedy_id"].as_str().unwrap()
    );
    let input =
        json!({"question_id":turn["remedy_id"],"answer":"wrong","idempotency_key":Uuid::now_v7()});
    request(&state, &student, &path, Some(input), 200).await;
    let next_key = json!({"idempotency_key":Uuid::now_v7()});
    let last = request(&state, &student, &issue, Some(next_key), 200).await;
    assert_eq!(last["status"], "completed");
    sqlx::query(
        "UPDATE class_tasks SET ended_at=clock_timestamp(),ended_by=teacher_id,end_reason='teacher'
        WHERE id=(SELECT task_id FROM class_works WHERE id=$1)",
    )
    .bind(work)
    .execute(&pool)
    .await
    .unwrap();
    request(&state, &student, &issue, Some(key), 409).await;
    let end = request(&state, &student, &next, None, 200).await;
    assert_eq!(end["work"]["status"], "ended");
    assert_eq!(end["work"]["blocked"], false);
    assert_eq!(end["work"]["can_remedy"], false);
    assert_eq!(end["work"]["progress"]["answered"], 2);
    assert!(end["question"].is_null());
}

#[sqlx::test]
async fn lost_pending_remedy_does_not_block_another_goal(pool: PgPool) {
    let (state, student, work) = fixture(&pool, 3).await;
    let prefix = format!("/api/v1/me/class-tasks/{work}");
    let issue = format!("{prefix}/remedies/next");
    for _ in 0..3 {
        let turn = request(&state, &student, &format!("{prefix}/next"), None, 200).await;
        request(&state,&student,&format!("{prefix}/answers"),Some(json!({"question_id":turn["question"]["id"],"answer":"wrong","idempotency_key":Uuid::now_v7()})),200).await;
    }
    sqlx::query(
        "UPDATE class_answers SET accepted_at=accepted_at-interval '11 minutes' WHERE work_id=$1",
    )
    .bind(work)
    .execute(&pool)
    .await
    .unwrap();
    let input = || Some(json!({"idempotency_key":Uuid::now_v7()}));
    let first = request(&state, &student, &issue, input(), 200).await;
    let id: Uuid = serde_json::from_value(first["remedy_id"].clone()).unwrap();
    // Simulate the loss of the sole source for this goal while other goals keep their grants.
    sqlx::query("UPDATE class_goals SET sources=ARRAY[gen_random_uuid()] WHERE id=(SELECT a.goal_id FROM class_remedies r JOIN class_answers a ON r.answer_id=a.id WHERE r.id=$1)").bind(id).execute(&pool).await.unwrap();
    let next = request(&state, &student, &issue, input(), 200).await;
    assert_eq!(next["status"], "ready");
    assert_ne!(next["remedy_id"], first["remedy_id"]);
    assert_ne!(
        next["question"]["definition"],
        first["question"]["definition"]
    );
}

#[sqlx::test]
async fn skill_custom_class_uses_platform_meanings(pool: PgPool) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    for (i, (word, zh)) in [("moon", "月亮"), ("torch", "火把"), ("chair", "椅子")]
        .iter()
        .enumerate()
    {
        let id = crate::wordlists_support::next::published_entry(&pool, word, &[zh]).await;
        sqlx::query(
            "INSERT INTO wordlist_items(wordlist_id,item_id,entry_id,position) VALUES($1,$2,$2,$3)",
        )
        .bind(list)
        .bind(id)
        .bind(1 + i as i32)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut draft = json!({"mode":"confirm","target_type":"classes","member_ids":[],"class_ids":[class],"name":"数字辨认","kind":"longterm","question_type":"configured","question_types":["single_choice"],"wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":null});
    let preview = request(
        &state,
        &teacher,
        "/api/v1/teacher/tasks/preview",
        Some(draft.clone()),
        200,
    )
    .await;
    assert_eq!(preview["max_questions"], 1, "{preview}");
    draft.as_object_mut().unwrap().remove("mode");
    draft["fingerprint"] = preview["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    draft["confirm_partial"] = json!(false);
    draft["confirmed_private_class_ids"] = json!([]);
    let task = request(&state, &teacher, "/api/v1/teacher/tasks", Some(draft), 201).await;
    let task: Uuid = serde_json::from_value(task["id"].clone()).unwrap();
    let work: Uuid = sqlx::query_scalar("SELECT id FROM class_works WHERE task_id=$1")
        .bind(task)
        .fetch_one(&pool)
        .await
        .unwrap();
    let prefix = format!("/api/v1/me/class-tasks/{work}");
    let turn = request(&state, &student, &format!("{prefix}/next"), None, 200).await;
    let q = &turn["question"];
    let choice = &q["meaning_choice"];
    assert_eq!(choice["spelling"], "one", "{turn}");
    let opts = choice["options"].as_array().unwrap();
    assert_eq!(opts.len(), 4);
    let correct = opts.iter().find(|o| o["definition"] == "一").unwrap();
    let answer = json!({"question_id":q["id"],"answer":correct["option_id"],"idempotency_key":Uuid::now_v7()});
    let saved = request(
        &state,
        &student,
        &format!("{prefix}/answers"),
        Some(answer),
        200,
    )
    .await;
    assert_eq!(saved["correct"], true, "{saved}");
}
