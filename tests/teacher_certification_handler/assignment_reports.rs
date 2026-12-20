use super::*;

async fn v2(state: &AppState, token: &str, uri: &str, input: Option<Value>) -> (StatusCode, Value) {
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri(uri)
                .method(if input.is_some() { "POST" } else { "GET" })
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-tsz-class-task-types", "v2")
                .header(header::CONTENT_TYPE, "application/json")
                .body(input.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
        .unwrap_or(Value::Null);
    (status, value)
}

async fn read(state: &AppState, token: &str, path: &str) -> Value {
    let (status, body) = v2(state, token, path, None).await;
    assert_eq!(status, 200, "{path} {body}");
    body
}

struct Assignment {
    state: AppState,
    teacher: String,
    student: String,
    task: Uuid,
    class: Uuid,
    wordlist: Uuid,
    learner: Uuid,
    member: Uuid,
    work: Uuid,
}

async fn assigned(pool: &PgPool) -> Assignment {
    let (owner, learner, class, _) = class_task_fixture(pool.clone()).await;
    let external = user(pool).await;
    let wordlist = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlists(id,name,owner_user_id,state,create_key,create_hash) VALUES($1,'课堂数字',$2,'published',$1,'hash')")
        .bind(wordlist).bind(external).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word) VALUES($1,gen_random_uuid(),0,$2)")
        .bind(wordlist).bind(json!({"word":"one","definition":"一"})).execute(pool).await.unwrap();
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    let member: Uuid = sqlx::query_scalar("SELECT id FROM class_members WHERE class_id=$1")
        .bind(class)
        .fetch_one(pool)
        .await
        .unwrap();
    let mut draft = json!({"class_ids":[class],"name":"数字练习","kind":"longterm","question_type":"configured","question_types":["spelling"],"wordlist_ids":[wordlist],"start_date":null,"end_date":null,"daily_count":null});
    let (status, preview) = send(
        &state,
        "POST",
        "/api/v1/teacher/tasks/preview",
        &teacher,
        draft.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    draft["fingerprint"] = preview["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    let (status, published) = send(&state, "POST", "/api/v1/teacher/tasks", &teacher, draft).await;
    assert_eq!(status, 201, "{published}");
    let task = Uuid::parse_str(published["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE class_tasks SET assignment_version=2,target_type='members' WHERE id=$1")
        .bind(task)
        .execute(pool)
        .await
        .unwrap();
    let work: Uuid = sqlx::query_scalar("SELECT id FROM class_works WHERE task_id=$1")
        .bind(task)
        .fetch_one(pool)
        .await
        .unwrap();
    Assignment {
        state,
        teacher,
        student,
        task,
        class,
        wordlist,
        learner,
        member,
        work,
    }
}

#[sqlx::test]
async fn targeted_visibility_requires_the_original_episode_and_compatible_client(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        student,
        task,
        class,
        learner,
        member,
        work,
        ..
    } = assigned(&pool).await;
    let outsider = user(&pool).await;
    let other = state.token_manager.generate(outsider, "student").unwrap();
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES ($1,'A1','BrE')",
    )
    .bind(outsider)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(class).bind(outsider).execute(&pool).await.unwrap();
    let room = format!("/api/v1/me/classes/{class}");
    let list = format!("{room}/tasks");
    let detail = format!("{list}/{task}");
    let assignment = format!("/api/v1/teacher/tasks/{task}");
    let study = format!("/api/v1/teacher/classes/{class}/members/{member}?task_id={task}");
    assert_eq!(
        read(&state, &other, JOINED).await["items"][0]["task_count"],
        0
    );
    assert_eq!(read(&state, &other, &room).await["task_count"], 0);
    assert_eq!(
        read(&state, &other, &format!("{list}?page_size=1&q=%E6%95%B0")).await["total"],
        0
    );
    assert_eq!(v2(&state, &other, &detail, None).await.0, 404);
    assert_eq!(get(state.clone(), &detail, Some(other)).await.0, 404);
    assert_eq!(read(&state, &student, &room).await["task_count"], 1);
    assert_eq!(
        read(&state, &student, &detail).await["work"]["id"],
        json!(work)
    );
    assert_eq!(student_read(&state, &student, &room).await["task_count"], 0);
    assert_eq!(student_read(&state, &student, &list).await["total"], 0);
    assert_eq!(
        student_read(&state, &teacher, "/api/v1/teacher/tasks").await["total"],
        0
    );
    assert_eq!(
        student_read(&state, &teacher, CLASSES).await["items"][0]["task_count"],
        0
    );
    assert_eq!(
        read(&state, &teacher, CLASSES).await["items"][0]["task_count"],
        1
    );
    for (token, path) in [
        (&teacher, &assignment),
        (&teacher, &study),
        (&student, &detail),
        (&student, &format!("/api/v1/me/class-tasks/{work}")),
    ] {
        assert_eq!(
            get(state.clone(), path, Some(token.clone())).await.0,
            409,
            "{path}"
        );
    }
    let board = "/api/v1/me/study-tasks?source=class";
    assert_eq!(
        student_read(&state, &student, board).await["items"],
        json!([])
    );
    assert_eq!(
        read(&state, &student, board).await["items"][0]["id"],
        json!(work)
    );
    assert_eq!(
        send(
            &state,
            "DELETE",
            &format!("{CLASSES}/{class}/members/{member}"),
            &teacher,
            Value::Null
        )
        .await
        .0,
        204
    );
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(class).bind(learner).execute(&pool).await.unwrap();
    assert_eq!(read(&state, &student, &room).await["task_count"], 0);
    assert_eq!(v2(&state, &student, &detail, None).await.0, 404);
    assert_eq!(v2(&state, &teacher, &study, None).await.0, 404);
    let report = read(&state, &teacher, &assignment).await;
    assert_eq!(report["members"], json!([]));
    assert_eq!(report["task"]["report"]["published"], 1);
    assert_eq!(report["task"]["report"]["active"], 0);
}

#[sqlx::test]
async fn assignment_end_is_owner_only_revision_checked_and_idempotent(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        student,
        task,
        work,
        ..
    } = assigned(&pool).await;
    let path = format!("/api/v1/teacher/tasks/{task}");
    let end = format!("{path}/end");
    let revision = read(&state, &teacher, &path).await["task"]["report"]["revision"].clone();
    assert!(revision.is_number());
    let input = json!({"expected_revision":revision,"idempotency_key":Uuid::now_v7()});
    let other = user(&pool).await;
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true)")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    let token = state.token_manager.generate(other, "student").unwrap();
    for (who, expected) in [(&token, 404), (&student, 403)] {
        assert_eq!(v2(&state, who, &end, Some(input.clone())).await.0, expected);
    }
    let stale = json!({"expected_revision":999,"idempotency_key":Uuid::now_v7()});
    assert_eq!(v2(&state, &teacher, &end, Some(stale)).await.0, 409);
    let (status, result) = v2(&state, &teacher, &end, Some(input.clone())).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["status"], "ended");
    assert_eq!(result["report"]["can_end"], false);
    let (status, again) = v2(&state, &teacher, &end, Some(input.clone())).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again, result);
    let mut changed = input;
    changed["expected_revision"] = json!(20);
    assert_eq!(v2(&state, &teacher, &end, Some(changed)).await.0, 409);
    assert_eq!(
        read(&state, &teacher, "/api/v1/teacher/tasks?history=true").await["total"],
        1
    );
    assert_eq!(
        read(&state, &teacher, "/api/v1/teacher/tasks?history=false").await["total"],
        0
    );
    assert_eq!(
        read(&state, &student, &format!("/api/v1/me/class-tasks/{work}")).await["status"],
        "ended"
    );
}

