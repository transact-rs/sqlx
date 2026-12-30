use anyhow::Context;
use futures_util::TryStreamExt;
use sqlx::mysql::{MySql, MySqlConnection, MySqlPool, MySqlPoolOptions, MySqlRow};
use sqlx::{Column, Connection, Executor, Row, SqlSafeStr, Statement, TypeInfo};
use sqlx_core::connection::ConnectOptions;
use sqlx_core::types::Type;
use sqlx_mysql::MySqlConnectOptions;
use sqlx_test::{new, setup_if_needed};
use std::env;
use url::Url;

#[sqlx_macros::test]
async fn it_connects() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    conn.ping().await?;
    conn.close().await?;

    Ok(())
}

#[sqlx_macros::test]
async fn it_connects_without_password() -> anyhow::Result<()> {
    setup_if_needed();

    let mut url = Url::parse(&env::var("DATABASE_URL").context("expected DATABASE_URL")?)
        .context("error parsing DATABASE_URL")?;

    url.set_username("no_password").unwrap();
    url.set_password(None).unwrap();

    let mut conn = MySqlConnectOptions::from_url(&url)?.connect().await?;

    let vars = sqlx::raw_sql("SHOW VARIABLES").fetch_all(&mut conn).await?;

    assert!(!vars.is_empty());

    conn.close().await?;

    Ok(())
}

#[sqlx_macros::test]
async fn it_connects_without_password_after_auth_switch() -> anyhow::Result<()> {
    setup_if_needed();

    let mut url = Url::parse(&env::var("DATABASE_URL").context("expected DATABASE_URL")?)
        .context("error parsing DATABASE_URL")?;

    url.set_username("no_password_native").unwrap();
    url.set_password(None).unwrap();

    let options = MySqlConnectOptions::from_url(&url)?;

    for options in [options.clone(), options.password("")] {
        let mut conn = options.connect().await?;

        let vars = sqlx::raw_sql("SHOW VARIABLES").fetch_all(&mut conn).await?;

        assert!(!vars.is_empty());

        conn.close().await?;
    }

    Ok(())
}

#[sqlx_macros::test]
async fn it_maths() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let value = sqlx::query("select 1 + CAST(? AS SIGNED)")
        .bind(5_i32)
        .try_map(|row: MySqlRow| row.try_get::<i32, _>(0))
        .fetch_one(&mut conn)
        .await?;

    assert_eq!(6i32, value);

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_fail_at_querying() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let _ = conn.execute(sqlx::query("SELECT 1")).await?;

    // we are testing that this does not cause a panic!
    let _ = conn
        .execute(sqlx::query("SELECT non_existence_table"))
        .await;

    Ok(())
}

#[sqlx_macros::test]
async fn it_executes() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let _ = conn
        .execute(
            r#"
CREATE TEMPORARY TABLE users (id INTEGER PRIMARY KEY);
            "#,
        )
        .await?;

    for index in 1..=10_i32 {
        let done = sqlx::query("INSERT INTO users (id) VALUES (?)")
            .bind(index)
            .execute(&mut conn)
            .await?;

        assert_eq!(done.rows_affected(), 1);
    }

    let sum: i32 = sqlx::query("SELECT id FROM users")
        .try_map(|row: MySqlRow| row.try_get::<i32, _>(0))
        .fetch(&mut conn)
        .try_fold(0_i32, |acc, x| async move { Ok(acc + x) })
        .await?;

    assert_eq!(sum, 55);

    Ok(())
}

#[sqlx_macros::test]
async fn it_executes_with_pool() -> anyhow::Result<()> {
    let pool: MySqlPool = MySqlPoolOptions::new()
        .min_connections(2)
        .max_connections(2)
        .test_before_acquire(false)
        .connect(&dotenvy::var("DATABASE_URL")?)
        .await?;

    let rows = pool.fetch_all("SELECT 1; SELECT 2").await?;

    assert_eq!(rows.len(), 2);

    let count = pool
        .fetch("SELECT 1; SELECT 2")
        .try_fold(0, |acc, _| async move { Ok(acc + 1) })
        .await?;

    assert_eq!(count, 2);

    Ok(())
}

