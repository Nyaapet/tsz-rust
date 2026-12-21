mod avatar_support;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use tsz_rust::{
    state::AppState,
    user::{
        model::UserRole,
        repository::{NewUser, UserRepository},
    },
};
use uuid::Uuid;

async fn create_user(pool: &PgPool, role: UserRole) -> Uuid {
    UserRepository::new(pool.clone())
        .create(NewUser {
            id: Uuid::now_v7(),
            phone: Some("13800138000".into()),
            email: None,
            password_hash: "private-hash".into(),
            display_name: "Before".into(),
            first_role: role,
            registration_ip: None,
        })
        .await
        .unwrap()
        .id
}

async fn patch(state: &AppState, token: Option<&str>, body: String) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("PATCH")
        .uri("/api/v1/me")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn learning_request(
    state: &AppState,
    token: Option<&str>,
    settings: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(if settings.is_some() { "PUT" } else { "GET" })
        .uri(if settings.is_some() {
            "/api/v1/me/learning-settings"
        } else {
            "/api/v1/me"
        })
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(
            request
                .body(settings.map_or(Body::empty(), |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    (status, body)
}

async fn learning_write(
    state: &AppState,
    token: &str,
    method: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/api/v1/me/learning-settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[sqlx::test]
async fn first_confirmation_retry_cannot_overwrite_later_variant(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool);
    let token = state.token_manager.generate(id, "student").unwrap();
    let initial = json!({"cefr_level": "B1", "english_variant": "BrE"});
    let (status, body) =
        learning_write(&state, &token, "PATCH", json!({"english_variant":"AmE"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "learning_settings_required");
    assert_eq!(
        learning_write(&state, &token, "POST", initial.clone())
            .await
            .0,
        StatusCode::OK
    );
    let (status, body) = learning_write(
        &state,
        &token,
        "POST",
        json!({"cefr_level":"B2","english_variant":"AmE"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "cefr_level_locked");
    for invalid in [
        json!({}),
        json!({"english_variant":null}),
        json!({"english_variant":"unknown"}),
        json!({"english_variant":{"BrE":null}}),
    ] {
        assert_eq!(
            learning_write(&state, &token, "PATCH", invalid).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert_eq!(
        learning_write(&state, &token, "POST", initial.clone())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        learning_write(&state, &token, "PATCH", json!({"english_variant":"AmE"}))
            .await
            .0,
        StatusCode::OK
    );
    let (status, body) = learning_write(&state, &token, "POST", initial).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "learning_settings_already_initialized");
    let (status, _) = learning_write(
        &state,
        &token,
        "PATCH",
        json!({"cefr_level":"B2","english_variant":"BrE"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(
        me["learning_settings"],
        json!({"cefr_level":"B1","english_variant":"AmE"})
    );
}

#[sqlx::test]
async fn simultaneous_first_confirmations_preserve_one_complete_choice(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool);
    let token = state.token_manager.generate(id, "student").unwrap();
    let (first, second) = tokio::join!(
        learning_write(
            &state,
            &token,
            "POST",
            json!({"cefr_level":"B1","english_variant":"BrE"})
        ),
        learning_write(
            &state,
            &token,
            "POST",
            json!({"cefr_level":"B1","english_variant":"AmE"})
        ),
    );
    assert!(matches!(
        (first.0, second.0),
        (StatusCode::OK, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::OK)
    ));
    let winner = if first.0 == StatusCode::OK {
        first.1
    } else {
        second.1
    };
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["learning_settings"], winner["learning_settings"]);
}

#[sqlx::test]
async fn unchanged_variant_does_not_update_student_profile(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "student").unwrap();
    let initial = json!({"cefr_level":"B1","english_variant":"BrE"});
    assert_eq!(
        learning_write(&state, &token, "POST", initial.clone())
            .await
            .0,
        StatusCode::OK
    );
    sqlx::query("UPDATE student_profiles SET updated_at='2000-01-01 00:00:00+00' WHERE user_id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let before: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated_at FROM student_profiles WHERE user_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        learning_write(&state, &token, "PATCH", json!({"english_variant":"BrE"}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        learning_write(&state, &token, "PUT", initial).await.0,
        StatusCode::OK
    );
    let after: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated_at FROM student_profiles WHERE user_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before, after);
}

#[sqlx::test]
async fn learning_first_save_locks_level_but_variant_remains_editable(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "student").unwrap();
    let (status, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["onboarded"], false);
    assert_eq!(me["learning_settings"], Value::Null);
    assert_eq!(me["user"]["id"], id.to_string());
    assert!(me["user"].get("password_hash").is_none());
    let settings = json!({"cefr_level": "B1", "english_variant": "BrE"});
    for _ in 0..2 {
        let (status, body) = learning_request(&state, Some(&token), Some(settings.clone())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"learning_settings": settings, "onboarded": true})
        );
    }
    let (status, body) = learning_request(
        &state,
        Some(&token),
        Some(json!({"cefr_level": "B2", "english_variant": "AmE"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "cefr_level_locked");
    assert_eq!(body["field"], "cefr_level");
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["learning_settings"], settings);
    let changed = json!({"cefr_level": "B1", "english_variant": "AmE"});
    let (status, body) = learning_request(&state, Some(&token), Some(changed.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["learning_settings"], changed);
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["onboarded"], true);
    assert_eq!(me["learning_settings"], changed);
}

#[sqlx::test]
async fn learning_empty_existing_profile_can_complete_onboarding(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    sqlx::query("INSERT INTO student_profiles (user_id) VALUES ($1)")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::for_test(pool);
    let token = state.token_manager.generate(id, "student").unwrap();
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["onboarded"], false);
    let settings = json!({"cefr_level": "A2", "english_variant": "AmE"});
    let (status, body) = learning_request(&state, Some(&token), Some(settings.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["learning_settings"], settings);
}

#[sqlx::test]
async fn learning_concurrent_first_save_has_one_winning_level(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool);
    let token = state.token_manager.generate(id, "student").unwrap();
    let (first, second) = tokio::join!(
        learning_request(
            &state,
            Some(&token),
            Some(json!({"cefr_level": "A1", "english_variant": "BrE"}))
        ),
        learning_request(
            &state,
            Some(&token),
            Some(json!({"cefr_level": "C2", "english_variant": "AmE"}))
        ),
    );
    let (winner, loser) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(winner.0, StatusCode::OK);
    assert_eq!(loser.0, StatusCode::CONFLICT);
    assert_eq!(loser.1["code"], "cefr_level_locked");
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["learning_settings"], winner.1["learning_settings"]);
}

#[sqlx::test]
async fn learning_requires_student_role_and_strict_settings(pool: PgPool) {
    let id = create_user(&pool, UserRole::Teacher).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "teacher").unwrap();
    let settings = json!({"cefr_level": "C1", "english_variant": "AmE"});
    for body in [None, Some(settings.clone())] {
        let (status, _) = learning_request(&state, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["onboarded"], true);
    assert_eq!(me["learning_settings"], Value::Null);
    let (status, _) = learning_request(&state, Some(&token), Some(settings.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM student_profiles WHERE user_id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::query("INSERT INTO user_roles (user_id, role) VALUES ($1, 'student')")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["onboarded"], false);
    assert_eq!(me["active_role"], "teacher");
    for invalid in [
        json!({}),
        json!({"cefr_level": "B3", "english_variant": "BrE"}),
        json!({"cefr_level": "A1", "english_variant": "common"}),
        json!({"cefr_level": null, "english_variant": "BrE"}),
        json!({"cefr_level": {"A1": null}, "english_variant": "BrE"}),
        json!({"cefr_level": "A1", "english_variant": {"BrE": null}}),
        json!({"cefr_level": "A1"}),
        json!({"cefr_level": "A1", "english_variant": "BrE", "user_id": id}),
    ] {
        let (status, body) = learning_request(&state, Some(&token), Some(invalid.clone())).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{invalid}: {body}"
        );
        assert_eq!(body["code"], "invalid_request_body");
    }
    let (status, _) = learning_request(&state, Some(&token), Some(settings.clone())).await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query("UPDATE users SET security_version = security_version + 1 WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    for body in [None, Some(settings)] {
        let (status, _) = learning_request(&state, Some(&token), body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[sqlx::test]
async fn saves_own_name_and_returns_safe_complete_profile(pool: PgPool) {
    let id = create_user(&pool, UserRole::Teacher).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "teacher").unwrap();
    let (status, body) = patch(
        &state,
        Some(&token),
        json!({"display_name": "  新昵称😀  "}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"user": {
            "id": id, "display_name": "新昵称😀", "phone": "13800138000",
            "avatar_url": "", "roles": ["teacher"], "active_role": "teacher"
        }})
    );
    let saved = UserRepository::new(pool).get_by_id(&id).await.unwrap();
    assert_eq!(saved.display_name, "新昵称😀");
    assert_eq!(saved.password_hash, "private-hash");
    assert_eq!(saved.security_version, 0);
}

#[sqlx::test]
async fn valid_boundaries_retry_and_auth_me_are_compatible(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "student").unwrap();
    for name in [
        "字".repeat(50),
        "😀".repeat(50),
        "O'Brien & \"友\"".into(),
        "\u{0085}昵称\u{0085}".into(),
    ] {
        for _ in 0..2 {
            let (status, body) = patch(
                &state,
                Some(&token),
                json!({"display_name": name}).to_string(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["user"]["display_name"], name.trim());
        }
    }
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["display_name"], "昵称");
    assert!(body.get("user").is_none());
    assert!(body.get("email").is_none());
    assert_eq!(
        UserRepository::new(pool)
            .get_by_id(&id)
            .await
            .unwrap()
            .security_version,
        0
    );
}

#[sqlx::test]
async fn rejects_invalid_names_and_strict_json_without_writes(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "student").unwrap();
    for name in [
        "".into(),
        " \t\n".into(),
        "字".repeat(51),
        "😀".repeat(51),
        "<b>".into(),
        "a\u{0000}b".into(),
        "a\u{0085}b".into(),
        "\u{feff}昵称".into(),
        "👨\u{200d}👩".into(),
    ] {
        let (status, body) = patch(
            &state,
            Some(&token),
            json!({"display_name": name}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}: {body}");
        assert_eq!(body["code"], "invalid_display_name");
        assert_eq!(body["field"], "display_name");
    }
    for body in [
        json!({}),
        json!({"display_name": null}),
        json!({"display_name": 5}),
        json!({"display_name": "ok", "id": id}),
        json!({"display_name": "ok", "phone": "13900139000"}),
        json!({"display_name": "ok", "avatar_url": "x"}),
        json!({"display_name": "ok", "roles": ["teacher"]}),
        json!({"display_name": "ok", "email": "x@y.com"}),
        json!({"display_name": "ok", "active_role": "teacher"}),
    ] {
        let (status, body) = patch(&state, Some(&token), body.to_string()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["code"], "invalid_request_body");
    }
    let (status, body) = patch(&state, Some(&token), "{".into()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_json");
    let (status, body) = patch(
        &state,
        Some(&token),
        json!({"display_name": "a".repeat(2100)}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["code"], "payload_too_large");
    assert_eq!(
        UserRepository::new(pool)
            .get_by_id(&id)
            .await
            .unwrap()
            .display_name,
        "Before"
    );
}

#[sqlx::test]
async fn rejects_anonymous_admin_expired_and_stale_sessions(pool: PgPool) {
    use chrono::Duration;
    use tsz_rust::auth::{Realm, TokenManager};
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let admin = TokenManager::new("test-secret", Realm::Admin, Duration::minutes(15))
        .generate(id, "student")
        .unwrap();
    let expired = TokenManager::new("test-secret", Realm::Web, Duration::seconds(-3600))
        .generate(id, "student")
        .unwrap();
    let stale = state
        .token_manager
        .generate_with_version(id, "student", 1)
        .unwrap();
    let ghost = state
        .token_manager
        .generate(Uuid::now_v7(), "student")
        .unwrap();
    for token in [
        None,
        Some(admin.as_str()),
        Some(expired.as_str()),
        Some(stale.as_str()),
        Some(ghost.as_str()),
    ] {
        let (status, body) = patch(&state, token, json!({"display_name": "No"}).to_string()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "invalid_token");
    }
    sqlx::query("UPDATE users SET status = 'disabled' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let token = state.token_manager.generate(id, "student").unwrap();
    let (status, body) = patch(
        &state,
        Some(&token),
        json!({"display_name": "No"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "invalid_token");
    assert_eq!(
        UserRepository::new(pool)
            .get_by_id(&id)
            .await
            .unwrap()
            .display_name,
        "Before"
    );
}

#[sqlx::test]
async fn rechecks_security_after_http_authentication(pool: PgPool) {
    for change in [
        "UPDATE users SET status = 'disabled' WHERE id = $1",
        "UPDATE users SET security_version = security_version + 1 WHERE id = $1",
        "DELETE FROM users WHERE id = $1",
    ] {
        let id = create_user(&pool, UserRole::Student).await;
        let state = AppState::for_test(pool.clone());
        let token = state.token_manager.generate(id, "student").unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(futures_util::stream::once(async move {
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok::<_, std::io::Error>(json!({"display_name": "Not allowed"}).to_string())
        }));
        let request = Request::builder()
            .method("PATCH")
            .uri("/api/v1/me")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(body)
            .unwrap();
        let task = tokio::spawn(tsz_rust::router(state).oneshot(request));
        tokio::time::timeout(std::time::Duration::from_secs(10), entered_rx)
            .await
            .unwrap()
            .unwrap();
        sqlx::query(change).bind(id).execute(&pool).await.unwrap();
        release_tx.send(()).unwrap();
        let response = task.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(body["code"], "invalid_token");
        let name = sqlx::query_scalar::<_, String>("SELECT display_name FROM users WHERE id = $1")
            .bind(id)
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert!(name.is_none() || name.as_deref() == Some("Before"));
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[sqlx::test]
async fn profile_assembly_failure_after_commit_allows_safe_retry(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "student").unwrap();
    sqlx::raw_sql("CREATE FUNCTION hide_roles_after_update() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN ALTER TABLE user_roles RENAME TO hidden_user_roles; RETURN NEW; END $$; CREATE TRIGGER hide_roles AFTER UPDATE OF display_name ON users FOR EACH STATEMENT EXECUTE FUNCTION hide_roles_after_update();").execute(&pool).await.unwrap();
    let request = json!({"display_name": "Committed"}).to_string();
    let (status, body) = patch(&state, Some(&token), request.clone()).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["code"], "internal_error");
    assert_eq!(body["detail"], "internal error");
    assert!(!body.to_string().contains("user_roles"));
    let saved = UserRepository::new(pool.clone())
        .get_by_id(&id)
        .await
        .unwrap();
    assert_eq!(saved.display_name, "Committed");
    assert_eq!(saved.security_version, 0);
    sqlx::raw_sql(
        "DROP TRIGGER hide_roles ON users; ALTER TABLE hidden_user_roles RENAME TO user_roles;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = patch(&state, Some(&token), request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["user"]["display_name"], "Committed");
    assert_eq!(body["user"]["roles"], json!(["student"]));
}

#[sqlx::test]
async fn nickname_and_avatar_updates_preserve_each_other_and_retry_reads_current_profile(
    pool: PgPool,
) {
    let (state, auth, store) = avatar_support::setup(&pool).await;
    let token = state
        .token_manager
        .generate(auth.subject, "student")
        .unwrap();
    let first_key = avatar_support::upload(&state, &auth, store.as_ref()).await;
    let (status, _) = patch(
        &state,
        Some(&token),
        json!({"display_name": "Before avatar"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let first = tsz_rust::avatar::service::confirm(&state, &auth, &first_key)
        .await
        .unwrap();
    assert_eq!(first.display_name, "Before avatar");
    assert!(!first.avatar_url.is_empty());
    let (status, body) = patch(
        &state,
        Some(&token),
        json!({"display_name": "After avatar"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["user"]["avatar_url"], first.avatar_url);

    let second_key = avatar_support::upload(&state, &auth, store.as_ref()).await;
    let ((status, _), confirmed) = tokio::join!(
        patch(
            &state,
            Some(&token),
            json!({"display_name": "Concurrent😀"}).to_string(),
        ),
        tsz_rust::avatar::service::confirm(&state, &auth, &second_key),
    );
    assert_eq!(status, StatusCode::OK);
    let confirmed = confirmed.unwrap();
    assert_ne!(confirmed.avatar_url, first.avatar_url);
    let saved = UserRepository::new(pool.clone())
        .get_by_id(&auth.subject)
        .await
        .unwrap();
    assert_eq!(saved.display_name, "Concurrent😀");
    assert_eq!(saved.avatar_url, confirmed.avatar_url);
    assert_eq!(saved.security_version, 0);
    let retried = tsz_rust::avatar::service::confirm(&state, &auth, &first_key)
        .await
        .unwrap();
    assert_eq!(retried.display_name, saved.display_name);
    assert_eq!(retried.avatar_url, saved.avatar_url);
    let response = tsz_rust::router(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["display_name"], saved.display_name);
    assert_eq!(body["avatar_url"], saved.avatar_url);
    assert!(body.get("password_hash").is_none());
}

#[test]
fn openapi_declares_strict_request_and_wrapped_profile() {
    use utoipa::OpenApi;
    let spec = serde_json::to_value(tsz_rust::openapi::ApiDoc::openapi()).unwrap();
    for (path, method, statuses) in [
        (
            "/api/v1/me/avatar/upload-url",
            "post",
            vec!["500", "501", "503"],
        ),
        (
            "/api/v1/avatars/{id}",
            "get",
            vec!["404", "500", "501", "503"],
        ),
    ] {
        for status in statuses {
            assert!(spec["paths"][path][method]["responses"][status].is_object());
        }
    }
    let operation = &spec["paths"]["/api/v1/me"]["patch"];
    assert_eq!(
        operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/UpdateProfileResponse"
    );
    assert_eq!(
        spec["components"]["schemas"]["UpdateProfileRequest"]["additionalProperties"],
        false
    );
    assert_eq!(
        spec["components"]["schemas"]["UpdateProfileRequest"]["required"],
        json!(["display_name"])
    );
    assert_eq!(
        spec["paths"]["/api/v1/auth/me"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/UserProfile"
    );
}

#[sqlx::test]
async fn pre_a1_read_and_retry_preserves_level(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'Pre-A1','BrE') ON CONFLICT(user_id) DO UPDATE SET cefr_level='Pre-A1', english_variant='BrE'")
        .bind(id).execute(&pool).await.unwrap();
    let state = AppState::for_test(pool);
    let token = state.token_manager.generate(id, "student").unwrap();
    let initial = json!({"cefr_level":"Pre-A1","english_variant":"BrE"});
    let (status, body) = learning_write(&state, &token, "POST", initial.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["learning_settings"], initial);
    let (status, body) =
        learning_write(&state, &token, "PATCH", json!({"english_variant":"AmE"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["learning_settings"]["cefr_level"], "Pre-A1");
}

#[sqlx::test]
async fn pre_a1_sql_order_and_enrollment(pool: PgPool) {
    let levels = ["Pre-A1", "A1", "A2", "B1", "B2", "C1", "C2"];
    for (i, level) in levels.iter().enumerate() {
        let allowed: Vec<String> = sqlx::query_scalar("SELECT public.cefr_levels_through($1)")
            .bind(level)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(allowed, levels[..=i]);
    }
    check_initial_level(&pool, "POST").await;
}

#[sqlx::test]
async fn legacy_put_can_select_pre_a1_without_a_course(pool: PgPool) {
    check_initial_level(&pool, "PUT").await;
}

async fn check_initial_level(pool: &PgPool, method: &str) {
    let mut state = AppState::for_test(pool.clone());
    state.learning_skills_enabled = false;
    let id = create_user(pool, UserRole::Student).await;
    let token = state.token_manager.generate(id, "student").unwrap();
    let initial = json!({"cefr_level":"Pre-A1","english_variant":"BrE"});
    let (_, me) = learning_request(&state, Some(&token), None).await;
    assert_eq!(me["can_select_pre_a1"], true);
    let (status, body) = learning_write(&state, &token, method, initial.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, saved) = learning_request(&state, Some(&token), None).await;
    assert_eq!(saved["learning_settings"], initial);
    assert_ne!(saved["can_select_pre_a1"], true);
    let changed = json!({"cefr_level":"B1","english_variant":"BrE"});
    assert_eq!(
        learning_write(&state, &token, method, changed).await.0,
        StatusCode::CONFLICT
    );
}

async fn promote_pilot(state: &AppState, token: &str, key: Uuid) -> (StatusCode, Value) {
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/me/learning-settings/promote")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(
                    json!({"target_level":"A1","idempotency_key":key}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = response.status();
    (
        code,
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
            .unwrap_or(Value::Null),
    )
}

#[sqlx::test]
async fn pre_a1_promotion_is_serialized_and_replay_keeps_variant(pool: PgPool) {
    let id = create_user(&pool, UserRole::Student).await;
    let state = AppState::for_test(pool.clone());
    let token = state.token_manager.generate(id, "student").unwrap();
    let key = Uuid::now_v7();
    assert_eq!(
        promote_pilot(&state, &token, key).await.1["code"],
        "learning_settings_required"
    );
    sqlx::query("INSERT INTO student_profiles(user_id,cefr_level,english_variant) VALUES($1,'Pre-A1','BrE')").bind(id).execute(&pool).await.unwrap();
    let other = Uuid::now_v7();
    let (a, b) = tokio::join!(
        promote_pilot(&state, &token, key),
        promote_pilot(&state, &token, other)
    );
    let (ok, failed, retry) = if a.0 == StatusCode::OK {
        (a, b, key)
    } else {
        (b, a, other)
    };
    assert_eq!(ok.0, StatusCode::OK, "{ok:?}");
    assert_eq!(
        ok.1["learning_settings"],
        json!({"cefr_level":"A1","english_variant":"BrE"})
    );
    assert_eq!(failed.1["code"], "cefr_level_locked");
    assert_eq!(
        learning_write(&state, &token, "PATCH", json!({"english_variant":"AmE"}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        promote_pilot(&state, &token, retry).await.1["learning_settings"],
        json!({"cefr_level":"A1","english_variant":"AmE"})
    );
    assert_eq!(
        learning_write(
            &state,
            &token,
            "POST",
            json!({"cefr_level":"Pre-A1","english_variant":"BrE"})
        )
        .await
        .1["code"],
        "cefr_level_locked"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pre_a1_promotions WHERE user_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}