#[sqlx::test]
async fn assignment_permanent_loss_settles_without_changing_the_denominator(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        task,
        wordlist,
        work,
        ..
    } = assigned(&pool).await;
    let path = format!("/api/v1/teacher/tasks/{task}");
    sqlx::query("WITH extra AS (
        INSERT INTO class_goals(id,task_id,profile,unit_key,position,exercise,sources,memberships)
        SELECT gen_random_uuid(),task_id,profile,'first-covered',position+1,exercise,sources,memberships
        FROM class_goals WHERE task_id=$1 RETURNING id,unit_key)
        INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type)
        SELECT gen_random_uuid(),$2,id,unit_key,gen_random_uuid(),'hash',check_in_day(now()),true,'spelling' FROM extra")
        .bind(task).bind(work).execute(&pool).await.unwrap();
    sqlx::query("UPDATE wordlists SET state='withdrawn' WHERE id=$1")
        .bind(wordlist)
        .execute(&pool)
        .await
        .unwrap();
    let data = read(&state, &teacher, &path).await;
    assert_eq!(data["task"]["status"], "partial");
    assert_eq!(data["task"]["report"]["partial"], 1);
    assert_eq!(data["task"]["completed"], 0);
    assert_eq!(data["task"]["started"], 0);
    assert_eq!(data["task"]["average"], 50.0);
    assert_eq!(data["task"]["accuracy"], 100.0);
    assert_eq!(data["members"][0]["report"]["invalid_count"], 1);
    assert_eq!(data["members"][0]["progress"]["total"], 2);
    assert_eq!(data["members"][0]["progress"]["covered"], 1);
    assert_eq!(
        read(&state, &teacher, "/api/v1/teacher/tasks?history=true").await["total"],
        1
    );
}

