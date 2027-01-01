use sqlx::PgPool;

const SKILL_DOWN: &str = concat!(
    include_str!("../migrations/20261220090200_dictation_playback.down.sql"),
    "\n",
    include_str!("../migrations/20261220090100_dictation_skill.down.sql"),
    "\n",
    include_str!("../migrations/20261219130000_skill_text.down.sql"),
    "\n",
    include_str!("../migrations/20261218233100_skill_practice.down.sql"),
);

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

#[sqlx::test]
async fn wordlist_practice_migration_roundtrip_refuses_custom_fact_loss(pool: PgPool) {
    let down = include_str!("../migrations/20261030070000_wordlist_practice.down.sql");
    let up = include_str!("../migrations/20261030070000_wordlist_practice.up.sql");
    sqlx::raw_sql(down).execute(&pool).await.unwrap();
    sqlx::raw_sql(up).execute(&pool).await.unwrap();
    let nullable: i64=sqlx::query_scalar("SELECT count(*) FROM information_schema.columns WHERE table_name IN ('learning_questions','learning_cycle_units') AND column_name='entry_id' AND is_nullable='YES'").fetch_one(&pool).await.unwrap();
    assert_eq!(nullable, 2);
    let user = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users(id,email,password_hash,display_name) VALUES($1,$2,'hash','schema')",
    )
    .bind(user)
    .bind(format!("{user}@example.test"))
    .execute(&pool)
    .await
    .unwrap();
    let task = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,create_key,create_hash) VALUES($1,$2,'schema','longterm',ARRAY[$3]::uuid[],$4,'hash')").bind(task).bind(user).bind(uuid::Uuid::now_v7()).bind(uuid::Uuid::now_v7()).execute(&pool).await.unwrap();
    let cycle = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO learning_cycles(id,task_id,user_id,cycle_number,state,total_count,settings_snapshot,generation_version,grading_version,earliest_day) VALUES($1,$2,$3,1,'active',1,'{}','wordlist_all_v1','spelling_exact_v1',CURRENT_DATE)").bind(cycle).bind(task).bind(user).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO learning_cycle_units(id,cycle_id,position,unit_key,source_wordlist_id,source_revision,source_membership_id,custom_item_id,form_ids,prompt_snapshot,answer_snapshot,fingerprint) VALUES($1,$2,0,'custom',$3,1,$4,$5,'{}','{}','{}','hash')").bind(uuid::Uuid::now_v7()).bind(cycle).bind(uuid::Uuid::now_v7()).bind(uuid::Uuid::now_v7()).bind(uuid::Uuid::now_v7()).execute(&pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(sqlx::raw_sql(down).execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM learning_cycle_units WHERE custom_item_id IS NOT NULL"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
}
#[sqlx::test]
async fn empty_down_up_roundtrip(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261221161002_starter_course.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261220143000_initial_choice_batches.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261220110000_study_replacement_cache.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(SKILL_DOWN).execute(&pool).await.unwrap();
    // Release newer dependencies before removing the original learning tables.
    sqlx::raw_sql(concat!(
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
        include_str!("../migrations/20261206150500_structured_gloss_recall.down.sql"),
        "\n",
        include_str!("../migrations/20261206150000_structured_practice.down.sql"),
        "\n",
        include_str!("../migrations/20261206140100_learning_follow_along_attempts.down.sql"),
        "\n",
        include_str!("../migrations/20261206140000_learning_plan_follow_along.down.sql"),
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261102010000_practice_configuration.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261031120000_learning_audio.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261018130000_learning_coverage.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261007020000_learning_rewards.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261007010000_learning_tasks.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261007010000_learning_tasks.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261031120000_learning_audio.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let tables:i64=sqlx::query_scalar("SELECT count(*) FROM information_schema.tables WHERE table_schema='public' AND table_name IN ('learning_tasks','learning_runs','learning_questions','learning_answers','learning_completions','learning_run_start_requests')").fetch_one(&pool).await.unwrap();
    assert_eq!(tables, 6);
}

#[sqlx::test]
async fn daily_requires_count_and_facts_block_down(pool: PgPool) {
    let user = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users(id,email,password_hash,display_name) VALUES($1,$2,'hash','schema')",
    )
    .bind(user)
    .bind(format!("{user}@example.test"))
    .execute(&pool)
    .await
    .unwrap();
    let insert = "INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,daily_question_count,create_key,create_hash) VALUES($1,$2,'test','daily',ARRAY[$3]::uuid[],$4,$5,'hash')";
    assert!(
        sqlx::query(insert)
            .bind(uuid::Uuid::now_v7())
            .bind(user)
            .bind(uuid::Uuid::now_v7())
            .bind(None::<i32>)
            .bind(uuid::Uuid::now_v7())
            .execute(&pool)
            .await
            .is_err()
    );
    sqlx::query(insert)
        .bind(uuid::Uuid::now_v7())
        .bind(user)
        .bind(uuid::Uuid::now_v7())
        .bind(Some(1))
        .bind(uuid::Uuid::now_v7())
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        sqlx::raw_sql(include_str!(
            "../migrations/20261007010000_learning_tasks.down.sql"
        ))
        .execute(&mut *tx)
        .await
        .is_err()
    );
    tx.rollback().await.unwrap();
}

#[sqlx::test]
async fn coverage_migration_preserves_legacy_and_rejects_partial_schedule(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../migrations/20261220143000_initial_choice_batches.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261220110000_study_replacement_cache.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(SKILL_DOWN).execute(&pool).await.unwrap();
    let user = uuid::Uuid::now_v7();
    let task = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users(id,email,password_hash,display_name) VALUES($1,$2,'hash','legacy')",
    )
    .bind(user)
    .bind(format!("{user}@example.test"))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,daily_question_count,create_key,create_hash) VALUES($1,$2,'legacy','daily',ARRAY[$3]::uuid[],1,$4,'hash')").bind(task).bind(user).bind(uuid::Uuid::now_v7()).bind(uuid::Uuid::now_v7()).execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261018130000_learning_coverage.down.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261018130000_learning_coverage.up.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let mode: String =
        sqlx::query_scalar("SELECT generation_policy FROM learning_tasks WHERE id=$1")
            .bind(task)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(mode, "legacy_v1");
    assert!(sqlx::query("UPDATE learning_tasks SET generation_policy='coverage_v1',start_date=current_date WHERE id=$1").bind(task).execute(&pool).await.is_err());
    let cycles: i64 = sqlx::query_scalar("SELECT count(*) FROM learning_cycles")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(cycles, 0);
}

