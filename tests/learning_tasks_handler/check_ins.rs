use super::*;

const ROOT: &str = "/api/v1/me/check-ins";

#[sqlx::test]
async fn check_in_only_daily_and_counts_wrong_answers(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    create(&state, &auth, list, "longterm").await;
    let (code, month) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(code, 200, "{month}");
    assert_eq!(month["days"][0]["status"], "rest");
    let day = format!("{ROOT}/{}", month["business_day"].as_str().unwrap());
    let task = create(&state, &auth, list, "daily").await;
    let (_, before) = call(&state, &auth, "GET", &day, Value::Null).await;
    assert_eq!(before["day"]["total"], 2, "{before}");
    assert_eq!(before["day"]["status"], "in_progress");
    let run = start(&state, &auth, &task).await;
    let items = questions(&state, &auth, &run).await;
    for (index, q) in items["items"].as_array().unwrap().iter().enumerate() {
        let body = answer_body(q, "wrong");
        for _ in 0..2 {
            let (code, v) = call(&state, &auth, "POST", &answer_path(&run), body.clone()).await;
            assert_eq!(code, 200, "{v}");
        }
        let (_, d) = call(&state, &auth, "GET", &day, Value::Null).await;
        assert_eq!(d["day"]["answered"], index + 1, "{d}");
        assert_eq!(d["tasks"][0]["source"], "personal");
    }
    let (_, month) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(month["completed_days"], 1, "{month}");
    assert_eq!(month["streak"], 1);
    create(&state, &auth, list, "daily").await;
    let (_, changed) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(changed["days"][0]["total"], 4);
    assert_eq!(changed["streak"], 0);
    for path in [
        "/2026-04-31",
        "?month=2026-13",
        "?month=2026-1",
        "?user_id=42",
    ] {
        assert_eq!(
            call(&state, &auth, "GET", &format!("{ROOT}{path}"), Value::Null)
                .await
                .0,
            400
        );
    }
    assert_eq!(
        call(
            &state,
            &auth,
            "GET",
            &format!("{ROOT}/2001-01-01"),
            Value::Null
        )
        .await
        .0,
        404
    );
}