#[sqlx::test]
async fn assignment_first_answers_distinguish_skips_ungraded_and_missing_days(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        task,
        class,
        member,
        work,
        ..
    } = assigned(&pool).await;
    sqlx::query("UPDATE class_tasks SET kind='daily',daily_count=2,start_date=check_in_day(now())-2,end_date=check_in_day(now()),question_types='[\"spelling\",\"follow_along\"]' WHERE id=$1").bind(task).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_goals(id,task_id,profile,unit_key,position,exercise,sources,memberships)
        SELECT gen_random_uuid(),task_id,profile,'test-'||n,position+n,
         CASE WHEN n<=2 THEN jsonb_set(exercise,'{answer,follow_along}','{}') ELSE exercise END,sources,memberships
        FROM class_goals CROSS JOIN generate_series(1,5) n WHERE task_id=$1").bind(task).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type,graded,skipped)
        SELECT gen_random_uuid(),$1,id,unit_key,gen_random_uuid(),'hash',check_in_day(now())-1,unit_key NOT LIKE 'test-%',
        CASE WHEN unit_key LIKE 'test-%' THEN 'follow_along' ELSE 'spelling' END,unit_key NOT LIKE 'test-%',unit_key='test-2'
        FROM class_goals WHERE task_id=$2 AND (unit_key NOT LIKE 'test-%' OR unit_key IN ('test-1','test-2'))").bind(work).bind(task).execute(&pool).await.unwrap();
    let data = read(&state, &teacher, &format!("/api/v1/teacher/tasks/{task}")).await;
    let report = &data["task"]["report"];
    assert_eq!(report["shortfall"], 1);
    assert_eq!(
        report["by_type"],
        json!([
            {"question_type":"follow_along","total":2,"answered":2,"graded":0,"correct":0,"skipped":1,"ungraded":1},
            {"question_type":"spelling","total":4,"answered":1,"graded":1,"correct":1,"skipped":0,"ungraded":0}
        ])
    );
    assert_eq!(data["task"]["accuracy"], 100.0);
    assert_eq!(data["members"][0]["report"]["today_total"], 2);
    let detail = read(
        &state,
        &teacher,
        &format!("{CLASSES}/{class}/members/{member}?task_id={task}"),
    )
    .await;
    assert_eq!(detail["member"]["report"]["by_type"], report["by_type"]);
    assert_eq!(detail["member"]["progress"]["total"], 6);
}

