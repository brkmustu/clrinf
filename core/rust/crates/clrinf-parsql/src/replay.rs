use clrinf_core::{
    auth::{AuthError, AuthResult, RevocationChecker},
    clock::{Clock, SystemClock},
    replay::ReplayGuard,
};
#[cfg(any(feature = "postgres", feature = "sqlite"))]
use clrinf_core::replay::{ReplayError, ReplayResult};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Timestamp and TTL storage unit used by [`ReplaySchema`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayTimeUnit {
    /// Store timestamps and TTLs as Unix epoch milliseconds (default).
    #[default]
    Milliseconds,
    /// Store timestamps and TTLs as Unix epoch seconds (e.g. `expires_at BIGINT`).
    Seconds,
}

impl ReplayTimeUnit {
    pub fn now(&self) -> i64 {
        self.now_from(&SystemClock)
    }

    pub fn now_from(&self, clock: &dyn Clock) -> i64 {
        match self {
            Self::Milliseconds => clock.now_ms(),
            Self::Seconds => clock.now_secs(),
        }
    }

    pub fn ttl_from_ms(&self, ttl_ms: u64) -> i64 {
        match self {
            Self::Milliseconds => i64::try_from(ttl_ms).unwrap_or(i64::MAX),
            Self::Seconds => {
                let secs = if ttl_ms == 0 {
                    0
                } else {
                    ttl_ms.div_ceil(1000)
                };
                i64::try_from(secs).unwrap_or(i64::MAX)
            }
        }
    }

    pub fn expires_at_from_ms(&self, expires_at_ms: i64) -> i64 {
        match self {
            Self::Milliseconds => expires_at_ms,
            Self::Seconds => expires_at_ms.div_euclid(1000),
        }
    }
}

fn validate_identifier(kind: &str, name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(format!("{kind} cannot be empty"));
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!(
            "Invalid SQL {kind} '{name}'; expected [a-zA-Z_][a-zA-Z0-9_]*"
        ));
    }
    Ok(())
}

/// Configurable table, column, and time-unit layout for SQL-backed [`ReplayGuard`] stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaySchema {
    pub table: String,
    pub scope_column: Option<String>,
    pub key_column: String,
    pub expires_at_column: String,
    pub updated_at_column: Option<String>,
    pub time_unit: ReplayTimeUnit,
}

impl Default for ReplaySchema {
    fn default() -> Self {
        Self::default_for("clrinf_replay")
    }
}

