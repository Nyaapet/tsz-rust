use super::*;

const CLASSES: &str = "/api/v1/teacher/classes";

#[sqlx::test]
async fn name_suggestions_require_teacher_and_default_to_own_classes(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    let owner = user(&pool).await;
    let other = user(&pool).await;
    let student = user(&pool).await;
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true),($2,true)")
        .bind(owner)
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    let owner_token = state.token_manager.generate(owner, "student").unwrap();
    let other_token = state.token_manager.generate(other, "student").unwrap();
    let student_token = state.token_manager.generate(student, "student").unwrap();
    for (token, name, school) in [
        (&owner_token, "Year １ A", "North High"),
        (&owner_token, "Year 1 B", "South High"),
        (&other_token, "Year 1 C", "Ｎｏｒｔｈ High"),
    ] {
        assert_eq!(
            send(
                &state,
                "POST",
                CLASSES,
                token,
                json!({"name":name,"campus_name":school})
            )
            .await
            .0,
            201
        );
    }
    let url = format!("{CLASSES}/name-suggestions?kind=class&q=year1&school_name=NorthHigh");
    assert_eq!(get(state.clone(), &url, None).await.0, 401);
    assert_eq!(get(state.clone(), &url, Some(student_token)).await.0, 403);
    let (status, names) = get(state.clone(), &url, Some(owner_token.clone())).await;
    assert_eq!(status, 200, "{names}");
    assert_eq!(names, json!({"items":["Year １ A"]}));
    let url = format!("{CLASSES}/name-suggestions?kind=school&q=high");
    let (status, names) = get(state.clone(), &url, Some(owner_token.clone())).await;
    assert_eq!(status, 200, "{names}");
    assert_eq!(names, json!({"items":["North High", "South High"]}));
    state.class_name_suggestions_shared = true;
    for (query, expected) in [
        ("kind=school&q=high", json!(["North High", "South High"])),
        (
            "kind=class&q=year1&school_name=NorthHigh",
            json!(["Year １ A", "Year 1 C"]),
        ),
        (
            "kind=class&q=year1&school_name=SouthHigh",
            json!(["Year 1 B"]),
        ),
        (
            "kind=class&q=year1&school_name=Unknown",
            json!(["Year １ A", "Year 1 B"]),
        ),
        ("kind=class&q=year1", json!(["Year １ A", "Year 1 B"])),
    ] {
        let (status, names) = get(
            state.clone(),
            &format!("{CLASSES}/name-suggestions?{query}"),
            Some(owner_token.clone()),
        )
        .await;
        assert_eq!(status, 200, "{query}: {names}");
        assert_eq!(names, json!({"items":expected}), "{query}");
    }
    let (status, _) = get(
        state,
        &format!("{CLASSES}/name-suggestions?kind=school&q=x"),
        Some(owner_token),
    )
    .await;
    assert_eq!(status, 422);
}