#[sqlx::test]
async fn assignment_completion_preserves_frozen_first_answers_and_cuts_remediation(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        task,
        class,
        member,
        work,
        ..
    } = assigned(&pool).await;
    let url = format!("/api/v1/teacher/tasks/{task}");
    let end = format!("{url}/end");
    let before = read(&state, &teacher, &url).await;
    assert_eq!(before["task"]["report"]["end_unfinished"], 1);
    sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type,graded)
        SELECT gen_random_uuid(),$1,id,unit_key,gen_random_uuid(),'hash',check_in_day(now()),false,'spelling',true
        FROM class_goals WHERE task_id=$2").bind(work).bind(task).execute(&pool).await.unwrap();
    sqlx::query("UPDATE class_works SET completed_day=check_in_day(now()) WHERE id=$1")
        .bind(work)
        .execute(&pool)
        .await
        .unwrap();
    let stale = json!({"expected_revision":before["task"]["report"]["revision"],"idempotency_key":Uuid::now_v7()});
    assert_eq!(v2(&state, &teacher, &end, Some(stale)).await.0, 409);
    let completed = read(&state, &teacher, &url).await;
    assert_eq!(completed["task"]["status"], "completed");
    let report = &completed["task"]["report"];
    assert_eq!(report["can_end"], true);
    assert_eq!(report["end_unfinished"], 0);
    let close = json!({"expected_revision":report["revision"],"idempotency_key":Uuid::now_v7()});
    let (a, b) = tokio::join!(
        v2(&state, &teacher, &end, Some(close.clone())),
        v2(&state, &teacher, &end, Some(close))
    );
    assert_eq!(a.0, 200, "{}", a.1);
    assert_eq!(a, b);
    assert_eq!(a.1["completed"], 1);
    assert_eq!(a.1["report"]["can_end"], false);
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM class_available_goals WHERE work_id=$1")
            .bind(work)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(
        send(
            &state,
            "DELETE",
            &format!("{CLASSES}/{class}/members/{member}"),
            &teacher,
            Value::Null
        )
        .await
        .0,
        204
    );
    let frozen = read(&state, &teacher, &url).await;
    assert_eq!(frozen["task"]["completed"], 1);
    assert_eq!(frozen["task"]["report"]["active"], 0);
    assert_eq!(frozen["task"]["report"]["by_type"][0]["answered"], 1);
    assert_eq!(frozen["members"], json!([]));
}

#[sqlx::test]
async fn assignment_recoverable_unavailability_pauses_instead_of_settling(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        task,
        wordlist,
        ..
    } = assigned(&pool).await;
    let path = format!("/api/v1/teacher/tasks/{task}");
    let owner: Uuid = sqlx::query_scalar("SELECT owner_user_id FROM wordlists WHERE id=$1")
        .bind(wordlist)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET status='disabled' WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let paused = read(&state, &teacher, &path).await;
    assert_eq!(paused["task"]["status"], "paused");
    assert_eq!(paused["task"]["report"]["blocked_count"], 1);
    assert_eq!(paused["task"]["report"]["partial"], 0);
    assert_eq!(paused["members"][0]["report"]["invalid_count"], 0);
    sqlx::query("UPDATE users SET status='active' WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let active = read(&state, &teacher, &path).await;
    assert_eq!(active["task"]["status"], "ready");
    assert_eq!(active["task"]["report"]["blocked_count"], 0);
}

#[sqlx::test]
async fn assignment_skipped_remediation_closes_after_seven_full_days(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        task,
        work,
        ..
    } = assigned(&pool).await;
    sqlx::query("UPDATE class_goals SET exercise=jsonb_set(exercise,'{answer,follow_along}','{}') WHERE task_id=$1")
        .bind(task).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type,graded,skipped)
        SELECT gen_random_uuid(),$1,id,unit_key,gen_random_uuid(),'hash',check_in_day(now())-7,false,'follow_along',false,true
        FROM class_goals WHERE task_id=$2").bind(work).bind(task).execute(&pool).await.unwrap();
    let path = format!("/api/v1/teacher/tasks/{task}");
    for (days, can_end) in [(7, true), (8, false)] {
        sqlx::query(
            "UPDATE class_works SET completed_day=check_in_day(now())-$2::integer WHERE id=$1",
        )
        .bind(work)
        .bind(days)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            read(&state, &teacher, &path).await["task"]["report"]["can_end"],
            can_end
        );
    }
}