#[sqlx_macros::test]
async fn it_works_with_cache_disabled() -> anyhow::Result<()> {
    setup_if_needed();

    let mut url = url::Url::parse(&env::var("DATABASE_URL")?)?;
    url.query_pairs_mut()
        .append_pair("statement-cache-capacity", "0");

    let mut conn = MySqlConnection::connect(url.as_ref()).await?;

    for index in 1..=10_i32 {
        let _ = sqlx::query("SELECT ?")
            .bind(index)
            .execute(&mut conn)
            .await?;
    }

    Ok(())
}

#[sqlx_macros::test]
async fn it_drops_results_in_affected_rows() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    // ~1800 rows should be iterated and dropped
    let done = conn
        .execute("select * from mysql.time_zone limit 1575")
        .await?;

    // In MySQL, rows being returned isn't enough to flag it as an _affected_ row
    assert_eq!(0, done.rows_affected());

    Ok(())
}

#[sqlx_macros::test]
async fn it_selects_null() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let (val,): (Option<i32>,) = sqlx::query_as("SELECT NULL").fetch_one(&mut conn).await?;

    assert!(val.is_none());

    let val: Option<i32> = conn.fetch_one("SELECT NULL").await?.try_get(0)?;

    assert!(val.is_none());

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_fetch_one_and_ping() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let (_id,): (i32,) = sqlx::query_as("SELECT 1 as id")
        .fetch_one(&mut conn)
        .await?;

    conn.ping().await?;

    let (_id,): (i32,) = sqlx::query_as("SELECT 1 as id")
        .fetch_one(&mut conn)
        .await?;

    Ok(())
}

/// Test that we can interleave reads and writes to the database in one simple query.
#[sqlx_macros::test]
async fn it_interleaves_reads_and_writes() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let mut s = conn.fetch(
        "
CREATE TEMPORARY TABLE messages (
    id BIGINT PRIMARY KEY AUTO_INCREMENT,
    text TEXT NOT NULL
);

SELECT 'Hello World' as _1;

INSERT INTO messages (text) VALUES ('this is a test');

SELECT id, text FROM messages;
        ",
    );

    let row = s.try_next().await?.unwrap();

    assert!("Hello World" == row.try_get::<&str, _>("_1")?);

    let row = s.try_next().await?.unwrap();

    let id: i64 = row.try_get("id")?;
    let text: &str = row.try_get("text")?;

    assert_eq!(1_i64, id);
    assert_eq!("this is a test", text);

    Ok(())
}

#[sqlx_macros::test]
async fn it_caches_statements() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    for i in 0..2 {
        let row = sqlx::query("SELECT ? AS val")
            .bind(i)
            .persistent(true)
            .fetch_one(&mut conn)
            .await?;

        let val: u32 = row.get("val");

        assert_eq!(i, val);
    }

    assert_eq!(1, conn.cached_statements_size());
    conn.clear_cached_statements().await?;
    assert_eq!(0, conn.cached_statements_size());

    for i in 0..2 {
        let row = sqlx::query("SELECT ? AS val")
            .bind(i)
            .persistent(false)
            .fetch_one(&mut conn)
            .await?;

        let val: u32 = row.get("val");

        assert_eq!(i, val);
    }

    assert_eq!(0, conn.cached_statements_size());

    Ok(())
}

#[sqlx_macros::test]
async fn it_closes_statements_with_persistent_disabled() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let old_statement_count = select_statement_count(&mut conn).await.unwrap_or_default();

    for i in 0..2 {
        let row = sqlx::query("SELECT ? AS val")
            .bind(i)
            .persistent(false)
            .fetch_one(&mut conn)
            .await?;

        let val: i32 = row.get("val");

        assert_eq!(i, val);
    }

    let new_statement_count = select_statement_count(&mut conn).await.unwrap_or_default();

    assert_eq!(old_statement_count, new_statement_count);

    Ok(())
}

