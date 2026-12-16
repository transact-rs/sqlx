use std::collections::HashMap;
use std::ffi::CStr;

use futures_executor::block_on;
use libsqlite3_sys::{
    sqlite3_next_stmt, sqlite3_sql, sqlite3_stmt_status, SQLITE_STMTSTATUS_REPREPARE,
};
use sqlx_core::connection::Connection;
use sqlx_core::query::query;
use sqlx_core::raw_sql::raw_sql;
use sqlx_core::row::Row;
use sqlx_sqlite::{Sqlite, SqliteConnection};

async fn execute_queries(conn: &mut SqliteConnection, count: usize) {
    for _ in 0..count {
        query::<Sqlite>("SELECT id FROM t WHERE a = ?1 AND b = ?2")
            .bind("x")
            .bind("y")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        query::<Sqlite>("SELECT DISTINCT b FROM t WHERE a = ?1 AND b IS NOT NULL")
            .bind("x")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        query::<Sqlite>("SELECT c.id FROM c JOIN p ON p.id = c.p WHERE c.p = ?1 AND c.kind = ?2")
            .bind(1_i64)
            .bind("y")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    }
}

async fn reprepare_counts(conn: &mut SqliteConnection) -> HashMap<String, i32> {
    let mut handle = conn.lock_handle().await.unwrap();
    let mut counts = HashMap::new();

    unsafe {
        let db = handle.as_raw_handle().as_ptr();
        let mut statement = sqlite3_next_stmt(db, std::ptr::null_mut());

        while !statement.is_null() {
            let sql = CStr::from_ptr(sqlite3_sql(statement))
                .to_string_lossy()
                .into_owned();
            let count = sqlite3_stmt_status(statement, SQLITE_STMTSTATUS_REPREPARE, 0);

            if count > 0 {
                counts.insert(sql, count);
            }

            statement = sqlite3_next_stmt(db, statement);
        }
    }

    counts
}

#[test]
fn cached_statements_are_not_reprepared_on_every_execution() {
    block_on(async {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();

        raw_sql(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, b TEXT);
             CREATE INDEX t_a ON t (a);
             CREATE INDEX t_b ON t (b);
             INSERT INTO t (a, b) VALUES ('x', 'y');
             CREATE TABLE p (id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE c (id INTEGER PRIMARY KEY, p INTEGER, kind TEXT);
             CREATE INDEX c_p ON c (p);
             INSERT INTO p (id, name) VALUES (1, 'x');
             INSERT INTO c (p, kind) VALUES (1, 'y');",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        execute_queries(&mut conn, 10).await;
        let initial_counts = reprepare_counts(&mut conn).await;
        execute_queries(&mut conn, 100).await;
        let final_counts = reprepare_counts(&mut conn).await;

        assert!(
            final_counts == initial_counts,
            "SQLite prepared cached statements again: initial={initial_counts:?}, final={final_counts:?}"
        );
    });
}

#[test]
fn cached_statement_binds_missing_arguments_to_null() {
    block_on(async {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();

        for sql in ["SELECT ?1, ?2", "SELECT ?, ?"] {
            let row = query::<Sqlite>(sql)
                .bind("x")
                .bind("y")
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(row.try_get::<String, _>(0).unwrap(), "x");
            assert_eq!(row.try_get::<String, _>(1).unwrap(), "y");

            let row = query::<Sqlite>(sql)
                .bind("x")
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(row.try_get::<String, _>(0).unwrap(), "x");
            assert_eq!(row.try_get::<Option<String>, _>(1).unwrap(), None);
        }
    });
}