#[sqlx::test]
async fn assignment_report_migration_preserves_legacy_coverage_and_refuses_v2(pool: PgPool) {
    const DOWN: &str = include_str!("../../migrations/20261220110002_assignment_reports.down.sql");
    const UP: &str = include_str!("../../migrations/20261220110002_assignment_reports.up.sql");
    let Assignment { task, work, .. } = assigned(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let error = sqlx::raw_sql(DOWN).execute(&mut *tx).await.unwrap_err();
    assert!(error.to_string().contains("v2 assignment settlements"));
    tx.rollback().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE class_tasks SET assignment_version=1,target_type='classes' WHERE id=$1")
        .bind(task)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261220110004_class_dictation_check_ins.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/20261220110003_class_skill_practice.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    for sql in [DOWN, UP] {
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM class_available_goals WHERE work_id=$1"
            )
            .bind(work)
            .fetch_one(&mut *tx)
            .await
            .unwrap(),
            1
        );
    }
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn assignment_report_uses_the_profile_at_publication(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        learner,
        member,
        class,
        task,
        ..
    } = assigned(&pool).await;
    sqlx::query(
        "UPDATE student_profiles SET cefr_level='B1',english_variant='AmE' WHERE user_id=$1",
    )
    .bind(learner)
    .execute(&pool)
    .await
    .unwrap();
    let task_detail = read(&state, &teacher, &format!("/api/v1/teacher/tasks/{task}")).await;
    let study = read(
        &state,
        &teacher,
        &format!("{CLASSES}/{class}/members/{member}?task_id={task}"),
    )
    .await;
    for member in [&task_detail["members"][0], &study["member"]] {
        assert_eq!(member["cefr_level"], "A1");
        assert_eq!(member["english_variant"], "BrE");
    }
    let current = read(&state, &teacher, &format!("{CLASSES}/{class}/members")).await;
    assert_eq!(current["items"][0]["cefr_level"], "B1");
}

#[sqlx::test]
async fn assignment_end_removes_daily_obligations_from_learner_board(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        student,
        task,
        work,
        ..
    } = assigned(&pool).await;
    sqlx::query("UPDATE class_tasks SET kind='daily',daily_count=1,start_date=check_in_day(now()),end_date=check_in_day(now())+2 WHERE id=$1")
        .bind(task).execute(&pool).await.unwrap();
    sqlx::query("SELECT check_in_class($1,check_in_day(now()))")
        .bind(work)
        .execute(&pool)
        .await
        .unwrap();
    let board = "/api/v1/me/study-overview";
    assert_eq!(read(&state, &student, board).await["today"]["total"], 1);
    assert_eq!(
        student_read(&state, &student, board).await["today"]["total"],
        0
    );
    let path = format!("/api/v1/teacher/tasks/{task}");
    let revision = read(&state, &teacher, &path).await["task"]["report"]["revision"].clone();
    let close = json!({"expected_revision":revision,"idempotency_key":Uuid::now_v7()});
    assert_eq!(
        v2(&state, &teacher, &format!("{path}/end"), Some(close))
            .await
            .0,
        200
    );
    let board = read(&state, &student, board).await;
    assert_eq!(board["today"]["total"], 0);
    assert!(board["featured"].is_null());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM check_in_slots WHERE source='class' AND task_id=$1"
        )
        .bind(work)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
}

