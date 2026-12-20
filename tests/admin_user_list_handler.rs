//! `GET /api/v1/admin/users` 的路由与列表契约测试。

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use tsz_rust::{
    admin::{AdminRepository, AdminRole, NewAdmin},
    state::AppState,
};

async fn seed_admin(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    AdminRepository::new(pool.clone())
        .create(NewAdmin {
            id,
            phone: "13800138000".to_owned(),
            display_name: "测试管理员".to_owned(),
            password_hash: "hashed-pw".to_owned(),
            role: AdminRole::Admin,
            must_change_password: false,
            created_by_admin_id: None,
        })
        .await
        .expect("seed admin 应成功");
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'users.access',$1),($1,'users.read_basic',$1),($1,'users.read_sensitive',$1)")
        .bind(id).execute(pool).await.unwrap();
    id
}

async fn seed_user(pool: &PgPool, display_name: &str, roles: &[&str]) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        r#"
        INSERT INTO users (id, phone, password_hash, display_name, avatar_url)
        VALUES ($1, $2, 'hashed-pw', $3, '')
        "#,
    )
    .bind(id)
    .bind(format!("{}", id.as_u128()))
    .bind(display_name)
    .execute(pool)
    .await
    .expect("seed user 应成功");

    seed_user_roles(pool, id, roles).await;
    id
}

async fn seed_email_user(pool: &PgPool, display_name: &str, roles: &[&str]) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        r#"
        INSERT INTO users (id, email, password_hash, display_name, avatar_url)
        VALUES ($1, $2, 'hashed-pw', $3, '')
        "#,
    )
    .bind(id)
    .bind(format!("{id}@example.test"))
    .bind(display_name)
    .execute(pool)
    .await
    .expect("seed email user 应成功");

    seed_user_roles(pool, id, roles).await;
    id
}

async fn seed_user_roles(pool: &PgPool, user_id: Uuid, roles: &[&str]) {
    for role in roles {
        sqlx::query("INSERT INTO user_roles (user_id, role) VALUES ($1, $2)")
            .bind(user_id)
            .bind(role)
            .execute(pool)
            .await
            .expect("seed user role 应成功");
    }
}

fn admin_token(state: &AppState, id: Uuid) -> String {
    state
        .admin_token_manager
        .generate(id, AdminRole::Admin.as_str())
        .expect("签 admin token 应成功")
}

async fn get(state: &AppState, uri: &str, token: &str) -> (StatusCode, String) {
    let response = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[sqlx::test]
async fn user_list_redacts_contacts_and_does_not_search_them_without_sensitive_permission(
    pool: PgPool,
) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='users.read_sensitive'")
        .bind(admin).execute(&pool).await.unwrap();
    let phone_user = seed_user(&pool, "Alice", &["student"]).await;
    let email_user = seed_email_user(&pool, "Bob", &["student"]).await;
    let bearer = admin_token(&state, admin);
    let (status, body) = get(&state, "/api/v1/admin/users", &bearer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    for item in response["items"].as_array().unwrap() {
        assert!(item.get("phone").is_none(), "{item}");
        assert!(item.get("email").is_none(), "{item}");
    }
    for query in [
        phone_user.as_u128().to_string(),
        format!("{email_user}@example.test"),
    ] {
        let (status, body) = get(&state, &format!("/api/v1/admin/users?q={query}"), &bearer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(response["page"]["total"], 0);
        assert_eq!(response["items"], serde_json::json!([]));
    }
    let (status, body) = get(&state, "/api/v1/admin/users?q=Alice", &bearer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["page"]["total"],
        1
    );
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'users.read_sensitive',$1)")
        .bind(admin).execute(&pool).await.unwrap();
    let (status, body) = get(
        &state,
        &format!("/api/v1/admin/users?q={}", phone_user.as_u128()),
        &bearer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["page"]["total"], 1);
    assert_eq!(
        response["items"][0]["phone"],
        phone_user.as_u128().to_string()
    );
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = get(&state, "/api/v1/admin/users", &bearer).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["code"],
        "forbidden"
    );
}

