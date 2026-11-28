use clrinf_core::RequestContext;
use serde_json::{json, Value};

fn build_context_event(
    ctx: &RequestContext,
    event_id: &str,
    event_type: &str,
    data: Value,
) -> Value {
    json!({
        "tenant_id": ctx.tenant_id,
        "correlation_id": ctx.correlation_id,
        "causation_id": ctx.causation_id,
        "event_id": event_id,
        "type": event_type,
        "data": data,
    })
}

#[cfg(feature = "postgres")]
mod pg_uow {
    use super::*;
    use crate::postgres::ParsqlPostgresOutboxStore;
    use clrinf_core::outbox::OutboxError;
    use parsql_deadpool_postgres::{PoolClient, Transaction};

    /// RequestContext-aware transactional Unit of Work for PostgreSQL / ScramDB.
    ///
    /// Wraps an active `deadpool_postgres::Transaction` and automatically stamps
    /// `tenant_id`, `correlation_id`, and `causation_id` onto every outbox event written via
    /// [`Self::publish_event`]. Dropping without [`Self::commit`] rolls back automatically.
    pub struct PgUnitOfWork<'a> {
        tx: Transaction<'a>,
        ctx: RequestContext,
        outbox_table: String,
    }

    impl<'a> PgUnitOfWork<'a> {
        pub async fn begin(
            client: &'a mut PoolClient,
            ctx: &RequestContext,
            outbox_table: impl Into<String>,
        ) -> Result<Self, OutboxError> {
            let tx = client
                .transaction()
                .await
                .map_err(|e| OutboxError::Other(format!("Failed to begin transaction: {e}")))?;
            Ok(Self {
                tx,
                ctx: ctx.clone(),
                outbox_table: outbox_table.into(),
            })
        }

        pub fn tx(&self) -> &Transaction<'a> {
            &self.tx
        }

        pub fn context(&self) -> &RequestContext {
            &self.ctx
        }

        pub async fn publish_event(
            &self,
            event_id: &str,
            event_type: &str,
            data: Value,
        ) -> Result<(), OutboxError> {
            let event = build_context_event(&self.ctx, event_id, event_type, data);
            ParsqlPostgresOutboxStore::append_in_tx(&self.tx, &self.outbox_table, &event).await
        }

        pub async fn commit(self) -> Result<(), OutboxError> {
            self.tx
                .commit()
                .await
                .map_err(|e| OutboxError::Other(format!("Failed to commit transaction: {e}")))
        }

        pub async fn rollback(self) -> Result<(), OutboxError> {
            self.tx
                .rollback()
                .await
                .map_err(|e| OutboxError::Other(format!("Failed to rollback transaction: {e}")))
        }
    }
}

#[cfg(feature = "postgres")]
pub use pg_uow::PgUnitOfWork;

#[cfg(feature = "sqlite")]
mod sqlite_uow {
    use super::*;
    use crate::sqlite::ParsqlSqliteOutboxStore;
    use clrinf_core::outbox::OutboxError;
    use parsql_core::error::ParsqlError;
    use parsql_sqlite::{AsyncSqlitePool, Transaction};

    /// RequestContext-aware SQLite Unit of Work inside an active `parsql-sqlite` transaction.
    pub struct SqliteUnitOfWork<'t, 'c> {
        tx: &'t Transaction<'c>,
        ctx: RequestContext,
        outbox_table: String,
    }

    impl<'t, 'c> SqliteUnitOfWork<'t, 'c> {
        pub fn new(
            tx: &'t Transaction<'c>,
            ctx: &RequestContext,
            outbox_table: impl Into<String>,
        ) -> Self {
            Self {
                tx,
                ctx: ctx.clone(),
                outbox_table: outbox_table.into(),
            }
        }

        pub fn tx(&self) -> &'t Transaction<'c> {
            self.tx
        }

        pub fn context(&self) -> &RequestContext {
            &self.ctx
        }