#[sqlx::test]
async fn campus_text_belongs_to_one_class(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let owner = user(&pool).await;
    let other = user(&pool).await;
    let student = user(&pool).await;
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true),($2,true)")
        .bind(owner)
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let colleague = state.token_manager.generate(other, "student").unwrap();
    let learner = state.token_manager.generate(student, "student").unwrap();

    let (status, class) = send(
        &state,
        "POST",
        CLASSES,
        &teacher,
        json!({"name":" A1 ", "campus_name":" North 校区 "}),
    )
    .await;
    assert_eq!(status, 201, "{class}");
    assert_eq!(class["name"], "A1");
    assert_eq!(class["campus_name"], "North 校区");
    assert!(class.get("campus_id").is_none());
    let code = class["code"].as_str().unwrap();
    let detail = format!("{CLASSES}/{}", class["id"].as_str().unwrap());
    let lookup = format!("/api/v1/me/classes/lookup?code={code}");
    let (status, same_name) = send(
        &state,
        "POST",
        CLASSES,
        &teacher,
        json!({"name":"A2", "campus_name":"North 校区"}),
    )
    .await;
    assert_eq!(status, 201, "{same_name}");
    assert_eq!(same_name["campus_name"], "North 校区");

    for input in [
        json!({"name":"A3"}),
        json!({"name":"A4", "campus_name":"   "}),
    ] {
        let (status, empty) = send(&state, "POST", CLASSES, &teacher, input).await;
        assert_eq!(status, 201, "{empty}");
        assert_eq!(empty.get("campus_name"), Some(&Value::Null));
    }

    for (token, status) in [(&colleague, 404), (&learner, 403)] {
        assert_eq!(
            send(
                &state,
                "PATCH",
                &detail,
                token,
                json!({"campus_name":"南校区"})
            )
            .await
            .0,
            status
        );
    }
    assert_eq!(
        send(
            &state,
            "PATCH",
            &detail,
            &teacher,
            json!({"campus_name":"界".repeat(51)})
        )
        .await
        .0,
        422
    );
    assert_eq!(
        send(&state, "PATCH", &detail, &teacher, json!({})).await.0,
        422
    );
    assert_eq!(
        get(state.clone(), &lookup, Some(learner.clone())).await.1["campus_name"],
        "North 校区"
    );

    let (status, edited) = send(
        &state,
        "PATCH",
        &detail,
        &teacher,
        json!({"campus_name":" South 校区 "}),
    )
    .await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["campus_name"], "South 校区");
    assert_eq!(edited["code"], code);
    for (query, total) in [("SOUTH", 1), ("north", 1), ("%25", 0), (code, 1)] {
        assert_eq!(
            get(
                state.clone(),
                &format!("{CLASSES}?q={query}"),
                Some(teacher.clone())
            )
            .await
            .1["total"],
            total
        );
    }
    assert_eq!(
        get(state.clone(), &lookup, Some(learner.clone())).await.1["campus_name"],
        "South 校区"
    );

    assert_eq!(
        send(
            &state,
            "PATCH",
            &detail,
            &teacher,
            json!({"campus_name":null})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        get(state.clone(), &detail, Some(teacher.clone()))
            .await
            .1
            .get("campus_name"),
        Some(&Value::Null)
    );
    assert_eq!(
        get(state.clone(), &lookup, Some(learner))
            .await
            .1
            .get("campus_name"),
        Some(&Value::Null)
    );
    assert_eq!(
        get(
            state.clone(),
            "/api/v1/teacher/campuses",
            Some(teacher.clone())
        )
        .await
        .0,
        404
    );
    sqlx::query("UPDATE teacher_profiles SET verified=false WHERE user_id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        send(
            &state,
            "PATCH",
            &detail,
            &teacher,
            json!({"campus_name":"北校区"})
        )
        .await
        .0,
        403
    );
}

