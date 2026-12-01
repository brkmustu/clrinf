use crate::error::{parsql_to_outbox_error, sqlite_to_outbox_error};
use crate::idempotency_schema::{decode_claim_row, IdempotencySchema};
use crate::outbox_schema::{OutboxSchema, SqlDialectStyle};
use async_trait::async_trait;
use clrinf_core::{
    crud::{CrudEntity, CrudError, CrudQuery, CrudStore, PagedResult},
    idempotency::{
        IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyResult, IdempotencyStore,
    },
    outbox::{OutboxDelivery, OutboxError, OutboxResult, OutboxStore},
};
use parsql_sqlite::{AsyncSqlitePool, Connection, Transaction};
use rusqlite::{params, params_from_iter, ErrorCode, OptionalExtension};
use serde_json::Value;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub(crate) fn validate_table_name(name: &str) -> Result<(), String> {
    parsql_core::dialect::validate_identifier(name).map_err(|e| e.to_string())
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[derive(Clone)]
pub(crate) enum SqliteBackend {
    Sync(Arc<Mutex<Connection>>),
    Async(AsyncSqlitePool),
}

impl SqliteBackend {
    pub(crate) fn lock_sync<'a>(
        conn: &'a Arc<Mutex<Connection>>,
        label: &str,
    ) -> Result<MutexGuard<'a, Connection>, String> {
        conn.lock()
            .map_err(|_| format!("{label} SQLite connection lock poisoned"))
    }

    pub(crate) async fn run_with<F, R>(&self, label: &'static str, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut Connection) -> Result<R, String> + Send + 'static,
        R: Send + 'static,
    {
        match self {
            Self::Sync(conn) => {
                let mut guard = Self::lock_sync(conn, label)?;
                f(&mut guard)
            }
            Self::Async(pool) => pool
                .interact(move |conn| f(conn).map_err(parsql_core::error::ParsqlError::Other))
                .await
                .map_err(|e| e.to_string()),
        }
    }
}

fn init_outbox_schema(conn: &Connection, schema: &OutboxSchema) -> Result<(), OutboxError> {
    schema.validate().map_err(OutboxError::Other)?;
    let ddl = schema.ddl_sql(SqlDialectStyle::Sqlite);
    conn.execute_batch(&ddl).map_err(sqlite_to_outbox_error)
}

fn sqlite_insert_outbox(
    conn: &Connection,
    schema: &OutboxSchema,
    event: &Value,
) -> Result<(), OutboxError> {
    let fields = schema.extract_event_fields(event)?;
    let now = now_ms();
    let sql = schema.insert_sql(SqlDialectStyle::Sqlite);
    let res = if let Some(ref tenant_id) = fields.tenant_id {
        conn.execute(&sql, params![tenant_id, fields.event_id, fields.payload, now])
    } else {
        conn.execute(&sql, params![fields.event_id, fields.payload, now])
    };
    match res {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(err, _))
            if err.code == ErrorCode::ConstraintViolation =>
        {
            Err(OutboxError::Duplicate(fields.event_id))
        }
        Err(e) => Err(sqlite_to_outbox_error(e)),
    }
}

fn sync_outbox_claim(
    conn: &mut Connection,
    schema: &OutboxSchema,
    limit: usize,
    lease_ms: u64,
) -> Result<Vec<OutboxDelivery>, OutboxError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let now = now_ms();
    let lease_until = now.saturating_add(i64::try_from(lease_ms).unwrap_or(i64::MAX));
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let has_tenant = schema.tenant_column.is_some();

    let tx = conn.transaction().map_err(sqlite_to_outbox_error)?;
    let select_sql = schema.select_claim_candidates_sql(SqlDialectStyle::Sqlite, true, false);
    let candidates: Vec<(Option<String>, String, String)> = {
        let mut stmt = tx.prepare(&select_sql).map_err(sqlite_to_outbox_error)?;
        let mut out = Vec::new();
        if has_tenant {
            let rows = stmt
                .query_map(params![now, limit_i64], |row| {
                    Ok((Some(row.get::<_, String>(0)?), row.get(1)?, row.get(2)?))
                })
                .map_err(sqlite_to_outbox_error)?;
            for row in rows {
                out.push(row.map_err(sqlite_to_outbox_error)?);
            }
        } else {
            let rows = stmt
                .query_map(params![now, limit_i64], |row| {
                    Ok((None, row.get(0)?, row.get(1)?))
                })
                .map_err(sqlite_to_outbox_error)?;
            for row in rows {
                out.push(row.map_err(sqlite_to_outbox_error)?);
            }
        }
        out
    };

    let update_sql = schema.claim_update_sql(SqlDialectStyle::Sqlite, false);
    let mut deliveries = Vec::with_capacity(candidates.len());
    for (tenant_id, event_id, payload_json) in candidates {
        let token = Uuid::new_v4().to_string();
        if let Some(tenant_id) = tenant_id {
            tx.execute(
                &update_sql,
                params![token, lease_until, tenant_id, event_id],
            )
        } else {
            tx.execute(&update_sql, params![token, lease_until, event_id])
        }
        .map_err(sqlite_to_outbox_error)?;
        let event: Value = serde_json::from_str(&payload_json)
            .map_err(|e| OutboxError::Other(format!("Failed to decode outbox event JSON: {e}")))?;
        deliveries.push(OutboxDelivery { event, token });
    }
    tx.commit().map_err(sqlite_to_outbox_error)?;
    Ok(deliveries)
}

