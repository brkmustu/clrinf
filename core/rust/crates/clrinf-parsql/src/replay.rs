use clrinf_core::{
    auth::{AuthError, AuthResult, RevocationChecker},
    replay::{ReplayError, ReplayGuard, ReplayResult},
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Adapts any [`ReplayGuard`] under a fixed `scope` (for example `"jwt_revocations"`) into
/// [`RevocationChecker`] for [`clrinf_adapters::AuthConfig`] / [`clrinf_adapters::TypedAuthConfig`].
pub struct ScopedRevocationChecker<G: ReplayGuard> {
    guard: Arc<G>,
    scope: String,
}

impl<G: ReplayGuard> ScopedRevocationChecker<G> {
    pub fn new(guard: Arc<G>, scope: impl Into<String>) -> Self {
        Self {
            guard,
            scope: scope.into(),
        }
    }
}

impl<G: ReplayGuard> RevocationChecker for ScopedRevocationChecker<G> {
    fn is_revoked(
        &self,
        token_id: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<bool>> + Send + '_>> {
        let token_id = token_id.to_owned();
        Box::pin(async move {
            self.guard
                .is_revoked(&self.scope, &token_id)
                .await
                .map_err(|e| AuthError::Other(e.to_string()))
        })
    }
}

#[cfg(feature = "sqlite")]
mod sqlite_impl {
    use super::*;
    use crate::sqlite::{now_ms, validate_table_name, SqliteBackend};
    use parsql_sqlite::{AsyncSqlitePool, Connection};
    use rusqlite::{params, OptionalExtension};
    use std::sync::Mutex;

    fn init_replay_schema(conn: &Connection, table: &str) -> Result<(), String> {
        validate_table_name(table)?;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                scope TEXT NOT NULL,
                entry_key TEXT NOT NULL,
                expires_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (scope, entry_key)
            );
            CREATE INDEX IF NOT EXISTS idx_{table}_exp ON {table}(expires_at_ms);"
        );
        conn.execute_batch(&ddl)
            .map_err(|e| format!("Failed to initialize replay schema: {e}"))
    }

    /// Lightweight SQLite [`ReplayGuard`] (sync `Connection` or `AsyncSqlitePool`).
    #[derive(Clone)]
    pub struct ParsqlSqliteReplayGuard {
        backend: SqliteBackend,
        table: String,
    }

    impl ParsqlSqliteReplayGuard {
        pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, ReplayError> {
            validate_table_name(table).map_err(ReplayError::Other)?;
            {
                let guard =
                    SqliteBackend::lock_sync(&conn, "replay").map_err(ReplayError::Other)?;
                init_replay_schema(&guard, table).map_err(ReplayError::Other)?;
            }
            Ok(Self {
                backend: SqliteBackend::Sync(conn),
                table: table.to_string(),
            })
        }

        pub fn from_async_pool(pool: AsyncSqlitePool, table: &str) -> Result<Self, ReplayError> {
            validate_table_name(table).map_err(ReplayError::Other)?;
            Ok(Self {
                backend: SqliteBackend::Async(pool),
                table: table.to_string(),
            })
        }

        pub fn in_memory(table: &str) -> Result<Self, ReplayError> {
            let conn = Connection::open_in_memory()
                .map_err(|e| ReplayError::Other(format!("Failed to open SQLite replay DB: {e}")))?;
            Self::from_conn(Arc::new(Mutex::new(conn)), table)
        }

        pub async fn ensure_schema(&self) -> Result<(), ReplayError> {
            let table = self.table.clone();
            self.backend
                .run_with("replay", move |conn| init_replay_schema(conn, &table))
                .await
                .map_err(ReplayError::Other)
        }
    }

    impl ReplayGuard for ParsqlSqliteReplayGuard {
        fn claim_once(
            &self,
            scope: &str,
            key: &str,
            ttl_ms: u64,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            let table = self.table.clone();
            Box::pin(async move {
                let now = now_ms();
                let expires_at = now.saturating_add(i64::try_from(ttl_ms).unwrap_or(i64::MAX));
                self.backend
                    .run_with("replay", move |conn| {
                        let tx = conn
                            .transaction()
                            .map_err(|e| format!("SQLite transaction failed: {e}"))?;
                        let del = format!(
                            "DELETE FROM {table} WHERE scope = ?1 AND entry_key = ?2 AND expires_at_ms <= ?3"
                        );
                        tx.execute(&del, params![scope, key, now])
                            .map_err(|e| format!("SQLite expiry cleanup failed: {e}"))?;
                        let ins = format!(
                            "INSERT OR IGNORE INTO {table} (scope, entry_key, expires_at_ms, updated_at_ms)
                             VALUES (?1, ?2, ?3, ?4)"
                        );
                        let rows = tx
                            .execute(&ins, params![scope, key, expires_at, now])
                            .map_err(|e| format!("SQLite claim_once failed: {e}"))?;
                        tx.commit()
                            .map_err(|e| format!("SQLite commit failed: {e}"))?;
                        Ok(rows == 1)
                    })
                    .await
                    .map_err(ReplayError::Other)
            })
        }

        fn revoke(
            &self,
            scope: &str,
            key: &str,
            expires_at_ms: i64,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<()>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            let table = self.table.clone();
            Box::pin(async move {
                let now = now_ms();
                self.backend
                    .run_with("replay", move |conn| {
                        let sql = format!(
                            "INSERT INTO {table} (scope, entry_key, expires_at_ms, updated_at_ms)
                             VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT(scope, entry_key) DO UPDATE SET
                               expires_at_ms = excluded.expires_at_ms,
                               updated_at_ms = excluded.updated_at_ms"
                        );
                        conn.execute(&sql, params![scope, key, expires_at_ms, now])
                            .map_err(|e| format!("SQLite revoke failed: {e}"))?;
                        Ok(())
                    })
                    .await
                    .map_err(ReplayError::Other)
            })
        }

        fn is_revoked(
            &self,
            scope: &str,
            key: &str,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            let table = self.table.clone();
            Box::pin(async move {
                let now = now_ms();
                self.backend
                    .run_with("replay", move |conn| {
                        let sql = format!(
                            "SELECT 1 FROM {table} WHERE scope = ?1 AND entry_key = ?2 AND expires_at_ms > ?3 LIMIT 1"
                        );
                        let found: Option<i64> = conn
                            .query_row(&sql, params![scope, key, now], |row| row.get(0))
                            .optional()
                            .map_err(|e| format!("SQLite is_revoked failed: {e}"))?;
                        Ok(found.is_some())
                    })
                    .await
                    .map_err(ReplayError::Other)
            })
        }

        fn purge_expired(&self) -> Pin<Box<dyn Future<Output = ReplayResult<u64>> + Send + '_>> {
            let table = self.table.clone();
            Box::pin(async move {
                let now = now_ms();
                self.backend
                    .run_with("replay", move |conn| {
                        let sql = format!("DELETE FROM {table} WHERE expires_at_ms <= ?1");
                        let rows = conn
                            .execute(&sql, params![now])
                            .map_err(|e| format!("SQLite purge failed: {e}"))?;
                        Ok(rows as u64)
                    })
                    .await
                    .map_err(ReplayError::Other)
            })
        }
    }
}

