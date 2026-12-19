use super::*;

async fn post(state: &AppState, teacher: &str, path: &str, data: &Value) -> (u16, Value) {
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/teacher/tasks{path}"))
                .header(header::AUTHORIZATION, format!("Bearer {teacher}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-tsz-class-task-types", "v2")
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn draft(class: Uuid, list: Uuid) -> Value {
    json!({"mode":"confirm","name":"Unit 3","kind":"longterm","target_type":"classes","class_ids":[class],"member_ids":[],
        "wordlist_ids":[list],"question_type":"configured","question_types":["spelling"],"daily_count":null,"start_date":null,"end_date":null})
}

fn confirm(mut data: Value, preview: &Value) -> Value {
    data.as_object_mut().unwrap().remove("mode");
    data["fingerprint"] = preview["fingerprint"].clone();
    data["idempotency_key"] = json!(Uuid::now_v7());
    data["confirm_partial"] = json!(false);
    data["confirmed_private_class_ids"] = json!([]);
    data
}

async fn join(pool: &PgPool, class: Uuid, student: Uuid) -> Uuid {
    sqlx::query_scalar("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now()) RETURNING id")
    .bind(class).bind(student).fetch_one(pool).await.unwrap()
}

#[sqlx::test]
async fn assignment_only_distributes_eligible_members(pool: PgPool) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let other = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO teacher_classes(id,name,code,teacher_id) VALUES($1,'二班','CODE09',$2)",
    )
    .bind(other)
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    join(&pool, other, learner).await;
    for i in 0..29 {
        let person = user(&pool).await;
        if i < 27 {
            sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'B1','AmE')").bind(person).execute(&pool).await.unwrap();
        }
        join(&pool, class, person).await;
    }
    let mut data = draft(class, list);
    data["class_ids"] = json!([class, other]);
    let (status, p) = post(&state, &teacher, "/preview", &data).await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["selected_count"], 30);
    assert_eq!(p["participating"], 28);
    assert_eq!(p["excluded"], 2);
    assert_eq!(p["groups"].as_array().unwrap().len(), 2);
    let (_,page)=post(&state,&teacher,"/preview/members",&json!({"draft":data,"preview_revision":p["preview_revision"],"page":1,"page_size":8,"excluded_only":true})).await;
    assert_eq!(page["total"], 2, "{page}");
    let mut publish = confirm(data, &p);
    assert_eq!(post(&state, &teacher, "", &publish).await.0, 422);
    publish["confirm_partial"] = json!(true);
    let (status, task) = post(&state, &teacher, "", &publish).await;
    assert_eq!(status, 201, "{task}");
    assert_eq!(
        post(&state, &teacher, "", &publish).await.1["id"],
        task["id"]
    );
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM class_works),(SELECT count(*) FROM class_recipients),(SELECT count(*) FROM class_task_exclusions)").fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (28, 29, 2));
}

#[sqlx::test]
async fn assignment_targets_and_minima_are_checked_on_the_server(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let member: Uuid = sqlx::query_scalar("SELECT id FROM class_members WHERE class_id=$1")
        .bind(class)
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut data = draft(class, list);
    data["target_type"] = json!("members");
    data["member_ids"] = json!([member]);
    assert_eq!(post(&state, &teacher, "/preview", &data).await.0, 422);
    data["class_ids"] = json!([]);
    data["minimum_counts"] = json!({"spelling":2});
    let (status, p) = post(&state, &teacher, "/preview", &data).await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["can_publish"], false);
    assert_eq!(p["groups"][0]["gaps"][0]["actual"], 1);
    assert!(p["fingerprint"].is_null());
    data["minimum_counts"] = json!({"spelling":1});
    let (_, p) = post(&state, &teacher, "/preview", &data).await;
    let publish = confirm(data.clone(), &p);
    sqlx::query("UPDATE student_profiles SET cefr_level='A2'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(post(&state, &teacher, "", &publish).await.0, 409);
    data["member_ids"] = json!([Uuid::now_v7()]);
    assert_eq!(post(&state, &teacher, "/preview", &data).await.0, 404);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_tasks")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
async fn assignment_estimate_never_authorizes_publication(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    // Distinct Chinese clues: the structured spelling filter removes ambiguous numbered glosses.
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word) SELECT $1,gen_random_uuid(),n,jsonb_build_object('word','word'||n,'definition',chr(21000+n)||chr(22000+n)) FROM generate_series(1,233) n").bind(list).execute(&pool).await.unwrap();
    let mut data = draft(class, list);
    data["kind"] = json!("daily");
    data["daily_count"] = json!(100);
    assert_eq!(post(&state, &teacher, "/preview", &data).await.0, 422);
    data["mode"] = json!("estimate");
    data["name"] = json!("");
    let (status, p) = post(&state, &teacher, "/preview", &data).await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["max_learning_days"], 3);
    assert!(p["fingerprint"].is_null());
    data["name"] = json!("Unit 3");
    data["mode"] = json!("confirm");
    data["start_date"] = json!("2099-04-18");
    data["end_date"] = json!("2099-04-19");
    let (_, p) = post(&state, &teacher, "/preview", &data).await;
    assert_eq!(p["insufficient_days"], true);
    data["end_date"] = json!("2099-04-20");
    let (_, p) = post(&state, &teacher, "/preview", &data).await;
    assert_eq!(p["can_publish"], true, "{p}");
    assert_eq!(p["max_questions"], 234);
}