/// [`OutboxStore`] backed by either a shared synchronous `parsql-sqlite::Connection` or
/// `parsql_sqlite::AsyncSqlitePool` so domain writes and outbox appends share the same DB.
#[derive(Clone)]
pub struct ParsqlSqliteOutboxStore {
    backend: SqliteBackend,
    schema: OutboxSchema,
}

impl ParsqlSqliteOutboxStore {
    pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, OutboxError> {
        Self::from_conn_with_schema(conn, OutboxSchema::default_for(table))
    }

    pub fn from_conn_with_schema(
        conn: Arc<Mutex<Connection>>,
        schema: OutboxSchema,
    ) -> Result<Self, OutboxError> {
        schema.validate().map_err(OutboxError::Other)?;
        {
            let guard = SqliteBackend::lock_sync(&conn, "outbox").map_err(OutboxError::Other)?;
            init_outbox_schema(&guard, &schema)?;
        }
        Ok(Self {
            backend: SqliteBackend::Sync(conn),
            schema,
        })
    }

    pub fn from_async_pool(pool: AsyncSqlitePool, table: &str) -> Result<Self, OutboxError> {
        Self::from_async_pool_with_schema(pool, OutboxSchema::default_for(table))
    }

    pub fn from_async_pool_with_schema(
        pool: AsyncSqlitePool,
        schema: OutboxSchema,
    ) -> Result<Self, OutboxError> {
        schema.validate().map_err(OutboxError::Other)?;
        Ok(Self {
            backend: SqliteBackend::Async(pool),
            schema,
        })
    }

    pub fn in_memory(table: &str) -> Result<Self, OutboxError> {
        Self::in_memory_with_schema(OutboxSchema::default_for(table))
    }

    pub fn in_memory_with_schema(schema: OutboxSchema) -> Result<Self, OutboxError> {
        let conn = Connection::open_in_memory().map_err(sqlite_to_outbox_error)?;
        Self::from_conn_with_schema(Arc::new(Mutex::new(conn)), schema)
    }

    #[must_use]
    pub fn schema(&self) -> &OutboxSchema {
        &self.schema
    }

    pub fn init_schema(conn: &Connection, table: &str) -> Result<(), OutboxError> {
        Self::init_schema_with_schema(conn, &OutboxSchema::default_for(table))
    }

    pub fn init_schema_with_schema(
        conn: &Connection,
        schema: &OutboxSchema,
    ) -> Result<(), OutboxError> {
        init_outbox_schema(conn, schema)
    }

    pub async fn ensure_schema(&self) -> Result<(), OutboxError> {
        let schema = self.schema.clone();
        match &self.backend {
            SqliteBackend::Sync(conn) => {
                let guard =
                    SqliteBackend::lock_sync(conn, "outbox").map_err(OutboxError::Other)?;
                init_outbox_schema(&guard, &schema)
            }
            SqliteBackend::Async(pool) => pool
                .interact(move |conn| Ok(init_outbox_schema(conn, &schema)))
                .await
                .map_err(parsql_to_outbox_error)?,
        }
    }

    /// Appends an outbox event inside an existing `parsql-sqlite` [`Transaction`].
    pub fn append_in_tx(
        tx: &Transaction<'_>,
        table: &str,
        event: &Value,
    ) -> Result<(), OutboxError> {
        Self::append_in_tx_with_schema(tx, &OutboxSchema::default_for(table), event)
    }

    /// Appends an outbox event using a custom [`OutboxSchema`] inside an existing `parsql-sqlite` [`Transaction`].
    pub fn append_in_tx_with_schema(
        tx: &Transaction<'_>,
        schema: &OutboxSchema,
        event: &Value,
    ) -> Result<(), OutboxError> {
        schema.validate().map_err(OutboxError::Other)?;
        sqlite_insert_outbox(tx, schema, event)
    }
}