#[sqlx::test]
async fn check_in_frozen_history_rest_streak_and_account_isolation(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    let today: chrono::NaiveDate = sqlx::query_scalar("SELECT check_in_day(clock_timestamp())")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (before, after): (chrono::NaiveDate, chrono::NaiveDate) = sqlx::query_as(
        "SELECT check_in_day('2027-01-01 03:59:59+08'),check_in_day('2027-01-01 04:00:00+08')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before.to_string(), "2026-12-31");
    assert_eq!(after.to_string(), "2027-01-01");
    // Simulate the calendar being in service for more than a month.
    sqlx::query("UPDATE check_in_calendar SET enabled_day=$1::date-45")
        .bind(today)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET created_at=created_at-interval '46 days' WHERE id=$1")
        .bind(auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    let task = create(&state, &auth, list, "daily").await;
    let tid: Uuid = serde_json::from_value(task["id"].clone()).unwrap();
    sqlx::query("UPDATE check_in_slots SET starts_on=$2::date-38 WHERE task_id=$1")
        .bind(tid)
        .bind(today)
        .execute(&pool)
        .await
        .unwrap();
    // No visits for 38 days. An archive today cannot erase yesterday's obligation.
    let path = format!("/api/v1/me/learning-tasks/{tid}/archive");
    let (code, res) = call(&state, &auth, "POST", &path, json!({"expected_revision":1})).await;
    assert_eq!(code, 200, "{res}");
    let past = today - chrono::Duration::days(35);
    let (_, prior) = call(
        &state,
        &auth,
        "GET",
        &format!("{ROOT}?month={}", past.format("%Y-%m")),
        Value::Null,
    )
    .await;
    assert!(
        prior["days"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["date"] == past.to_string() && row["status"] == "incomplete")
    );
    let (_, old) = call(&state, &auth, "GET", &format!("{ROOT}/{past}"), Value::Null).await;
    assert_eq!(old["tasks"][0]["name"], "真实练习");
    let (_, other) = account_deletion_support::setup_bound(&pool).await;
    sqlx::query(
        "INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES ($1,'A1','BrE')",
    )
    .bind(other.subject)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        call(
            &state,
            &other,
            "GET",
            &format!("{ROOT}/{past}"),
            Value::Null
        )
        .await
        .0,
        404
    );

    // Two completed days separated by rest and followed by rest; the previous
    // missed day breaks the earlier streak. Today's work is not due yet.
    sqlx::query("UPDATE check_in_slots SET ends_before=$2::date-5 WHERE task_id=$1")
        .bind(tid)
        .bind(today)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO check_in_slots SELECT $1,'class',gen_random_uuid(),$2::date-i,$2::date-i+1,'已完成',1,1 FROM unnest(ARRAY[40,5,2]) i")
        .bind(auth.subject).bind(today).execute(&pool).await.unwrap();
    let (_, m) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(m["streak"], 2, "{m}");
    assert_eq!(
        m["days"].as_array().unwrap().last().unwrap()["status"],
        "rest"
    );
    create(&state, &auth, list, "daily").await;
    let (_, m) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(m["streak"], 2);
    let (_, m) = call(&state, &other, "GET", ROOT, Value::Null).await;
    assert_eq!(m["streak"], 0);
    assert_eq!(m["days"].as_array().unwrap().len(), 1);
    let mut tx = pool.begin().await.unwrap();
    assert!(
        sqlx::raw_sql(include_str!(
            "../../migrations/20261218100000_student_check_ins.down.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap_err()
        .to_string()
        .contains("retained check-in history")
    );
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn check_in_does_not_require_unstartable_legacy_work(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    let mut input = create_body(list, "daily");
    input["daily_question_count"] = json!(3);
    let (status, task) = call(&state, &auth, "POST", "/api/v1/me/learning-tasks", input).await;
    assert_eq!(status, 200, "{task}");
    let (_, month) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(month["days"][0]["status"], "rest", "{month}");
    let entry: Uuid =
        sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
            .bind(list)
            .fetch_one(&pool)
            .await
            .unwrap();
    let extra = wordlists_support::next::full_entry(&pool, "banana").await;
    for (rev, items, total) in [(1, vec![entry, extra], 3), (2, vec![entry], 0)] {
        let (status,res)=call(&state,&auth,"PUT",&format!("/api/v1/me/wordlists/{list}"),json!({"expected_revision":rev,"content":{"name":"变更题量","entry_ids":items},"note_updates":[]})).await;
        assert_eq!(status, 200, "{res}");
        let (_, cal) = call(&state, &auth, "GET", ROOT, Value::Null).await;
        assert_eq!(cal["days"][0]["total"], total, "{cal}");
        if rev == 1 {
            sqlx::query("UPDATE student_profiles SET english_variant='AmE' WHERE user_id=$1")
                .bind(auth.subject)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE learning_tasks SET name='切换英语偏好' WHERE user_id=$1")
                .bind(auth.subject)
                .execute(&pool)
                .await
                .unwrap();
            let (_, cal) = call(&state, &auth, "GET", ROOT, Value::Null).await;
            assert_eq!(cal["days"][0]["total"], 3, "{cal}");
            start(&state, &auth, &task).await;
        }
    }
}

#[sqlx::test]
async fn check_in_entry_loss_exempts_remaining_questions(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    let task = create(&state, &auth, list, "daily").await;
    start(&state, &auth, &task).await;
    let entry = sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .fetch_one(&pool)
        .await
        .unwrap();
    wordlists_support::next::set_archived(&pool, entry, true).await;
    let (_, month) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(month["days"][0]["status"], "rest", "{month}");
}

#[sqlx::test]
async fn check_in_existing_daily_task_starts_on_launch_without_opening_it(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    sqlx::raw_sql(concat!(
        include_str!("../../migrations/20261220110004_class_dictation_check_ins.down.sql"),
        "\n",
        include_str!("../../migrations/20261220110003_class_skill_practice.down.sql"),
        "\n",
        include_str!("../../migrations/20261220110002_assignment_reports.down.sql"),
        "\n",
        include_str!("../../migrations/20261220110001_class_assignments.down.sql"),
        "\n",
        include_str!("../../migrations/20261218100000_student_check_ins.down.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,daily_question_count,create_key,create_hash,created_at)
         VALUES(gen_random_uuid(),$1,'已安排的旧任务','daily',ARRAY[$2::uuid],2,gen_random_uuid(),'hash',now()-interval '3 days')")
        .bind(auth.subject).bind(list).execute(&pool).await.unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../../migrations/20261218100000_student_check_ins.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110001_class_assignments.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110002_assignment_reports.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110003_class_skill_practice.up.sql"),
        "\n",
        include_str!("../../migrations/20261220110004_class_dictation_check_ins.up.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    for _ in 0..2 {
        tsz_rust::check_ins::backfill(&pool).await.unwrap();
    }
    let (code, month) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(code, 200, "{month}");
    assert_eq!(month["days"].as_array().unwrap().len(), 1);
    assert_eq!(month["days"][0]["total"], 2, "{month}");
}

#[sqlx::test]
async fn check_in_follows_public_list_owner_without_rewriting_elapsed_days(pool: PgPool) {
    let (_, owner, list) = setup(&pool).await;
    publish_list(&pool, list).await;
    let (state, student) = borrower(&pool).await;
    let task = create(&state, &student, list, "daily").await;
    start(&state, &student, &task).await;
    let tid: Uuid = serde_json::from_value(task["id"].clone()).unwrap();
    sqlx::query("INSERT INTO check_in_slots SELECT user_id,source,task_id,starts_on-1,starts_on,name,0,total
        FROM check_in_slots WHERE task_id=$1 AND starts_on=check_in_day(now())")
        .bind(tid).execute(&pool).await.unwrap();
    for (status, total) in [("disabled", 0), ("active", 2)] {
        sqlx::query("UPDATE users SET status=$2 WHERE id=$1")
            .bind(owner.subject)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        let (_, calendar) = call(&state, &student, "GET", ROOT, Value::Null).await;
        assert_eq!(calendar["days"][0]["total"], total, "{calendar}");
    }
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(owner.subject)
        .execute(&pool)
        .await
        .unwrap();
    let remaining: Vec<(i32, bool)> = sqlx::query_as(
        "SELECT total,ends_before=check_in_day(now()) FROM check_in_slots WHERE task_id=$1",
    )
    .bind(tid)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, vec![(2, true)]);
}

#[sqlx::test]
async fn check_in_source_update_does_not_lock_the_borrowers_account(pool: PgPool) {
    let (_, _, list) = setup(&pool).await;
    publish_list(&pool, list).await;
    let (state, student) = borrower(&pool).await;
    create(&state, &student, list, "daily").await;
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(student.subject)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let mut writer = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout='500ms'")
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query("UPDATE wordlists SET revision=revision+1 WHERE id=$1")
        .bind(list)
        .execute(&mut *writer)
        .await
        .unwrap();
    writer.commit().await.unwrap();
    reader.rollback().await.unwrap();
}

#[sqlx::test]
async fn check_in_legacy_losing_answered_sources_does_not_leave_an_impossible_batch(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    let keep: Uuid = sqlx::query_scalar("SELECT entry_id FROM wordlist_items WHERE wordlist_id=$1")
        .bind(list)
        .fetch_one(&pool)
        .await
        .unwrap();
    let removed = wordlists_support::next::full_entry(&pool, "banana").await;
    let path = format!("/api/v1/me/wordlists/{list}");
    let (status,result)=call(&state,&auth,"PUT",&path,
        json!({"expected_revision":1,"content":{"name":"四道题","entry_ids":[keep,removed]},"note_updates":[]})).await;
    assert_eq!(status, 200, "{result}");
    let mut input = create_body(list, "daily");
    input["daily_question_count"] = json!(4);
    let (status, task) = call(&state, &auth, "POST", "/api/v1/me/learning-tasks", input).await;
    assert_eq!(status, 200, "{task}");
    let run = start(&state, &auth, &task).await;
    let r: Uuid = serde_json::from_value(run["id"].clone()).unwrap();
    let qs: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM learning_questions WHERE run_id=$1 AND entry_id=$2")
            .bind(r)
            .bind(removed)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(qs.len(), 2);
    for q in qs {
        let (code, answer) = call(
            &state,
            &auth,
            "POST",
            &answer_path(&run),
            answer_body(&json!({"id":q}), "banana"),
        )
        .await;
        assert_eq!(code, 200, "{answer}");
    }
    let (status,result)=call(&state,&auth,"PUT",&path,
        json!({"expected_revision":2,"content":{"name":"两道题","entry_ids":[keep]},"note_updates":[]})).await;
    assert_eq!(status, 200, "{result}");
    let (_, cal) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(cal["days"][0]["answered"], 2, "{cal}");
    assert_eq!(cal["days"][0]["total"], 2, "{cal}");
}

#[sqlx::test]
async fn check_in_legacy_skips_lists_above_the_start_limit(pool: PgPool) {
    let (state, auth, list) = setup(&pool).await;
    create(&state, &auth, list, "daily").await;
    let admin = wordlists_support::admin(&pool).await;
    sqlx::query("WITH entries AS (
        INSERT INTO lexicon.entries(id,content_schema_version,language,kind,detection_snapshot,created_by_admin_id,updated_by_admin_id)
        SELECT gen_random_uuid(),3,'en','word','{}',$1,$1 FROM generate_series(1,1000) RETURNING id
    ) INSERT INTO wordlist_items(wordlist_id,entry_id,position)
    SELECT $2,id,row_number() OVER () FROM entries").bind(admin).bind(list).execute(&pool).await.unwrap();
    sqlx::query("UPDATE wordlists SET revision=revision+1 WHERE id=$1")
        .bind(list)
        .execute(&pool)
        .await
        .unwrap();
    let (_, cal) = call(&state, &auth, "GET", ROOT, Value::Null).await;
    assert_eq!(cal["days"][0]["status"], "rest", "{cal}");
}