#[sqlx_macros::test]
async fn it_closes_statements_with_cache_disabled() -> anyhow::Result<()> {
    setup_if_needed();

    let mut url = url::Url::parse(&env::var("DATABASE_URL")?)?;
    url.query_pairs_mut()
        .append_pair("statement-cache-capacity", "0");

    let mut conn = MySqlConnection::connect(url.as_ref()).await?;

    let old_statement_count = select_statement_count(&mut conn).await.unwrap_or_default();

    for index in 1..=10_i32 {
        let _ = sqlx::query("SELECT ?")
            .bind(index)
            .execute(&mut conn)
            .await?;
    }

    let new_statement_count = select_statement_count(&mut conn).await.unwrap_or_default();

    assert_eq!(old_statement_count, new_statement_count);

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_bind_null_and_non_null_issue_540() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let row = sqlx::query("SELECT ?, ?")
        .bind(50_i32)
        .bind(None::<i32>)
        .fetch_one(&mut conn)
        .await?;

    let v0: Option<i32> = row.get(0);
    let v1: Option<i32> = row.get(1);

    assert_eq!(v0, Some(50));
    assert_eq!(v1, None);

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_bind_only_null_issue_540() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    let row = sqlx::query("SELECT ?")
        .bind(None::<i32>)
        .fetch_one(&mut conn)
        .await?;

    let v0: Option<i32> = row.get(0);

    assert_eq!(v0, None);

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_bind_and_return_years() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    sqlx::raw_sql(
        r#"
CREATE TEMPORARY TABLE too_many_years (
    id INT PRIMARY KEY AUTO_INCREMENT,
    the YEAR NOT NULL
);
    "#,
    )
    .execute(&mut conn)
    .await?;

    sqlx::query(
        r#"
INSERT INTO too_many_years ( the ) VALUES ( ? );
    "#,
    )
    .bind(2142)
    .execute(&mut conn)
    .await?;

    let the: u16 = sqlx::query_scalar("SELECT the FROM too_many_years")
        .fetch_one(&mut conn)
        .await?;

    assert_eq!(the, 2142);

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_prepare_then_execute() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;
    let mut tx = conn.begin().await?;

    let tweet_id: u64 = sqlx::query("INSERT INTO tweet ( text ) VALUES ( 'Hello, World' )")
        .execute(&mut *tx)
        .await?
        .last_insert_id();

    let statement = tx
        .prepare("SELECT * FROM tweet WHERE id = ?".into_sql_str())
        .await?;

    assert_eq!(statement.column(0).name(), "id");
    assert_eq!(statement.column(1).name(), "created_at");
    assert_eq!(statement.column(2).name(), "text");
    assert_eq!(statement.column(3).name(), "owner_id");

    assert_eq!(statement.column(0).type_info().name(), "BIGINT");
    assert_eq!(statement.column(1).type_info().name(), "TIMESTAMP");
    assert_eq!(statement.column(2).type_info().name(), "TEXT");
    assert_eq!(statement.column(3).type_info().name(), "BIGINT");

    let row = statement.query().bind(tweet_id).fetch_one(&mut *tx).await?;
    let tweet_text: &str = row.try_get("text")?;

    assert_eq!(tweet_text, "Hello, World");

    Ok(())
}

// repro is more reliable with the basic scheduler used by `#[tokio::test]`
#[cfg(feature = "_rt-tokio")]
#[tokio::test]
async fn test_issue_622() -> anyhow::Result<()> {
    use std::time::Instant;

    setup_if_needed();

    let pool = MySqlPoolOptions::new()
        .max_connections(1) // also fails with higher counts, e.g. 5
        .connect(&std::env::var("DATABASE_URL").unwrap())
        .await?;

    println!("pool state: {pool:?}");

    let mut handles = vec![];

    // given repro spawned 100 tasks but I found it reliably reproduced with 3
    for i in 0..3 {
        let pool = pool.clone();

        handles.push(sqlx_core::rt::spawn(async move {
            {
                let mut conn = pool.acquire().await.unwrap();

                let _ = sqlx::query("SELECT 1").fetch_one(&mut *conn).await.unwrap();

                // conn gets dropped here and should be returned to the pool
            }

            // (do some other work here without holding on to a connection)
            // this actually fixes the issue, depending on the timeout used
            // sqlx_core::rt::sleep(Duration::from_millis(500)).await;

            {
                let start = Instant::now();
                match pool.acquire().await {
                    Ok(conn) => {
                        println!("{} acquire took {:?}", i, start.elapsed());
                        drop(conn);
                    }
                    Err(e) => panic!("{i} acquire returned error: {e} pool state: {pool:?}"),
                }
            }

            Result::<(), anyhow::Error>::Ok(())
        }));
    }

    futures_util::future::try_join_all(handles).await?;

    Ok(())
}