impl OutboxStore for ParsqlSqliteOutboxStore {
    fn append(&self, event: Value) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        let schema = self.schema.clone();
        Box::pin(async move {
            match &self.backend {
                SqliteBackend::Sync(conn) => {
                    let guard =
                        SqliteBackend::lock_sync(conn, "outbox").map_err(OutboxError::Other)?;
                    sqlite_insert_outbox(&guard, &schema, &event)
                }
                SqliteBackend::Async(pool) => pool
                    .interact(move |conn| Ok(sqlite_insert_outbox(conn, &schema, &event)))
                    .await
                    .map_err(parsql_to_outbox_error)?,
            }
        })
    }

    fn claim(
        &self,
        limit: usize,
        lease_ms: u64,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<Vec<OutboxDelivery>>> + Send + '_>> {
        let schema = self.schema.clone();
        Box::pin(async move {
            match &self.backend {
                SqliteBackend::Sync(conn) => {
                    let mut guard =
                        SqliteBackend::lock_sync(conn, "outbox").map_err(OutboxError::Other)?;
                    sync_outbox_claim(&mut guard, &schema, limit, lease_ms)
                }
                SqliteBackend::Async(pool) => pool
                    .interact(move |conn| Ok(sync_outbox_claim(conn, &schema, limit, lease_ms)))
                    .await
                    .map_err(parsql_to_outbox_error)?,
            }
        })
    }

    fn acknowledge(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        let tenant_id = tenant_id.to_owned();
        let event_id = event_id.to_owned();
        let token = token.to_owned();
        let schema = self.schema.clone();
        Box::pin(async move {
            let run = move |conn: &Connection| -> OutboxResult<()> {
                let sql = schema.ack_sql(SqlDialectStyle::Sqlite);
                let rows = if schema.tenant_column.is_some() {
                    conn.execute(&sql, params![tenant_id, event_id, token])
                } else {
                    conn.execute(&sql, params![event_id, token])
                }
                .map_err(sqlite_to_outbox_error)?;
                if rows == 0 {
                    return Err(OutboxError::Other(
                        "outbox lease not found or token mismatch".into(),
                    ));
                }
                Ok(())
            };
            match &self.backend {
                SqliteBackend::Sync(conn) => {
                    let guard =
                        SqliteBackend::lock_sync(conn, "outbox").map_err(OutboxError::Other)?;
                    run(&guard)
                }
                SqliteBackend::Async(pool) => pool
                    .interact(move |conn| Ok(run(conn)))
                    .await
                    .map_err(parsql_to_outbox_error)?,
            }
        })
    }

    fn retry(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
        delay_ms: u64,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        let tenant_id = tenant_id.to_owned();
        let event_id = event_id.to_owned();
        let token = token.to_owned();
        let schema = self.schema.clone();
        Box::pin(async move {
            let available_at = now_ms().saturating_add(i64::try_from(delay_ms).unwrap_or(i64::MAX));
            let run = move |conn: &Connection| -> OutboxResult<()> {
                let sql = schema.retry_sql(SqlDialectStyle::Sqlite);
                let rows = if schema.tenant_column.is_some() {
                    conn.execute(&sql, params![tenant_id, event_id, token, available_at])
                } else {
                    conn.execute(&sql, params![event_id, token, available_at])
                }
                .map_err(sqlite_to_outbox_error)?;
                if rows == 0 {
                    return Err(OutboxError::Other(
                        "outbox lease not found or token mismatch".into(),
                    ));
                }
                Ok(())
            };
            match &self.backend {
                SqliteBackend::Sync(conn) => {
                    let guard =
                        SqliteBackend::lock_sync(conn, "outbox").map_err(OutboxError::Other)?;
                    run(&guard)
                }
                SqliteBackend::Async(pool) => pool
                    .interact(move |conn| Ok(run(conn)))
                    .await
                    .map_err(parsql_to_outbox_error)?,
            }
        })
    }

    fn dead_letter(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
        _reason: &str,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        let tenant_id = tenant_id.to_owned();
        let event_id = event_id.to_owned();
        let token = token.to_owned();
        let schema = self.schema.clone();
        Box::pin(async move {
            let run = move |conn: &Connection| -> OutboxResult<()> {
                let sql = schema.dead_letter_sql(SqlDialectStyle::Sqlite);
                let rows = if schema.tenant_column.is_some() {
                    conn.execute(&sql, params![tenant_id, event_id, token])
                } else {
                    conn.execute(&sql, params![event_id, token])
                }
                .map_err(sqlite_to_outbox_error)?;
                if rows == 0 {
                    return Err(OutboxError::Other(
                        "outbox lease not found or token mismatch".into(),
                    ));
                }
                Ok(())
            };
            match &self.backend {
                SqliteBackend::Sync(conn) => {
                    let guard =
                        SqliteBackend::lock_sync(conn, "outbox").map_err(OutboxError::Other)?;
                    run(&guard)
                }
                SqliteBackend::Async(pool) => pool
                    .interact(move |conn| Ok(run(conn)))
                    .await
                    .map_err(parsql_to_outbox_error)?,
            }
        })
    }
}

fn init_idem_schema(conn: &Connection, schema: &IdempotencySchema) -> Result<(), String> {
    schema.validate().map_err(|e| e.to_string())?;
    let ddl = schema.ddl_sql(SqlDialectStyle::Sqlite);
    conn.execute_batch(&ddl)
        .map_err(|e| format!("Failed to init idempotency schema: {e}"))
}

fn sync_idem_claim(
    conn: &mut Connection,
    schema: &IdempotencySchema,
    key: &IdempotencyKey,
    ttl_ms: Option<u64>,
) -> Result<IdempotencyClaim, String> {
    let now = now_ms();
    let expires_at = ttl_ms.map(|ttl| now.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX)));
    let tx = conn
        .transaction()
        .map_err(|e| format!("SQLite transaction failed: {e}"))?;

    let cleanup_sql = schema.cleanup_one_expired_sql(SqlDialectStyle::Sqlite);
    let mut cleanup_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(4);
    schema.push_sqlite_key_params(key, &mut cleanup_params);
    cleanup_params.push(&now);
    tx.execute(&cleanup_sql, params_from_iter(cleanup_params))
        .map_err(|e| format!("SQLite cleanup failed: {e}"))?;

    let select_sql = schema.select_status_sql(SqlDialectStyle::Sqlite, false);
    let mut key_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(3);
    schema.push_sqlite_key_params(key, &mut key_params);
    let existing: Option<(String, Option<String>)> = tx
        .query_row(&select_sql, params_from_iter(key_params), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()
        .map_err(|e| format!("SQLite lookup failed: {e}"))?;

    let claim = match existing {
        Some((status, result_json)) => {
            decode_claim_row(&status, result_json).map_err(|e| e.to_string())?
        }
        None => {
            let token = Uuid::new_v4().to_string();
            let insert_sql = schema.insert_in_flight_sql(SqlDialectStyle::Sqlite, false);
            let mut insert_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(6);
            schema.push_sqlite_key_params(key, &mut insert_params);
            insert_params.push(&token);
            insert_params.push(&expires_at);
            if schema.updated_at_ms_column.is_some() {
                insert_params.push(&now);
            }
            tx.execute(&insert_sql, params_from_iter(insert_params))
                .map_err(|e| format!("SQLite claim failed: {e}"))?;
            IdempotencyClaim::Acquired { token }
        }
    };
    tx.commit()
        .map_err(|e| format!("SQLite commit failed: {e}"))?;
    Ok(claim)
}