#[sqlx::test]
async fn skill_schema_preserves_legacy_and_guards_down(pool: PgPool) {
    let up = concat!(
        include_str!("../migrations/20261218233100_skill_practice.up.sql"),
        "\n",
        include_str!("../migrations/20261219130000_skill_text.up.sql"),
        "\n",
        include_str!("../migrations/20261220090100_dictation_skill.up.sql"),
        "\n",
        include_str!("../migrations/20261220090200_dictation_playback.up.sql"),
    );
    let user = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users(id,email,password_hash,display_name) VALUES ($1,$2,'hash','legacy')",
    )
    .bind(user)
    .bind(format!("{user}@example.test"))
    .execute(&pool)
    .await
    .unwrap();
    let insert = "INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,create_key,create_hash,generation_policy) VALUES(gen_random_uuid(),$1,'unchanged','longterm',ARRAY[gen_random_uuid()],gen_random_uuid(),'hash',$2)";
    sqlx::query(insert)
        .bind(user)
        .bind("mastery_v1")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(SKILL_DOWN).execute(&pool).await.unwrap();
    sqlx::raw_sql(up).execute(&pool).await.unwrap();
    sqlx::query(insert)
        .bind(user)
        .bind("skill_v1")
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let failure = sqlx::raw_sql(SKILL_DOWN)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("Cannot roll back"));
    tx.rollback().await.unwrap();
    let modes: Vec<String> = sqlx::query_scalar(
        "SELECT generation_policy FROM learning_tasks WHERE user_id=$1 ORDER BY generation_policy",
    )
    .bind(user)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(modes, ["mastery_v1", "skill_v1"]);
}