#[sqlx::test]
async fn assignment_private_grants_must_match_the_confirmed_scope(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    sqlx::query("UPDATE wordlists SET state='draft' WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let data = draft(class, list);
    let (status, p) = post(&state, &teacher, "/preview", &data).await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["required_private_class_ids"], json!([class]));
    let mut payload = confirm(data.clone(), &p);
    assert_eq!(post(&state, &teacher, "", &payload).await.0, 422);
    payload["confirmed_private_class_ids"] = json!([class, Uuid::now_v7()]);
    assert_eq!(post(&state, &teacher, "", &payload).await.0, 422);
    payload["confirmed_private_class_ids"] = json!([class]);
    join(&pool, class, user(&pool).await).await;
    assert_eq!(post(&state, &teacher, "", &payload).await.0, 409);
    let (_, fresh) = post(&state, &teacher, "/preview", &data).await;
    payload["confirm_partial"] = json!(true);
    payload["fingerprint"] = fresh["fingerprint"].clone();
    let (a, b) = tokio::join!(
        post(&state, &teacher, "", &payload),
        post(&state, &teacher, "", &payload)
    );
    assert_eq!((a.0, b.0), (201, 201), "{a:?} {b:?}");
    assert_eq!(a.1["id"], b.1["id"]);
    payload["name"] = json!("另一份任务");
    let (status, conflict) = post(&state, &teacher, "", &payload).await;
    assert_eq!(status, 409);
    assert_eq!(conflict["code"], "idempotency_conflict");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_works")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn assignment_legacy_partial_does_not_create_empty_work(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    join(&pool, class, user(&pool).await).await;
    let mut data = json!({"name":"旧版","class_ids":[class],"wordlist_ids":[list],"kind":"longterm","question_type":"spelling","daily_count":null,"start_date":null,"end_date":null});
    let (_, p) = send(
        &state,
        "POST",
        "/api/v1/teacher/tasks/preview",
        &teacher,
        data.clone(),
    )
    .await;
    assert_eq!(p["excluded"], 1);
    data["fingerprint"] = p["fingerprint"].clone();
    data["idempotency_key"] = json!(Uuid::now_v7());
    let (status, task) = send(&state, "POST", "/api/v1/teacher/tasks", &teacher, data).await;
    assert_eq!(status, 201, "{task}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_works")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn assignment_rechecks_settings_after_waiting_for_content(pool: PgPool) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(owner, "student").unwrap();
    let data = draft(class, list);
    let (_, preview) = post(&state, &token, "/preview", &data).await;
    let input = confirm(data, &preview);
    let mut editing = pool.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM wordlists WHERE id=$1 FOR UPDATE")
            .bind(list)
            .fetch_one(&mut *editing)
            .await
            .unwrap();
    let writer = tokio::spawn(async move { post(&state, &token, "", &input).await });
    tokio::time::timeout(std::time::Duration::from_secs(5),async{
        loop {
            if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))")
                .bind(pid).fetch_one(&pool).await.unwrap(){break;}
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE NOWAIT")
        .bind(learner)
        .execute(&mut *editing)
        .await
        .unwrap();
    sqlx::query("UPDATE student_profiles SET english_variant='AmE' WHERE user_id=$1")
        .bind(learner)
        .execute(&mut *editing)
        .await
        .unwrap();
    editing.commit().await.unwrap();
    let (status, body) = writer.await.unwrap();
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "revision_conflict");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_tasks")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test]
async fn assignment_uses_current_wordlist_metadata(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(owner, "student").unwrap();
    let data = draft(class, list);
    let (_, old) = post(&state, &token, "/preview", &data).await;
    sqlx::query("UPDATE wordlists SET name='更新词表',state='draft' WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let (_, now) = post(&state, &token, "/preview", &data).await;
    assert_ne!(old["preview_revision"], now["preview_revision"]);
    assert_eq!(
        now["sources"],
        json!([{"id":list,"name":"更新词表","author_name":"学生","is_private":true,"item_count":1,"custom_count":1}])
    );
}

#[sqlx::test]
async fn assignment_rollover_after_confirmation_is_a_stale_preview(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    sqlx::raw_sql("CREATE SCHEMA assignment_time; CREATE TABLE assignment_time.instant(at timestamptz NOT NULL);
        INSERT INTO assignment_time.instant VALUES('2026-10-17T19:59:59Z');
        CREATE FUNCTION assignment_time.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE AS 'SELECT at FROM assignment_time.instant';")
        .execute(&pool).await.unwrap();
    let clock = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO assignment_time,public,pg_catalog")
                    .execute(c)
                    .await?;
                Ok(())
            })
        })
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let state = AppState::for_test(clock);
    let token = state.token_manager.generate(owner, "student").unwrap();
    let mut data = draft(class, list);
    data["kind"] = json!("daily");
    data["daily_count"] = json!(1);
    data["start_date"] = json!("2026-10-17");
    data["end_date"] = json!("2026-10-17");
    let (_, p) = post(&state, &token, "/preview", &data).await;
    let original = confirm(data.clone(), &p);
    let (status, created) = post(&state, &token, "", &original).await;
    assert_eq!(status, 201, "{created}");
    sqlx::query("UPDATE assignment_time.instant SET at='2026-10-17T20:00:01Z'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        post(&state, &token, "", &original).await.1["id"],
        created["id"]
    );
    assert_eq!(post(&state, &token, "/preview", &data).await.0, 422);
    let (status, body) = post(&state, &token, "", &confirm(data, &p)).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "revision_conflict");
}
