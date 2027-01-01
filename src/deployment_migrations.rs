use anyhow::{Context, ensure};
use serde::Serialize;
use sqlx::PgPool;

#[derive(Debug, Serialize)]
pub struct UndoReport {
    pub previous_version: i64,
    pub target_version: i64,
    pub current_version: i64,
}

/// 只读构建事实：不加载配置、不连接数据库，也不执行迁移。
pub fn info() -> serde_json::Value {
    let migrator = sqlx::migrate!("./migrations");
    let migrations: Vec<_> = migrator
        .iter()
        .map(|migration| {
            serde_json::json!({
                "version": migration.version,
                "direction": if migration.migration_type.is_up_migration() { "up" } else { "down" },
                "checksum": migration.checksum.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
                "transactional": !migration.no_tx,
            })
        })
        .collect();
    serde_json::json!({ "schema_version": 1, "migrations": migrations })
}

/// 撤销一次失败部署新引入的迁移。调用方必须先停止所有业务写入，并提供部署前后
/// 两个精确版本；全部 down migration 与迁移账本更新在一个外层事务里提交。
pub async fn undo(
    pool: &PgPool,
    target_version: i64,
    expected_version: i64,
) -> anyhow::Result<UndoReport> {
    ensure!(
        target_version > 0,
        "target migration version must be positive"
    );
    ensure!(
        expected_version > target_version,
        "expected migration version must be newer than target"
    );

    let migrator = sqlx::migrate!("./migrations");
    ensure!(
        migrator.version_exists(target_version),
        "target migration version is not embedded in this binary"
    );
    ensure!(
        migrator.version_exists(expected_version),
        "expected migration version is not embedded in this binary"
    );

    let mut transaction = pool.begin().await?;
    let previous_version: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
    )
    .fetch_one(&mut *transaction)
    .await
    .context("failed to read current migration version")?;
    ensure!(
        previous_version == expected_version,
        "database migration version does not match the failed deployment"
    );

    // 该目标起已支持下面全部历史字段；较新的 down 由各自迁移的数据守卫保护。
    let incompatible_payloads: i64 = if target_version >= 20260917120000 {
        0
    } else {
        sqlx::query_scalar(
        r#"
        SELECT
            (SELECT count(*)
             FROM lexicon.entry_editor_projection
             WHERE jsonb_path_exists(forms, '$.**.text_links'::jsonpath)
                OR jsonb_path_exists(meanings, '$.**.text_links'::jsonpath)
                OR jsonb_path_exists(forms, '$.**.audio_assets'::jsonpath)
                OR jsonb_path_exists(meanings, '$.**.audio_assets'::jsonpath)
                OR jsonb_path_exists(forms, '$.**.actual_pron_rich'::jsonpath)
                OR jsonb_path_exists(forms, '$.pos[*] ? (!(exists (@.dialect_rules)))'::jsonpath)
                OR jsonb_path_exists(meanings, '$.**.senses[*].form_group_id'::jsonpath)
                OR jsonb_path_exists(meanings, '$.**.senses[*].form_group_ids'::jsonpath)
                OR jsonb_path_exists(
                     meanings,
                     '$.**.band ? (@ == "word_for_word" || @ == "balanced_fluency"
                        || @ == "adapted_creation")'::jsonpath))
          + (SELECT count(*)
             FROM lexicon.entry_publications
             WHERE content_schema_version = 3
               AND (jsonb_path_exists(snapshot, '$.**.text_links'::jsonpath)
                 OR jsonb_path_exists(snapshot, '$.**.audio_assets'::jsonpath)
                 OR jsonb_path_exists(snapshot, '$.**.actual_pron_rich'::jsonpath)
                 OR jsonb_path_exists(snapshot, '$.forms.pos[*] ? (!(exists (@.dialect_rules)))'::jsonpath)
                 OR jsonb_path_exists(snapshot, '$.**.senses[*].form_group_id'::jsonpath)
                 OR jsonb_path_exists(snapshot, '$.**.senses[*].form_group_ids'::jsonpath)
                 OR jsonb_path_exists(
                      snapshot,
                      '$.**.band ? (@ == "word_for_word" || @ == "balanced_fluency"
                         || @ == "adapted_creation")'::jsonpath)))
        "#,
    )
    .fetch_one(&mut *transaction)
    .await
    .context("failed to inspect persisted V3 payload compatibility")?
    };
    ensure!(
        incompatible_payloads == 0,
        "persisted V3 payloads are not readable by the rollback release"
    );

    migrator
        .undo(&mut *transaction, target_version)
        .await
        .context("failed to undo deployment migrations")?;

    let current_version: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
    )
    .fetch_one(&mut *transaction)
    .await
    .context("failed to verify migration rollback")?;
    ensure!(
        current_version == target_version,
        "migration rollback did not reach the requested target"
    );
    transaction.commit().await?;

    Ok(UndoReport {
        previous_version,
        target_version,
        current_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    // These guards exercise rollback boundaries from before the irreversible
    // dictation retirement migration. Keeping their fixture at that release
    // makes the test assert the intended older refusal rather than the newer
    // data-deletion boundary.
    static PRE_RETIRE_MIGRATOR: std::sync::LazyLock<sqlx::migrate::Migrator> =
        std::sync::LazyLock::new(|| {
            let mut migrator = sqlx::migrate!("./migrations");
            migrator.migrations = migrator
                .migrations
                .into_owned()
                .into_iter()
                .filter(|migration| migration.version <= 20261230220000)
                .collect::<Vec<_>>()
                .into();
            migrator
        });

    #[test]
    fn deployment_info_matches_embedded_migrations_without_database() {
        let value = info();
        let rows = value["migrations"].as_array().unwrap();
        let migrator = sqlx::migrate!("./migrations");
        assert_eq!(rows.len(), migrator.iter().len());
        for (row, migration) in rows.iter().zip(migrator.iter()) {
            assert_eq!(row["version"], migration.version);
            assert_eq!(row["transactional"], !migration.no_tx);
            assert_eq!(row["checksum"].as_str().unwrap().len(), 96);
        }
        assert!(rows.iter().any(|row| row["direction"] == "up"));
        assert!(rows.iter().any(|row| row["direction"] == "down"));
    }

    #[sqlx::test(migrator = "PRE_RETIRE_MIGRATOR")]
    async fn default_template_undo_refusal_preserves_catalog_schema_and_entire_ledger(
        pool: PgPool,
    ) {
        // Reach the older #160 guard without the newer sharing configuration guard masking it.
        sqlx::query("DELETE FROM catalog.form_sharing_groups")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM catalog.form_sharing_settings")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE catalog.form_types SET is_default=false WHERE code='plural'")
            .execute(&pool)
            .await
            .unwrap();
        let snapshot = "SELECT jsonb_build_object('ledger',(SELECT jsonb_agg(jsonb_build_object('version',version,'checksum',encode(checksum,'hex'),'success',success) ORDER BY version) FROM _sqlx_migrations),'types',(SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM catalog.form_types t),'metadata',(SELECT to_jsonb(m) FROM catalog.metadata m WHERE id),'stable_index',pg_get_indexdef('lexicon.lexicon_nodes_stable_slot_key'::regclass),'region_index',to_regclass('lexicon.lexicon_v3_form_content_slots_region_key'))";
        let before: serde_json::Value =
            sqlx::query_scalar(snapshot).fetch_one(&pool).await.unwrap();
        let current: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&pool)
                .await
                .unwrap();
        let error = undo(&pool, 20261102010000, current).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("default form templates require manual recovery"),
            "{error:#}"
        );
        let after: serde_json::Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await.unwrap();
        assert_eq!(
            before, after,
            "a refused deployment undo must preserve data, indexes and every migration row"
        );
    }

    async fn form_sharing_recovery_snapshot(pool: &PgPool) -> serde_json::Value {
        // VACUUM maintenance counters may change without changing schema or application data.
        let schema: serde_json::Value = sqlx::query_scalar(r#"
            WITH namespaces AS (
                SELECT oid FROM pg_namespace
                WHERE nspname NOT LIKE 'pg_%' AND nspname <> 'information_schema'
            ), relations AS (SELECT oid FROM pg_class WHERE relnamespace IN (SELECT oid FROM namespaces))
            SELECT jsonb_build_object(
                'namespaces', (SELECT jsonb_agg(to_jsonb(n) ORDER BY oid) FROM pg_namespace n WHERE oid IN (SELECT oid FROM namespaces)),
                'relations', (SELECT jsonb_agg(to_jsonb(c) - ARRAY['relpages','reltuples','relallvisible','relallfrozen','relfrozenxid'] ORDER BY oid) FROM pg_class c WHERE oid IN (SELECT oid FROM relations)),
                'columns', (SELECT jsonb_agg(to_jsonb(a) ORDER BY attrelid,attnum) FROM pg_attribute a WHERE attrelid IN (SELECT oid FROM relations)),
                'defaults', (SELECT jsonb_agg(to_jsonb(d) ORDER BY oid) FROM pg_attrdef d WHERE adrelid IN (SELECT oid FROM relations)),
                'constraints', (SELECT jsonb_agg(to_jsonb(c) ORDER BY oid) FROM pg_constraint c WHERE connamespace IN (SELECT oid FROM namespaces)),
                'indexes', (SELECT jsonb_agg(to_jsonb(i) ORDER BY indexrelid) FROM pg_index i WHERE indrelid IN (SELECT oid FROM relations)),
                'triggers', (SELECT jsonb_agg(to_jsonb(t) ORDER BY oid) FROM pg_trigger t WHERE tgrelid IN (SELECT oid FROM relations)),
                'functions', (SELECT jsonb_agg(to_jsonb(p) ORDER BY oid) FROM pg_proc p WHERE pronamespace IN (SELECT oid FROM namespaces)),
                'types', (SELECT jsonb_agg(to_jsonb(t) ORDER BY oid) FROM pg_type t WHERE typnamespace IN (SELECT oid FROM namespaces)),
                'sequences', (SELECT jsonb_agg(to_jsonb(s) ORDER BY schemaname,sequencename) FROM pg_sequences s WHERE schemaname NOT LIKE 'pg_%' AND schemaname <> 'information_schema')
            )
        "#).fetch_one(pool).await.unwrap();
        let tables: Vec<(String, String)> = sqlx::query_as(
            "SELECT schemaname,tablename FROM pg_tables WHERE schemaname NOT LIKE 'pg_%' AND schemaname <> 'information_schema' ORDER BY 1,2",
        ).fetch_all(pool).await.unwrap();
        let mut data = std::collections::BTreeMap::new();
        for (schema, table) in tables {
            let qualified = format!(
                "\"{}\".\"{}\"",
                schema.replace('"', "\"\""),
                table.replace('"', "\"\"")
            );
            let rows: serde_json::Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text),'[]'::jsonb) FROM {qualified} t"
            ))).fetch_one(pool).await.unwrap();
            data.insert(format!("{schema}.{table}"), rows);
        }
        serde_json::json!({"schema": schema, "data": data})
    }

    #[sqlx::test(migrator = "PRE_RETIRE_MIGRATOR")]
    async fn form_sharing_undo_refusal_preserves_all_schema_data_and_ledger(pool: PgPool) {
        for scenario in ["seed", "custom", "empty_template"] {
            if scenario == "custom" {
                sqlx::query("UPDATE catalog.form_sharing_groups SET sort_order=sort_order+10")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE catalog.form_sharing_settings SET revision=revision+1,updated_at=now()",
                )
                .execute(&pool)
                .await
                .unwrap();
            } else if scenario == "empty_template" {
                sqlx::query("DELETE FROM catalog.form_sharing_groups")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let before = form_sharing_recovery_snapshot(&pool).await;
            let current: i64 =
                sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let result = undo(&pool, 20261114100000, current).await;
            let tables_remain: bool = sqlx::query_scalar("SELECT to_regclass('catalog.form_sharing_settings') IS NOT NULL AND to_regclass('catalog.form_sharing_groups') IS NOT NULL AND to_regclass('catalog.form_sharing_members') IS NOT NULL AND to_regclass('catalog.form_sharing_template') IS NOT NULL")
                .fetch_one(&pool).await.unwrap();
            assert!(
                result.is_err(),
                "{scenario}: configured undo must refuse; got {result:?}; sharing tables/view remain={tables_remain}"
            );
            let error = format!("{:#}", result.unwrap_err());
            assert!(
                error.contains("form sharing templates require manual recovery"),
                "{error}"
            );
            let after = form_sharing_recovery_snapshot(&pool).await;
            let changed: Vec<_> = ["schema", "data"]
                .into_iter()
                .filter(|section| before[section] != after[section])
                .collect();
            assert!(
                before == after,
                "{scenario}: refusal must preserve all schema, application data and the complete migration ledger; changed={changed:?}"
            );
        }
    }

    const PREVIOUS_RELEASE_VERSION: i64 = 20260906180000;
    const HISTORICAL_RELEASE_VERSION: i64 = 20261027100000;

    // Exercise older rollback guards from the last release before the manual-only boundary.
    static HISTORICAL_MIGRATOR: std::sync::LazyLock<sqlx::migrate::Migrator> =
        std::sync::LazyLock::new(|| {
            let mut migrator = sqlx::migrate!("./migrations");
            migrator.migrations = migrator
                .migrations
                .into_owned()
                .into_iter()
                .filter(|migration| migration.version <= HISTORICAL_RELEASE_VERSION)
                .collect::<Vec<_>>()
                .into();
            migrator
        });

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn coverage_release_undo_restores_the_deployed_custom_item_schema(pool: PgPool) {
        let current: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&pool)
                .await
                .unwrap();
        let report = undo(&pool, 20261018120000, current).await.expect(
            "the pending coverage migration must be inside the deployment rollback interval",
        );
        assert_eq!(report.current_version, 20261018120000);
        assert!(sqlx::query_scalar::<_,bool>("SELECT to_regclass('learning_cycles') IS NULL AND EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema='public' AND table_name='wordlist_items' AND column_name='custom_word')").fetch_one(&pool).await.unwrap());
        HISTORICAL_MIGRATOR.run(&pool).await.unwrap();
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT to_regclass('learning_cycles') IS NOT NULL")
                .fetch_one(&pool)
                .await
                .unwrap()
        );
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn coverage_release_undo_preserves_coverage_facts_and_ledger(pool: PgPool) {
        let user = Uuid::now_v7();
        sqlx::query("INSERT INTO users(id,email,password_hash,display_name) VALUES($1,$2,'hash','coverage rollback')").bind(user).bind(format!("{user}@example.test")).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,daily_question_count,create_key,create_hash,generation_policy) VALUES($1,$2,'coverage','daily',ARRAY[$3]::uuid[],1,$4,'hash','coverage_v1')").bind(Uuid::now_v7()).bind(user).bind(Uuid::now_v7()).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
        let current: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&pool)
                .await
                .unwrap();
        let error = undo(&pool, 20261018120000, current).await.unwrap_err();
        assert!(format!("{error:#}").contains("coverage learning data exists"));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&pool)
                .await
                .unwrap(),
            current
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM learning_tasks WHERE user_id=$1")
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_preserves_author_annotations_and_ledger(pool: PgPool) {
        let admin = Uuid::now_v7();
        let list = Uuid::now_v7();
        let request = Uuid::now_v7();
        let entry = Uuid::now_v7();
        sqlx::query("INSERT INTO admins(id,phone,password_hash,display_name) VALUES($1,$2,'hash','annotation rollback')")
            .bind(admin).bind(admin.to_string()).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO wordlists(id,owner_admin_id,name,create_key,create_hash) VALUES($1,$2,'historical list',$3,'hash')")
            .bind(list).bind(admin).bind(Uuid::now_v7()).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO wordlist_review_requests(id,wordlist_id,submitted_revision,name,entry_ids,state,submit_key,request_hash,author_notes) VALUES($1,$2,1,'historical review',ARRAY[$3]::uuid[],'rejected',$4,'hash',$5)")
            .bind(request).bind(list).bind(entry).bind(Uuid::now_v7())
            .bind(serde_json::json!({(entry.to_string()): "must preserve public annotation"}))
            .execute(&pool).await.unwrap();
        let error = undo(&pool, 20261013100000, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("wordlist author annotations must be preserved"));
        let current: i64 =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(current, HISTORICAL_RELEASE_VERSION);
        let notes: serde_json::Value =
            sqlx::query_scalar("SELECT author_notes FROM wordlist_review_requests WHERE id=$1")
                .bind(request)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(notes[entry.to_string()], "must preserve public annotation");
    }

    #[sqlx::test]
    async fn split_edit_migration_preserves_grants_and_blocks_unsafe_downgrade(pool: PgPool) {
        let owner = Uuid::now_v7();
        let tag = Uuid::now_v7();
        sqlx::query("INSERT INTO admins(id, phone, password_hash, display_name) VALUES($1,$2,'hash','split permissions')")
            .bind(owner).bind(owner.to_string()).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO admin_permission_grants(admin_id,permission_key,granted_by) SELECT $1,unnest(ARRAY['words.access','words.edit','sentences.access','sentences.edit','words.edit_others']),$1")
            .bind(owner).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO permission_tags(id,name) VALUES($1,'editors')")
            .bind(tag)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO permission_tag_items(tag_id,permission_key) VALUES($1,'words.edit')",
        )
        .bind(tag)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/20261011010000_split_content_edit_permissions.up.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let keys: Vec<String> = sqlx::query_scalar("SELECT permission_key FROM admin_permission_grants WHERE admin_id=$1 ORDER BY permission_key").bind(owner).fetch_all(&pool).await.unwrap();
        assert!(
            keys.contains(&"words.associate".into())
                && keys.contains(&"sentences.associate".into())
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT permission_version FROM admins WHERE id=$1")
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM permission_tag_items WHERE tag_id=$1 AND permission_key='words.associate'").bind(tag).fetch_one(&pool).await.unwrap(),1);
        // Safe rollback removes only the new keys, and reapplying restores the old editor capability.
        sqlx::raw_sql(include_str!(
            "../migrations/20261011010000_split_content_edit_permissions.down.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM admin_permission_grants WHERE admin_id=$1 AND permission_key LIKE '%.associate'").bind(owner).fetch_one(&pool).await.unwrap(),0);
        sqlx::raw_sql(include_str!(
            "../migrations/20261011010000_split_content_edit_permissions.up.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='words.associate'").bind(owner).execute(&pool).await.unwrap();
        assert!(
            sqlx::raw_sql(include_str!(
                "../migrations/20261011010000_split_content_edit_permissions.down.sql"
            ))
            .execute(&pool)
            .await
            .is_err()
        );
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM admin_permission_grants WHERE admin_id=$1 AND permission_key='sentences.associate'").bind(owner).fetch_one(&pool).await.unwrap(),1);
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn coin_release_undo_matches_deployed_phone_schema_and_preserves_new_funds(pool: PgPool) {
        use crate::coins::{model::*, service};
        let user = Uuid::now_v7();
        sqlx::query("INSERT INTO users(id,email,password_hash,display_name) VALUES($1,$2,'hash','release rollback')")
            .bind(user).bind(format!("{user}@example.test")).execute(&pool).await.unwrap();
        let report = undo(&pool, 20261002000000, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap();
        assert_eq!(report.current_version, 20261002000000);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users WHERE id=$1")
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT to_regclass('wordlists') IS NULL AND to_regclass('coin_wallets') IS NULL"
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        );
        HISTORICAL_MIGRATOR.run(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        service::credit_in(
            &mut tx,
            Owner {
                owner_type: OwnerType::User,
                owner_id: user,
            },
            Amount::new(1).unwrap(),
            &Context {
                actor: Actor::System,
                idempotency_scope: "release-test".into(),
                idempotency_key: Uuid::now_v7().to_string(),
                source_type: "release-test".into(),
                source_id: user.to_string(),
                reason: "rollback guard".into(),
                evidence_ref: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(
            undo(&pool, 20261002000000, HISTORICAL_RELEASE_VERSION)
                .await
                .is_err()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT max(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&pool)
                .await
                .unwrap(),
            HISTORICAL_RELEASE_VERSION
        );
        assert!(sqlx::query_scalar::<_,bool>("SELECT to_regclass('wordlists') IS NOT NULL AND to_regclass('wordlist_tips') IS NOT NULL").fetch_one(&pool).await.unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT balance FROM coin_wallets WHERE owner_type='user' AND owner_id=$1"
            )
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn permission_history_prevents_destructive_rollback_after_revocation(pool: PgPool) {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO admins (id, phone, password_hash, display_name, permission_version) VALUES ($1, $2, 'hash', 'permission rollback', 2)")
            .bind(id).bind(id.to_string()).execute(&pool).await.unwrap();
        let error = undo(&pool, 20261001000000, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("cannot remove permission schema"));
        let current: i64 =
            sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success IS TRUE")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(current, HISTORICAL_RELEASE_VERSION);
        let version: i64 =
            sqlx::query_scalar("SELECT permission_version FROM admins WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(version, 2);
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_preserves_payloads_supported_by_target_and_guards_new_regularity(
        pool: PgPool,
    ) {
        let admin_id = Uuid::now_v7();
        let entry_id = Uuid::now_v7();
        sqlx::query("INSERT INTO admins (id, phone, password_hash, display_name) VALUES ($1, $2, 'hash', 'regularity rollback')")
            .bind(admin_id).bind(format!("regularity-rollback-{}", admin_id.simple())).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO lexicon.entries (id, content_schema_version, language, kind, revision, detection_snapshot, created_by_admin_id, updated_by_admin_id) VALUES ($1, 3, 'en', 'word', 1, '{}', $2, $2)")
            .bind(entry_id).bind(admin_id).execute(&pool).await.unwrap();
        let forms = serde_json::json!({"pos":[{"forms":[{"regional_variants":{"common":{"is_regular":false,"pronunciations":[{"audio_assets":[]}]}}}],"form_groups":[]}]});
        let meanings =
            serde_json::json!({"pos":[{"senses":[{"form_group_ids":[],"text_links":[]}]}]});
        sqlx::query("INSERT INTO lexicon.entry_editor_projection (entry_id, forms, meanings, rebuilt_revision) VALUES ($1, $2, $3, 1)")
            .bind(entry_id).bind(&forms).bind(&meanings).execute(&pool).await.unwrap();
        let target = 20260917120000;
        let error = undo(&pool, target, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot rollback spelling regularity"),
            "new fields must reach the migration-specific guard: {error:#}"
        );
        let current: i64 =
            sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success IS TRUE")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(current, HISTORICAL_RELEASE_VERSION);
        let mut legacy_forms = forms.clone();
        legacy_forms["pos"][0]["forms"][0]["regional_variants"]["common"]
            .as_object_mut()
            .unwrap()
            .remove("is_regular");
        sqlx::query("UPDATE lexicon.entry_editor_projection SET forms=$2 WHERE entry_id=$1")
            .bind(entry_id)
            .bind(&legacy_forms)
            .execute(&pool)
            .await
            .unwrap();
        let report = undo(&pool, target, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap();
        assert_eq!(report.current_version, target);
        let stored: (serde_json::Value, serde_json::Value) = sqlx::query_as(
            "SELECT forms, meanings FROM lexicon.entry_editor_projection WHERE entry_id=$1",
        )
        .bind(entry_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, (legacy_forms, meanings));
        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, target)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("persisted V3 payloads are not readable"),
            "older schema still needs the legacy guard: {error:#}"
        );
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_reaches_the_previous_ledger_version(pool: PgPool) {
        let report = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap();

        assert_eq!(report.previous_version, HISTORICAL_RELEASE_VERSION);
        assert_eq!(report.target_version, PREVIOUS_RELEASE_VERSION);
        assert_eq!(report.current_version, PREVIOUS_RELEASE_VERSION);
        let remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM _sqlx_migrations WHERE version > $1 AND success IS TRUE",
        )
        .bind(PREVIOUS_RELEASE_VERSION)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, 0);
    }

    #[sqlx::test]
    async fn translation_slot_migration_restores_active_and_retired_node_identity(pool: PgPool) {
        // 这一版的数据形态早于 20260910180000 的档位改名，先把 schema 退回旧命名。
        sqlx::raw_sql(include_str!(
            "../migrations/20260910180000_rename_translation_bands.down.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/20260907180000_allow_multiple_sentence_translations.down.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        let admin_id = Uuid::now_v7();
        let entry_id = Uuid::now_v7();
        let sentence_id = Uuid::now_v7();
        let active_id = Uuid::now_v7();
        let retired_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO admins (id, phone, password_hash, display_name) VALUES ($1, $2, 'hash', 'rollback test')",
        )
        .bind(admin_id)
        .bind(format!("rollback-{}", admin_id.simple()))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.entries (
                id, content_schema_version, language, kind, revision,
                detection_snapshot, created_by_admin_id, updated_by_admin_id
            ) VALUES ($1, 3, 'en', 'word', 1, '{}', $2, $2)
            "#,
        )
        .bind(entry_id)
        .bind(admin_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.nodes (
                id, entry_id, node_type, parent_node_id, node_role, stable_slot
            ) VALUES
                ($1, $3, 'sentence', NULL, 'meanings.sentence', FALSE),
                ($2, $3, 'text_variant', $1,
                 'meanings.zh_translation_a1_a2:zh:common', TRUE),
                ($4, $3, 'text_variant', $1,
                 'meanings.zh_translation_b1_b2:zh:common', TRUE)
            "#,
        )
        .bind(sentence_id)
        .bind(active_id)
        .bind(entry_id)
        .bind(retired_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.text_variants (
                id, entry_id, owner_node_id, field_role, language, dialect,
                rich_text_version, content, plain_text, content_hash, origin, sort_order
            ) VALUES (
                $1, $2, $3, 'zh_translation_a1_a2', 'zh', 'common',
                2, '{"version":2,"text":"译文","annotations":[]}', '译文',
                decode('00', 'hex'), 'manual', 0
            )
            "#,
        )
        .bind(active_id)
        .bind(entry_id)
        .bind(sentence_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE lexicon.nodes SET removed_from_draft_at = now() WHERE id = $1")
            .bind(retired_id)
            .execute(&pool)
            .await
            .unwrap();

        sqlx::raw_sql(include_str!(
            "../migrations/20260907180000_allow_multiple_sentence_translations.up.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let migrated: Vec<(Uuid, String, bool)> = sqlx::query_as(
            "SELECT id, node_role, stable_slot FROM lexicon.nodes WHERE id = ANY($1) ORDER BY id",
        )
        .bind([active_id, retired_id])
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(migrated.len(), 2);
        assert!(
            migrated
                .iter()
                .all(|(_, role, stable)| role == "meanings.zh_translation" && !stable)
        );

        sqlx::query(
            "UPDATE lexicon.text_variants SET field_role = 'zh_translation_b1_b2' WHERE id = $1",
        )
        .bind(active_id)
        .execute(&pool)
        .await
        .unwrap();
        let rebanded = sqlx::raw_sql(include_str!(
            "../migrations/20260907180000_allow_multiple_sentence_translations.down.sql"
        ))
        .execute(&pool)
        .await;
        assert!(rebanded.is_err());
        sqlx::query(
            "UPDATE lexicon.text_variants SET field_role = 'zh_translation_a1_a2' WHERE id = $1",
        )
        .bind(active_id)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::raw_sql(include_str!(
            "../migrations/20260907180000_allow_multiple_sentence_translations.down.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let restored: Vec<(Uuid, String, bool)> = sqlx::query_as(
            "SELECT id, node_role, stable_slot FROM lexicon.nodes WHERE id = ANY($1) ORDER BY id",
        )
        .bind([active_id, retired_id])
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(restored.contains(&(
            active_id,
            "meanings.zh_translation_a1_a2:zh:common".to_owned(),
            true
        )));
        assert!(restored.contains(&(
            retired_id,
            "meanings.zh_translation_b1_b2:zh:common".to_owned(),
            true
        )));
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn translation_slot_rollback_rejects_nodes_created_after_migration(pool: PgPool) {
        let admin_id = Uuid::now_v7();
        let entry_id = Uuid::now_v7();
        let new_node_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO admins (id, phone, password_hash, display_name) VALUES ($1, $2, 'hash', 'rollback guard')",
        )
        .bind(admin_id)
        .bind(format!("rollback-guard-{}", admin_id.simple()))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.entries (
                id, content_schema_version, language, kind, revision,
                detection_snapshot, created_by_admin_id, updated_by_admin_id
            ) VALUES ($1, 3, 'en', 'word', 1, '{}', $2, $2)
            "#,
        )
        .bind(entry_id)
        .bind(admin_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.nodes (
                id, entry_id, node_type, parent_node_id, node_role, stable_slot
            ) VALUES ($1, $2, 'text_variant', NULL, 'meanings.zh_translation', FALSE)
            "#,
        )
        .bind(new_node_id)
        .bind(entry_id)
        .execute(&pool)
        .await
        .unwrap();

        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("failed to undo deployment migrations")
        );
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION);
        let audio_reference_table: Option<String> =
            sqlx::query_scalar("SELECT to_regclass('lexicon.v3_audio_asset_references')::text")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            audio_reference_table.as_deref(),
            Some("lexicon.v3_audio_asset_references")
        );
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_reports_duplicate_sub_pos_name_en(pool: PgPool) {
        // 放开 name_en 唯一后管理员就该能填重复的正式英文；回退要给出可读原因而不是裸 23505。
        let noun: Uuid =
            sqlx::query_scalar("SELECT id FROM catalog.parts_of_speech WHERE code = 'noun'")
                .fetch_one(&pool)
                .await
                .unwrap();
        sqlx::query(
            r#"
            INSERT INTO catalog.sub_parts_of_speech (
                id, part_of_speech_id, code, name_zh, name_en,
                short_name_zh, abbreviation, full_name_en, sort_order
            ) VALUES (
                $1, $2, 'N-UNCOUNT-MASS', '不可数物质名词', 'N-UNCOUNT',
                '不可数名词', 'n.', 'uncountable material noun', 200
            )
            "#,
        )
        .bind(Uuid::now_v7())
        .bind(noun)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE catalog.sub_parts_of_speech SET name_en = 'N-UNCOUNT' WHERE code = 'N-PROPER'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("duplicate name_en"),
            "回退失败原因应指名重复的正式英文：{rendered}"
        );
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION, "守卫失败时账本不应回退");
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_reports_duplicate_form_type_abbreviation(pool: PgPool) {
        // 放开词形缩写唯一后同一词性下可以有 V-ing / v-ing；回退要指名重复的词形而不是裸 23505。
        let verb: Uuid =
            sqlx::query_scalar("SELECT id FROM catalog.parts_of_speech WHERE code = 'verb'")
                .fetch_one(&pool)
                .await
                .unwrap();
        for (code, name_zh, short_name_zh, name_en, abbreviation, full_name_en) in [
            (
                "gerund",
                "动名词形式",
                "动名词",
                "GERUND",
                "V-ing",
                "gerund",
            ),
            (
                "ing_form",
                "ing 形式",
                "ing形",
                "Ing form",
                "v-ing",
                "ing form",
            ),
        ] {
            sqlx::query(
                r#"
                INSERT INTO catalog.form_types (
                    id, part_of_speech_id, code, name_zh, name_en,
                    short_name_zh, abbreviation, full_name_en, sort_order
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 200)
                "#,
            )
            .bind(Uuid::now_v7())
            .bind(verb)
            .bind(code)
            .bind(name_zh)
            .bind(name_en)
            .bind(short_name_zh)
            .bind(abbreviation)
            .bind(full_name_en)
            .execute(&pool)
            .await
            .unwrap();
        }

        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("verb 下的 gerund/ing_form"),
            "回退失败原因应指名缩写重复的词形：{rendered}"
        );
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION, "守卫失败时账本不应回退");
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_refuses_while_full_name_en_exceeds_64_characters(pool: PgPool) {
        // 英文全称上限放宽到 200 后再回退会让超长存量撞 CHECK：要报出表名与 code，账本不动。
        sqlx::query(
            r#"
            INSERT INTO catalog.parts_of_speech (
                id, kind, code, name_zh, name_en, abbreviation,
                short_name_zh, full_name_en, sort_order
            ) VALUES ($1, 'word', 'long_full_name', '长全称', 'LONG FULL', 'lf.', '长全称', $2, 10)
            "#,
        )
        .bind(Uuid::now_v7())
        .bind("f".repeat(65))
        .execute(&pool)
        .await
        .unwrap();

        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("parts_of_speech:long_full_name"),
            "回退失败原因应指名超长英文全称所在的表与 code：{rendered}"
        );
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION, "守卫失败时账本不应回退");
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_refuses_while_phrase_parts_of_speech_exist(pool: PgPool) {
        // 删 kind 列会把短语词性静默变成单词词性：有短语词性时回退要报出 code，账本不动。
        sqlx::query(
            r#"
            INSERT INTO catalog.parts_of_speech (
                id, kind, code, name_zh, name_en, abbreviation,
                short_name_zh, full_name_en, sort_order
            ) VALUES ($1, 'phrase', 'phrase_noun', '名词', 'NOUN', 'n.', '名词', 'noun', 10)
            "#,
        )
        .bind(Uuid::now_v7())
        .execute(&pool)
        .await
        .unwrap();

        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("phrase_noun"),
            "回退失败原因应指名短语词性的 code：{rendered}"
        );
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION, "守卫失败时账本不应回退");
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_is_atomic_when_an_older_down_guard_fails(pool: PgPool) {
        let admin_id = Uuid::now_v7();
        let asset_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO admins (id, phone, password_hash, display_name) VALUES ($1, $2, 'hash', 'audio rollback guard')",
        )
        .bind(admin_id)
        .bind(format!("audio-rollback-{}", admin_id.simple()))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.audio_assets (
                id, object_key, source_key, content_type, size_bytes,
                locale, gender, original_name, created_by_admin_id
            ) VALUES ($1, $2, $3, 'audio/mpeg', 1, 'en-GB', 'female', 'guard.mp3', $4)
            "#,
        )
        .bind(asset_id)
        .bind(format!("audio/{asset_id}"))
        .bind(format!("tmp/{asset_id}"))
        .bind(admin_id)
        .execute(&pool)
        .await
        .unwrap();

        let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("failed to undo deployment migrations")
        );
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION);
        let asset_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM lexicon.audio_assets WHERE id = $1")
                .bind(asset_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(asset_count, 1);
        let translation_rollback_table: Option<String> = sqlx::query_scalar(
            "SELECT to_regclass('lexicon.sentence_translation_slot_rollback_v20260907180000')::text",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            translation_rollback_table.as_deref(),
            Some("lexicon.sentence_translation_slot_rollback_v20260907180000")
        );
    }

    #[sqlx::test(migrator = "HISTORICAL_MIGRATOR")]
    async fn deployment_undo_rejects_new_keys_in_persisted_v3_payloads(pool: PgPool) {
        let admin_id = Uuid::now_v7();
        let entry_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO admins (id, phone, password_hash, display_name) VALUES ($1, $2, 'hash', 'payload rollback guard')",
        )
        .bind(admin_id)
        .bind(format!("payload-rollback-{}", admin_id.simple()))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO lexicon.entries (
                id, content_schema_version, language, kind, revision,
                detection_snapshot, created_by_admin_id, updated_by_admin_id
            ) VALUES ($1, 3, 'en', 'word', 1, '{}', $2, $2)
            "#,
        )
        .bind(entry_id)
        .bind(admin_id)
        .execute(&pool)
        .await
        .unwrap();
        // 守卫拦的是「回退后的旧二进制读不了的键」。逐个投影形态各验一遍：
        // 写错 jsonpath 时守卫会静默返回 0 并放行，没有别的地方会报警。
        let payloads = [
            (r#"{}"#, r#"{"pos":[{"senses":[{"form_group_ids":[]}]}]}"#),
            (r#"{}"#, r#"{"pos":[{"text_links":[]}]}"#),
            (
                r#"{"pos":[{"forms":[{"regional_variants":{"common":{"pronunciations":[{"actual_pron_rich":{"version":2,"text":"a","annotations":[]}}]}}}]}]}"#,
                r#"{}"#,
            ),
            (
                r#"{}"#,
                r#"{"pos":[{"senses":[{"sentences":[{"zh_translations":[{"band":"word_for_word"}]}]}]}]}"#,
            ),
            (
                // 英美配置已下沉到组：词性上缺 dialect_rules 就是回退版本读不了的形状，词性下还没有组也一样。
                r#"{"pos":[{"form_groups":[]}]}"#,
                r#"{}"#,
            ),
            (
                r#"{}"#,
                r#"{"pos":[{"senses":[{"form_group_id":"019d2a80-0000-7000-8000-000000000001"}]}]}"#,
            ),
            (
                r#"{}"#,
                r#"{"pos":[{"senses":[{"sentences":[{"zh_translations":[{"band":"balanced_fluency"}]}]}]}]}"#,
            ),
            (
                r#"{}"#,
                r#"{"pos":[{"senses":[{"sentences":[{"zh_translations":[{"band":"adapted_creation"}]}]}]}]}"#,
            ),
        ];
        for (forms, meanings) in payloads {
            sqlx::query(
                r#"
                INSERT INTO lexicon.entry_editor_projection (
                    entry_id, forms, meanings, rebuilt_revision
                ) VALUES ($1, $2::jsonb, $3::jsonb, 1)
                ON CONFLICT (entry_id) DO UPDATE
                    SET forms = EXCLUDED.forms, meanings = EXCLUDED.meanings
                "#,
            )
            .bind(entry_id)
            .bind(forms)
            .bind(meanings)
            .execute(&pool)
            .await
            .unwrap();

            let error = undo(&pool, PREVIOUS_RELEASE_VERSION, HISTORICAL_RELEASE_VERSION)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("persisted V3 payloads are not readable"),
                "forms={forms} meanings={meanings}: {error}"
            );
        }

        // 旧档位取值是回退目标能读的，不该被守卫拦下。
        sqlx::query(
            r#"
            UPDATE lexicon.entry_editor_projection
            SET forms = '{}'::jsonb,
                meanings = '{"pos":[{"senses":[{"sentences":[{"zh_translations":[{"band":"b1_b2"}]}]}]}]}'::jsonb
            WHERE entry_id = $1
            "#,
        )
        .bind(entry_id)
        .execute(&pool)
        .await
        .unwrap();
        let readable: i64 = sqlx::query_scalar(
            r#"
            SELECT count(*)
            FROM lexicon.entry_editor_projection
            WHERE jsonb_path_exists(
                meanings,
                '$.**.band ? (@ == "word_for_word" || @ == "balanced_fluency"
                   || @ == "adapted_creation")'::jsonpath)
            "#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(readable, 0);
        let latest: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success IS TRUE",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, HISTORICAL_RELEASE_VERSION);
    }
}
