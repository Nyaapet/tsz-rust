use super::*;

const CLASSES: &str = "/api/v1/teacher/classes";
const JOINED: &str = "/api/v1/me/classes/joined";

async fn student_read(state: &AppState, token: &str, path: &str) -> Value {
    let (status, body) = get(state.clone(), path, Some(token.to_owned())).await;
    assert_eq!(status, 200, "{path} {body}");
    body
}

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

    let boundary = "界".repeat(50);
    let (status, edited) = send(
        &state,
        "PATCH",
        &detail,
        &teacher,
        json!({"campus_name":format!(" {boundary} ")}),
    )
    .await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["campus_name"], boundary);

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
async fn campus_patch_returns_bad_request_for_invalid_path_or_json(pool: PgPool) {
    let owner = user(&pool).await;
    let state = AppState::for_test(pool);
    let token = state.token_manager.generate(owner, "student").unwrap();
    for (id, body, code) in [
        (
            "not-a-uuid".to_owned(),
            r#"{"campus_name":null}"#,
            "invalid_path_parameter",
        ),
        (Uuid::now_v7().to_string(), "{", "invalid_json"),
    ] {
        let response = tsz_rust::router(state.clone())
            .oneshot(
                Request::patch(format!("{CLASSES}/{id}"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(problem["code"], code);
    }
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
    let first_class = format!("/api/v1/me/classes/{}", classes[0]);
    let second_class = format!("/api/v1/me/classes/{}", classes[1]);
    let joined = student_read(&state, &learner, JOINED).await;
    assert_eq!(joined["total"], 2);
    let details = student_read(&state, &learner, &first_class).await;
    assert_eq!(details["task_count"], 0);
    assert_eq!(details["code"], codes[0]);
    assert_eq!(details["membership_id"], members[0]);
    assert_eq!(student_read(&state, &peer, JOINED).await["total"], 0);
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
    let root = Uuid::now_v7();
    let child = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlist_library_nodes(id,user_id,space,parent_id,name) VALUES ($1,$3,'owned',NULL,'root'), ($2,$3,'owned',$1,'child')").bind(root).bind(child).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO wordlist_library_nodes(id,user_id,space,parent_id,wordlist_id) SELECT gen_random_uuid(),$1,'owned',$2,id FROM unnest($3::uuid[]) id").bind(owner).bind(child).bind(&lists).execute(&pool).await.unwrap();
    let library = "/api/v1/me/wordlist-library/owned";
    let page = student_read(
        &state,
        &teacher,
        &format!("{library}?include_descendants=true"),
    )
    .await;
    assert_eq!(
        page["items"][0]["descendant_wordlist_ids"]
            .as_array()
            .map(Vec::len),
        Some(8)
    );
    let selection = json!({"node_ids":[root,child],"expected_version":page["version"]});
    let expand = &format!("{CLASSES}/wordlist-selection");
    assert_eq!(
        send(&state, "POST", expand, &learner, selection.clone())
            .await
            .0,
        403
    );
    assert_eq!(
        send(&state, "POST", expand, &peer, selection.clone())
            .await
            .0,
        409
    );
    let (status, selected) = send(&state, "POST", expand, &teacher, selection.clone()).await;
    assert_eq!(status, 200, "{selected}");
    assert_eq!(selected["wordlists"].as_array().unwrap().len(), 8);
    // Renaming a rejected list restores draft state but leaves the rejection in place.
    let review = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlist_review_requests(id,wordlist_id,submitted_revision,name,entry_ids,state,submit_key,request_hash) VALUES($1,$2,1,'old',ARRAY[gen_random_uuid()],'rejected',gen_random_uuid(),'hash')")
        .bind(review).bind(lists[0]).execute(&pool).await.unwrap();
    let (status, blocked) = send(&state, "POST", expand, &teacher, selection.clone()).await;
    assert_eq!(status, 200, "{blocked}");
    assert_eq!(blocked["unshareable_wordlist_ids"], json!([lists[0]]));
    sqlx::query("DELETE FROM wordlist_review_requests WHERE id=$1")
        .bind(review)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES ($1,'A1','BrE')",
    )
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        send(
            &state,
            "POST",
            &format!("{library}/selection"),
            &teacher,
            selection.clone()
        )
        .await
        .0,
        400
    );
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
    let matches = &format!("{CLASSES}/wordlist-matches");
    let ids = json!({"wordlist_ids": &lists[..2]});
    assert_eq!(
        send(&state, "POST", matches, &learner, ids.clone()).await.0,
        403
    );
    assert_eq!(
        send(&state, "POST", matches, &peer, ids.clone()).await.0,
        404
    );
    let (status, page) = send(&state, "POST", matches, &teacher, ids).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["total"], 2);
    for row in page["items"].as_array().unwrap() {
        assert_eq!(
            row["matched_wordlist_count"],
            if row["id"] == classes[0] { 2 } else { 0 }
        );
    }
    assert_eq!(header["task_count"], 1);
    let works = "/api/v1/me/class-tasks";
    let board = get(state.clone(), works, Some(learner.clone())).await.1;
    assert_eq!(board["total"], 1, "{board}");
    let work = board["items"][0]["id"].as_str().unwrap();
    let fixed_path = format!("{first_class}/tasks/{}", classes[0]);
    let reading_path = format!("{first_class}/wordlists/{}", lists[0]);
    assert_eq!(
        get(
            state.clone(),
            &format!("{reading_path}/items"),
            Some(peer.clone())
        )
        .await
        .0,
        404
    );
    assert_eq!(
        get(
            state.clone(),
            &format!("{sources}/{}/items", lists[0]),
            Some(peer.clone())
        )
        .await
        .0,
        404
    );
    let observed = student_read(&state, &learner, &fixed_path).await;
    assert_eq!(observed["work"]["id"], work);
    assert!(observed.get("question").is_none());
    sqlx::query("UPDATE wordlist_items SET custom_word=$2 WHERE wordlist_id=$1")
        .bind(lists[0])
        .bind(json!({"word":"new","definition":"新草稿"}))
        .execute(&pool)
        .await
        .unwrap();
    let reading = student_read(&state, &learner, &reading_path).await;
    for (path, token) in [
        (format!("{reading_path}/items"), &learner),
        (
            format!("{CLASSES}/{}/wordlists/{}/items", classes[0], lists[0]),
            &teacher,
        ),
    ] {
        assert_eq!(
            get(
                state.clone(),
                &format!("{path}?sort=unknown"),
                Some(token.clone())
            )
            .await
            .0,
            400
        );
        let page = student_read(&state, token, &format!("{path}?q=RED&sort=label_asc")).await;
        assert_eq!(
            page["items"][0]["custom_word"],
            json!({"word":"red","definition":"颜色"})
        );
        assert_eq!(page["pagination"]["total"], 1);
        assert!(page["items"][0].get("private_note").is_none());
        assert_eq!(
            student_read(&state, token, &format!("{path}?q=new")).await["items"],
            json!([])
        );
    }
    assert_eq!(
        reading["units"],
        json!([{"word":"red","definition":"颜色","covered":false}])
    );
    assert_eq!(reading["source"]["interaction"], "none");
    assert_eq!(reading["source"]["custom_count"], 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM class_works WHERE started_at IS NOT NULL"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    for route in [
        &first_class,
        &fixed_path,
        &reading_path,
        &format!("{first_class}/members"),
        &format!("{first_class}/wordlists"),
        &format!("{first_class}/tasks"),
    ] {
        assert_eq!(
            get(state.clone(), route, Some(peer.clone())).await.0,
            404,
            "{route}"
        );
    }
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
    let reading = student_read(&state, &learner, &reading_path).await;
    assert_eq!(reading["units"][0]["covered"], true);
    assert_eq!(reading["source"]["covered"], 1);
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
    let task_id = published["id"].as_str().unwrap();
    let daily_card =
        student_read(&state, &learner, &format!("{first_class}/tasks/{task_id}")).await;
    assert_eq!(daily_card["daily_count"], 1);
    assert_eq!(daily_card["work"]["class_names"], json!(["甲班"]));
    assert_eq!(daily_card["work"]["id"], daily);
    // A paused fixed task yields to actionable work, even across pages.
    let first_page = student_read(
        &state,
        &learner,
        &format!("{first_class}/tasks?page_size=1"),
    )
    .await;
    assert_eq!(first_page["total"], 2);
    assert_eq!(first_page["items"][0], daily_card);
    assert_eq!(
        get(
            state.clone(),
            &format!("{second_class}/tasks/{}", classes[0]),
            Some(learner.clone())
        )
        .await
        .0,
        404
    );
    let leave_path = format!("{first_class}/leave");
    let leave_body = json!({"membership_id":members[0]});
    assert_eq!(
        send(&state, "POST", &leave_path, &peer, leave_body.clone())
            .await
            .0,
        404
    );
    let leave = || send(&state, "POST", &leave_path, &learner, leave_body.clone());
    let (remove, left, retry) = tokio::join!(
        send(&state, "DELETE", &member, &teacher, Value::Null),
        leave(),
        leave()
    );
    assert_eq!(
        (remove.0.as_u16(), left.0.as_u16(), retry.0.as_u16()),
        (204, 204, 204)
    );
    assert_eq!(
        get(state.clone(), &first_class, Some(learner.clone()))
            .await
            .0,
        404
    );
    assert_eq!(
        get(state.clone(), &reading_path, Some(learner.clone()))
            .await
            .0,
        404
    );
    assert_eq!(student_read(&state, &learner, JOINED).await["total"], 1);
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
    let daily_info =
        student_read(&state, &learner, &format!("{second_class}/tasks/{task_id}")).await;
    assert_eq!(daily_info["work"]["status"], "today_completed");
    assert_eq!(daily_info["work"]["progress"]["covered"], 1);
    assert_eq!(daily_info["work"]["progress"]["total"], 2);
    let history = student_read(
        &state,
        &learner,
        &format!("{works}?history=true&page_size=1"),
    )
    .await;
    assert_eq!(history["total"], 1, "{history}");
    assert_eq!(history["items"][0]["status"], "expired");
    let current = student_read(
        &state,
        &learner,
        &format!("{works}?history=false&page_size=1"),
    )
    .await;
    assert_eq!(current["total"], 1, "{current}");
    assert_eq!(current["items"][0]["status"], "today_completed");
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
    let (status, history) = get(
        state.clone(),
        &format!("{tasks}?history=true&page_size=1"),
        Some(teacher.clone()),
    )
    .await;
    assert_eq!(status, 200, "{history}");
    assert_eq!(history["total"], 1, "{history}");
    assert_eq!(history["items"][0]["id"], task_id);
    assert_eq!(history["items"][0]["status"], "completed");
    let scoped_history = format!("{tasks}?history=true&class_id={}", classes[1]);
    let (status, scoped) = get(state.clone(), &scoped_history, Some(teacher.clone())).await;
    assert_eq!(status, 200, "{scoped}");
    assert_eq!(scoped["items"][0]["id"], task_id);
    assert_eq!(
        get(state.clone(), &scoped_history, Some(learner.clone()))
            .await
            .0,
        403
    );
    assert_eq!(
        get(
            state.clone(),
            &format!("{tasks}?history=true&class_id={}", Uuid::nil()),
            Some(teacher.clone())
        )
        .await
        .0,
        404
    );
    let current = get(
        state.clone(),
        &format!("{tasks}?history=false&page_size=1"),
        Some(teacher.clone()),
    )
    .await
    .1;
    assert_eq!(current["total"], 1, "{current}");
    assert_ne!(current["items"][0]["id"], task_id);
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
    let path2 = format!("{second_class}/leave");
    assert_eq!(
        send(
            &state,
            "POST",
            &path2,
            &learner,
            json!({"membership_id":members[1]})
        )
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
    assert_eq!(student_read(&state, &learner, JOINED).await["total"], 0);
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
    assert_eq!(leave().await.0, 204);
    assert_eq!(
        student_read(&state, &learner, &first_class).await["membership_id"],
        request
    );
    let summary = student_read(&state, &learner, &format!("{first_class}/tasks/{task_id}")).await;
    assert_eq!(summary["id"], published["id"]);
    assert_eq!(summary.get("work"), Some(&Value::Null));
    assert_eq!(summary.get("daily_count"), Some(&Value::Null));
    let second_page = student_read(
        &state,
        &learner,
        &format!("{first_class}/tasks?page_size=1&page=2"),
    )
    .await;
    assert_eq!(second_page["items"][0], summary);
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
    let roster = student_read(&state, &learner, &format!("{first_class}/members")).await;
    assert_eq!(roster["has_task"], false);
    assert_eq!(roster["total"], 1);
    assert!(roster["my_rank"].is_null() && roster["items"][0]["progress"].is_null());
    assert_eq!(
        get(state.clone(), &fixed_path, Some(learner.clone()))
            .await
            .0,
        404
    );
    assert_eq!(
        get(state.clone(), &reading_path, Some(learner.clone()))
            .await
            .0,
        404
    );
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
        assert!(stats["source"].get("interaction").is_none());
        let items = student_read(&state, &teacher, &format!("{url}/{list}/items")).await;
        assert_eq!(items["items"][0]["entry"]["label"], "apple");
        assert_eq!(stats["progress"]["covered"], 1, "{stats}");
        assert_eq!(stats["progress"]["total"], 2);
        let own = student_read(
            &state,
            &student,
            &format!("/api/v1/me/classes/{id}/wordlists/{list}"),
        )
        .await;
        assert_eq!(own["source"]["total"], 1);
        assert_eq!(own["source"]["covered"], 1);
        assert_eq!(own["source"]["interaction"], "public");
        assert_eq!(own["units"][0]["word"], "apple");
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
    let base = format!("/api/v1/me/classes/{id}/wordlists");
    assert_eq!(
        get(state.clone(), &format!("{base}/{a}"), Some(student.clone()))
            .await
            .0,
        404
    );
    for (route, token) in [(&base, &student), (&url, &teacher)] {
        assert_eq!(
            get(
                state.clone(),
                &format!("{route}/{b}/items"),
                Some(token.clone())
            )
            .await
            .0,
            404
        );
    }
    let hidden = student_read(&state, &student, &format!("{base}/{b}")).await;
    assert_eq!(hidden["source"]["available"], false);
    assert_eq!(hidden["source"]["interaction"], "none");
    assert_eq!(hidden["source"]["total"], 0);
    assert_eq!(hidden["units"], json!([]));
    assert!(!hidden.to_string().contains("词表"));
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

async fn class_task_fixture(pool: PgPool) -> (Uuid, Uuid, Uuid, Uuid) {
    let owner = user(&pool).await;
    let learner = user(&pool).await;
    let class = Uuid::now_v7();
    let list = Uuid::now_v7();
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true)")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(learner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO teacher_classes(id,name,code,teacher_id) VALUES($1,'一班','COUNT9',$2)",
    )
    .bind(class)
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(class).bind(learner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO wordlists(id,name,owner_user_id,state,create_key,create_hash) VALUES($1,'数字',$2,'published',$1,'hash')")
        .bind(list).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,position,custom_word) VALUES($1,gen_random_uuid(),0,$2)")
        .bind(list).bind(json!({"word":"one","definition":"一"})).execute(&pool).await.unwrap();
    (owner, learner, class, list)
}

