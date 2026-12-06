use super::*;

#[sqlx::test]
async fn opened_spelling_hint_does_not_count_as_independent_recall(pool: PgPool) {
    let mut f = fixture(&pool).await;
    f.state.learning_memory_enabled = true;
    sqlx::query("INSERT INTO learning_memory_enrollments(user_id,enabled) VALUES($1,true)")
        .bind(f.auth.subject)
        .execute(&pool)
        .await
        .unwrap();
    for assisted in [true, false] {
        let mut input = json!({"question_type":"form_spelling_zh_to_en","practice_mode":"mastery_v1",
            "task_type":"longterm","wordlist_ids":[f.list],"daily_question_count":null,"schedule":null});
        let preview = structured_request(
            &f,
            "POST",
            "/api/v1/me/learning-plans/preview",
            input.clone(),
        )
        .await;
        input["idempotency_key"] = json!(Uuid::now_v7());
        input["name"] = json!("原形拼写");
        input["preview_fingerprint"] = preview["preview_fingerprint"].clone();
        let plan = structured_request(&f, "POST", "/api/v1/me/learning-plans", input).await;
        let run = structured_request(
            &f,
            "POST",
            &format!(
                "/api/v1/me/learning-plans/{}/runs",
                plan["task"]["id"].as_str().unwrap()
            ),
            learning_tasks_support::start_body(None),
        )
        .await;
        let qs = structured_request(
            &f,
            "GET",
            &format!(
                "/api/v1/me/learning-runs/{}/questions",
                run["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
        let question = &qs["items"][0];
        assert_eq!(question["form_spelling"], true);
        assert!(question.get("phonetic").is_none());
        assert!(question["feedback"].is_null());
        if assisted {
            let hint = structured_request(
                &f,
                "GET",
                &format!(
                    "/api/v1/me/learning-runs/{}/questions/{}/audio?accent=uk",
                    run["id"].as_str().unwrap(),
                    question["id"].as_str().unwrap()
                ),
                Value::Null,
            )
            .await;
            assert!(
                hint["phonetic"].as_str().is_some_and(|ipa| !ipa.is_empty()),
                "{hint}"
            );
        }
        let receipt = structured_request(
            &f,
            "POST",
            &learning_tasks_support::answer_path(&run),
            learning_tasks_support::answer_body(question, "apple"),
        )
        .await;
        assert_eq!(receipt["is_correct"], true, "{receipt}");
        let (opened, days, events): (bool,i16,i64) = sqlx::query_as(
            "SELECT EXISTS(SELECT FROM learning_question_spelling_hints h WHERE h.question_id=q.id), u.practice_success_days,
             (SELECT count(*) FROM learning_memory_events e WHERE e.answer_id=u.covered_answer_id)
             FROM learning_questions q JOIN learning_cycle_units u ON q.cycle_unit_id=u.id WHERE q.id=$1")
            .bind(question["id"].as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (opened, days, events),
            (assisted, i16::from(!assisted), i64::from(!assisted))
        );
    }
}