impl ReplaySchema {
    /// Standard scoped millisecond schema:
    /// `(scope, entry_key, expires_at_ms, updated_at_ms)` with `PRIMARY KEY (scope, entry_key)`.
    pub fn default_for(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            scope_column: Some("scope".into()),
            key_column: "entry_key".into(),
            expires_at_column: "expires_at_ms".into(),
            updated_at_column: Some("updated_at_ms".into()),
            time_unit: ReplayTimeUnit::Milliseconds,
        }
    }

    /// Minimal unscoped seconds schema (ideal for dedicated tables like `jwt_revocations(jti, expires_at)`
    /// or `seen_transfers(transfer_id, expires_at)`).
    pub fn unscoped(
        table: impl Into<String>,
        key_column: impl Into<String>,
        expires_at_column: impl Into<String>,
    ) -> Self {
        Self {
            table: table.into(),
            scope_column: None,
            key_column: key_column.into(),
            expires_at_column: expires_at_column.into(),
            updated_at_column: None,
            time_unit: ReplayTimeUnit::Seconds,
        }
    }

    pub fn with_scope_column(mut self, col: impl Into<String>) -> Self {
        self.scope_column = Some(col.into());
        self
    }

    pub fn without_scope_column(mut self) -> Self {
        self.scope_column = None;
        self
    }

    pub fn with_updated_at_column(mut self, col: impl Into<String>) -> Self {
        self.updated_at_column = Some(col.into());
        self
    }

    pub fn without_updated_at_column(mut self) -> Self {
        self.updated_at_column = None;
        self
    }

    pub fn with_time_unit(mut self, unit: ReplayTimeUnit) -> Self {
        self.time_unit = unit;
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        parsql_core::dialect::validate_identifier(&self.table).map_err(|e| e.to_string())?;
        if let Some(scope) = &self.scope_column {
            validate_identifier("scope column", scope)?;
        }
        validate_identifier("key column", &self.key_column)?;
        validate_identifier("expires_at column", &self.expires_at_column)?;
        if let Some(upd) = &self.updated_at_column {
            validate_identifier("updated_at column", upd)?;
        }
        Ok(())
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    fn pk_columns(&self) -> String {
        match &self.scope_column {
            Some(scope) => format!("{scope}, {}", self.key_column),
            None => self.key_column.clone(),
        }
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    pub(crate) fn ddl(&self, int_type: &str) -> String {
        let mut cols = Vec::with_capacity(4);
        if let Some(scope) = &self.scope_column {
            cols.push(format!("{scope} TEXT NOT NULL"));
        }
        cols.push(format!("{} TEXT NOT NULL", self.key_column));
        cols.push(format!("{} {int_type} NOT NULL", self.expires_at_column));
        if let Some(upd) = &self.updated_at_column {
            cols.push(format!("{upd} {int_type} NOT NULL"));
        }
        cols.push(format!("PRIMARY KEY ({})", self.pk_columns()));
        let idx_table = self.table.replace('.', "_");
        format!(
            "CREATE TABLE IF NOT EXISTS {table} (\n  {body}\n);\nCREATE INDEX IF NOT EXISTS idx_{idx_table}_exp ON {table}({exp});",
            table = self.table,
            body = cols.join(",\n  "),
            exp = self.expires_at_column
        )
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    fn delete_one_expired_sql(&self, p: &str) -> String {
        match &self.scope_column {
            Some(scope) => format!(
                "DELETE FROM {} WHERE {scope} = {p}1 AND {} = {p}2 AND {} <= {p}3",
                self.table, self.key_column, self.expires_at_column
            ),
            None => format!(
                "DELETE FROM {} WHERE {} = {p}1 AND {} <= {p}2",
                self.table, self.key_column, self.expires_at_column
            ),
        }
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    fn write_sql(&self, p: &str, do_update_on_conflict: bool) -> String {
        let mut cols = Vec::with_capacity(4);
        let mut idx = 1usize;
        let mut vals = Vec::with_capacity(4);

        if let Some(scope) = &self.scope_column {
            cols.push(scope.as_str());
            vals.push(format!("{p}{idx}"));
            idx += 1;
        }
        cols.push(self.key_column.as_str());
        vals.push(format!("{p}{idx}"));
        idx += 1;

        cols.push(self.expires_at_column.as_str());
        vals.push(format!("{p}{idx}"));
        idx += 1;

        if let Some(upd) = &self.updated_at_column {
            cols.push(upd.as_str());
            vals.push(format!("{p}{idx}"));
        }

        let pk = self.pk_columns();
        let conflict = if do_update_on_conflict {
            let mut sets = vec![format!("{0} = EXCLUDED.{0}", self.expires_at_column)];
            if let Some(upd) = &self.updated_at_column {
                sets.push(format!("{upd} = EXCLUDED.{upd}"));
            }
            format!("ON CONFLICT ({pk}) DO UPDATE SET {}", sets.join(", "))
        } else {
            format!("ON CONFLICT ({pk}) DO NOTHING")
        };

        format!(
            "INSERT INTO {} ({}) VALUES ({}) {}",
            self.table,
            cols.join(", "),
            vals.join(", "),
            conflict
        )
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    fn is_revoked_sql(&self, p: &str) -> String {
        match &self.scope_column {
            Some(scope) => format!(
                "SELECT 1 FROM {} WHERE {scope} = {p}1 AND {} = {p}2 AND {} > {p}3 LIMIT 1",
                self.table, self.key_column, self.expires_at_column
            ),
            None => format!(
                "SELECT 1 FROM {} WHERE {} = {p}1 AND {} > {p}2 LIMIT 1",
                self.table, self.key_column, self.expires_at_column
            ),
        }
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    fn purge_expired_sql(&self, p: &str) -> String {
        format!(
            "DELETE FROM {} WHERE {} <= {p}1",
            self.table, self.expires_at_column
        )
    }
}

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
    use crate::sqlite::SqliteBackend;
    use parsql_sqlite::{AsyncSqlitePool, Connection};
    use rusqlite::{types::ToSql, OptionalExtension};
    use std::sync::Mutex;

    fn init_replay_schema(conn: &Connection, schema: &ReplaySchema) -> Result<(), String> {
        schema.validate()?;
        let ddl = schema.ddl("INTEGER");
        conn.execute_batch(&ddl)
            .map_err(|e| format!("Failed to initialize replay schema: {e}"))
    }

    /// Lightweight SQLite [`ReplayGuard`] (sync `Connection` or `AsyncSqlitePool`).
    #[derive(Clone)]
    pub struct ParsqlSqliteReplayGuard {
        backend: SqliteBackend,
        schema: ReplaySchema,
        clock: Arc<dyn Clock>,
    }

    impl ParsqlSqliteReplayGuard {
        pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, ReplayError> {
            Self::from_conn_with_schema(conn, ReplaySchema::default_for(table))
        }

        pub fn from_conn_with_schema(
            conn: Arc<Mutex<Connection>>,
            schema: ReplaySchema,
        ) -> Result<Self, ReplayError> {
            schema.validate().map_err(ReplayError::Other)?;
            {
                let guard =
                    SqliteBackend::lock_sync(&conn, "replay").map_err(ReplayError::Other)?;
                init_replay_schema(&guard, &schema).map_err(ReplayError::Other)?;
            }
            Ok(Self {
                backend: SqliteBackend::Sync(conn),
                schema,
                clock: Arc::new(SystemClock),
            })
        }

        pub fn from_async_pool(pool: AsyncSqlitePool, table: &str) -> Result<Self, ReplayError> {
            Self::from_async_pool_with_schema(pool, ReplaySchema::default_for(table))
        }

        pub fn from_async_pool_with_schema(
            pool: AsyncSqlitePool,
            schema: ReplaySchema,
        ) -> Result<Self, ReplayError> {
            schema.validate().map_err(ReplayError::Other)?;
            Ok(Self {
                backend: SqliteBackend::Async(pool),
                schema,
                clock: Arc::new(SystemClock),
            })
        }

        pub fn in_memory(table: &str) -> Result<Self, ReplayError> {
            Self::in_memory_with_schema(ReplaySchema::default_for(table))
        }

        pub fn in_memory_with_schema(schema: ReplaySchema) -> Result<Self, ReplayError> {
            let conn = Connection::open_in_memory().map_err(|e| {
                ReplayError::database(format!("Failed to open SQLite replay DB: {e}"), None, false)
            })?;
            Self::from_conn_with_schema(Arc::new(Mutex::new(conn)), schema)
        }

        pub fn with_time_unit(mut self, unit: ReplayTimeUnit) -> Self {
            self.schema.time_unit = unit;
            self
        }

        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        pub fn schema(&self) -> &ReplaySchema {
            &self.schema
        }

        pub async fn ensure_schema(&self) -> Result<(), ReplayError> {
            let schema = self.schema.clone();
            self.backend
                .run_with("replay", move |conn| init_replay_schema(conn, &schema))
                .await
                .map_err(ReplayError::Other)
        }
    }

    #[allow(clippy::ptr_arg)]
    fn sqlite_scope_key_time_params<'a>(
        has_scope: bool,
        scope: &'a String,
        key: &'a String,
        ts: &'a i64,
    ) -> Vec<&'a dyn ToSql> {
        if has_scope {
            vec![scope as &dyn ToSql, key, ts]
        } else {
            vec![key as &dyn ToSql, ts]
        }
    }

    #[allow(clippy::ptr_arg)]
    fn sqlite_write_params<'a>(
        schema: &ReplaySchema,
        scope: &'a String,
        key: &'a String,
        expires_at: &'a i64,
        updated_at: &'a i64,
    ) -> Vec<&'a dyn ToSql> {
        let mut p: Vec<&dyn ToSql> = Vec::with_capacity(4);
        if schema.scope_column.is_some() {
            p.push(scope);
        }
        p.push(key);
        p.push(expires_at);
        if schema.updated_at_column.is_some() {
            p.push(updated_at);
        }
        p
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
            let schema = self.schema.clone();
            let clock = Arc::clone(&self.clock);
            Box::pin(async move {
                let now = schema.time_unit.now_from(&*clock);
                let ttl = schema.time_unit.ttl_from_ms(ttl_ms);
                let expires_at = now.saturating_add(ttl);
                let del = schema.delete_one_expired_sql("?");
                let ins = schema.write_sql("?", false);
                let has_scope = schema.scope_column.is_some();
                self.backend
                    .run_with("replay", move |conn| {
                        let tx = conn
                            .transaction()
                            .map_err(|e| format!("SQLite transaction failed: {e}"))?;
                        let del_params =
                            sqlite_scope_key_time_params(has_scope, &scope, &key, &now);
                        tx.execute(&del, rusqlite::params_from_iter(del_params))
                            .map_err(|e| format!("SQLite expiry cleanup failed: {e}"))?;
                        let ins_params =
                            sqlite_write_params(&schema, &scope, &key, &expires_at, &now);
                        let rows = tx
                            .execute(&ins, rusqlite::params_from_iter(ins_params))
                            .map_err(|e| format!("SQLite claim_once failed: {e}"))?;
                        tx.commit()
                            .map_err(|e| format!("SQLite commit failed: {e}"))?;
                        Ok(rows == 1)
                    })
                    .await
                    .map_err(|e| ReplayError::database(e, None, false))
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
            let schema = self.schema.clone();
            let clock = Arc::clone(&self.clock);
            Box::pin(async move {
                let now = schema.time_unit.now_from(&*clock);
                let expires_at = schema.time_unit.expires_at_from_ms(expires_at_ms);
                let sql = schema.write_sql("?", true);
                self.backend
                    .run_with("replay", move |conn| {
                        let p = sqlite_write_params(&schema, &scope, &key, &expires_at, &now);
                        conn.execute(&sql, rusqlite::params_from_iter(p))
                            .map_err(|e| format!("SQLite revoke failed: {e}"))?;
                        Ok(())
                    })
                    .await
                    .map_err(|e| ReplayError::database(e, None, false))
            })
        }

        fn is_revoked(
            &self,
            scope: &str,
            key: &str,
        ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>> {
            let scope = scope.to_owned();
            let key = key.to_owned();
            let schema = self.schema.clone();
            let clock = Arc::clone(&self.clock);
            Box::pin(async move {
                let now = schema.time_unit.now_from(&*clock);
                let sql = schema.is_revoked_sql("?");
                let has_scope = schema.scope_column.is_some();
                self.backend
                    .run_with("replay", move |conn| {
                        let p = sqlite_scope_key_time_params(has_scope, &scope, &key, &now);
                        let found: Option<i64> = conn
                            .query_row(&sql, rusqlite::params_from_iter(p), |row| row.get(0))
                            .optional()
                            .map_err(|e| format!("SQLite is_revoked failed: {e}"))?;
                        Ok(found.is_some())
                    })
                    .await
                    .map_err(|e| ReplayError::database(e, None, false))
            })
        }

        fn purge_expired(&self) -> Pin<Box<dyn Future<Output = ReplayResult<u64>> + Send + '_>> {
            let schema = self.schema.clone();
            let clock = Arc::clone(&self.clock);
            Box::pin(async move {
                let now = schema.time_unit.now_from(&*clock);
                let sql = schema.purge_expired_sql("?");
                self.backend
                    .run_with("replay", move |conn| {
                        let rows = conn
                            .execute(&sql, rusqlite::params![now])
                            .map_err(|e| format!("SQLite purge failed: {e}"))?;
                        Ok(rows as u64)
                    })
                    .await
                    .map_err(|e| ReplayError::database(e, None, false))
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
    use tokio_postgres::types::ToSql;

    #[allow(clippy::ptr_arg)]
    fn pg_scope_key_time_params<'a>(
        has_scope: bool,
        scope: &'a String,
        key: &'a String,
        ts: &'a i64,
    ) -> Vec<&'a (dyn ToSql + Sync)> {
        if has_scope {
            vec![scope as &(dyn ToSql + Sync), key, ts]
        } else {
            vec![key as &(dyn ToSql + Sync), ts]
        }
    }

    #[allow(clippy::ptr_arg)]
    fn pg_write_params<'a>(
        schema: &ReplaySchema,
        scope: &'a String,
        key: &'a String,
        expires_at: &'a i64,
        updated_at: &'a i64,
    ) -> Vec<&'a (dyn ToSql + Sync)> {
        let mut p: Vec<&(dyn ToSql + Sync)> = Vec::with_capacity(4);
        if schema.scope_column.is_some() {
            p.push(scope);
        }
        p.push(key);
        p.push(expires_at);
        if schema.updated_at_column.is_some() {
            p.push(updated_at);
        }
        p
    }

    fn pg_replay_err(err: tokio_postgres::Error) -> ReplayError {
        if let Some(db) = err.as_db_error() {
            let code = db.code().code().to_string();
            let retryable = matches!(code.as_str(), "40001" | "40P01" | "55P03");
            ReplayError::database(err.to_string(), Some(code), retryable)
        } else {
            ReplayError::Unavailable(err.to_string())
        }
    }

    /// PostgreSQL TTL [`ReplayGuard`] backed by `parsql-deadpool-postgres` [`Pool`].
    #[derive(Clone)]
    pub struct ParsqlPostgresReplayGuard {
        pool: Pool,
        schema: ReplaySchema,
        clock: Arc<dyn Clock>,
    }

    impl ParsqlPostgresReplayGuard {
        pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, ReplayError> {
            Self::with_schema(pool, ReplaySchema::default_for(table))
        }

        pub fn with_schema(pool: Pool, schema: ReplaySchema) -> Result<Self, ReplayError> {
            schema.validate().map_err(ReplayError::Other)?;
            Ok(Self {
                pool,
                schema,
                clock: Arc::new(SystemClock),
            })
        }

        pub fn with_time_unit(mut self, unit: ReplayTimeUnit) -> Self {
            self.schema.time_unit = unit;
            self
        }

        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        pub fn schema(&self) -> &ReplaySchema {
            &self.schema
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
            let ddl = self.schema.ddl("BIGINT");
            client.batch_execute(&ddl).await.map_err(pg_replay_err)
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
                let now = self.schema.time_unit.now_from(&*self.clock);
                let ttl = self.schema.time_unit.ttl_from_ms(ttl_ms);
                let expires_at = now.saturating_add(ttl);
                let mut client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let tx = client.transaction().await.map_err(pg_replay_err)?;
                let del = self.schema.delete_one_expired_sql("$");
                let del_params = pg_scope_key_time_params(
                    self.schema.scope_column.is_some(),
                    &scope,
                    &key,
                    &now,
                );
                tx.execute(&del, &del_params).await.map_err(pg_replay_err)?;
                let ins = self.schema.write_sql("$", false);
                let ins_params = pg_write_params(&self.schema, &scope, &key, &expires_at, &now);
                let rows = tx.execute(&ins, &ins_params).await.map_err(pg_replay_err)?;
                tx.commit().await.map_err(pg_replay_err)?;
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
                let now = self.schema.time_unit.now_from(&*self.clock);
                let expires_at = self.schema.time_unit.expires_at_from_ms(expires_at_ms);
                let client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let sql = self.schema.write_sql("$", true);
                let params = pg_write_params(&self.schema, &scope, &key, &expires_at, &now);
                client.execute(&sql, &params).await.map_err(pg_replay_err)?;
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
                let now = self.schema.time_unit.now_from(&*self.clock);
                let client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let sql = self.schema.is_revoked_sql("$");
                let params = pg_scope_key_time_params(
                    self.schema.scope_column.is_some(),
                    &scope,
                    &key,
                    &now,
                );
                let found = client
                    .query_opt(&sql, &params)
                    .await
                    .map_err(pg_replay_err)?;
                Ok(found.is_some())
            })
        }

        fn purge_expired(&self) -> Pin<Box<dyn Future<Output = ReplayResult<u64>> + Send + '_>> {
            Box::pin(async move {
                let now = self.schema.time_unit.now_from(&*self.clock);
                let client = self
                    .pool
                    .get()
                    .await
                    .map_err(|e| ReplayError::Unavailable(e.to_string()))?;
                let sql = self.schema.purge_expired_sql("$");
                client.execute(&sql, &[&now]).await.map_err(pg_replay_err)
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
            Self::from_pool_with_schema(pool, ReplaySchema::default_for(table))
        }

        pub fn from_pool_with_schema(
            pool: Pool,
            schema: ReplaySchema,
        ) -> Result<Self, ReplayError> {
            Ok(Self {
                inner: ParsqlPostgresReplayGuard::with_schema(pool, schema)?,
            })
        }

        pub fn from_config(
            config: &ScramDbConfig,
            table: impl Into<String>,
        ) -> Result<Self, ReplayError> {
            Self::from_config_with_schema(config, ReplaySchema::default_for(table))
        }

        pub fn from_config_with_schema(
            config: &ScramDbConfig,
            schema: ReplaySchema,
        ) -> Result<Self, ReplayError> {
            let pool = create_pool(config).map_err(|e| ReplayError::Unavailable(e.to_string()))?;
            Self::from_pool_with_schema(pool, schema)
        }

        pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, ReplayError> {
            Self::from_url_with_schema(url, ReplaySchema::default_for(table))
        }

        pub fn from_url_with_schema(url: &str, schema: ReplaySchema) -> Result<Self, ReplayError> {
            Self::from_config_with_schema(&ScramDbConfig::from_url(url), schema)
        }

        pub fn with_time_unit(mut self, unit: ReplayTimeUnit) -> Self {
            self.inner = self.inner.with_time_unit(unit);
            self
        }

        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.inner = self.inner.with_clock(clock);
            self
        }

        pub fn schema(&self) -> &ReplaySchema {
            self.inner.schema()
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

    #[tokio::test]
    async fn sqlite_unscoped_seconds_schema_works_for_jwt_revocations() {
        let pool = AsyncSqlitePool::open_in_memory().await.unwrap();
        let schema = ReplaySchema::unscoped("jwt_revocations", "jti", "expires_at");
        let guard = Arc::new(
            ParsqlSqliteReplayGuard::from_async_pool_with_schema(pool.clone(), schema).unwrap(),
        );
        guard.ensure_schema().await.unwrap();

        assert!(guard
            .claim_once("ignored", "nonce-1", 60_000)
            .await
            .unwrap());
        assert!(!guard
            .claim_once("ignored", "nonce-1", 60_000)
            .await
            .unwrap());

        let future_ms = ReplayTimeUnit::Milliseconds.now() + 60_000;
        guard.revoke("ignored", "jti-1", future_ms).await.unwrap();
        let checker = ScopedRevocationChecker::new(Arc::clone(&guard), "jwt_revocations");
        assert!(checker.is_revoked("jti-1").await.unwrap());

        // Verify stored timestamp is in Unix seconds rather than milliseconds
        let stored: i64 = pool
            .interact(|conn| {
                conn.query_row(
                    "SELECT expires_at FROM jwt_revocations WHERE jti = 'jti-1'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| parsql_core::error::ParsqlError::Database(e.to_string()))
            })
            .await
            .unwrap();
        assert_eq!(stored, future_ms.div_euclid(1000));

        guard.revoke("ignored", "jti-expired", 1000).await.unwrap();
        assert!(guard.purge_expired().await.unwrap() >= 1);
        assert!(!guard.is_revoked("ignored", "jti-expired").await.unwrap());
    }

    #[tokio::test]
    async fn sqlite_replay_guard_uses_injected_manual_clock_deterministically() {
        use clrinf_core::clock::ManualClock;

        let clock = Arc::new(ManualClock::from_secs(100));
        let pool = AsyncSqlitePool::open_in_memory().await.unwrap();
        let guard = ParsqlSqliteReplayGuard::from_async_pool_with_schema(
            pool,
            ReplaySchema::unscoped("seen_transfer_ids", "transfer_id", "expires_at"),
        )
        .unwrap()
        .with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
        guard.ensure_schema().await.unwrap();

        // Expires at 100 + 400s = 500s
        assert!(guard.claim_once("_", "tx-500", 400_000).await.unwrap());
        assert!(!guard.claim_once("_", "tx-500", 400_000).await.unwrap());

        clock.set_secs(499);
        assert!(guard.is_revoked("_", "tx-500").await.unwrap());

        // At t=500s expiry threshold is reached, claim_once re-acquires cleanly without sleeping
        clock.set_secs(500);
        assert!(!guard.is_revoked("_", "tx-500").await.unwrap());
        assert!(guard.claim_once("_", "tx-500", 60_000).await.unwrap());
    }
}