#[sqlx::test]
async fn daily_task_accepts_999_and_rejects_out_of_range_counts(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let (owner, _, class, list) = class_task_fixture(pool).await;
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let tasks = "/api/v1/teacher/tasks";
    let preview_url = format!("{tasks}/preview");
    let mut draft = json!({"class_ids":[class],"name":"数字练习","kind":"daily","question_type":"spelling","wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":999});
    let (status, preview) = send(&state, "POST", &preview_url, &teacher, draft.clone()).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["participating"], 1, "{preview}");
    for count in [0, 1000] {
        let mut invalid = draft.clone();
        invalid["daily_count"] = json!(count);
        assert_eq!(
            send(&state, "POST", &preview_url, &teacher, invalid)
                .await
                .0,
            422
        );
    }
    draft["fingerprint"] = preview["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    let (status, published) = send(&state, "POST", tasks, &teacher, draft).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    let detail = format!("{tasks}/{}", published["id"].as_str().unwrap());
    let (status, body) = get(state.clone(), &detail, Some(teacher)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["task"]["daily_count"], 999, "{body}");
}

#[sqlx::test]
async fn configured_assignment_previews_only_selected_question_types(pool: PgPool) {
    let (owner, _, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool);
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let (status, capabilities) = get(
        state.clone(),
        "/api/v1/teacher/task-question-types",
        Some(teacher.clone()),
    )
    .await;
    assert_eq!(status, 200, "{capabilities}");
    assert_eq!(
        capabilities["question_types"],
        json!(["single_choice", "multi_select", "spelling"])
    );
    let path = "/api/v1/teacher/tasks/preview";
    let mut draft = json!({"class_ids":[class],"name":"组合练习","kind":"longterm","question_type":"configured","wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":null});
    draft["question_types"] = json!([
        "single_choice",
        "multi_select",
        "spelling",
        "follow_along",
        "translation"
    ]);
    let (status, body) = send(&state, "POST", path, &teacher, draft.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["max_questions"], 1, "{body}");
    assert_eq!(
        body["missing_question_types"],
        json!([
            "single_choice",
            "multi_select",
            "follow_along",
            "translation"
        ])
    );

    draft["question_types"] = json!(["multi_select"]);
    let (status, body) = send(&state, "POST", path, &teacher, draft.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["participating"], 0, "{body}");
    assert_eq!(body["missing_question_types"], json!(["multi_select"]));

    for invalid in [json!([]), json!(["spelling", "spelling"])] {
        draft["question_types"] = invalid;
        assert_eq!(
            send(&state, "POST", path, &teacher, draft.clone()).await.0,
            422
        );
    }
}