// A query cancelled mid-read must leave the connection usable.
// Tokio only, since the test cancels through `tokio::select!`.
#[cfg(feature = "_rt-tokio")]
#[tokio::test]
async fn test_cancelled_mid_read_leaves_connection_usable() -> anyhow::Result<()> {
    use std::time::Duration;

    setup_if_needed();

    let mut conn = MySqlConnection::connect(&env::var("DATABASE_URL")?).await?;

    // Rows large enough to span several socket reads, so reads await
    // mid-packet. Built by doubling to keep the SQL short.
    conn.execute("DROP TABLE IF EXISTS sqlx_test_cancel_probe")
        .await?;
    conn.execute(
        "CREATE TABLE sqlx_test_cancel_probe (
            id INT AUTO_INCREMENT PRIMARY KEY,
            filler MEDIUMTEXT NOT NULL
        )",
    )
    .await?;
    conn.execute("INSERT INTO sqlx_test_cancel_probe (filler) VALUES (REPEAT('x', 100000))")
        .await?;
    for _ in 0..5 {
        conn.execute(
            "INSERT INTO sqlx_test_cancel_probe (filler) \
             SELECT filler FROM sqlx_test_cancel_probe",
        )
        .await?;
    }

    let query = "SELECT id, filler FROM sqlx_test_cancel_probe";

    for i in 0u64..300 {
        // Tokio rounds sleeps up to whole milliseconds: a 0 to 3 ms race.
        let cancel_after = Duration::from_micros((i % 23) * 90);

        tokio::select! {
            rows = conn.fetch_all(query) => {
                rows?;
            }
            _ = tokio::time::sleep(cancel_after) => {}
        }

        // `ping` drains what the cancelled read left; a misaligned stream
        // fails or hangs here.
        tokio::time::timeout(Duration::from_secs(30), conn.ping())
            .await
            .map_err(|_| anyhow::anyhow!("connection wedged after cancelled read (iteration {i})"))?
            .with_context(|| format!("iteration {i}"))?;
    }

    conn.execute("DROP TABLE sqlx_test_cancel_probe").await?;
    conn.close().await?;

    Ok(())
}