        pub fn publish_event(
            &self,
            event_id: &str,
            event_type: &str,
            data: Value,
        ) -> Result<(), OutboxError> {
            let event = build_context_event(&self.ctx, event_id, event_type, data);
            ParsqlSqliteOutboxStore::append_in_tx(self.tx, &self.outbox_table, &event)
        }
    }

    /// Executes `f` inside an atomic SQLite transaction (`AsyncSqlitePool::transaction`) with a
    /// [`SqliteUnitOfWork`] carrying the caller's [`RequestContext`].
    pub async fn run_sqlite_uow<F, R>(
        pool: &AsyncSqlitePool,
        ctx: &RequestContext,
        outbox_table: impl Into<String>,
        f: F,
    ) -> Result<R, ParsqlError>
    where
        F: FnOnce(&SqliteUnitOfWork<'_, '_>) -> Result<R, ParsqlError> + Send + 'static,
        R: Send + 'static,
    {
        let ctx_cloned = ctx.clone();
        let table = outbox_table.into();
        pool.transaction(move |tx| {
            let uow = SqliteUnitOfWork::new(tx, &ctx_cloned, table);
            f(&uow)
        })
        .await
    }
}

#[cfg(feature = "sqlite")]
pub use sqlite_uow::{run_sqlite_uow, SqliteUnitOfWork};

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::sqlite::ParsqlSqliteOutboxStore;
    use clrinf_core::outbox::OutboxStore;
    use parsql_sqlite::{AsyncSqlitePool, Connection};
    use serde_json::json;

    #[tokio::test]
    async fn sqlite_unit_of_work_commits_and_stamps_request_context() {
        let pool = AsyncSqlitePool::open_in_memory().await.unwrap();
        let outbox = ParsqlSqliteOutboxStore::from_async_pool(pool.clone(), "uow_outbox").unwrap();
        outbox.ensure_schema().await.unwrap();
        pool.interact(|conn: &mut Connection| {
            conn.execute_batch("CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT NOT NULL);")
                .map_err(|e| parsql_core::error::ParsqlError::Database(e.to_string()))
        })
        .await
        .unwrap();

        let ctx = RequestContext::new("tenant-uow", "corr-123", "caus-456").unwrap();

        // Rollback preserves neither note nor outbox event
        let rb = run_sqlite_uow(&pool, &ctx, "uow_outbox", |uow| {
            uow.tx()
                .execute("INSERT INTO notes (id, body) VALUES (?1, ?2)", ["n0", "rb"])
                .map_err(|e| parsql_core::error::ParsqlError::Database(e.to_string()))?;
            uow.publish_event("e0", "NoteCreated", json!({"id": "n0"}))
                .map_err(|e| parsql_core::error::ParsqlError::Other(e.to_string()))?;
            Err::<(), _>(parsql_core::error::ParsqlError::Other("abort".into()))
        })
        .await;
        assert!(rb.is_err());
        assert!(outbox.claim(10, 5_000).await.unwrap().is_empty());

        // Commit writes note + context-stamped outbox event atomically
        run_sqlite_uow(&pool, &ctx, "uow_outbox", |uow| {
            uow.tx()
                .execute("INSERT INTO notes (id, body) VALUES (?1, ?2)", ["n1", "ok"])
                .map_err(|e| parsql_core::error::ParsqlError::Database(e.to_string()))?;
            uow.publish_event("e1", "NoteCreated", json!({"id": "n1"}))
                .map_err(|e| parsql_core::error::ParsqlError::Other(e.to_string()))?;
            Ok(())
        })
        .await
        .unwrap();

        let delivered = outbox.claim(10, 5_000).await.unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].event["tenant_id"], "tenant-uow");
        assert_eq!(delivered[0].event["correlation_id"], "corr-123");
        assert_eq!(delivered[0].event["causation_id"], "caus-456");
        assert_eq!(delivered[0].event["type"], "NoteCreated");
    }
}