/// [`IdempotencyStore`] backed by `parsql-sqlite` (sync `Connection` or `AsyncSqlitePool`).
#[derive(Clone)]
pub struct ParsqlSqliteIdempotencyStore {
    backend: SqliteBackend,
    schema: IdempotencySchema,
    ttl_ms: Option<u64>,
}

impl ParsqlSqliteIdempotencyStore {
    pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, IdempotencyError> {
        Self::from_conn_with_schema(conn, IdempotencySchema::default_for(table))
    }

    pub fn from_conn_with_schema(
        conn: Arc<Mutex<Connection>>,
        schema: IdempotencySchema,
    ) -> Result<Self, IdempotencyError> {
        schema.validate()?;
        {
            let guard =
                SqliteBackend::lock_sync(&conn, "idempotency").map_err(IdempotencyError::Other)?;
            init_idem_schema(&guard, &schema).map_err(IdempotencyError::Other)?;
        }
        Ok(Self {
            backend: SqliteBackend::Sync(conn),
            schema,
            ttl_ms: None,
        })
    }

    pub fn from_async_pool(pool: AsyncSqlitePool, table: &str) -> Result<Self, IdempotencyError> {
        Self::from_async_pool_with_schema(pool, IdempotencySchema::default_for(table))
    }

    pub fn from_async_pool_with_schema(
        pool: AsyncSqlitePool,
        schema: IdempotencySchema,
    ) -> Result<Self, IdempotencyError> {
        schema.validate()?;
        Ok(Self {
            backend: SqliteBackend::Async(pool),
            schema,
            ttl_ms: None,
        })
    }

    pub fn in_memory(table: &str) -> Result<Self, IdempotencyError> {
        Self::in_memory_with_schema(IdempotencySchema::default_for(table))
    }

    pub fn in_memory_with_schema(schema: IdempotencySchema) -> Result<Self, IdempotencyError> {
        let conn = Connection::open_in_memory().map_err(|e| {
            IdempotencyError::Other(format!("Failed to open SQLite idempotency store: {e}"))
        })?;
        Self::from_conn_with_schema(Arc::new(Mutex::new(conn)), schema)
    }

    #[must_use]
    pub fn schema(&self) -> &IdempotencySchema {
        &self.schema
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = Some(ttl_ms);
        self
    }

    pub fn init_schema(conn: &Connection, table: &str) -> Result<(), IdempotencyError> {
        Self::init_schema_with_schema(conn, &IdempotencySchema::default_for(table))
    }

    pub fn init_schema_with_schema(
        conn: &Connection,
        schema: &IdempotencySchema,
    ) -> Result<(), IdempotencyError> {
        init_idem_schema(conn, schema).map_err(IdempotencyError::Other)
    }

    pub async fn ensure_schema(&self) -> Result<(), IdempotencyError> {
        let schema = self.schema.clone();
        self.backend
            .run_with("idempotency", move |conn| init_idem_schema(conn, &schema))
            .await
            .map_err(IdempotencyError::Other)
    }

    pub fn purge_expired(&self) -> Result<usize, IdempotencyError> {
        let SqliteBackend::Sync(ref conn) = self.backend else {
            return Err(IdempotencyError::Other(
                "Use purge_expired_async() with AsyncSqlitePool".into(),
            ));
        };
        let guard =
            SqliteBackend::lock_sync(conn, "idempotency").map_err(IdempotencyError::Other)?;
        let sql = self.schema.purge_expired_sql(SqlDialectStyle::Sqlite);
        guard
            .execute(&sql, params![now_ms()])
            .map_err(|e| IdempotencyError::Other(format!("SQLite purge failed: {e}")))
    }

    pub async fn purge_expired_async(&self) -> Result<usize, IdempotencyError> {
        let sql = self.schema.purge_expired_sql(SqlDialectStyle::Sqlite);
        self.backend
            .run_with("idempotency", move |conn| {
                conn.execute(&sql, params![now_ms()])
                    .map_err(|e| format!("SQLite purge failed: {e}"))
            })
            .await
            .map_err(IdempotencyError::Other)
    }
}