// A prepare cancelled before its response is read must leave the
// connection usable, and every prepared statement closed or cached.
#[cfg(feature = "_rt-tokio")]
#[tokio::test]
async fn test_cancelled_mid_prepare_leaves_connection_usable() -> anyhow::Result<()> {
    use futures_util::FutureExt;
    use std::time::Duration;

    setup_if_needed();

    let mut conn = MySqlConnection::connect(&env::var("DATABASE_URL")?).await?;

    conn.execute("DROP TABLE IF EXISTS sqlx_test_cancel_probe_prepared")
        .await?;
    conn.execute(
        "CREATE TABLE sqlx_test_cancel_probe_prepared (
            id INT AUTO_INCREMENT PRIMARY KEY,
            filler MEDIUMTEXT NOT NULL
        )",
    )
    .await?;
    conn.execute(
        "INSERT INTO sqlx_test_cancel_probe_prepared (filler) VALUES (REPEAT('x', 100000))",
    )
    .await?;
    for _ in 0..5 {
        conn.execute(
            "INSERT INTO sqlx_test_cancel_probe_prepared (filler) \
             SELECT filler FROM sqlx_test_cancel_probe_prepared",
        )
        .await?;
    }

    let query = "SELECT id, filler FROM sqlx_test_cancel_probe_prepared";

    let (p, c, r) = stmt_prepare_close_counts(&mut conn).await?;
    let mut counts = (p, c, 0, r);

    // Polled once, a fetch sends COM_STMT_PREPARE and is dropped, leaving
    // the response to the drain. The statements cover columns only,
    // parameters and columns, parameters only, and neither.
    let shapes = [
        (query, false),
        (
            "SELECT id FROM sqlx_test_cancel_probe_prepared WHERE id > ?",
            true,
        ),
        ("DO ?", true),
        ("DO 1", false),
    ];

    // Poll-once drops are deterministic: the first poll always ends at the
    // prepare response read, so the balance below can only fail if the
    // drain or the close tracking is wrong. Checked per persistent setting.
    for persistent in [false, true] {
        for (sql, with_param) in shapes {
            for i in 0..100 {
                let mut polled = sqlx::query(sql).persistent(persistent);

                if with_param {
                    polled = polled.bind(0);
                }

                if let Some(rows) = polled.fetch_all(&mut conn).now_or_never() {
                    rows?;
                }

                tokio::time::timeout(Duration::from_secs(30), conn.ping())
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "connection wedged after dropped prepare \
                             ({sql:?}, persistent({persistent}), iteration {i})"
                        )
                    })?
                    .with_context(|| format!("{sql:?}, persistent({persistent}), iteration {i}"))?;
            }
        }

        counts = assert_statement_balance(
            &mut conn,
            counts,
            &format!("dropped prepares, persistent({persistent})"),
        )
        .await?;
    }

    // Mostly cancels inside binary row reads; the loop above covers the
    // prepare drain. No counter balance here: a cancel lands wherever the
    // timer catches the fetch, so the balance depends on timing the code
    // under test does not control. The pings cover the recovery.
    for i in 0u64..300 {
        // A 0 to 3 ms race, as above.
        let cancel_after = Duration::from_micros((i % 23) * 90);

        tokio::select! {
            rows = sqlx::query(query).persistent(false).fetch_all(&mut conn) => {
                rows?;
            }
            _ = tokio::time::sleep(cancel_after) => {}
        }

        tokio::time::timeout(Duration::from_secs(30), conn.ping())
            .await
            .map_err(|_| {
                anyhow::anyhow!("connection wedged after cancelled prepare/execute (iteration {i})")
            })?
            .with_context(|| format!("iteration {i}"))?;
    }

    conn.execute("DROP TABLE sqlx_test_cancel_probe_prepared")
        .await?;
    conn.close().await?;

    Ok(())
}

// The Com_stmt_prepare/Com_stmt_close deltas since `before` must balance
// against the statement cache delta, with server-side re-prepares taken out
// of the prepare side: an execute that finds the statement's metadata stale
// re-prepares it on the server, which counts as Com_stmt_prepare without
// ever getting a COM_STMT_CLOSE. The phase name pins down a leak.
#[cfg(feature = "_rt-tokio")]
async fn assert_statement_balance(
    conn: &mut MySqlConnection,
    before: (u64, u64, u64, u64),
    phase: &str,
) -> anyhow::Result<(u64, u64, u64, u64)> {
    let (prepared, closed, reprepared) = stmt_prepare_close_counts(conn).await?;
    let cached = conn.cached_statements_size() as u64;

    assert_eq!(
        (closed - before.1) + (cached - before.2),
        (prepared - before.0) - (reprepared - before.3),
        "{phase}: {} prepared ({} reprepared), {} closed, cached {cached}",
        prepared - before.0,
        reprepared - before.3,
        closed - before.1
    );

    Ok((prepared, closed, cached, reprepared))
}

// The session's Com_stmt_prepare, Com_stmt_close and Com_stmt_reprepare counts.
#[cfg(feature = "_rt-tokio")]
async fn stmt_prepare_close_counts(conn: &mut MySqlConnection) -> anyhow::Result<(u64, u64, u64)> {
    let rows = conn
        .fetch_all(
            "SHOW SESSION STATUS WHERE Variable_name IN ('Com_stmt_prepare', 'Com_stmt_close', 'Com_stmt_reprepare')",
        )
        .await?;

    let counter = |name: &str| -> anyhow::Result<u64> {
        let row = rows
            .iter()
            .find(|row| row.get::<&str, _>(0).eq_ignore_ascii_case(name))
            .with_context(|| format!("{name} is missing from SHOW SESSION STATUS"))?;

        Ok(row.try_get::<&str, _>(1)?.parse()?)
    };

    Ok((
        counter("Com_stmt_prepare")?,
        counter("Com_stmt_close")?,
        counter("Com_stmt_reprepare")?,
    ))
}

