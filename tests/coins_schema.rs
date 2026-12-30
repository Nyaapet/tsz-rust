mod coins_support;
use coins_support::*;
use sqlx::PgPool;
use tsz_rust::coins::{model::*, service};
use uuid::Uuid;
const UP: &str = include_str!("../migrations/20261006000000_coins.up.sql");
const DOWN: &str = include_str!("../migrations/20261006000000_coins.down.sql");
#[sqlx::test]
async fn empty_roundtrip_and_constraints(pool: PgPool) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../migrations/20261220160000_public_choice_draws.down.sql"),
        "\n",
        include_str!("../migrations/20261220143000_initial_choice_batches.down.sql"),
        "\n",
        include_str!("../migrations/20261216110000_choice_preview_catalogue_version.down.sql"),
        "\n",
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/recognition_support/down.rs"
        )),
        include_str!("../migrations/20261214060000_private_recommendations.down.sql"),
        "\n",
        include_str!("../migrations/20261214050000_private_multiselect_reviews.down.sql"),
        "\n",
        include_str!("../migrations/20261214030000_private_practice.down.sql"),
        "\n",
        include_str!("../migrations/20261220110004_class_dictation_check_ins.down.sql"),
        "\n",
        include_str!("../migrations/20261220110003_class_skill_practice.down.sql"),
        "\n",
        include_str!("../migrations/20261220110002_assignment_reports.down.sql"),
        "\n",
        include_str!("../migrations/20261220110001_class_assignments.down.sql"),
        "\n",
        include_str!("../migrations/20261217131100_class_task_question_types.down.sql"),
        "\n",
        include_str!("../migrations/20261217131000_class_task_daily_count.down.sql"),
        "\n",
        include_str!("../migrations/20261214020000_class_learning.down.sql"),
        "\n",
        include_str!("../migrations/20261208104500_multiselect_topic_recall.down.sql"),
        "\n",
        include_str!("../migrations/20261208103000_multiselect_evidence.down.sql"),
        "\n",
        include_str!("../migrations/20261207112000_multiselect_review_jobs.down.sql"),
        "\n",
        include_str!("../migrations/20261207110000_remove_multiselect_contrasts.down.sql"),
        "\n",
        include_str!("../migrations/20261206150500_structured_gloss_recall.down.sql"),
        "\n",
        include_str!("../migrations/20261203090000_lexicon_next_consumers.down.sql"),
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261126020000_assessed_learning_sources.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261023090000_wordlist_custom_audio.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261018060000_qualified_invitation_rewards.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261007020000_learning_rewards.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261006050000_wordlist_tips.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261006030000_invitations.down.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(DOWN).execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(UP).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let owner = seed(&pool, OwnerType::User, Uuid::now_v7()).await;
    credit(&pool, owner, 10, "initial").await;
    for statement in [
        "UPDATE coin_wallets SET balance=-1",
        "UPDATE coin_wallets SET status='closed'",
        "UPDATE coin_wallets SET owner_type='teacher'",
        "UPDATE coin_entries SET delta=0",
        "UPDATE coin_entries SET balance_after=-1",
        "DELETE FROM coin_wallets",
        "DELETE FROM coin_operations",
        "INSERT INTO coin_wallets (id,owner_type,owner_id) SELECT gen_random_uuid(),owner_type,owner_id FROM coin_wallets",
        "INSERT INTO coin_entries (wallet_id,operation_id,delta,balance_after) SELECT wallet_id,operation_id,delta,balance_after FROM coin_entries",
        "INSERT INTO coin_operations SELECT gen_random_uuid(),kind,actor_type,actor_id,idempotency_scope,idempotency_key,request_hash,source_type,source_id,reason,evidence_ref,created_at FROM coin_operations",
    ] {
        assert!(
            sqlx::query(statement).execute(&pool).await.is_err(),
            "{statement}"
        );
    }
    let mut tx = pool.begin().await.unwrap();
    assert!(sqlx::raw_sql(DOWN).execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
    assert_eq!(balance(&pool, owner).await, "10");
    reconciled(&pool).await;
}
#[sqlx::test]
async fn down_keeps_zero_balance_lifecycle_evidence(pool: PgPool) {
    let owner = seed(&pool, OwnerType::User, Uuid::now_v7()).await;
    let mut tx = pool.begin().await.unwrap();
    service::pause_in(&mut tx, owner).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(sqlx::raw_sql(DOWN).execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
    assert_eq!(balance(&pool, owner).await, "0");
    reconciled(&pool).await;
}