#[sqlx::test]
async fn user_list_preserves_pagination_with_or_without_sensitive_permission(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    let bearer = admin_token(&state, admin);
    seed_user(&pool, "Alice", &["student"]).await;
    seed_user(&pool, "Bob", &["teacher"]).await;

    for read_sensitive in [true, false] {
        if !read_sensitive {
            sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='users.read_sensitive'")
                .bind(admin).execute(&pool).await.unwrap();
        }

        for (query, page, page_size, total, total_pages, item_count) in [
            ("", 1, 20, 2, 1, 2),
            ("page=2&page_size=1", 2, 1, 2, 2, 1),
            ("page=3&page_size=1", 3, 1, 2, 2, 0),
            ("q=absent&page=3&page_size=1", 3, 1, 0, 0, 0),
        ] {
            let (status, body) =
                get(&state, &format!("/api/v1/admin/users?{query}"), &bearer).await;
            assert_eq!(status, StatusCode::OK, "{query}: {body}");
            let response: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                response["page"],
                serde_json::json!({"page": page, "page_size": page_size, "total": total, "total_pages": total_pages}),
                "{query}: {body}"
            );
            assert_eq!(response["items"].as_array().unwrap().len(), item_count);
        }
    }
}

#[sqlx::test]
async fn user_list_uses_admin_users_path_and_documents_contract(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin_id = seed_admin(&pool).await;
    let token = admin_token(&state, admin_id);
    let alice_id = seed_user(&pool, "Alice 学员", &["teacher", "student"]).await;
    seed_user(&pool, "Bob 教师", &["teacher"]).await;

    let (status, body) = get(
        &state,
        "/api/v1/admin/users?role=student&q=Alice&registered_from=2020-01-01T00:00:00Z&registered_to=2030-01-01T00:00:00Z&page=1&page_size=20",
        &token,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "用户列表应返回 200：{body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["items"].as_array().unwrap().len(), 1);
    assert_eq!(json["items"][0]["id"], alice_id.to_string());
    assert_eq!(json["items"][0]["display_name"], "Alice 学员");
    assert_eq!(
        json["items"][0]["roles"],
        serde_json::json!(["student", "teacher"])
    );
    assert_eq!(json["items"][0]["status"], "active");
    assert_eq!(json["items"][0]["avatar_url"], "");
    assert_eq!(json["page"]["page"], 1);
    assert_eq!(json["page"]["page_size"], 20);
    assert_eq!(json["page"]["total"], 1);

    let (old_status, _) = get(&state, "/api/v1/admin/admins/users", &token).await;
    assert_eq!(
        old_status,
        StatusCode::FORBIDDEN,
        "普通业务授权不能访问管理员治理路径，即使请求方法本身不支持"
    );
}

#[sqlx::test]
async fn user_list_reads_learning_settings_and_requires_basic_permission(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    let configured = seed_user(&pool, "已配置", &["student"]).await;
    let unconfigured = seed_user(&pool, "未配置", &["student"]).await;
    let no_profile = seed_user(&pool, "无学生资料", &["teacher"]).await;
    sqlx::query("INSERT INTO student_profiles (user_id, cefr_level, english_variant) VALUES ($1, 'C1', 'BrE'), ($2, NULL, NULL)")
        .bind(configured).bind(unconfigured).execute(&pool).await.unwrap();
    let bearer = admin_token(&state, admin);

    for read_sensitive in [true, false] {
        if !read_sensitive {
            sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='users.read_sensitive'")
                .bind(admin).execute(&pool).await.unwrap();
        }
        let (status, body) = get(&state, "/api/v1/admin/users", &bearer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        let items = response["items"].as_array().unwrap();
        assert_eq!(items.len(), 3, "{body}");
        for (id, expected) in [
            (
                configured,
                serde_json::json!({"cefr_level": "C1", "english_variant": "BrE"}),
            ),
            (unconfigured, Value::Null),
            (no_profile, Value::Null),
        ] {
            let item = items
                .iter()
                .find(|item| item["id"] == id.to_string())
                .unwrap();
            assert_eq!(item.get("learning_settings"), Some(&expected), "{item}");
        }
    }

    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='users.read_basic'")
        .bind(admin).execute(&pool).await.unwrap();
    let (status, body) = get(&state, "/api/v1/admin/users", &bearer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    for item in response["items"].as_array().unwrap() {
        assert!(item.get("learning_settings").is_none(), "{item}");
    }
}

#[sqlx::test]
async fn user_list_reads_teacher_verification_without_inferring_from_roles(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    let verified = seed_user(&pool, "已认证", &["student", "teacher"]).await;
    let unverified = seed_user(&pool, "未认证", &["teacher"]).await;
    let no_profile = seed_user(&pool, "无教师资料", &["student"]).await;
    for (id, value) in [(verified, true), (unverified, false)] {
        sqlx::query("INSERT INTO teacher_profiles (user_id, verified) VALUES ($1, $2)")
            .bind(id)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
    }
    let (status, body) = get(&state, "/api/v1/admin/users", &admin_token(&state, admin)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    let items = response["items"].as_array().unwrap();
    for (id, expected) in [(verified, true), (unverified, false), (no_profile, false)] {
        let item = items
            .iter()
            .find(|item| item["id"] == id.to_string())
            .unwrap();
        assert_eq!(item["teacher_verified"], expected, "{item}");
    }
}

#[sqlx::test]
async fn user_list_rejects_inverted_registration_interval(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin_id = seed_admin(&pool).await;
    let token = admin_token(&state, admin_id);

    let (status, body) = get(
        &state,
        "/api/v1/admin/users?registered_from=2030-01-01T00:00:00Z&registered_to=2020-01-01T00:00:00Z",
        &token,
    )
    .await;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "反向时间区间应返回 400：{body}"
    );
}

#[sqlx::test]
async fn user_list_omits_absent_phone_and_email_instead_of_returning_null(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin_id = seed_admin(&pool).await;
    let token = admin_token(&state, admin_id);
    let phone_user_id = seed_user(&pool, "手机用户", &["student"]).await;
    let email_user_id = seed_email_user(&pool, "邮箱用户", &["teacher"]).await;

    let (status, body) = get(&state, "/api/v1/admin/users?page=1&page_size=20", &token).await;

    assert_eq!(status, StatusCode::OK, "用户列表应返回 200：{body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    let items = json["items"].as_array().expect("items 应为数组");

    let phone_user = items
        .iter()
        .find(|item| item["id"] == phone_user_id.to_string())
        .expect("列表应包含手机用户")
        .as_object()
        .expect("手机用户应为对象");
    assert!(phone_user["phone"].is_string());
    assert!(
        !phone_user.contains_key("email"),
        "纯手机用户不应返回 email:null"
    );

    let email_user = items
        .iter()
        .find(|item| item["id"] == email_user_id.to_string())
        .expect("列表应包含邮箱用户")
        .as_object()
        .expect("邮箱用户应为对象");
    assert!(email_user["email"].is_string());
    assert!(
        !email_user.contains_key("phone"),
        "纯邮箱用户不应返回 phone:null"
    );
}

#[sqlx::test]
async fn list_only_permission_does_not_disclose_basic_profile_or_filter_roles(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    let user = seed_user(&pool, "名单用户", &["teacher"]).await;
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key <> 'users.access'")
        .bind(admin).execute(&pool).await.unwrap();
    let bearer = admin_token(&state, admin);
    for path in [
        "/api/v1/admin/users".to_string(),
        format!("/api/v1/admin/users/{user}"),
    ] {
        let (status, body) = get(&state, &path, &bearer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        let item = response.get("items").map_or(&response, |items| &items[0]);
        assert_eq!(item["display_name"], "名单用户");
        assert!(item["created_at"].is_string());
        for key in [
            "avatar_url",
            "roles",
            "teacher_verified",
            "status",
            "updated_at",
            "phone",
            "email",
        ] {
            assert!(item.get(key).is_none(), "leaked {key}: {item}");
        }
    }
    assert_eq!(
        get(&state, "/api/v1/admin/users?role=teacher", &bearer)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    for path in [
        "coin-wallet",
        "coin-entries",
        "identity-documents",
        "registration-region",
    ] {
        assert_eq!(
            get(
                &state,
                &format!("/api/v1/admin/users/{user}/{path}"),
                &bearer
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'users.read_coin_entries',$1)")
        .bind(admin).execute(&pool).await.unwrap();
    let (status, body) = get(
        &state,
        &format!("/api/v1/admin/users/{user}/coin-entries"),
        &bearer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        get(
            &state,
            &format!("/api/v1/admin/users/{user}/coin-wallet"),
            &bearer
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'users.read_coin_balance',$1)")
        .bind(admin).execute(&pool).await.unwrap();
    let (status, body) = get(
        &state,
        &format!("/api/v1/admin/users/{user}/coin-wallet"),
        &bearer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["balance"],
        "0"
    );
    assert_eq!(
        get(
            &state,
            &format!("/api/v1/admin/users/{}/coin-wallet", Uuid::now_v7()),
            &bearer
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn registration_region_requires_its_own_permission_and_never_exposes_ip(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    let user = seed_user(&pool, "地区用户", &["student"]).await;
    let bearer = admin_token(&state, admin);
    let path = format!("/api/v1/admin/users/{user}/registration-region");
    sqlx::query("UPDATE users SET registration_ip='220.181.38.148' WHERE id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(get(&state, &path, &bearer).await.0, StatusCode::FORBIDDEN);
    // 地区读取不依赖基本资料或联系方式的授权。
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key <> 'users.access'")
        .bind(admin).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'users.read_registration_region',$1)")
        .bind(admin).execute(&pool).await.unwrap();
    let (status, body) = get(&state, &path, &bearer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        serde_json::json!({
            "city": "北京", "status": "resolved"
        })
    );
    for uri in [
        "/api/v1/admin/users".to_owned(),
        format!("/api/v1/admin/users/{user}"),
    ] {
        let (status, body) = get(&state, &uri, &bearer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("220.181.38.148"));
        assert!(!body.contains("registration_ip"));
        assert!(!body.contains("北京"));
    }
    assert_eq!(
        get(
            &state,
            &format!("/api/v1/admin/users/{}/registration-region", Uuid::now_v7()),
            &bearer
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='users.read_registration_region'")
        .bind(admin).execute(&pool).await.unwrap();
    assert_eq!(get(&state, &path, &bearer).await.0, StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn registration_region_distinguishes_missing_ip_from_unknown_city(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) VALUES ($1,'users.read_registration_region',$1)")
        .bind(admin).execute(&pool).await.unwrap();
    let user = seed_user(&pool, "历史用户", &["student"]).await;
    let path = format!("/api/v1/admin/users/{user}/registration-region");
    let bearer = admin_token(&state, admin);
    let (status, body) = get(&state, &path, &bearer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        serde_json::json!({
            "city": null, "status": "not_recorded"
        })
    );
    for ip in ["127.0.0.1", "192.168.1.1", "invalid"] {
        sqlx::query("UPDATE users SET registration_ip=$2 WHERE id=$1")
            .bind(user)
            .bind(ip)
            .execute(&pool)
            .await
            .unwrap();
        let (status, body) = get(&state, &path, &bearer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            serde_json::json!({
                "city": null, "status": "unknown"
            })
        );
    }
}

#[sqlx::test]
async fn presence_filters_before_paging_with_both_contact_scopes(pool: PgPool) {
    let state = AppState::for_test(pool.clone());
    let admin = seed_admin(&pool).await;
    let bearer = admin_token(&state, admin);
    let online = seed_user(&pool, "Alice", &["student"]).await;
    seed_user(&pool, "Alan", &["student"]).await;
    let token = state.token_manager.generate(online, "student").unwrap();
    let stream = tsz_rust::router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/v1/me/notifications/events")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    for sensitive in [true, false] {
        if !sensitive {
            sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='users.read_sensitive'").bind(admin).execute(&pool).await.unwrap();
        }
        for (flag, name) in [(true, "Alice"), (false, "Alan")] {
            let (status, body) = get(
                &state,
                &format!("/api/v1/admin/users?is_online={flag}&page_size=1&role=student&q=Al"),
                &bearer,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let data: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(data["online_count"], 1);
            assert_eq!(data["page"]["total"], 1);
            assert_eq!(data["items"][0]["display_name"], name);
            assert_eq!(data["items"][0]["is_online"], flag);
            assert_eq!(data["items"][0]["phone"].is_string(), sensitive);
        }
    }
}