#[sqlx::test]
async fn assignment_ending_other_students_does_not_reopen_partial_settlements(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        student,
        task,
        class,
        member,
        wordlist,
        ..
    } = assigned(&pool).await;
    let other = user(&pool).await;
    let other_work = Uuid::now_v7();
    let other_list = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlists(id,name,owner_user_id,state,create_key,create_hash) SELECT $2,'另一份',owner_user_id,'published',$2,'hash' FROM wordlists WHERE id=$1")
        .bind(wordlist).bind(other_list).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_sources(task_id,wordlist_id,position,revision,public_generation,content_hash,platform_entry_ids,item_count,custom_count,grant_generation)
        SELECT task_id,$2,position+1,revision,public_generation,content_hash,platform_entry_ids,item_count,custom_count,grant_generation FROM class_sources WHERE task_id=$1")
        .bind(task).bind(other_list).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_goals(id,task_id,profile,unit_key,position,exercise,sources,memberships)
        SELECT gen_random_uuid(),task_id,'B1/AmE',unit_key,position,exercise,ARRAY[$2::uuid],memberships FROM class_goals WHERE task_id=$1")
        .bind(task).bind(other_list).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_works(id,task_id,student_id,profile) VALUES($1,$2,$3,'B1/AmE')")
        .bind(other_work)
        .bind(task)
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("WITH m AS(INSERT INTO class_members(id,class_id,student_id,status,joined_at)
        VALUES(gen_random_uuid(),$1,$2,'approved',now()) RETURNING id)
        INSERT INTO class_recipients(task_id,class_id,student_id,work_id,member_id) SELECT $3,$1,$2,$4,id FROM m")
        .bind(class).bind(other).bind(task).bind(other_work).execute(&pool).await.unwrap();
    sqlx::query("UPDATE wordlists SET state='withdrawn' WHERE id=$1")
        .bind(wordlist)
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("/api/v1/teacher/tasks/{task}");
    let detail = read(&state, &teacher, &path).await;
    let report = &detail["task"]["report"];
    assert_eq!(report["partial"], 1);
    assert_eq!(report["end_unfinished"], 1);
    let close = json!({"expected_revision":report["revision"],"idempotency_key":Uuid::now_v7()});
    assert_eq!(
        v2(&state, &teacher, &format!("{path}/end"), Some(close))
            .await
            .0,
        200
    );
    let study = read(
        &state,
        &teacher,
        &format!("{CLASSES}/{class}/members/{member}?task_id={task}"),
    )
    .await;
    assert_eq!(study["member"]["report"]["status"], "partial");
    assert_eq!(study["member"]["report"]["invalid_count"], 1);
    let task = read(
        &state,
        &student,
        &format!("/api/v1/me/classes/{class}/tasks/{task}"),
    )
    .await;
    assert_eq!(task["work"]["status"], "partial");
}

