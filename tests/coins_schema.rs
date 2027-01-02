#[allow(dead_code)]
mod coins_support;
use coins_support::{balance, reconciled, seed};
use sqlx::PgPool;
use tsz_rust::coins::{model::*, service};
use uuid::Uuid;
const DOWN: &str = include_str!("../migrations/20261006000000_coins.down.sql");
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