#[sqlx::test]
async fn campus_migration_preserves_disabled_names_and_members(pool: PgPool) {
    use sqlx::Acquire as _;

    const UP: &str = include_str!("../../migrations/20261214040000_class_campus_name.up.sql");
    const DOWN: &str = include_str!("../../migrations/20261214040000_class_campus_name.down.sql");

    let owner = user(&pool).await;
    let student = user(&pool).await;
    let class = Uuid::now_v7();
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(DOWN).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO campuses(id,name,enabled) VALUES ($1,'已停用校区',false)")
        .bind(class)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO teacher_classes(id,teacher_id,campus_id,name,code) VALUES ($1,$2,$1,'旧班','ABC123')")
        .bind(class)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(class)
        .bind(student)
        .execute(&mut *tx)
        .await
        .unwrap();

    for _ in 0..2 {
        sqlx::raw_sql(UP).execute(&mut *tx).await.unwrap();
        let data: (Uuid, String, String, i64) = sqlx::query_as(
            "SELECT id, code, campus_name, member_count FROM teacher_class_counts WHERE id=$1",
        )
        .bind(class)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(data, (class, "ABC123".into(), "已停用校区".into(), 1));
        sqlx::raw_sql(DOWN).execute(&mut *tx).await.unwrap();
    }
    sqlx::raw_sql(UP).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE teacher_classes SET campus_name=NULL WHERE id=$1")
        .bind(class)
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut savepoint = tx.begin().await.unwrap();
    let error = sqlx::raw_sql(DOWN)
        .execute(&mut *savepoint)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("after teachers have saved them"));
    savepoint.rollback().await.unwrap();
    let preserved: (Option<String>, i64) =
        sqlx::query_as("SELECT campus_name, member_count FROM teacher_class_counts WHERE id=$1")
            .bind(class)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(preserved, (None, 1));
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn teaching_lifecycle(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let owner = user(&pool).await;
    let student = user(&pool).await;
    let second = user(&pool).await;
    for id in [owner, second] {
        sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true)")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let peer = state.token_manager.generate(second, "student").unwrap();
    let learner = state.token_manager.generate(student, "student").unwrap();
    sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES ($1,'A1','BrE'),($2,'B2','AmE')").bind(student).bind(second).execute(&pool).await.unwrap();
    let mut classes = Vec::new();
    let mut members = Vec::new();
    let mut codes = Vec::new();
    let apply = "/api/v1/me/classes/applications";
    for name in ["甲班", "乙班"] {
        let (_, class) = send(
            &state,
            "POST",
            CLASSES,
            &teacher,
            json!({"name":name,"campus_name":"教学实验"}),
        )
        .await;
        let id = class["id"].as_str().unwrap();
        let code = class["code"].as_str().unwrap();
        let (status, info) = get(
            state.clone(),
            &format!("/api/v1/me/classes/lookup?code={code}"),
            Some(learner.clone()),
        )
        .await;
        assert_eq!(status, 200, "{info}");
        assert_eq!(info["status"], "none");
        let body = json!({"code":code});
        for _ in 0..2 {
            assert_eq!(
                send(&state, "POST", apply, &learner, body.clone()).await.1["status"],
                "pending"
            );
        }
        let path = format!("{CLASSES}/{id}/applications");
        assert_eq!(get(state.clone(), &path, Some(peer.clone())).await.0, 404);
        let requests = get(state.clone(), &path, Some(teacher.clone())).await.1;
        assert_eq!(requests["total"], 1, "{requests}");
        let request = requests["items"][0]["id"].as_str().unwrap();
        let decision = format!("{path}/{request}");
        let approve = || send(&state, "POST", &decision, &teacher, json!({"approve":true}));
        let (a, b) = tokio::join!(approve(), approve());
        assert_eq!((a.0.as_u16(), b.0.as_u16()), (204, 204), "{a:?} {b:?}");
        assert_eq!(
            send(
                &state,
                "POST",
                &decision,
                &teacher,
                json!({"approve":false})
            )
            .await
            .0,
            409
        );
        let roster = get(
            state.clone(),
            &format!("{CLASSES}/{id}/members?sort=joined"),
            Some(teacher.clone()),
        )
        .await
        .1;
        assert_eq!(roster["total"], 1, "{roster}");
        members.push(roster["items"][0]["id"].as_str().unwrap().to_owned());
        classes.push(id.to_owned());
        codes.push(code.to_owned());
    }
    let mut lists = Vec::new();
    let shared_local_id = Uuid::now_v7();
    for word in [
        "red", "blue", "green", "black", "white", "orange", "yellow", "purple",
    ] {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO wordlists(id,owner_user_id,name,create_key,create_hash) VALUES($1,$2,$3,$1,'hash')").bind(id).bind(owner).bind(word).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,$3,$2,0)").bind(id).bind(json!({"word":word,"definition":"颜色"})).bind(shared_local_id).execute(&pool).await.unwrap();
        lists.push(id);
    }
    let path = format!("{CLASSES}/{}", classes[0]);
    let sources = format!("{path}/wordlists");
    let operator = admin(&pool, AdminRole::SuperAdmin).await;
    sqlx::query(
        "INSERT INTO lexicon_next.test_resource_runs(run_id,actor_id) VALUES('teacher-private',$1)",
    )
    .bind(operator)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO private_practice.grants VALUES('teacher-private',$1,$2,now()+interval '1 hour',NULL)")
        .bind(owner).bind(lists[0]).execute(&pool).await.unwrap();
    let mut scoped = state.clone();
    let options = (*pool.connect_options()).clone().options([
        ("tsz.practice_users", owner.to_string()),
        ("tsz.practice_admins", operator.to_string()),
    ]);
    scoped.pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options)
        .await
        .unwrap();
    let restricted = send(
        &scoped,
        "POST",
        &format!("{sources}/preview"),
        &teacher,
        json!({"wordlist_ids":[lists[0]],"refresh_ids":[],"revision":0}),
    )
    .await;
    scoped.pool.close().await;
    assert_eq!(restricted.0, 422, "{restricted:?}");
    sqlx::query("DELETE FROM private_practice.grants WHERE run_id='teacher-private'")
        .execute(&pool)
        .await
        .unwrap();
    let mut draft = json!({"wordlist_ids":lists,"refresh_ids":[],"revision":0});
    let preview = send(
        &state,
        "POST",
        &format!("{sources}/preview"),
        &teacher,
        draft.clone(),
    )
    .await
    .1;
    assert_eq!(preview["min_questions"], 8, "{preview}");
    draft["fingerprint"] = preview["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    for _ in 0..2 {
        let result = send(&state, "PUT", &sources, &teacher, draft.clone()).await;
        assert_eq!(result.0, 204, "{result:?}");
    }
    let fixed = get(
        state.clone(),
        &format!("/api/v1/teacher/tasks/{}", classes[0]),
        Some(teacher.clone()),
    )
    .await
    .1;
    assert_eq!(
        fixed["task"]["item_count"], 8,
        "custom item IDs are list-local"
    );
    let header = get(state.clone(), &path, Some(teacher.clone())).await.1;
    assert_eq!(header["wordlist_count"], 8);
    assert_eq!(header["task_count"], 1);
    let works = "/api/v1/me/class-tasks";
    let board = get(state.clone(), works, Some(learner.clone())).await.1;
    assert_eq!(board["total"], 1, "{board}");
    let work = board["items"][0]["id"].as_str().unwrap();
    let exercise = format!("{works}/{work}/next");
    let q = get(state.clone(), &exercise, Some(learner.clone())).await.1;
    assert!(q["question"]["id"].is_string(), "{q}");
    assert!(q["question"]["answer"].is_null());
    assert_eq!(
        get(state.clone(), &exercise, Some(peer.clone())).await.0,
        404
    );
    // A roster change is not a change to the question already issued to this learner.
    assert_eq!(
        send(&state, "POST", apply, &peer, json!({"code":codes[0]}))
            .await
            .1["status"],
        "pending"
    );
    let queue = format!("{path}/applications");
    let added = get(state.clone(), &queue, Some(teacher.clone())).await.1["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        send(
            &state,
            "POST",
            &format!("{queue}/{added}"),
            &teacher,
            json!({"approve":true})
        )
        .await
        .0,
        204
    );
    assert_eq!(
        get(state.clone(), &exercise, Some(learner.clone())).await.1["question"],
        q["question"]
    );
    assert_eq!(
        send(
            &state,
            "DELETE",
            &format!("{path}/members/{added}"),
            &teacher,
            Value::Null
        )
        .await
        .0,
        204
    );
    let input = json!({"question_id":q["question"]["id"],"answer":"incorrect","idempotency_key":Uuid::now_v7()});
    let answer_path = format!("{works}/{work}/answers");
    for _ in 0..2 {
        let a = send(&state, "POST", &answer_path, &learner, input.clone()).await;
        assert_eq!(a.0, 200, "{a:?}");
        assert_eq!(a.1["correct"], false);
    }
    let member = format!("{path}/members/{}", members[0]);
    let report = get(state.clone(), &member, Some(teacher.clone())).await.1;
    assert_eq!(report["member"]["progress"]["covered"], 1, "{report}");
    assert_eq!(report["wordlists"].as_array().unwrap().len(), 8);
    // The response for the last usable target can be lost just as other grants expire.
    sqlx::query("UPDATE class_sources SET grant_generation=grant_generation+1 WHERE task_id=$1 AND wordlist_id<>$2")
        .bind(classes[0].parse::<Uuid>().unwrap()).bind(lists[0]).execute(&pool).await.unwrap();
    let paused = get(state.clone(), works, Some(learner.clone())).await.1;
    assert_eq!(paused["items"][0]["status"], "paused", "{paused}");
    assert_eq!(paused["items"][0]["progress"]["total"], 8);
    assert_eq!(
        send(&state, "POST", &answer_path, &learner, input.clone())
            .await
            .0,
        200
    );
    assert_eq!(
        get(state.clone(), &exercise, Some(learner.clone())).await.1["question"],
        Value::Null
    );
    let tasks = "/api/v1/teacher/tasks";
    let mut job = json!({"name":"颜色作业","kind":"daily","question_type":"spelling","daily_count":1,"start_date":null,"end_date":null,"wordlist_ids":&lists[..2],"class_ids":classes});
    let preview = send(
        &state,
        "POST",
        &format!("{tasks}/preview"),
        &teacher,
        job.clone(),
    )
    .await
    .1;
    assert_eq!(preview["participating"], 1, "{preview}");
    job["fingerprint"] = preview["fingerprint"].clone();
    job["idempotency_key"] = json!(Uuid::now_v7());
    let (status, published) = send(&state, "POST", tasks, &teacher, job.clone()).await;
    assert_eq!(status, 201, "{published}");
    assert_eq!(
        send(&state, "POST", tasks, &teacher, job).await.1["id"],
        published["id"]
    );
    let board = get(state.clone(), works, Some(learner.clone())).await.1;
    assert_eq!(board["total"], 2, "{board}");
    let filtered = get(
        state.clone(),
        &format!("{works}?q=%E9%A2%9C%E8%89%B2"),
        Some(learner.clone()),
    )
    .await
    .1;
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["items"][0]["kind"], "daily");
    let daily = board["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == "daily")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let daily_path = format!("{works}/{daily}/next");
    let remove = send(&state, "DELETE", &member, &teacher, Value::Null).await;
    assert_eq!(remove.0, 204, "{remove:?}");
    assert_eq!(
        get(state.clone(), &member, Some(teacher.clone())).await.0,
        404
    );
    assert_eq!(
        get(state.clone(), &exercise, Some(learner.clone())).await.1["work"]["status"],
        "expired"
    );
    let late = send(&state, "POST", &answer_path, &learner, input).await;
    assert_eq!(late.0, 409);
    let q = get(state.clone(), &daily_path, Some(learner.clone()))
        .await
        .1;
    assert_eq!(q["work"]["class_names"], json!(["乙班"]));
    assert!(q["question"]["id"].is_string());
    let prompt = q["question"]["id"].clone();
    let answer = json!({"question_id":prompt,"answer":"red","idempotency_key":Uuid::now_v7()});
    assert_eq!(
        send(
            &state,
            "POST",
            &format!("{works}/{daily}/answers"),
            &learner,
            answer
        )
        .await
        .0,
        200
    );
    let next = get(state.clone(), &daily_path, Some(learner.clone()))
        .await
        .1;
    assert_eq!(next["work"]["today_answered"], 1);
    assert!(next["question"].is_null());
    // Simulate a new learning day. The second day only includes the one remaining target.
    sqlx::query("UPDATE class_answers SET business_day=business_day-1 WHERE work_id=$1")
        .bind(daily.parse::<Uuid>().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let tail = get(state.clone(), &daily_path, Some(learner.clone()))
        .await
        .1;
    assert_eq!(tail["work"]["today_total"], 1);
    assert_eq!(tail["work"]["today_answered"], 0);
    let tail_body = json!({"question_id":tail["question"]["id"],"answer":"blue","idempotency_key":Uuid::now_v7()});
    let url = format!("{works}/{daily}/answers");
    assert_eq!(send(&state, "POST", &url, &learner, tail_body).await.0, 200);
    let task_url = format!(
        "{tasks}/{}?class_id={}",
        published["id"].as_str().unwrap(),
        classes[1]
    );
    let report = get(state.clone(), &task_url, Some(teacher.clone())).await.1;
    assert_eq!(report["task"]["completed"], 1, "{report}");
    assert_eq!(report["task"]["today"], 100.0);
    assert_eq!(report["task"]["average"], 100.0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM class_progress_sources")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE class_task_reports SET created_at=created_at-interval '1 day'")
        .execute(&pool)
        .await
        .unwrap();
    let yesterday = get(state.clone(), &task_url, Some(teacher.clone())).await.1;
    assert!(yesterday["task"]["today"].is_null());
    assert_eq!(yesterday["task"]["average"], 100.0);
    let path2 = format!("{CLASSES}/{}/members/{}", classes[1], members[1]);
    assert_eq!(
        send(&state, "DELETE", &path2, &teacher, Value::Null)
            .await
            .0,
        204
    );
    assert_eq!(
        get(state.clone(), &daily_path, Some(learner.clone()))
            .await
            .1["work"]["status"],
        "expired"
    );
    assert_eq!(
        send(&state, "POST", apply, &learner, json!({"code":codes[0]}))
            .await
            .1["status"],
        "pending"
    );
    let frozen = get(state.clone(), &task_url, Some(teacher.clone())).await.1;
    assert_eq!(frozen["task"]["completed"], 1);
    assert_eq!(frozen["members"], json!([]));
    let queue = format!("{path}/applications");
    let request = get(state.clone(), &queue, Some(teacher.clone())).await.1["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(request, members[0]);
    assert_eq!(
        send(
            &state,
            "POST",
            &format!("{queue}/{request}"),
            &teacher,
            json!({"approve":true})
        )
        .await
        .0,
        204
    );
    let board = get(state.clone(), works, Some(learner.clone())).await.1;
    let live: Vec<_> = board["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["status"] == "ready")
        .collect();
    assert_eq!(live.len(), 1, "{board}");
    assert_eq!(live[0]["progress"]["covered"], 0);
    assert_eq!(live[0]["kind"], "fixed");
    let revision = get(state.clone(), &sources, Some(teacher.clone())).await.1["revision"].clone();
    let mut clear = json!({"revision":revision,"wordlist_ids":[],"refresh_ids":[]});
    let proposal = send(
        &state,
        "POST",
        &format!("{sources}/preview"),
        &teacher,
        clear.clone(),
    )
    .await
    .1;
    clear["idempotency_key"] = json!(Uuid::now_v7());
    clear["fingerprint"] = proposal["fingerprint"].clone();
    assert_eq!(send(&state, "PUT", &sources, &teacher, clear).await.0, 204);
    let summary = get(state.clone(), &path, Some(teacher.clone())).await.1;
    assert_eq!(summary["wordlist_count"], 0);
    assert_eq!(summary["task_count"], 1);
    let retired = get(state.clone(), &exercise, Some(learner.clone())).await.1;
    assert_eq!(
        retired["work"]["progress"]["covered"], 1,
        "removed students keep their history"
    );
    assert_eq!(retired["work"]["progress"]["total"], 8);
    assert_eq!(retired["work"]["wordlists"], json!([]));
}

#[sqlx::test]
async fn shared_senses_and_revised_grants(pool: PgPool) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_memory_enabled = true;
    let owner = user(&pool).await;
    let learner = user(&pool).await;
    let peer = user(&pool).await;
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true)")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE'),($2,'B2','AmE')").bind(learner).bind(peer).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(learner)
        .execute(&pool)
        .await
        .unwrap();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO teacher_classes(id,name,code,teacher_id,campus_name) VALUES($1,'初一','ACX345',$2,'南')").bind(id).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_members(id,student_id,class_id,status,joined_at) VALUES(gen_random_uuid(),$1,$3,'approved',now()),(gen_random_uuid(),$2,$3,'approved',now())").bind(learner).bind(peer).bind(id).execute(&pool).await.unwrap();
    let entry = crate::wordlists_support::next::entry(&pool, "apple").await;
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    for list in [a, b] {
        sqlx::query("INSERT INTO wordlists(id,name,create_key,create_hash,owner_user_id,state) VALUES($1,'词表',$1,'hash',$2,'published')").bind(list).bind(owner).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,entry_id,position) VALUES($1,$2,0)")
            .bind(list)
            .bind(entry)
            .execute(&pool)
            .await
            .unwrap();
    }
    let url = format!("{CLASSES}/{id}/wordlists");
    let preview = format!("{url}/preview");
    let mut input = json!({"wordlist_ids":[a,b],"revision":0,"refresh_ids":[]});
    let p = send(&state, "POST", &preview, &teacher, input.clone())
        .await
        .1;
    assert_eq!(p["max_questions"], 1, "{p}");
    input["fingerprint"] = p["fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    assert_eq!(
        send(&state, "PUT", &url, &teacher, input.clone()).await.0,
        204
    );
    input["idempotency_key"] = json!(Uuid::now_v7());
    assert_eq!(send(&state, "PUT", &url, &teacher, input).await.0, 409);
    let board = get(
        state.clone(),
        "/api/v1/me/class-tasks",
        Some(student.clone()),
    )
    .await
    .1;
    let work = board["items"][0]["id"].as_str().unwrap();
    let next = format!("/api/v1/me/class-tasks/{work}/next");
    let q = get(state.clone(), &next, Some(student.clone())).await.1;
    let path = format!("/api/v1/me/class-tasks/{work}/answers");
    let reply = json!({"question_id":q["question"]["id"],"answer":"apple","idempotency_key":Uuid::now_v7()});
    let (status, feedback) = send(&state, "POST", &path, &student, reply.clone()).await;
    assert_eq!(status, 200, "{feedback}");
    assert_eq!(feedback["correct"], true, "{feedback}");
    assert_eq!(send(&state, "POST", &path, &student, reply).await.0, 200);
    for list in [a, b] {
        let stats = get(
            state.clone(),
            &format!("{url}/{list}"),
            Some(teacher.clone()),
        )
        .await
        .1;
        assert_eq!(stats["progress"]["covered"], 1, "{stats}");
        assert_eq!(stats["progress"]["total"], 2);
        let personal = get(
            state.clone(),
            &format!("/api/v1/me/wordlists/{list}/learning-progress"),
            Some(student.clone()),
        )
        .await
        .1;
        assert_eq!(
            personal["items"][0]["units"][0]["results"][0]["answered"], 1,
            "{personal}"
        );
    }
    let links: Vec<Uuid> = sqlx::query_scalar(
        "SELECT wordlist_id FROM learning_memory_sources WHERE user_id=$1 ORDER BY wordlist_id",
    )
    .bind(learner)
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![a, b];
    expected.sort();
    assert_eq!(links, expected);
    let mut remove = json!({"wordlist_ids":[b],"revision":1,"refresh_ids":[]});
    let p = send(&state, "POST", &preview, &teacher, remove.clone())
        .await
        .1;
    assert_eq!(p["removed"], 0, "{p}");
    remove["fingerprint"] = p["fingerprint"].clone();
    remove["idempotency_key"] = json!(Uuid::now_v7());
    let r = send(&state, "PUT", &url, &teacher, remove).await;
    assert_eq!(r.0, 204, "{r:?}");
    let q = get(state.clone(), &next, Some(student.clone())).await.1;
    assert_eq!(q["work"]["progress"]["covered"], 1, "{q}");
    let task = get(
        state.clone(),
        &format!("/api/v1/teacher/tasks/{id}"),
        Some(teacher.clone()),
    )
    .await
    .1;
    assert_eq!(task["task"]["average"], 50.0, "{task}");
    assert_eq!(task["task"]["median"], 50.0);
    assert_eq!(task["task"]["accuracy"], 100.0);
    sqlx::query("UPDATE wordlists SET state='withdrawn' WHERE id=$1")
        .bind(b)
        .execute(&pool)
        .await
        .unwrap();
    let hidden = get(state.clone(), &format!("{url}/{b}"), Some(teacher.clone()))
        .await
        .1;
    assert_eq!(hidden["units"], json!([]));
    let board = get(
        state.clone(),
        "/api/v1/me/class-tasks",
        Some(state.token_manager.generate(peer, "student").unwrap()),
    )
    .await
    .1;
    assert_eq!(board["items"][0]["status"], "paused");
    let memory: i64 =
        sqlx::query_scalar("SELECT count(*) FROM learning_memory_events WHERE user_id=$1")
            .bind(learner)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(memory, 1);
}