#[sqlx::test]
async fn configured_assignment_requires_a_capable_student_and_preserves_class_progress(
    pool: PgPool,
) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool);
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    let tasks = "/api/v1/teacher/tasks";
    let mut draft = json!({"class_ids":[class],"name":"班级拼写","kind":"longterm","question_type":"configured","question_types":["spelling"],"wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":null});
    let (status, preview) = send(
        &state,
        "POST",
        &format!("{tasks}/preview"),
        &teacher,
        draft.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    draft["fingerprint"] = preview["fingerprint"].clone();
    draft["idempotency_key"] = json!(Uuid::now_v7());
    let (status, task) = send(&state, "POST", tasks, &teacher, draft).await;
    assert_eq!(status, 201, "{task}");
    assert_eq!(task["question_types"], json!(["spelling"]));
    let board = get(
        state.clone(),
        "/api/v1/me/class-tasks",
        Some(student.clone()),
    )
    .await
    .1;
    let work = board["items"][0]["id"].as_str().unwrap();
    let path = format!("/api/v1/me/class-tasks/{work}/next");
    assert_eq!(
        get(state.clone(), &path, Some(student.clone())).await.0,
        409
    );
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri(&path)
                .header(header::AUTHORIZATION, format!("Bearer {student}"))
                .header("x-tsz-class-task-types", "v1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["question"]["question_type"], "spelling", "{body}");
    assert_eq!(body["question"]["definition"], "一", "{body}");
    let input = json!({"idempotency_key":Uuid::now_v7(),"question_id":body["question"]["id"],"answer":"one"});
    let path = format!("/api/v1/me/class-tasks/{work}/answers");
    for _ in 0..2 {
        let (status, answer) = send(&state, "POST", &path, &student, input.clone()).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["correct"], true, "{answer}");
    }
    let detail = get(
        state.clone(),
        &format!("{tasks}/{}", task["id"].as_str().unwrap()),
        Some(teacher),
    )
    .await
    .1;
    assert!(detail["task"].get("question_types").is_none());
    assert_eq!(detail["members"][0]["progress"]["answered"], 1, "{detail}");
    assert_eq!(detail["task"]["accuracy"], 100.0, "{detail}");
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
    let other_class = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO teacher_classes(id,name,code,teacher_id) VALUES($1,'四班','OTHER4',$2)",
    )
    .bind(other_class)
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    let mut draft = json!({"class_ids":[id,other_class],"name":"景色","kind":"longterm","question_type":"mixed","wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":null});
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
    // The student joined the namesake class after publication. A grant from
    // the first class cannot grant access via the second.
    sqlx::query("INSERT INTO class_members(id,student_id,class_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(learner).bind(other_class).execute(&pool).await.unwrap();
    let task_id = job["id"].as_str().unwrap();
    let synopsis = student_read(
        &state,
        &student,
        &format!("/api/v1/me/classes/{other_class}/tasks/{task_id}"),
    )
    .await;
    assert_eq!(synopsis.get("work"), Some(&Value::Null));
    let assigned = student_read(
        &state,
        &student,
        &format!("/api/v1/me/classes/{id}/tasks/{task_id}"),
    )
    .await;
    assert_eq!(assigned["work"]["wordlists"], json!(["个人草稿"]));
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
    let interval: (bool, bool) = sqlx::query_as(
        "SELECT starts_on=check_in_day(now()),ends_before=check_in_day(now())+1 FROM check_in_slots WHERE task_id=$1")
        .bind(work.parse::<Uuid>().unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(
        interval,
        (true, true),
        "deletion grace ends at the learning day boundary"
    );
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

#[sqlx::test]
async fn student_ranks_precede_search_and_hide_unavailable_teacher(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let owner = user(&pool).await;
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let class = Uuid::now_v7();
    sqlx::query("INSERT INTO teacher_profiles(user_id,verified) VALUES($1,true)")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO teacher_classes(id,name,code,teacher_id,campus_name) VALUES($1,'三班','CLASS3',$2,'北校')")
        .bind(class).bind(owner).execute(&pool).await.unwrap();

    let mut students = Vec::new();
    for i in 0..6 {
        let id = user(&pool).await;
        students.push(id);
        sqlx::query("UPDATE users SET display_name=$2 WHERE id=$1")
            .bind(id)
            .bind(format!("student{i}"))
            .execute(&pool)
            .await
            .unwrap();
        if i < 5 {
            sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES ($1,'A1','BrE')")
                .bind(id).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES($1,$2,$3,'approved',clock_timestamp())")
            .bind(Uuid::now_v7()).bind(class).bind(id).execute(&pool).await.unwrap();
    }
    let me = state
        .token_manager
        .generate(students[2], "student")
        .unwrap();
    let platform = admin(&pool, AdminRole::SuperAdmin).await;
    let own = Uuid::now_v7();
    let official = Uuid::now_v7();
    sqlx::query("INSERT INTO wordlists(id,owner_user_id,owner_admin_id,name,state,create_key,create_hash)
        VALUES($1,$2,NULL,'Mine','published',$1,'hash'),($3,NULL,$4,'Platform','published',$3,'hash')")
        .bind(own).bind(students[2]).bind(official).bind(platform).execute(&pool).await.unwrap();
    for (position, word) in [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ]
    .iter()
    .enumerate()
    {
        sqlx::query("INSERT INTO wordlist_items(wordlist_id,item_id,custom_word,position) VALUES($1,gen_random_uuid(),$2,$3)")
            .bind(if position < 5 { own } else { official }).bind(json!({"word":word,"definition":"数字"}))
            .bind((position%5) as i32).execute(&pool).await.unwrap();
    }
    let url = format!("{CLASSES}/{class}/wordlists");
    let mut input = json!({"wordlist_ids":[official,own],"revision":0,"refresh_ids":[]});
    let preview = send(
        &state,
        "POST",
        &format!("{url}/preview"),
        &teacher,
        input.clone(),
    )
    .await
    .1;
    assert_eq!(preview["max_questions"], 10, "{preview}");
    input["fingerprint"] = preview["fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    assert_eq!(send(&state, "PUT", &url, &teacher, input).await.0, 204);
    for (i, (answered, correct)) in [(9, 8), (6, 3), (6, 6), (3, 0)].into_iter().enumerate() {
        sqlx::query("INSERT INTO class_answers(id,work_id,goal_id,unit_key,request_key,request_hash,business_day,correct,question_type)
            SELECT gen_random_uuid(),w.id,g.id,g.unit_key,gen_random_uuid(),'hash',current_date,row_number() OVER (ORDER BY g.position)<=$3,'spelling'
            FROM class_works w JOIN class_goals g ON g.profile=w.profile AND g.task_id=w.task_id
            WHERE w.student_id=$1 ORDER BY g.position LIMIT $2")
            .bind(students[i]).bind(answered as i64).bind(correct as i64).execute(&pool).await.unwrap();
    }
    let base = format!("/api/v1/me/classes/{class}");
    let lists = student_read(&state, &me, &format!("{base}/wordlists")).await;
    assert_eq!(lists["items"][0]["interaction"], "platform");
    assert_eq!(lists["items"][1]["interaction"], "own");
    let result = student_read(&state, &me, &format!("{base}/wordlists?q=mine")).await;
    assert_eq!(result["total"], 1);
    assert_eq!(result["items"][0]["id"], json!(own));
    let members = format!("{base}/members");
    for invalid in ["page=0", "page_size=101", "sort=joined"] {
        assert_eq!(
            get(
                state.clone(),
                &format!("{members}?{invalid}"),
                Some(me.clone())
            )
            .await
            .0,
            422
        );
    }
    let ranks = student_read(&state, &me, &members).await;
    assert_eq!(ranks["total"], 6);
    assert_eq!(ranks["has_task"], true);
    let rows = ranks["items"].as_array().unwrap();
    assert_eq!(
        rows.iter().map(|r| r["rank"].as_i64()).collect::<Vec<_>>(),
        [Some(1), Some(2), Some(2), Some(4), Some(5), None]
    );
    assert_eq!(rows[0]["accuracy"], 89);
    assert_eq!(rows[2]["is_me"], true);
    assert_eq!(rows[2]["progress"], 60);
    assert_eq!(rows[4]["progress"], 0);
    assert!(rows[4]["accuracy"].is_null() && rows[5]["progress"].is_null());
    let filter = student_read(&state, &me, &format!("{members}?q=student3&page_size=2")).await;
    assert_eq!(filter["my_page"], 2);
    assert_eq!(filter["my_tied"], true);
    assert_eq!(filter["my_rank"], 2);
    assert_eq!(filter["items"][0]["rank"], 4);
    assert_eq!(filter["total"], 1);
    let sorted = student_read(&state, &me, &format!("{members}?sort=accuracy")).await;
    assert_eq!(sorted["my_rank"], 1);
    assert_eq!(sorted["my_tied"], false);
    assert!(sorted["items"][4]["rank"].is_null());
    assert_eq!(
        rows[0].as_object().unwrap().len(),
        9,
        "only public fields: {rows:?}"
    );
    assert!(!ranks.to_string().contains(&students[0].to_string()));
    let membership = rows[2]["id"].clone();
    sqlx::query("UPDATE teacher_profiles SET verified=false WHERE user_id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let summary = student_read(&state, &me, &base).await;
    assert_eq!(summary["active"], false);
    assert!(summary["code"].is_null() && summary["campus_name"].is_null());
    assert_eq!(summary["teacher_name"], "");
    assert_eq!(summary["member_count"], 0);
    assert_eq!(student_read(&state, &me, JOINED).await["items"][0], summary);
    let applications = student_read(&state, &me, "/api/v1/me/classes").await;
    assert_eq!(applications["items"][0]["status"], "approved");
    assert_eq!(applications["items"][0]["teacher_name"], "");
    assert!(applications["items"][0]["campus_name"].is_null());
    for suffix in [
        "tasks",
        "members",
        "wordlists",
        &format!("wordlists/{own}"),
        &format!("tasks/{class}"),
    ] {
        assert_eq!(
            get(state.clone(), &format!("{base}/{suffix}"), Some(me.clone()))
                .await
                .0,
            404
        );
    }
    assert_eq!(
        send(
            &state,
            "POST",
            &format!("{base}/leave"),
            &me,
            json!({"membership_id":membership})
        )
        .await
        .0,
        204
    );
    assert_eq!(student_read(&state, &me, JOINED).await["total"], 0);
    let former = student_read(&state, &me, "/api/v1/me/classes").await;
    assert_eq!(former["items"][0]["status"], "removed");
    assert_eq!(former["items"][0]["teacher_name"], "");
    assert!(former["items"][0]["campus_name"].is_null());
}

#[sqlx::test]
async fn check_in_counts_one_shared_assignment_and_caps_last_day(pool: PgPool) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let second = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO teacher_classes(id,name,code,teacher_id) VALUES($1,'二班','COUNT8',$2)",
    )
    .bind(second)
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())")
        .bind(second).bind(learner).execute(&pool).await.unwrap();
    let state = AppState::for_test(pool);
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    let mut draft = json!({"class_ids":[class,second],"name":"每日数字","kind":"daily","question_type":"spelling","wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":5});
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
    let overview = student_read(&state, &student, "/api/v1/me/study-overview").await;
    assert_eq!(overview["today"]["total"], 1);
    let work = &overview["featured"];
    assert_eq!(work["source"], "class");
    assert_eq!(work["action"], "start");
    let id: Uuid = serde_json::from_value(work["id"].clone()).unwrap();
    let path = format!("/api/v1/me/class-tasks/{id}");
    let details = student_read(&state, &student, &path).await;
    assert_eq!(details["class_names"].as_array().unwrap().len(), 2);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT started_at IS NULL FROM class_works WHERE id=$1")
            .bind(id)
            .fetch_one(&state.pool)
            .await
            .unwrap()
    );
    let peer = user(&state.pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'A1','BrE')",
    )
    .bind(peer)
    .execute(&state.pool)
    .await
    .unwrap();
    let peer_token = state.token_manager.generate(peer, "student").unwrap();
    assert_eq!(get(state.clone(), &path, Some(peer_token)).await.0, 404);
    let calendar = "/api/v1/me/check-ins";
    let month = student_read(&state, &student, calendar).await;
    let day = format!("{calendar}/{}", month["business_day"].as_str().unwrap());
    let before = student_read(&state, &student, &day).await;
    assert_eq!(
        before["tasks"],
        json!([{"source":"class","name":"每日数字","answered":0,"total":1}])
    );
    for verified in [false, true] {
        sqlx::query("UPDATE teacher_profiles SET verified=$2 WHERE user_id=$1")
            .bind(owner)
            .bind(verified)
            .execute(&state.pool)
            .await
            .unwrap();
        let projected = student_read(&state, &student, &day).await;
        assert_eq!(
            projected["day"]["total"],
            i32::from(verified),
            "{projected}"
        );
    }
    let work = student_read(&state, &student, "/api/v1/me/class-tasks").await;
    let id = work["items"][0]["id"].as_str().unwrap();
    let path = format!("/api/v1/me/class-tasks/{id}");
    let q = student_read(&state, &student, &format!("{path}/next")).await;
    let body = json!({"question_id":q["question"]["id"],"answer":"wrong","idempotency_key":Uuid::now_v7()});
    let (code, answer) = send(&state, "POST", &format!("{path}/answers"), &student, body).await;
    assert_eq!(code, 200, "{answer}");
    let after = student_read(&state, &student, &day).await;
    assert_eq!(after["day"]["status"], "completed", "{after}");
    assert_eq!(after["tasks"][0]["answered"], 1);
    assert_eq!(student_read(&state, &student, calendar).await["streak"], 1);
}

#[sqlx::test]
async fn check_in_stops_unanswered_work_when_teacher_is_deleted(pool: PgPool) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let teacher = state.token_manager.generate(owner, "student").unwrap();
    let student = state.token_manager.generate(learner, "student").unwrap();
    let mut body = json!({"class_ids":[class],"name":"数字","kind":"daily","question_type":"spelling","wordlist_ids":[list],"daily_count":1});
    let (status, preview) = send(
        &state,
        "POST",
        "/api/v1/teacher/tasks/preview",
        &teacher,
        body.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    body["fingerprint"] = preview["fingerprint"].clone();
    body["idempotency_key"] = json!(Uuid::now_v7());
    let (status, task) = send(&state, "POST", "/api/v1/teacher/tasks", &teacher, body).await;
    assert_eq!(status, 201, "{task}");
    let root = "/api/v1/me/check-ins";
    assert_eq!(
        student_read(&state, &student, root).await["days"][0]["total"],
        1
    );
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        student_read(&state, &student, root).await["days"][0]["status"],
        "rest"
    );
}

#[path = "assignment_v2.rs"]
mod assignment_v2;

#[path = "assignment_practice.rs"]
mod assignment_practice;

#[path = "assignment_reports.rs"]
mod assignment_reports;

#[sqlx::test]
async fn starter_missing_class_profile_requires_teacher_confirmation(pool: PgPool) {
    let (owner, learner, class, list) = class_task_fixture(pool.clone()).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(owner, "student").unwrap();
    let url = format!("{CLASSES}/{class}/wordlists");
    let make = |revision: i64| json!({"wordlist_ids":[list],"revision":revision,"refresh_ids":[]});
    let mut input = make(0);
    let p = send(
        &state,
        "POST",
        &format!("{url}/preview"),
        &token,
        input.clone(),
    )
    .await
    .1;
    input["fingerprint"] = p["fingerprint"].clone();
    input["idempotency_key"] = json!(Uuid::now_v7());
    assert_eq!(send(&state, "PUT", &url, &token, input).await.0, 204, "{p}");
    let prior: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM class_goals WHERE task_id=$1 AND profile NOT LIKE 'Pre-A1/%' ORDER BY id",
    )
    .bind(class)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(prior.len(), 12);
    let existing = state.token_manager.generate(learner, "student").unwrap();
    let original = student_read(&state, &existing, "/api/v1/me/class-tasks").await;
    let work = original["items"][0]["id"].as_str().unwrap();
    let issued = student_read(
        &state,
        &existing,
        &format!("/api/v1/me/class-tasks/{work}/next"),
    )
    .await;
    assert!(issued["question"]["id"].is_string(), "{issued}");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM class_goals WHERE task_id=$1 AND profile LIKE 'Pre-A1/%'"
        )
        .bind(class)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    let child = user(&pool).await;
    sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'Pre-A1','AmE')").bind(child).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO class_members(id,class_id,student_id,status,joined_at) VALUES(gen_random_uuid(),$1,$2,'approved',now())").bind(class).bind(child).execute(&pool).await.unwrap();
    let daily = json!({"class_ids":[class],"name":"练习","kind":"daily","question_type":"spelling","wordlist_ids":[list],"start_date":null,"end_date":null,"daily_count":1});
    let (status, summary) = send(
        &state,
        "POST",
        "/api/v1/teacher/tasks/preview",
        &token,
        daily,
    )
    .await;
    assert_eq!(status, 200, "{summary}");
    assert_eq!(
        summary["participating"], 1,
        "disabled pilot should not generate an extra profile"
    );
    let mut next = make(1);
    let preview = send(
        &state,
        "POST",
        &format!("{url}/preview"),
        &token,
        next.clone(),
    )
    .await
    .1;
    assert_eq!(preview["min_questions"], 0, "{preview}");
    assert!(
        preview.get("missing_starter_students").is_none(),
        "{preview}"
    );
    // Even an old teacher whose preview omits the warning must not commit zero supply.
    let mut old_confirmation = next.clone();
    old_confirmation["fingerprint"] = preview["fingerprint"].clone();
    old_confirmation["idempotency_key"] = json!(Uuid::now_v7());
    let (status, problem) = send(&state, "PUT", &url, &token, old_confirmation).await;
    assert_eq!(status, 422, "{problem}");
    let modern = |body: Value| {
        let req = Request::builder()
            .method("POST")
            .uri(format!("{url}/preview"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-tsz-next-pre-a1", "v1")
            .body(Body::from(body.to_string()))
            .unwrap();
        let router = tsz_rust::router(state.clone());
        async move {
            let response = router.oneshot(req).await.unwrap();
            assert_eq!(response.status(), 200);
            serde_json::from_slice::<Value>(
                &response.into_body().collect().await.unwrap().to_bytes(),
            )
            .unwrap()
        }
    };
    assert_eq!(modern(next.clone()).await["missing_starter_students"], 1);
    sqlx::query("UPDATE pre_a1_controls SET admitting=true")
        .execute(&pool)
        .await
        .unwrap();
    let preview = modern(next.clone()).await;
    assert_eq!(preview["min_questions"], 1, "{preview}");
    next["fingerprint"] = preview["fingerprint"].clone();
    next["idempotency_key"] = json!(Uuid::now_v7());
    assert_eq!(send(&state, "PUT", &url, &token, next.clone()).await.0, 204);
    assert_eq!(send(&state, "PUT", &url, &token, next).await.0, 204);
    let current: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM class_goals WHERE task_id=$1 AND profile NOT LIKE 'Pre-A1/%' ORDER BY id",
    )
    .bind(class)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(current, prior);
    let extra: Vec<String> = sqlx::query_scalar(
        "SELECT profile FROM class_goals WHERE task_id=$1 AND profile LIKE 'Pre-A1/%'",
    )
    .bind(class)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(extra, ["Pre-A1/AmE"]);
    let reply = json!({"question_id":issued["question"]["id"],"answer":"one","idempotency_key":Uuid::now_v7()});
    let (status, feedback) = send(
        &state,
        "POST",
        &format!("/api/v1/me/class-tasks/{work}/answers"),
        &existing,
        reply,
    )
    .await;
    assert_eq!(status, 200, "{feedback}");
    assert_eq!(feedback["correct"], true);
    let student = state.token_manager.generate(child, "student").unwrap();
    let (code, _) = send(
        &state,
        "POST",
        "/api/v1/me/learning-settings/promote",
        &student,
        json!({"target_level":"A1","idempotency_key":Uuid::now_v7()}),
    )
    .await;
    assert_eq!(code, 200);
    for (user, expected) in [(child, "Pre-A1/AmE"), (learner, "A1/BrE")] {
        let profile: String = sqlx::query_scalar(
            "SELECT profile FROM class_works WHERE task_id=$1 AND student_id=$2",
        )
        .bind(class)
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(profile, expected);
    }
}