#[sqlx::test]
async fn class_dictation_check_ins_follow_material_and_asset_availability(pool: PgPool) {
    let Assignment {
        task,
        work,
        learner,
        ..
    } = assigned(&pool).await;
    let entry = crate::wordlists_support::next::entry(&pool, "apple").await;
    let (publication,actor):(Uuid,Uuid)=sqlx::query_as("SELECT id,published_by_admin_id FROM lexicon_next.publications WHERE entry_id=$1 ORDER BY lifecycle_revision DESC LIMIT 1")
        .bind(entry).fetch_one(&pool).await.unwrap();
    let asset = Uuid::now_v7();
    let sentence = Uuid::now_v7();
    sqlx::query("INSERT INTO lexicon.audio_assets(id,object_key,source_key,content_type,size_bytes,locale,gender,original_name,created_by_admin_id)
        VALUES($1,$2,$2,'audio/mpeg',3,'en-GB','female','fixture.mp3',$3)")
        .bind(asset).bind(format!("fixtures/learning/{asset}.mp3")).bind(actor).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO lexicon_next.publication_audio_references(publication_id,asset_id,resource_id) VALUES($1,$2,$3)")
        .bind(publication).bind(asset).bind(sentence).execute(&pool).await.unwrap();
    let material:Uuid=sqlx::query_scalar("INSERT INTO learning_dictation_materials(publication_id,sense_id,sentence_id,accent,min_level,sentence,answer,asset_id)
        VALUES($1,gen_random_uuid(),$2,'uk','A1','I ate an apple.','apple',$3) RETURNING id")
        .bind(publication).bind(sentence).bind(asset).fetch_one(&pool).await.unwrap();
    sqlx::query("UPDATE class_tasks SET kind='daily',daily_count=1,start_date=check_in_day(now())-1,end_date=check_in_day(now())+2,question_types='[\"dictation\"]' WHERE id=$1")
        .bind(task).execute(&pool).await.unwrap();
    sqlx::query("UPDATE class_goals SET exercise=jsonb_set(exercise,'{answer,dictation}',$2) WHERE task_id=$1")
        .bind(task).bind(json!({"material_id":material,"asset_id":asset,"sentence_id":sentence,"accent":"uk"})).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO check_in_slots VALUES($1,'class',$2,check_in_day(now())-1,check_in_day(now()),'昨天',1,1)")
        .bind(learner).bind(work).execute(&pool).await.unwrap();
    sqlx::query("SELECT check_in_class($1,check_in_day(now()))")
        .bind(work)
        .execute(&pool)
        .await
        .unwrap();
    let schedule = || {
        sqlx::query_as::<_,(i64,i64,i64)>(
        "SELECT (SELECT count(*) FROM class_available_goals WHERE work_id=$1),
            count(*) FILTER(WHERE starts_on=check_in_day(now()) AND ends_before=check_in_day(now())+3 AND total=1),
            count(*) FILTER(WHERE ends_before=check_in_day(now()) AND answered=1)
         FROM check_in_slots WHERE source='class' AND task_id=$1")
         .bind(work).fetch_one(&pool)
    };
    assert_eq!(schedule().await.unwrap(), (1, 1, 1));

    // A stale pre-migration schedule is repaired at upgrade. Neither rolling
    // back the listeners nor repairing the mutable tail erases yesterday.
    sqlx::raw_sql(include_str!(
        "../../migrations/20261220110004_class_dictation_check_ins.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE learning_dictation_materials SET enabled=false WHERE id=$1")
        .bind(material)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(schedule().await.unwrap(), (0, 1, 1));
    sqlx::raw_sql(include_str!(
        "../../migrations/20261220110004_class_dictation_check_ins.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(schedule().await.unwrap(), (0, 0, 1));
    for (sql, id, expected) in [
        (
            "UPDATE learning_dictation_materials SET enabled=true WHERE id=$1",
            material,
            1,
        ),
        (
            "UPDATE learning_dictation_materials SET enabled=false WHERE id=$1",
            material,
            0,
        ),
        (
            "UPDATE learning_dictation_materials SET enabled=true WHERE id=$1",
            material,
            1,
        ),
        (
            "UPDATE lexicon.audio_assets SET reclamation_started_at=now() WHERE id=$1",
            asset,
            0,
        ),
        (
            "UPDATE lexicon.audio_assets SET reclamation_started_at=NULL WHERE id=$1",
            asset,
            1,
        ),
        (
            "DELETE FROM lexicon_next.publication_audio_references WHERE asset_id=$1",
            asset,
            0,
        ),
    ] {
        sqlx::query(sql).bind(id).execute(&pool).await.unwrap();
        assert_eq!(schedule().await.unwrap(), (expected, expected, 1), "{sql}");
    }
}

#[sqlx::test]
async fn assignment_replaced_distractor_is_permanent_for_both_choice_types(pool: PgPool) {
    let Assignment { task, work, .. } = assigned(&pool).await;
    let entry = crate::wordlists_support::next::entry(&pool, "pear").await;
    let publication:Uuid=sqlx::query_scalar("SELECT id FROM lexicon_next.publications WHERE entry_id=$1 ORDER BY lifecycle_revision DESC LIMIT 1")
        .bind(entry).fetch_one(&pool).await.unwrap();
    let source = json!({"entry_id":entry,"publication_id":publication});
    let choices = [
        json!({"multi_select":{"options":[{"source":source}]}}),
        json!({"choice":{"content":{"options":[{"candidate":{"source":source}}]}}}),
    ];
    for replaced in [false, true] {
        if replaced {
            crate::wordlists_support::next::republish(&pool, entry, |draft| {
                draft["senses"][0]["definitions"][0]["text"] = json!("修订后的干扰词");
            })
            .await;
        }
        for snapshot in &choices {
            sqlx::query("UPDATE class_goals SET exercise=jsonb_set(exercise,'{answer}',$2) WHERE task_id=$1")
                .bind(task).bind(snapshot).execute(&pool).await.unwrap();
            let partial: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM class_partial_works WHERE work_id=$1)",
            )
            .bind(work)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(partial, replaced, "{snapshot}");
        }
    }
}

async fn wait_for_list(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, table: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_locks WHERE relation=$1::text::regclass
                     AND NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
            )
            .bind(table)
            .fetch_one(&mut **tx)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("task list must reach the blocked query");
}

#[sqlx::test]
async fn unfiltered_teacher_list_keeps_one_snapshot_during_submission(pool: PgPool) {
    let Assignment {
        state,
        teacher,
        task,
        work,
        ..
    } = assigned(&pool).await;
    let mut submission = pool.begin().await.unwrap();
    // Hold the list between reading coverage and collecting per-type evidence.
    sqlx::query("LOCK TABLE class_task_exclusions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *submission)
        .await
        .unwrap();
    let request = || read(&state, &teacher, "/api/v1/teacher/tasks");
    let publish_answer = async {
        wait_for_list(&mut submission, "class_task_exclusions").await;
        sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type)
            SELECT gen_random_uuid(),$1,id,unit_key,gen_random_uuid(),'hash',check_in_day(now()),true,'spelling'
            FROM class_goals WHERE task_id=$2")
            .bind(work).bind(task).execute(&mut *submission).await.unwrap();
        sqlx::query("UPDATE class_works SET completed_day=check_in_day(now()) WHERE id=$1")
            .bind(work)
            .execute(&mut *submission)
            .await
            .unwrap();
        submission.commit().await.unwrap();
    };
    let (before, ()) = tokio::join!(request(), publish_answer);
    let after = request().await;
    let expected_id = task.to_string();
    for (page, answered) in [(before, 0), (after, 1)] {
        let item = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == expected_id)
            .unwrap();
        assert_eq!(item["completed"], answered, "{item}");
        assert_eq!(item["report"]["by_type"][0]["answered"], answered, "{item}");
    }
}

#[sqlx::test]
async fn unfiltered_student_list_keeps_count_and_page_together(pool: PgPool) {
    let Assignment {
        state,
        student,
        task,
        work,
        class,
        member,
        learner,
        ..
    } = assigned(&pool).await;
    let profile: String =
        sqlx::query_scalar("DELETE FROM class_works WHERE id=$1 RETURNING profile")
            .bind(work)
            .fetch_one(&pool)
            .await
            .unwrap();
    let mut publish = pool.begin().await.unwrap();
    // Publish a new recipient between the count and the work projection.
    sqlx::query("LOCK TABLE class_remedies IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *publish)
        .await
        .unwrap();
    sqlx::query("INSERT INTO class_works(id,task_id,student_id,profile) VALUES($1,$2,$3,$4)")
        .bind(work)
        .bind(task)
        .bind(learner)
        .bind(profile)
        .execute(&mut *publish)
        .await
        .unwrap();
    sqlx::query("INSERT INTO class_recipients(task_id,class_id,student_id,work_id,member_id) VALUES($1,$2,$3,$4,$5)")
        .bind(task).bind(class).bind(learner).bind(work).bind(member).execute(&mut *publish).await.unwrap();
    let request = || read(&state, &student, "/api/v1/me/class-tasks");
    let release = async {
        wait_for_list(&mut publish, "class_remedies").await;
        publish.commit().await.unwrap();
    };
    let (before, ()) = tokio::join!(request(), release);
    let after = request().await;
    assert_eq!(before["total"].as_i64().unwrap() + 1, after["total"]);
    let id = work.to_string();
    for (page, visible) in [(before, false), (after, true)] {
        let items = page["items"].as_array().unwrap();
        assert_eq!(page["total"], items.len(), "{page}");
        assert_eq!(items.iter().any(|item| item["id"] == id), visible, "{page}");
    }
}