#[sqlx::test]
async fn pre_a1_snapshot_round_trip_preserves_history_and_guards_new_data(pool: PgPool) {
    let down = include_str!("../migrations/20261221161003_learning_settings_snapshot.down.sql");
    let up = include_str!("../migrations/20261221161003_learning_settings_snapshot.up.sql");
    sqlx::raw_sql(down).execute(&pool).await.unwrap();
    let user = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO users(id,email,password_hash,display_name) VALUES($1,'test@example.test','hash','schema')").bind(user).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO learning_tasks(id,user_id,name,task_type,wordlist_ids,create_key,create_hash,generation_policy) SELECT gen_random_uuid(),$1,'old','longterm',ARRAY[gen_random_uuid()],gen_random_uuid(),'hash',policy FROM unnest(ARRAY['legacy_v1','coverage_v1']) policy").bind(user).execute(&pool).await.unwrap();
    for _ in 0..2 {
        sqlx::raw_sql(up).execute(&pool).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM learning_tasks WHERE settings_snapshot IS NULL"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        sqlx::raw_sql(down).execute(&pool).await.unwrap();
    }
    sqlx::raw_sql(up).execute(&pool).await.unwrap();
    sqlx::query("UPDATE learning_tasks SET settings_snapshot=jsonb_build_object('cefr_level','Pre-A1','english_variant','BrE')").execute(&pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let err = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(err.to_string().contains("Pre-A1"), "{err}");
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM learning_tasks WHERE settings_snapshot->>'cefr_level'='Pre-A1'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        2
    );
}

#[sqlx::test(migrator = "PRE_RETIRE_MIGRATOR")]
async fn pre_a1_deployment_undo_restores_ledger_and_is_atomic_on_refusal(pool: PgPool) {
    use tsz_rust::deployment_migrations::undo;
    const BASE: i64 = 20261221160000;
    let new = PRE_RETIRE_MIGRATOR.iter().map(|m| m.version).max().unwrap();
    let expected = PRE_RETIRE_MIGRATOR
        .iter()
        .filter(|m| m.version > BASE && m.migration_type.is_up_migration())
        .count() as i64;
    let report = undo(&pool, BASE, new).await.unwrap();
    assert_eq!(report.current_version, BASE);
    let original: String = sqlx::query_scalar(
        "SELECT pg_get_functiondef('check_in_personal(uuid,date)'::regprocedure)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!original.contains("settings_snapshot"));
    PRE_RETIRE_MIGRATOR.run(&pool).await.unwrap();
    let user = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO users(id,email,password_hash,display_name) VALUES($1,'test@example.test','hash','schema')").bind(user).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pre_a1_pilot_students(user_id) VALUES($1)")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    let err = undo(&pool, BASE, new).await.unwrap_err();
    assert!(format!("{err:#}").contains("enrollment exists"), "{err:#}");
    let intact:(i64,bool,bool)=sqlx::query_as("SELECT (SELECT count(*) FROM _sqlx_migrations WHERE version>$1 AND success),
        EXISTS(SELECT FROM pre_a1_pilot_students WHERE user_id=$2),
        EXISTS(SELECT FROM information_schema.columns WHERE table_name='learning_tasks' AND column_name='settings_snapshot') AND EXISTS(SELECT FROM pre_a1_controls)").bind(BASE).bind(user).fetch_one(&pool).await.unwrap();
    assert_eq!(intact, (expected, true, true));
}
