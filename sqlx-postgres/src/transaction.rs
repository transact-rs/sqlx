use sqlx_core::bytes::Bytes;
use sqlx_core::database::Database;
use sqlx_core::sql_str::SqlStr;

use crate::error::{Error, PgDatabaseError};
use crate::executor::Executor;
use crate::io::ProtocolDecode;
use crate::message::Notice;

use crate::{PgConnection, Postgres};

pub(crate) use sqlx_core::transaction::*;

/// Implementation of [`TransactionManager`] for PostgreSQL.
pub struct PgTransactionManager;

impl TransactionManager for PgTransactionManager {
    type Database = Postgres;

    async fn begin(conn: &mut PgConnection, statement: Option<SqlStr>) -> Result<(), Error> {
        let depth = conn.inner.transaction_depth;

        let statement = match statement {
            // custom `BEGIN` statements are not allowed if we're already in
            // a transaction (we need to issue a `SAVEPOINT` instead)
            Some(_) if depth > 0 => return Err(Error::InvalidSavePointStatement),
            Some(statement) => statement,
            None => begin_ansi_transaction_sql(depth),
        };

        let rollback = Rollback::new(conn);
        rollback.conn.queue_simple_query(statement.as_str())?;
        // Claim the depth before the round trip, not after. `start_rollback` -- which both
        // this guard and `Transaction`'s own drop guard call -- is a no-op while the depth is
        // zero, so a future cancelled during the await below would otherwise leave the server
        // in a transaction with nothing queued to end it. `Pool` then hands that connection
        // to the next borrower, whose statements silently run inside it. Unwound just below
        // if the BEGIN did not take.
        rollback.conn.inner.transaction_depth += 1;
        rollback.conn.wait_until_ready().await?;
        if !rollback.conn.in_transaction() {
            rollback.conn.inner.transaction_depth -= 1;
            return Err(Error::BeginFailed);
        }
        rollback.defuse();

        Ok(())
    }

    async fn commit(conn: &mut PgConnection) -> Result<(), Error> {
        let depth = conn.inner.transaction_depth;
        if depth == 0 {
            return Ok(());
        }

        if depth == 1 {
            // The server answers `COMMIT` with a `CommandComplete` whose tag is
            // `COMMIT` when the transaction commits and `ROLLBACK` when it rolls
            // the transaction back instead (the block was already aborted), and
            // it may still raise a database error *after* the commit completed
            // (e.g. a pending cancel, or the `log_min_duration_statement`
            // check). `execute` only reports the error, so the tag decides the
            // outcome:
            // - `COMMIT` tag plus a trailing database error: the transaction
            //   committed; report success.
            // - `ROLLBACK` tag: the transaction was rolled back; report an error.
            // - any other outcome: report `execute`'s result as-is.
            // A nested commit issues `RELEASE SAVEPOINT` (tag `RELEASE`), so
            // this only applies to a top-level `COMMIT`.
            conn.inner.last_command_tag = None;

            match conn.execute(commit_ansi_transaction_sql(depth)).await {
                Ok(_) => {
                    conn.inner.transaction_depth -= 1;

                    if conn.inner.last_command_tag.as_deref() == Some(b"ROLLBACK".as_slice()) {
                        return Err(aborted_transaction_error());
                    }

                    Ok(())
                }
                Err(e) => {
                    if matches!(e, Error::Database(_))
                        && conn.inner.last_command_tag.as_deref() == Some(b"COMMIT".as_slice())
                    {
                        // The commit completed before the error arrived.
                        conn.inner.transaction_depth -= 1;
                        Ok(())
                    } else {
                        Err(e)
                    }
                }
            }
        } else {
            conn.execute(commit_ansi_transaction_sql(depth)).await?;

            conn.inner.transaction_depth -= 1;

            Ok(())
        }
    }

    async fn rollback(conn: &mut PgConnection) -> Result<(), Error> {
        if conn.inner.transaction_depth > 0 {
            conn.execute(rollback_ansi_transaction_sql(conn.inner.transaction_depth))
                .await?;

            conn.inner.transaction_depth -= 1;
        }

        Ok(())
    }

    fn start_rollback(conn: &mut PgConnection) {
        if conn.inner.transaction_depth > 0 {
            conn.queue_simple_query(
                rollback_ansi_transaction_sql(conn.inner.transaction_depth).as_str(),
            )
            .expect("BUG: Rollback query somehow too large for protocol");

            conn.inner.transaction_depth -= 1;
        }
    }

    fn get_transaction_depth(conn: &<Self::Database as Database>::Connection) -> usize {
        conn.inner.transaction_depth
    }
}

struct Rollback<'c> {
    conn: &'c mut PgConnection,
    defuse: bool,
}

impl Drop for Rollback<'_> {
    fn drop(&mut self) {
        if !self.defuse {
            PgTransactionManager::start_rollback(self.conn)
        }
    }
}

impl<'c> Rollback<'c> {
    fn new(conn: &'c mut PgConnection) -> Self {
        Self {
            conn,
            defuse: false,
        }
    }
    fn defuse(mut self) {
        self.defuse = true;
    }
}

/// The error to report when the server answers `COMMIT` with a
/// `CommandComplete("ROLLBACK")` tag: the transaction block was already aborted,
/// so the server rolls the transaction back without sending an error of its own.
///
/// This is the standard error PostgreSQL itself returns for any other command
/// run in an aborted block (`25P02`, `in_failed_sql_transaction`), so callers
/// can match on it the same way.
fn aborted_transaction_error() -> Error {
    // `Notice::decode` expects the wire format of an `ErrorResponse` body:
    // a sequence of `[field][string]\0` pairs terminated by an extra `\0`.
    let notice = Notice::decode(Bytes::from_static(
        b"VERROR\0C25P02\0Mcurrent transaction is aborted, commands ignored until end of transaction block\0\0",
    ))
    .expect("BUG: hardcoded error response is not valid");

    Error::Database(Box::new(PgDatabaseError(notice)))
}