#[sqlx::test]
async fn publication_grants_do_not_follow_privacy_or_roster_changes(pool: PgPool) {
    let owner = user(&pool).await;
    let learner = user(&pool).await;
    let late = user(&pool).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    let later = state.token_manager.generate(late, "student").unwrap();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true)")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE'),($2,'B2','AmE')").bind(learner).bind(late).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO teacher_classes(id,name,code,teacher_id,campus_name) VALUES($1,'四班','CLASS4',$2,'北校')").bind(id).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_members(id,student_id,class_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())").bind(learner).bind(id).execute(&pool).await.unwrap();
    let list = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlists(id,name,owner_user_id,create_key,create_hash) VALUES($1,'个人草稿',$2,$1,'hash')").bind(list).bind(late).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word,private_note) VALUES($1,gen_random_uuid(),0,$2,'HIDDEN')").bind(list).bind(json!({"word":"lake","definition":"湖泊"})).execute(&pool).await.unwrap();
    let tasks = "/api/v1/teacher/tasks";
    let preview = format!("{tasks}/preview");
    let mut draft = json!({"class_ids":[id],"name":"景色","kind":"longterm","question_type":"mixed","wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":null});
    assert_eq!(
        send(&state, "POST", &preview, &teacher, draft.clone())
            .await
            .0,
        422
    );
    sqlx::query("UPDATE wordlists SET state='published' WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let proposal = send(&state, "POST", &preview, &teacher, draft.clone())
        .await
        .1;
    assert_eq!(proposal["participating"], 1);
    let mut stale = draft.clone();
    stale["fingerprint"] = proposal["fingerprint"].clone();
    stale["idempotency_key"] = json!(Uuid::now_v7());
    sqlx::query("INSERT INTO class_members(id,student_id,class_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())").bind(late).bind(id).execute(&pool).await.unwrap();
    assert_eq!(send(&state, "POST", tasks, &teacher, stale).await.0, 409);
    let proposal = send(&state, "POST", &preview, &teacher, draft.clone())
        .await
        .1;
    draft["fingerprint"] = proposal["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    let (status, job) = send(&state, "POST", tasks, &teacher, draft).await;
    assert_eq!(status, 201, "{job}");
    assert_eq!(job["participating"], 2);
    let board = "/api/v1/me/class-tasks";
    let work = get(state.clone(), board, Some(student.clone())).await.1["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = get(state.clone(), board, Some(later.clone())).await.1["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // An earlier learning day cannot lend a start to today's daily batch.
    sqlx::query("UPDATE class_tasks SET kind='daily',daily_count=1 WHERE id=$1")
        .bind(job["id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE class_works SET started_at=clock_timestamp()-interval '1 day' WHERE id=$1")
        .bind(other.parse::<Uuid>().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("{board}/{work}/next");
    let first = get(state.clone(), &path, Some(student.clone())).await.1;
    assert!(first["question"]["id"].is_string(), "{first}");
    assert!(!first.to_string().contains("HIDDEN"));
    sqlx::query("INSERT INTO wordlist_deletion_events(id,wordlist_id,public_generation,prior_state,deleted_at,grace_until,deleted_by_user_id)
        SELECT gen_random_uuid(),id,learning_public_generation,state,clock_timestamp(),clock_timestamp()+interval '7 day',owner_user_id FROM wordlists WHERE id=$1")
    .bind(list).execute(&pool).await.unwrap();
    sqlx::query("UPDATE wordlists SET deleted_at=clock_timestamp() WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(state.clone(), &path, Some(student.clone())).await.1["question"],
        first["question"]
    );
    sqlx::query("UPDATE wordlists SET state='draft',deleted_at=NULL,name='未分享的新标题',revision=revision+1 WHERE id=$1").bind(list).execute(&pool).await.unwrap();
    sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE wordlist_id=$1")
        .bind(list)
        .bind(json!({"word":"river","definition":"河流"}))
        .execute(&pool)
        .await
        .unwrap();
    let during_grace = get(state.clone(), &path, Some(student.clone())).await.1;
    assert_eq!(during_grace["question"], first["question"]);
    assert!(!during_grace.to_string().contains("未分享的新标题"));
    let task_path = format!("{tasks}/{}", job["id"].as_str().unwrap());
    let hidden = get(state.clone(), &task_path, Some(teacher.clone()))
        .await
        .1;
    assert_eq!(hidden["sources"][0]["changed"], false, "{hidden}");
    assert!(!hidden.to_string().contains("未分享的新标题"));
    let excluded = get(state.clone(), &format!("{board}/{other}/next"), Some(later))
        .await
        .1;
    assert_eq!(excluded["work"]["status"], "paused", "{excluded}");
    assert_eq!(excluded["question"], Value::Null);
    sqlx::query("UPDATE teacher_profiles SET verified=false WHERE user_id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let body = json!({"question_id":first["question"]["id"],"answer":"lake","idempotency_key":Uuid::now_v7()});
    assert_eq!(
        send(
            &state,
            "POST",
            &format!("{board}/{work}/answers"),
            &student,
            body
        )
        .await
        .0,
        409
    );
    assert_eq!(get(state.clone(), tasks, Some(teacher)).await.0, 403);
}

#[sqlx::test]
async fn teacher_write_locks_the_account_before_certification(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let teacher = user(&pool).await;
    let token = state.token_manager.generate(teacher, "student").unwrap();
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES ($1,true)")
        .bind(teacher)
        .execute(&pool)
        .await
        .unwrap();
    // Pause revocation immediately after it obtains the account lock. The creator must
    // block on that row without holding the certification lock needed by revocation.
    let mut revoke = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM users WHERE id=$1 FOR UPDATE")
        .bind(teacher)
        .fetch_one(&mut *revoke)
        .await
        .unwrap();
    let writer = tokio::spawn(async move {
        send(&state, "POST", CLASSES, &token, json!({"name":"一班"})).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5),async{
        loop{
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))")
                .bind(pid).fetch_one(&pool).await.unwrap();
            if waiting{break}
            tokio::task::yield_now().await;
        }
    }).await.expect("creator must wait for the reviewer");
    sqlx::query("SELECT user_id FROM teacher_profiles WHERE user_id=$1 FOR UPDATE NOWAIT")
        .bind(teacher)
        .execute(&mut *revoke)
        .await
        .unwrap();
    sqlx::query("UPDATE teacher_profiles SET verified=false WHERE user_id=$1")
        .bind(teacher)
        .execute(&mut *revoke)
        .await
        .unwrap();
    revoke.commit().await.unwrap();
    assert_eq!(writer.await.unwrap().0, 403);
}