#[sqlx_macros::test]
async fn it_can_work_with_transactions() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;
    sqlx::raw_sql("CREATE TEMPORARY TABLE users (id INTEGER PRIMARY KEY);")
        .execute(&mut conn)
        .await?;

    // begin .. rollback

    let mut tx = conn.begin().await?;
    sqlx::query("INSERT INTO users (id) VALUES (?)")
        .bind(1_i32)
        .execute(&mut *tx)
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(count, 1);
    tx.rollback().await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut conn)
        .await?;
    assert_eq!(count, 0);

    // begin .. commit

    let mut tx = conn.begin().await?;
    sqlx::query("INSERT INTO users (id) VALUES (?)")
        .bind(1_i32)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut conn)
        .await?;
    assert_eq!(count, 1);

    // begin .. (drop)

    {
        let mut tx = conn.begin().await?;

        sqlx::query("INSERT INTO users (id) VALUES (?)")
            .bind(2)
            .execute(&mut *tx)
            .await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(count, 2);
        // tx is dropped
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut conn)
        .await?;
    assert_eq!(count, 1);

    Ok(())
}

#[sqlx_macros::test]
async fn it_can_handle_split_packets() -> anyhow::Result<()> {
    // This will only take effect on new connections
    new::<MySql>()
        .await?
        .execute("SET GLOBAL max_allowed_packet = 4294967297")
        .await?;

    let mut conn = new::<MySql>().await?;

    conn.execute(
        r#"
CREATE TEMPORARY TABLE large_table (data LONGBLOB);
        "#,
    )
    .await?;

    let data = vec![0x41; 0xFF_FF_FF * 2];

    sqlx::query("INSERT INTO large_table (data) VALUES (?)")
        .bind(&data)
        .execute(&mut conn)
        .await?;

    let ret: Vec<u8> = sqlx::query_scalar("SELECT * FROM large_table")
        .fetch_one(&mut conn)
        .await?;

    assert_eq!(ret, data);

    Ok(())
}

#[sqlx_macros::test]
async fn test_shrink_buffers() -> anyhow::Result<()> {
    // We don't really have a good way to test that `.shrink_buffers()` functions as expected
    // without exposing a lot of internals, but we can at least be sure it doesn't
    // materially affect the operation of the connection.

    let mut conn = new::<MySql>().await?;

    // The connection buffer is only 8 KiB by default so this should definitely force it to grow.
    let data = "This string should be 32 bytes!\n".repeat(1024);
    assert_eq!(data.len(), 32 * 1024);

    let ret: String = sqlx::query_scalar("SELECT ?")
        .bind(&data)
        .fetch_one(&mut conn)
        .await?;

    assert_eq!(ret, data);

    conn.shrink_buffers();

    let ret: i64 = sqlx::query_scalar("SELECT ?")
        .bind(12345678i64)
        .fetch_one(&mut conn)
        .await?;

    assert_eq!(ret, 12345678i64);

    Ok(())
}

async fn select_statement_count(conn: &mut MySqlConnection) -> Result<i64, sqlx::Error> {
    // Fails if performance schema does not exist
    sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM performance_schema.threads AS t
        INNER JOIN performance_schema.prepared_statements_instances AS psi
            ON psi.OWNER_THREAD_ID = t.THREAD_ID 
        WHERE t.processlist_id = CONNECTION_ID()
        "#,
    )
    .fetch_one(conn)
    .await
}

#[sqlx_macros::test]
async fn issue_3200() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    sqlx::raw_sql(
        "\
        CREATE TABLE IF NOT EXISTS users
        (
            `id`                     BIGINT AUTO_INCREMENT,
            `username`               VARCHAR(128) NOT NULL,
            PRIMARY KEY (id)
        );
    ",
    )
    .execute(&mut conn)
    .await?;

    let result = sqlx::raw_sql(
        "\
        SET @myvar := 'test@test.com';
        select id from users where username = @myvar;
    ",
    )
    .fetch_optional(&mut conn)
    .await?;

    assert!(result.is_none(), "{result:?}");

    Ok(())
}