#[cfg(feature = "sqlite")]
pub use sqlite_impl::ParsqlSqliteReplayGuard;

#[cfg(feature = "postgres")]
mod postgres_impl {
    use super::*;
    use parsql_deadpool_postgres::Pool;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn validate_pg_table(name: &str) -> Result<(), ReplayError> {
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return Err(ReplayError::Other(
                "PostgreSQL table name cannot be empty".into(),
            ));
        };
        if !(first.is_ascii_alphabetic() || first == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(ReplayError::Other(format!(
                "Invalid PostgreSQL table name '{name}'"
            )));
        }
        Ok(())
    }

    fn pg_now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }

    /// PostgreSQL TTL [`ReplayGuard`] backed by `parsql-deadpool-postgres` [`Pool`].
    #[derive(Clone)]
    pub struct ParsqlPostgresReplayGuard {
        pool: Pool,
        table: String,
    }

    impl ParsqlPostgresReplayGuard {
        pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, ReplayError> {
            let table = table.into();
            validate_pg_table(&table)?;
            Ok(Self { pool, table })
        }

        pub fn pool(&self) -> &Pool {
            &self.pool
        }

        pub async fn ensure_schema(&self) -> Result<(), ReplayError> {
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
            let ddl = format!(
                "CREATE TABLE IF NOT EXISTS {table} (
                    scope TEXT NOT NULL,
                    entry_key TEXT NOT NULL,
                    expires_at_ms BIGINT NOT NULL,
                    updated_at_ms BIGINT NOT NULL,
                    PRIMARY KEY (scope, entry_key)
                );
                CREATE INDEX IF NOT EXISTS idx_{table}_exp ON {table}(expires_at_ms);",
                table = self.table
            );
            client
                .batch_execute(&ddl)
                .await
                .map_err(|e| ReplayError::Other(format!("PG replay schema failed: {e}")))
        }
    }

    impl ReplayGuard for ParsqlPostgresReplayGuard {
        fn claim_once(
            &self,
            scope: &str,
            key: &str,
            ttl_ms: u64,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            Box::pin(async move {
                let now = pg_now_ms();
                let expires_at = now.saturating_add(i64::try_from(ttl_ms).unwrap_or(i64::MAX));
                let mut client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let tx = client
                    .transaction()
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))?;
                let del = format!(
                    "DELETE FROM {} WHERE scope = $1 AND entry_key = $2 AND expires_at_ms <= $3",
                    self.table
                );
                tx.execute(&del, &[&scope, &key, &now])
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))?;
                let ins = format!(
                    "INSERT INTO {} (scope, entry_key, expires_at_ms, updated_at_ms)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (scope, entry_key) DO NOTHING",
                    self.table
                );
                let rows = tx
                    .execute(&ins, &[&scope, &key, &expires_at, &now])
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))?;
                tx.commit()
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))?;
                Ok(rows == 1)
            })
        }

        fn revoke(
            &self,
            scope: &str,
            key: &str,
            expires_at_ms: i64,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<()>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            Box::pin(async move {
                let now = pg_now_ms();
                let client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let sql = format!(
                    "INSERT INTO {} (scope, entry_key, expires_at_ms, updated_at_ms)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (scope, entry_key) DO UPDATE SET
                       expires_at_ms = EXCLUDED.expires_at_ms,
                       updated_at_ms = EXCLUDED.updated_at_ms",
                    self.table
                );
                client
                    .execute(&sql, &[&scope, &key, &expires_at_ms, &now])
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))?;
                Ok(())
            })
        }

        fn is_revoked(
            &self,
            scope: &str,
            key: &str,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            Box::pin(async move {
                let now = pg_now_ms();
                let client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let sql = format!(
                    "SELECT 1 FROM {} WHERE scope = $1 AND entry_key = $2 AND expires_at_ms > $3 LIMIT 1",
                    self.table
                );
                let found = client
                    .query_opt(&sql, &[&scope, &key, &now])
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))?;
                Ok(found.is_some())
            })
        }

        fn purge_expired(&self) -> Pin<Box<dyn Future<Output = ReplayResult<u64>> + Send + '_>> {
            Box::pin(async move {
                let now = pg_now_ms();
                let client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let sql = format!("DELETE FROM {} WHERE expires_at_ms <= $1", self.table);
                client
                    .execute(&sql, &[&now])
                    .await
                    .map_err(|e| ReplayError::Other(e.to_string()))
            })
        }
    }
}