impl IdempotencyStore for ParsqlSqliteIdempotencyStore {
    fn claim(
        &self,
        key: &IdempotencyKey,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<IdempotencyClaim>> + Send + '_>> {
        let key = key.clone();
        let schema = self.schema.clone();
        let ttl_ms = self.ttl_ms;
        Box::pin(async move {
            self.backend
                .run_with("idempotency", move |conn| {
                    sync_idem_claim(conn, &schema, &key, ttl_ms)
                })
                .await
                .map_err(IdempotencyError::Other)
        })
    }

    fn complete(
        &self,
        key: &IdempotencyKey,
        token: &str,
        result: Value,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<()>> + Send + '_>> {
        let key = key.clone();
        let token = token.to_owned();
        let schema = self.schema.clone();
        let ttl_ms = self.ttl_ms;
        Box::pin(async move {
            let now = now_ms();
            let expires_at =
                ttl_ms.map(|ttl| now.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX)));
            let result_json = serde_json::to_string(&result)
                .map_err(|e| IdempotencyError::Other(format!("Failed to serialize result: {e}")))?;
            let rows = self
                .backend
                .run_with("idempotency", move |conn| {
                    let sql = schema.complete_sql(SqlDialectStyle::Sqlite);
                    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(7);
                    schema.push_sqlite_key_params(&key, &mut params);
                    params.push(&result_json);
                    params.push(&expires_at);
                    if schema.updated_at_ms_column.is_some() {
                        params.push(&now);
                    }
                    params.push(&token);
                    conn.execute(&sql, params_from_iter(params))
                        .map_err(|e| format!("SQLite complete failed: {e}"))
                })
                .await
                .map_err(IdempotencyError::Other)?;
            if rows == 0 {
                return Err(IdempotencyError::NotOwned);
            }
            Ok(())
        })
    }

    fn release(
        &self,
        key: &IdempotencyKey,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<()>> + Send + '_>> {
        let key = key.clone();
        let token = token.to_owned();
        let schema = self.schema.clone();
        Box::pin(async move {
            let rows = self
                .backend
                .run_with("idempotency", move |conn| {
                    let sql = schema.release_sql(SqlDialectStyle::Sqlite);
                    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(4);
                    schema.push_sqlite_key_params(&key, &mut params);
                    params.push(&token);
                    conn.execute(&sql, params_from_iter(params))
                        .map_err(|e| format!("SQLite release failed: {e}"))
                })
                .await
                .map_err(IdempotencyError::Other)?;
            if rows == 0 {
                return Err(IdempotencyError::NotOwned);
            }
            Ok(())
        })
    }
}

fn init_crud_schema(conn: &Connection, table: &str) -> Result<(), String> {
    validate_table_name(table)?;
    let idx_table = table.replace('.', "_");
    let ddl = format!(
        "CREATE TABLE IF NOT EXISTS {table} (
            tenant_id TEXT NOT NULL,
            id TEXT NOT NULL,
            payload TEXT NOT NULL,
            PRIMARY KEY (tenant_id, id)
        );
        CREATE INDEX IF NOT EXISTS idx_{idx_table}_tenant ON {table}(tenant_id);"
    );
    conn.execute_batch(&ddl)
        .map_err(|e| format!("Failed to initialize table: {e}"))
}

/// [`CrudStore`] backed by `parsql-sqlite` (sync `Connection` or `AsyncSqlitePool`).
pub struct ParsqlSqliteCrudStore<T: CrudEntity> {
    backend: SqliteBackend,
    table: String,
    _marker: PhantomData<T>,
}

impl<T: CrudEntity> Clone for ParsqlSqliteCrudStore<T> {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            table: self.table.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T: CrudEntity> ParsqlSqliteCrudStore<T> {
    pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, CrudError> {
        validate_table_name(table).map_err(CrudError::Validation)?;
        {
            let guard = SqliteBackend::lock_sync(&conn, "crud").map_err(CrudError::Storage)?;
            init_crud_schema(&guard, table).map_err(CrudError::Storage)?;
        }
        Ok(Self {
            backend: SqliteBackend::Sync(conn),
            table: table.to_string(),
            _marker: PhantomData,
        })
    }

    pub fn from_async_pool(pool: AsyncSqlitePool, table: &str) -> Result<Self, CrudError> {
        validate_table_name(table).map_err(CrudError::Validation)?;
        Ok(Self {
            backend: SqliteBackend::Async(pool),
            table: table.to_string(),
            _marker: PhantomData,
        })
    }

    pub fn in_memory(table: &str) -> Result<Self, CrudError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| CrudError::Storage(format!("Failed to open SQLite DB: {e}")))?;
        Self::from_conn(Arc::new(Mutex::new(conn)), table)
    }

    pub async fn ensure_schema(&self) -> Result<(), CrudError> {
        let table = self.table.clone();
        self.backend
            .run_with("crud", move |conn| init_crud_schema(conn, &table))
            .await
            .map_err(CrudError::Storage)
    }
}

#[async_trait]
impl<T: CrudEntity> CrudStore<T> for ParsqlSqliteCrudStore<T> {
    async fn get_by_id(&self, tenant_id: &str, id: &T::Id) -> Result<Option<T>, CrudError> {
        let tenant = tenant_id.to_owned();
        let id_str = id.to_string();
        let table = self.table.clone();
        let raw = self
            .backend
            .run_with("crud", move |conn| {
                let sql = format!("SELECT payload FROM {table} WHERE tenant_id = ?1 AND id = ?2");
                conn.query_row(&sql, params![tenant, id_str], |row| row.get::<_, String>(0))
                    .optional()
                    .map_err(|e| format!("SQLite get_by_id failed: {e}"))
            })
            .await
            .map_err(CrudError::Storage)?;
        raw.map(|json| {
            serde_json::from_str::<T>(&json)
                .map_err(|e| CrudError::Storage(format!("Failed to decode entity JSON: {e}")))
        })
        .transpose()
    }