#[cfg(mariadb)]
#[sqlx_macros::test]
async fn it_can_name_columns_issue_2206() -> anyhow::Result<()> {
    let mut conn = new::<MySql>().await?;

    sqlx::raw_sql(
        "\
        CREATE TABLE IF NOT EXISTS issue_2206
        (
            `id`                     BIGINT AUTO_INCREMENT,
            `name`                   VARCHAR(128) NOT NULL,
            PRIMARY KEY (id)
        );
    ",
    )
    .execute(&mut conn)
    .await?;

    let row = sqlx::query("INSERT INTO issue_2206 (name) VALUES (?) RETURNING *")
        .bind("Alice")
        .fetch_one(&mut conn)
        .await?;
    let _id: i64 = row.get("id");
    let name: String = row.get("name");

    assert_eq!(&name, "Alice");

    Ok(())
}

#[cfg(feature = "any")]
#[sqlx_macros::test]
async fn any_blob_conversions() -> anyhow::Result<()> {
    use sqlx::Any;
    use sqlx::Decode;
    use sqlx::ValueRef;

    sqlx::any::install_default_drivers();

    let mut conn = new::<Any>().await?;

    sqlx::raw_sql(
        r#"
        CREATE TEMPORARY TABLE any_blob_conversions(
            id INTEGER PRIMARY KEY,
            regular_text TEXT NOT NULL,
            text_binary TEXT COLLATE "utf8mb4_bin" NOT NULL,
            binary_blob BLOB NOT NULL
        );

        INSERT INTO any_blob_conversions(id, regular_text, text_binary, binary_blob)
        VALUES (1, 'Hello, world!', 'Lorem ipsum dolor sit amet', X'01020304DEADBEEF');
   "#,
    )
    .execute(&mut conn)
    .await?;

    let row = sqlx::query("SELECT * FROM any_blob_conversions")
        .fetch_one(&mut conn)
        .await?;

    let id = row.try_get_raw("id")?;
    let regular_text = row.try_get_raw("regular_text")?;
    let text_binary = row.try_get_raw("text_binary")?;
    let binary_blob = row.try_get_raw("binary_blob")?;

    assert_eq!(*id.type_info(), <i32 as Type<Any>>::type_info());
    assert_eq!(<i32 as Decode<Any>>::decode(id).unwrap(), 1);

    assert_eq!(*regular_text.type_info(), <str as Type<Any>>::type_info());
    assert_eq!(
        <&str as Decode<Any>>::decode(regular_text).unwrap(),
        "Hello, world!"
    );

    assert_eq!(*text_binary.type_info(), <str as Type<Any>>::type_info());
    assert_eq!(
        <&str as Decode<Any>>::decode(text_binary).unwrap(),
        "Lorem ipsum dolor sit amet"
    );

    assert_eq!(*binary_blob.type_info(), <[u8] as Type<Any>>::type_info());
    assert_eq!(
        <&[u8] as Decode<Any>>::decode(binary_blob).unwrap(),
        [0x01, 0x02, 0x03, 0x04, 0xDE, 0xAD, 0xBE, 0xEF],
    );

    Ok(())
}

