use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnection, Postgres};
use sqlx::Executor;
use sqlx::Row;
use sqlx::SqlSafeStr;
use std::path::Path;

#[sqlx::test(migrations = false)]
async fn simple(mut conn: PoolConnection<Postgres>) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;

    let migrator = Migrator::new(Path::new("tests/postgres/migrations_simple")).await?;

    // run migration
    migrator.run(&mut conn).await?;

    // check outcome
    let res: String = conn
        .fetch_one("SELECT some_payload FROM migrations_simple_test")
        .await?
        .get(0);
    assert_eq!(res, "110_suffix");

    // running it a 2nd time should still work
    migrator.run(&mut conn).await?;

    Ok(())
}

async fn advisory_locks_held(conn: &mut PgConnection) -> anyhow::Result<i64> {
    let held = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(conn)
    .await?;

    Ok(held)
}

#[sqlx::test(migrations = false)]
async fn run_releases_lock_on_error(mut conn: PoolConnection<Postgres>) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;

    let simple = Migrator::new(Path::new("tests/postgres/migrations_simple")).await?;
    let reversible = Migrator::new(Path::new("tests/postgres/migrations_reversible")).await?;

    simple.run(&mut conn).await?;

    // the applied migrations of `simple` are unknown to `reversible`
    reversible
        .run(&mut conn)
        .await
        .expect_err("migrator with missing migrations should fail");

    assert_eq!(advisory_locks_held(&mut conn).await?, 0);

    Ok(())
}

#[sqlx::test(migrations = false)]
async fn run_releases_lock_on_failed_migration(
    mut conn: PoolConnection<Postgres>,
) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;

    let failing = Migrator::with_migrations(vec![Migration::new(
        1,
        "fail".into(),
        MigrationType::Simple,
        "SELECT * FROM table_that_does_not_exist".into_sql_str(),
        false,
    )]);

    failing
        .run(&mut conn)
        .await
        .expect_err("failing migration should fail");

    assert_eq!(advisory_locks_held(&mut conn).await?, 0);

    Ok(())
}

#[sqlx::test(migrations = false)]
async fn undo_releases_lock_on_error(mut conn: PoolConnection<Postgres>) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;

    let simple = Migrator::new(Path::new("tests/postgres/migrations_simple")).await?;
    let reversible = Migrator::new(Path::new("tests/postgres/migrations_reversible")).await?;

    reversible.run(&mut conn).await?;

    // the applied migrations of `reversible` are unknown to `simple`
    simple
        .undo(&mut conn, 0)
        .await
        .expect_err("migrator with missing migrations should fail");

    assert_eq!(advisory_locks_held(&mut conn).await?, 0);

    Ok(())
}

#[sqlx::test(migrations = false)]
async fn reversible(mut conn: PoolConnection<Postgres>) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;

    let migrator = Migrator::new(Path::new("tests/postgres/migrations_reversible")).await?;

    // run only until first reversible migration
    migrator
        .run_through_version(&mut conn, 20220721124650)
        .await?;

    let latest_version = migrator.latest_version();
    assert_eq!(latest_version, 20220721125033);

    // run migration
    migrator.run(&mut conn).await?;

    let latest_applied_version = migrator.latest_applied_version(&mut conn).await?.unwrap();
    assert_eq!(latest_applied_version, latest_version);

    // check outcome
    let res: i64 = conn
        .fetch_one("SELECT some_payload FROM migrations_reversible_test")
        .await?
        .get(0);
    assert_eq!(res, 101);

    // roll back nothing (last version)
    migrator.undo(&mut conn, 20220721125033).await?;

    // check outcome
    let res: i64 = conn
        .fetch_one("SELECT some_payload FROM migrations_reversible_test")
        .await?
        .get(0);
    assert_eq!(res, 101);

    // roll back one version
    migrator.undo(&mut conn, 20220721124650).await?;

    // check outcome
    let res: i64 = conn
        .fetch_one("SELECT some_payload FROM migrations_reversible_test")
        .await?
        .get(0);
    assert_eq!(res, 100);

    Ok(())
}

#[sqlx::test(migrations = false)]
async fn skip(mut conn: PoolConnection<Postgres>) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;
    let migrator = Migrator::new(Path::new("tests/postgres/migrations_reversible")).await?;

    // get to the state of after the first migration manually
    let sql = include_str!("migrations_reversible/20220721124650_add_table.up.sql");
    let statements: Vec<&str> = sql.split(';').filter(|s| !s.trim().is_empty()).collect();
    for statement in statements {
        conn.execute(statement).await?;
    }

    // skip first migration
    migrator.skip(&mut conn, Some(20220721124650)).await?;

    // check outcome
    let res: i64 = conn
        .fetch_one("SELECT some_payload FROM migrations_reversible_test")
        .await?
        .get(0);
    assert_eq!(res, 100);

    // run remaining migration
    migrator.run(&mut conn).await?;

    // check outcome
    let res: i64 = conn
        .fetch_one("SELECT some_payload FROM migrations_reversible_test")
        .await?
        .get(0);
    assert_eq!(res, 101);

    // roll back one version
    migrator.undo(&mut conn, 20220721124650).await?;

    // check outcome
    let res: i64 = conn
        .fetch_one("SELECT some_payload FROM migrations_reversible_test")
        .await?
        .get(0);
    assert_eq!(res, 100);

    Ok(())
}

#[sqlx::test(migrations = false)]
async fn no_tx(mut conn: PoolConnection<Postgres>) -> anyhow::Result<()> {
    clean_up(&mut conn).await?;
    let migrator = Migrator::new(Path::new("tests/postgres/migrations_no_tx")).await?;

    // run migration
    migrator.run(&mut conn).await?;

    // check outcome
    let res: String = conn
        .fetch_one("SELECT datname FROM pg_database WHERE datname = 'test_db'")
        .await?
        .get(0);

    assert_eq!(res, "test_db");

    Ok(())
}

/// Ensure that we have a clean initial state.
async fn clean_up(conn: &mut PgConnection) -> anyhow::Result<()> {
    conn.execute("DROP DATABASE IF EXISTS test_db").await.ok();
    conn.execute("DROP TABLE migrations_simple_test").await.ok();
    conn.execute("DROP TABLE migrations_reversible_test")
        .await
        .ok();
    conn.execute("DROP TABLE _sqlx_migrations").await.ok();

    Ok(())
}
