use sqlx::postgres::PgConnectOptions;
use sqlx::postgres::PgPoolOptions;
use sqlx::{ConnectOptions, PgPool};
use std::str::FromStr;
use std::time::Duration;

/// 从连接串建连接池。参数（连接数/超时）先给保守默认值。
pub async fn connect(database_url: &str) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(PgConnectOptions::from_str(database_url)?.disable_statement_logging())
        .await?;
    Ok(pool)
}
/// 判断 sqlx 错误是否为「撞了指定唯一约束」的 23505 冲突。
/// 只做判断不做映射——映射成哪个领域错误归各域自己。
pub fn is_unique_violation(e: &sqlx::Error, constraint: &str) -> bool {
    if let sqlx::Error::Database(db) = e {
        return db.code().as_deref() == Some("23505") && db.constraint() == Some(constraint);
    }
    false
}

/// 判断 sqlx 错误是否为指定外键约束的 23503；业务映射仍由各领域负责。
pub fn is_foreign_key_violation(e: &sqlx::Error, constraint: &str) -> bool {
    if let sqlx::Error::Database(db) = e {
        return db.code().as_deref() == Some("23503") && db.constraint() == Some(constraint);
    }
    false
}

/// Startup options remain DEFAULT inside transactions that restore lock_timeout.
pub async fn connect_runtime(database_url: &str) -> anyhow::Result<PgPool> {
    connect_with_practice(database_url, None, None).await
}

pub(crate) async fn connect_with_practice(
    database_url: &str,
    practice: Option<&crate::test_resources::TestResourcesConfig>,
    maximum: Option<std::num::NonZeroU16>,
) -> anyhow::Result<PgPool> {
    let mut options = PgConnectOptions::from_str(database_url)?
        .disable_statement_logging()
        .options([("statement_timeout", "10s"), ("lock_timeout", "3s")]);
    if let Some(config) = practice {
        let ids = |values: &[uuid::Uuid]| {
            values
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        };
        if !config.admins.is_empty() && !config.users.is_empty() {
            options = options.options([
                ("tsz.practice_users", ids(&config.users)),
                ("tsz.practice_admins", ids(&config.admins)),
            ]);
        }
    }
    Ok(PgPoolOptions::new()
        .max_connections(maximum.map_or(20, |n| u32::from(n.get())))
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?)
}