#[sqlx_macros::test]
async fn test_client_found_rows() -> anyhow::Result<()> {
    setup_if_needed();

    let url = url::Url::parse(&env::var("DATABASE_URL")?)?;

    // CLIENT_AFFECTED_ROWS unspecified = true by default.
    let mut conn = MySqlConnectOptions::from_url(&url)?.connect().await?;
    let mut tx = conn.begin().await?;

    tx.execute(sqlx::query(
        "CREATE TEMPORARY TABLE found_rows_testing (id INT PRIMARY KEY, field INT NOT NULL)",
    ))
    .await?;

    let result = tx.execute(sqlx::query("INSERT INTO found_rows_testing VALUES (0, 10) ON DUPLICATE KEY UPDATE field = VALUES(field)")).await?;
    assert_eq!(result.rows_affected(), 1);

    let result = tx.execute(sqlx::query("INSERT INTO found_rows_testing VALUES (0, 10) ON DUPLICATE KEY UPDATE field = VALUES(field)")).await?;
    assert_eq!(result.rows_affected(), 1);

    let result = tx.execute(sqlx::query("INSERT INTO found_rows_testing VALUES (0, 20) ON DUPLICATE KEY UPDATE field = VALUES(field)")).await?;
    assert_eq!(result.rows_affected(), 2);

    tx.rollback().await?;

    // Explicitly unset CLIENT_AFFECTED_ROWS.
    let mut conn = MySqlConnectOptions::from_url(&url)?
        .found_rows(false)
        .connect()
        .await?;
    let mut tx = conn.begin().await?;

    tx.execute(sqlx::query(
        "CREATE TEMPORARY TABLE found_rows_testing (id INT PRIMARY KEY, field INT NOT NULL)",
    ))
    .await?;

    let result = tx.execute(sqlx::query("INSERT INTO found_rows_testing VALUES (0, 10) ON DUPLICATE KEY UPDATE field = VALUES(field)")).await?;
    assert_eq!(result.rows_affected(), 1);

    let result = tx.execute(sqlx::query("INSERT INTO found_rows_testing VALUES (0, 10) ON DUPLICATE KEY UPDATE field = VALUES(field)")).await?;
    assert_eq!(result.rows_affected(), 0);

    let result = tx.execute(sqlx::query("INSERT INTO found_rows_testing VALUES (0, 20) ON DUPLICATE KEY UPDATE field = VALUES(field)")).await?;
    assert_eq!(result.rows_affected(), 2);

    tx.rollback().await?;

    Ok(())
}

// https://github.com/transact-rs/sqlx/issues/879
#[cfg(any(feature = "tls-rustls-base", feature = "tls-native-tls"))]
#[sqlx_macros::test]
async fn ssl_mode_required_with_custom_root_ca() -> anyhow::Result<()> {
    use sqlx::mysql::{MySqlConnectOptions, MySqlSslMode};

    /// Throwaway certificate, guaranteed not to validate.
    ///
    /// Valid until Nov 29 2046 02:26:59 GMT
    const INVALID_CERTIFICATE: &str = "\
-----BEGIN CERTIFICATE-----
MIIBfDCCAS6gAwIBAgIUCBgeyKZUsyDQO5IhN6iWCuAspC0wBQYDK2VwMEQxCzAJ
BgNVBAYTAnVzMQswCQYDVQQIDAJjYTEUMBIGA1UECgwLdHJhbnNhY3QtcnMxEjAQ
BgNVBAMMCXNxbHgudGVzdDAeFw0yNjEyMDQwMjI2NTlaFw00NjExMjkwMjI2NTla
MEQxCzAJBgNVBAYTAnVzMQswCQYDVQQIDAJjYTEUMBIGA1UECgwLdHJhbnNhY3Qt
cnMxEjAQBgNVBAMMCXNxbHgudGVzdDAqMAUGAytlcAMhALQq1P0DArBn+isuAFTK
i4nKnW3Yvj5cdlyDLNx7jDBWozIwMDAdBgNVHQ4EFgQUI6wigLP/4GkzsHA3sxi5
9YjGlGIwDwYDVR0TAQH/BAUwAwEB/zAFBgMrZXADQQA+NxmfS1LfQgLhvIkK27Ew
rzzpBsF5SJIbo/LoX7axIsIFbN9Msn+kNbZ8tfQMlJxKm5QcqlsWI5dhxQoIVF0A
-----END CERTIFICATE-----";

    let url = dotenvy::var("DATABASE_URL")?;

    let options = url
        .parse::<MySqlConnectOptions>()?
        .ssl_mode(MySqlSslMode::Required)
        .ssl_ca_from_pem(INVALID_CERTIFICATE.as_bytes().into())
        .ssl_include_builtin_roots(false);

    let Err(e) = options.connect().await else {
        panic!("expected connection attempt with invalid CA certificate to fail")
    };

    let err_str = e.to_string();

    assert!(
        // OpenSSL
        err_str.contains("certificate verify failed")
            // RusTLS
            || err_str.contains("UnknownIssuer")
            // TLS disabled
            || err_str.contains("server does not support TLS"),
        "unexpected error {err_str:?}"
    );

    Ok(())
}