    async fn list(&self, tenant_id: &str, query: &CrudQuery) -> Result<PagedResult<T>, CrudError> {
        let q = query.normalized();
        let needle = q.search.as_ref().map(|s| s.to_ascii_lowercase());
        let tenant = tenant_id.to_owned();
        let table = self.table.clone();

        let raws = self
            .backend
            .run_with("crud", move |conn| {
                let sql =
                    format!("SELECT payload FROM {table} WHERE tenant_id = ?1 ORDER BY id ASC");
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| format!("SQLite prepare failed: {e}"))?;
                let rows = stmt
                    .query_map(params![tenant], |row| row.get::<_, String>(0))
                    .map_err(|e| format!("SQLite list query failed: {e}"))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row.map_err(|e| format!("SQLite row failed: {e}"))?);
                }
                Ok(out)
            })
            .await
            .map_err(CrudError::Storage)?;

        let mut matching = Vec::new();
        for raw in raws {
            if let Some(ref n) = needle
                && !raw.to_ascii_lowercase().contains(n)
            {
                continue;
            }
            let entity: T = serde_json::from_str(&raw)
                .map_err(|e| CrudError::Storage(format!("Failed to decode entity JSON: {e}")))?;
            matching.push(entity);
        }
        let total = matching.len();
        let start = (q.page - 1).saturating_mul(q.page_size);
        let items = matching.into_iter().skip(start).take(q.page_size).collect();
        Ok(PagedResult {
            items,
            total,
            page: q.page,
            page_size: q.page_size,
        })
    }

    async fn create(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        entity.set_tenant_id(tenant_id.to_string());
        let tenant = tenant_id.to_owned();
        let id = entity.id().to_string();
        let payload = serde_json::to_string(&entity)
            .map_err(|e| CrudError::Validation(format!("Failed to serialize entity: {e}")))?;
        let table = self.table.clone();

        enum InsertOutcome {
            Inserted,
            Duplicate,
        }

        let outcome = self
            .backend
            .run_with("crud", move |conn| {
                let sql =
                    format!("INSERT INTO {table} (tenant_id, id, payload) VALUES (?1, ?2, ?3)");
                match conn.execute(&sql, params![tenant, id, payload]) {
                    Ok(_) => Ok(InsertOutcome::Inserted),
                    Err(rusqlite::Error::SqliteFailure(err, _))
                        if err.code == ErrorCode::ConstraintViolation =>
                    {
                        Ok(InsertOutcome::Duplicate)
                    }
                    Err(e) => Err(format!("SQLite insert failed: {e}")),
                }
            })
            .await
            .map_err(CrudError::Storage)?;

        match outcome {
            InsertOutcome::Inserted => Ok(entity),
            InsertOutcome::Duplicate => Err(CrudError::Conflict(format!(
                "entity '{}' already exists",
                entity.id()
            ))),
        }
    }

    async fn update(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        entity.set_tenant_id(tenant_id.to_string());
        let tenant = tenant_id.to_owned();
        let id = entity.id().to_string();
        let next_version = entity.version();
        let payload = serde_json::to_string(&entity)
            .map_err(|e| CrudError::Validation(format!("Failed to serialize entity: {e}")))?;
        let table = self.table.clone();

        let existing_raw = if next_version.is_some() {
            self.backend
                .run_with("crud", move |conn| {
                    let select_sql =
                        format!("SELECT payload FROM {table} WHERE tenant_id = ?1 AND id = ?2");
                    conn.query_row(&select_sql, params![tenant, id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()
                    .map_err(|e| format!("SQLite read failed: {e}"))
                })
                .await
                .map_err(CrudError::Storage)?
        } else {
            None
        };

        if let Some(next_ver) = next_version {
            let Some(raw) = existing_raw else {
                return Err(CrudError::NotFound(format!(
                    "entity '{}' not found",
                    entity.id()
                )));
            };
            let existing: T = serde_json::from_str(&raw)
                .map_err(|e| CrudError::Storage(format!("Failed to decode entity: {e}")))?;
            if let Some(curr_ver) = existing.version()
                && next_ver <= curr_ver
            {
                return Err(CrudError::Conflict(format!(
                    "stale version for entity '{}': expected > {curr_ver}, got {next_ver}",
                    entity.id()
                )));
            }
        }

        let tenant2 = tenant_id.to_owned();
        let id2 = entity.id().to_string();
        let table2 = self.table.clone();
        let rows = self
            .backend
            .run_with("crud", move |conn| {
                let sql =
                    format!("UPDATE {table2} SET payload = ?3 WHERE tenant_id = ?1 AND id = ?2");
                conn.execute(&sql, params![tenant2, id2, payload])
                    .map_err(|e| format!("SQLite update failed: {e}"))
            })
            .await
            .map_err(CrudError::Storage)?;

        if rows == 0 {
            return Err(CrudError::NotFound(format!(
                "entity '{}' not found",
                entity.id()
            )));
        }
        Ok(entity)
    }

    async fn delete(&self, tenant_id: &str, id: &T::Id) -> Result<bool, CrudError> {
        let tenant = tenant_id.to_owned();
        let id_str = id.to_string();
        let table = self.table.clone();
        let rows = self
            .backend
            .run_with("crud", move |conn| {
                let sql = format!("DELETE FROM {table} WHERE tenant_id = ?1 AND id = ?2");
                conn.execute(&sql, params![tenant, id_str])
                    .map_err(|e| format!("SQLite delete failed: {e}"))
            })
            .await
            .map_err(CrudError::Storage)?;
        Ok(rows > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parsql_sqlite::prelude::*;
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Insertable, SqlParams)]
    #[table("widgets_log")]
    struct NewLog {
        id: String,
    }

    #[derive(FromRow)]
    struct LogRow {
        id: String,
    }

    #[tokio::test]
    async fn shared_parsql_connection_runs_transactional_outbox_and_idempotency() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE widgets_log (id TEXT PRIMARY KEY);")
            .unwrap();
        let shared = Arc::new(Mutex::new(conn));
        let outbox = ParsqlSqliteOutboxStore::from_conn(Arc::clone(&shared), "outbox").unwrap();
        let idem = ParsqlSqliteIdempotencyStore::from_conn(Arc::clone(&shared), "idempotency")
            .unwrap()
            .with_ttl_ms(60_000);

        {
            let mut guard = shared.lock().unwrap();
            let tx = guard.transaction().unwrap();
            assert!(<NewLog as SqlCommand<Sqlite>>::SQL.contains("widgets_log"));
            tx.execute("INSERT INTO widgets_log (id) VALUES (?1)", params!["w-1"])
                .unwrap();
            ParsqlSqliteOutboxStore::append_in_tx(
                &tx,
                "outbox",
                &json!({ "tenant_id": "t1", "event_id": "e1", "id": "w-1" }),
            )
            .unwrap();
            tx.commit().unwrap();
        }

        let delivered = outbox.claim(10, 5_000).await.unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].event["id"], "w-1");
        outbox
            .acknowledge("t1", "e1", &delivered[0].token)
            .await
            .unwrap();

        let key = IdempotencyKey {
            tenant_id: "t1".into(),
            operation: "create_widget".into(),
            key: "req-1".into(),
        };
        let IdempotencyClaim::Acquired { token } = idem.claim(&key).await.unwrap() else {
            panic!("expected Acquired");
        };
        idem.complete(&key, &token, json!({ "id": "w-1" }))
            .await
            .unwrap();
        assert!(matches!(
            idem.claim(&key).await.unwrap(),
            IdempotencyClaim::Completed { .. }
        ));

        let _verify_row = LogRow { id: "w-1".into() };
        assert_eq!(_verify_row.id, "w-1");
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Item {
        id: String,
        tenant_id: String,
        name: String,
    }

    impl CrudEntity for Item {
        type Id = String;
        fn id(&self) -> Self::Id {
            self.id.clone()
        }
        fn set_id(&mut self, id: Self::Id) {
            self.id = id;
        }
        fn tenant_id(&self) -> &str {
            &self.tenant_id
        }
        fn set_tenant_id(&mut self, tenant_id: String) {
            self.tenant_id = tenant_id;
        }
    }

    #[tokio::test]
    async fn async_sqlite_pool_backs_crud_outbox_and_idempotency() {
        let pool = AsyncSqlitePool::open_in_memory().await.unwrap();
        let crud =
            ParsqlSqliteCrudStore::<Item>::from_async_pool(pool.clone(), "async_items").unwrap();
        let outbox =
            ParsqlSqliteOutboxStore::from_async_pool(pool.clone(), "async_outbox").unwrap();
        let idem = ParsqlSqliteIdempotencyStore::from_async_pool(pool, "async_idem")
            .unwrap()
            .with_ttl_ms(60_000);

        crud.ensure_schema().await.unwrap();
        outbox.ensure_schema().await.unwrap();
        idem.ensure_schema().await.unwrap();

        let created = crud
            .create(
                "tenant-a",
                Item {
                    id: "a-1".into(),
                    tenant_id: String::new(),
                    name: "AsyncAlpha".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(created.tenant_id, "tenant-a");
        assert!(matches!(
            crud.create("tenant-a", created.clone()).await,
            Err(CrudError::Conflict(_))
        ));

        outbox
            .append(json!({ "tenant_id": "tenant-a", "event_id": "ev-1" }))
            .await
            .unwrap();
        let batch = outbox.claim(5, 5_000).await.unwrap();
        assert_eq!(batch.len(), 1);
        outbox
            .acknowledge("tenant-a", "ev-1", &batch[0].token)
            .await
            .unwrap();

        let key = IdempotencyKey {
            tenant_id: "tenant-a".into(),
            operation: "op".into(),
            key: "k1".into(),
        };
        let IdempotencyClaim::Acquired { token } = idem.claim(&key).await.unwrap() else {
            panic!("expected Acquired");
        };
        idem.complete(&key, &token, json!({ "done": true }))
            .await
            .unwrap();
        assert!(matches!(
            idem.claim(&key).await.unwrap(),
            IdempotencyClaim::Completed { .. }
        ));
    }

    #[tokio::test]
    async fn sqlite_outbox_custom_schema_without_tenant_supports_full_lifecycle() {
        let schema = OutboxSchema::default_for("custom_outbox")
            .without_tenant_column()
            .with_event_id_column("job_id")
            .with_payload_column("body")
            .with_status_column("state")
            .with_lease_token_column("lock_token")
            .with_lease_until_ms_column("lock_expires_ms")
            .with_available_at_ms_column("run_after_ms")
            .with_attempts_column("retry_count")
            .with_created_at_ms_column("queued_at_ms");
        let store = ParsqlSqliteOutboxStore::in_memory_with_schema(schema.clone()).unwrap();
        assert_eq!(store.schema(), &schema);

        store
            .append(json!({ "job_id": "job-1", "kind": "transcode" }))
            .await
            .unwrap();
        assert!(matches!(
            store.append(json!({ "job_id": "job-1" })).await,
            Err(OutboxError::Duplicate(ref id)) if id == "job-1"
        ));

        let batch = store.claim(10, 5_000).await.unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].event["job_id"], "job-1");

        store
            .retry("ignored-tenant", "job-1", &batch[0].token, 0)
            .await
            .unwrap();

        let reclaimed = store.claim(10, 5_000).await.unwrap();
        assert_eq!(reclaimed.len(), 1);
        store
            .acknowledge("ignored-tenant", "job-1", &reclaimed[0].token)
            .await
            .unwrap();

        assert!(store.claim(10, 5_000).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn sqlite_idempotency_custom_schema_without_tenant_supports_full_lifecycle() {
        let schema = IdempotencySchema::default_for("custom_idem")
            .without_tenant_column()
            .with_operation_column("action_name")
            .with_key_column("req_id")
            .with_status_column("state")
            .with_owner_token_column("lock_tok")
            .with_result_column("response_body")
            .with_expires_at_ms_column("ttl_until_ms")
            .without_updated_at_ms_column();
        let store = ParsqlSqliteIdempotencyStore::in_memory_with_schema(schema.clone())
            .unwrap()
            .with_ttl_ms(60_000);
        assert_eq!(store.schema(), &schema);

        let key = IdempotencyKey {
            tenant_id: "ignored-tenant".into(),
            operation: "settle".into(),
            key: "idem-1".into(),
        };
        let IdempotencyClaim::Acquired { token: tok1 } = store.claim(&key).await.unwrap() else {
            panic!("expected Acquired");
        };
        assert!(matches!(store.claim(&key).await.unwrap(), IdempotencyClaim::Busy));

        // Release with wrong token fails, right token succeeds
        assert!(matches!(
            store.release(&key, "wrong-token").await,
            Err(IdempotencyError::NotOwned)
        ));
        store.release(&key, &tok1).await.unwrap();

        // Reclaim, complete, and replay
        let IdempotencyClaim::Acquired { token: tok2 } = store.claim(&key).await.unwrap() else {
            panic!("expected re-Acquired after release");
        };
        store
            .complete(&key, &tok2, json!({ "settled": true, "amount": 42 }))
            .await
            .unwrap();
        let IdempotencyClaim::Completed { result } = store.claim(&key).await.unwrap() else {
            panic!("expected Completed replay");
        };
        assert_eq!(result["settled"], true);
        assert_eq!(result["amount"], 42);

        // Single-column schema (without tenant and operation) also works end-to-end
        let single_col = IdempotencySchema::default_for("single_col_idem")
            .without_tenant_column()
            .without_operation_column();
        let single_store = ParsqlSqliteIdempotencyStore::in_memory_with_schema(single_col).unwrap();
        let k2 = IdempotencyKey {
            tenant_id: "t".into(),
            operation: "op".into(),
            key: "only-key-1".into(),
        };
        let IdempotencyClaim::Acquired { token: t_single } =
            single_store.claim(&k2).await.unwrap()
        else {
            panic!("expected Acquired on single-col schema");
        };
        single_store
            .complete(&k2, &t_single, json!({ "ok": 1 }))
            .await
            .unwrap();
        assert!(matches!(
            single_store.claim(&k2).await.unwrap(),
            IdempotencyClaim::Completed { .. }
        ));
    }

    #[tokio::test]
    async fn sqlite_stores_reject_invalid_table_identifiers_and_support_dead_letter() {
        for bad in ["", "1bad", "bad;DROP TABLE x", "a.b.c", "bad-name"] {
            assert!(ParsqlSqliteOutboxStore::in_memory(bad).is_err());
            assert!(ParsqlSqliteIdempotencyStore::in_memory(bad).is_err());
            assert!(ParsqlSqliteCrudStore::<Item>::in_memory(bad).is_err());
        }

        let store = ParsqlSqliteOutboxStore::in_memory("dl_outbox").unwrap();
        store
            .append(json!({ "tenant_id": "t1", "event_id": "dl-1" }))
            .await
            .unwrap();
        let batch = store.claim(5, 5_000).await.unwrap();
        assert_eq!(batch.len(), 1);
        store
            .dead_letter("t1", "dl-1", &batch[0].token, "poison")
            .await
            .unwrap();
        assert!(store.claim(5, 5_000).await.unwrap().is_empty());
    }
}