#[cfg(feature = "postgres")]
pub use postgres_impl::ParsqlPostgresReplayGuard;

#[cfg(feature = "scramdb")]
mod scramdb_impl {
    use super::*;
    use parsql_deadpool_postgres::Pool;
    use parsql_scramdb::{create_pool, ScramDbConfig};

    /// ScramDB TTL [`ReplayGuard`] built on `parsql-scramdb` pooling.
    #[derive(Clone)]
    pub struct ParsqlScramDbReplayGuard {
        inner: ParsqlPostgresReplayGuard,
    }

    impl ParsqlScramDbReplayGuard {
        pub fn from_pool(pool: Pool, table: impl Into<String>) -> Result<Self, ReplayError> {
            Ok(Self {
                inner: ParsqlPostgresReplayGuard::new(pool, table)?,
            })
        }

        pub fn from_config(
            config: &ScramDbConfig,
            table: impl Into<String>,
        ) -> Result<Self, ReplayError> {
            let pool = create_pool(config).map_err(|e| ReplayError::Unavailable(e.to_string()))?;
            Self::from_pool(pool, table)
        }

        pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, ReplayError> {
            Self::from_config(&ScramDbConfig::from_url(url), table)
        }

        pub fn pool(&self) -> &Pool {
            self.inner.pool()
        }

        pub async fn ensure_schema(&self) -> Result<(), ReplayError> {
            self.inner.ensure_schema().await
        }
    }

    impl ReplayGuard for ParsqlScramDbReplayGuard {
        fn claim_once(
            &self,
            scope: &str,
            key: &str,
            ttl_ms: u64,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            self.inner.claim_once(scope, key, ttl_ms)
        }

        fn revoke(
            &self,
            scope: &str,
            key: &str,
            expires_at_ms: i64,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<()>> + Send + '_>> {
            self.inner.revoke(scope, key, expires_at_ms)
        }

        fn is_revoked(
            &self,
            scope: &str,
            key: &str,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            self.inner.is_revoked(scope, key)
        }

        fn purge_expired(&self) -> Pin<Box<dyn Future<Output = ReplayResult<u64>> + Send + '_>> {
            self.inner.purge_expired()
        }
    }
}

#[cfg(feature = "scramdb")]
pub use scramdb_impl::ParsqlScramDbReplayGuard;

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use parsql_sqlite::AsyncSqlitePool;

    #[tokio::test]
    async fn sqlite_replay_guard_claim_revoke_and_scoped_checker_work() {
        let pool = AsyncSqlitePool::open_in_memory().await.unwrap();
        let guard =
            Arc::new(ParsqlSqliteReplayGuard::from_async_pool(pool, "clrinf_replay").unwrap());
        guard.ensure_schema().await.unwrap();

        assert!(guard.claim_once("transfers", "tx-1", 60_000).await.unwrap());
        assert!(!guard.claim_once("transfers", "tx-1", 60_000).await.unwrap());
        assert!(guard.is_revoked("transfers", "tx-1").await.unwrap());

        guard.revoke("jwt", "jti-9", i64::MAX).await.unwrap();
        let checker = ScopedRevocationChecker::new(Arc::clone(&guard), "jwt");
        assert!(checker.is_revoked("jti-9").await.unwrap());
        assert!(!checker.is_revoked("jti-other").await.unwrap());

        guard.revoke("jwt", "jti-old", 0).await.unwrap();
        assert!(guard.purge_expired().await.unwrap() >= 1);
    }
}
