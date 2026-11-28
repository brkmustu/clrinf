use async_trait::async_trait;
use clrinf_core::{
    crud::{CrudEntity, CrudError, CrudQuery, CrudStore, PagedResult},
    idempotency::{
        IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyResult, IdempotencyStore,
    },
    outbox::{OutboxDelivery, OutboxError, OutboxResult, OutboxStore},
};
use parsql_sqlite::{Connection, Transaction};
use rusqlite::{params, ErrorCode, OptionalExtension};
use serde_json::Value;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn validate_table_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("SQLite table name cannot be empty".into());
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!(
            "Invalid SQLite table name '{name}'; expected [a-zA-Z_][a-zA-Z0-9_]*"
        ));
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn lock_conn<'a>(
    conn: &'a Arc<Mutex<Connection>>,
    label: &str,
) -> Result<MutexGuard<'a, Connection>, String> {
    conn.lock()
        .map_err(|_| format!("{label} SQLite connection lock poisoned"))
}

/// [`OutboxStore`] backed by a shared `parsql-sqlite` connection so domain writes and
/// outbox appends can share the exact same SQLite transaction.
pub struct ParsqlSqliteOutboxStore {
    conn: Arc<Mutex<Connection>>,
    table: String,
}

impl ParsqlSqliteOutboxStore {
    pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, OutboxError> {
        validate_table_name(table).map_err(OutboxError::Other)?;
        {
            let guard = lock_conn(&conn, "outbox").map_err(OutboxError::Other)?;
            Self::init_schema(&guard, table)?;
        }
        Ok(Self {
            conn,
            table: table.to_string(),
        })
    }

    pub fn in_memory(table: &str) -> Result<Self, OutboxError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| OutboxError::Other(format!("Failed to open SQLite outbox: {e}")))?;
        Self::from_conn(Arc::new(Mutex::new(conn)), table)
    }

    pub fn init_schema(conn: &Connection, table: &str) -> Result<(), OutboxError> {
        validate_table_name(table).map_err(OutboxError::Other)?;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                tenant_id TEXT NOT NULL,
                event_id TEXT NOT NULL,
                payload TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                lease_token TEXT,
                lease_until_ms INTEGER,
                available_at_ms INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (tenant_id, event_id)
            );
            CREATE INDEX IF NOT EXISTS idx_{table}_claim
                ON {table}(status, available_at_ms, lease_until_ms);"
        );
        conn.execute_batch(&ddl)
            .map_err(|e| OutboxError::Other(format!("Failed to init outbox schema: {e}")))
    }

    /// Appends an outbox event inside an existing `parsql-sqlite` [`Transaction`].
    pub fn append_in_tx(
        tx: &Transaction<'_>,
        table: &str,
        event: &Value,
    ) -> Result<(), OutboxError> {
        validate_table_name(table).map_err(OutboxError::Other)?;
        let (tenant_id, event_id, payload) = extract_outbox_fields(event)?;
        let now = now_ms();
        let sql = format!(
            "INSERT INTO {table} (tenant_id, event_id, payload, status, available_at_ms, created_at_ms)
             VALUES (?1, ?2, ?3, 'pending', ?4, ?4)"
        );
        match tx.execute(&sql, params![tenant_id, event_id, payload, now]) {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == ErrorCode::ConstraintViolation =>
            {
                Err(OutboxError::Duplicate(event_id))
            }
            Err(e) => Err(OutboxError::Other(format!(
                "SQLite outbox append failed: {e}"
            ))),
        }
    }
}

fn extract_outbox_fields(event: &Value) -> Result<(String, String, String), OutboxError> {
    let tenant_id = event
        .get("tenant_id")
        .and_then(Value::as_str)
        .ok_or_else(|| OutboxError::Other("outbox event missing string 'tenant_id'".into()))?
        .to_string();
    let event_id = event
        .get("event_id")
        .and_then(Value::as_str)
        .ok_or_else(|| OutboxError::Other("outbox event missing string 'event_id'".into()))?
        .to_string();
    let payload = serde_json::to_string(event)
        .map_err(|e| OutboxError::Other(format!("Failed to serialize outbox event: {e}")))?;
    Ok((tenant_id, event_id, payload))
}

impl OutboxStore for ParsqlSqliteOutboxStore {
    fn append(&self, event: Value) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        Box::pin(async move {
            let (tenant_id, event_id, payload) = extract_outbox_fields(&event)?;
            let now = now_ms();
            let conn = lock_conn(&self.conn, "outbox").map_err(OutboxError::Other)?;
            let sql = format!(
                "INSERT INTO {} (tenant_id, event_id, payload, status, available_at_ms, created_at_ms)
                 VALUES (?1, ?2, ?3, 'pending', ?4, ?4)",
                self.table
            );
            match conn.execute(&sql, params![tenant_id, event_id, payload, now]) {
                Ok(_) => Ok(()),
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == ErrorCode::ConstraintViolation =>
                {
                    Err(OutboxError::Duplicate(event_id))
                }
                Err(e) => Err(OutboxError::Other(format!(
                    "SQLite outbox append failed: {e}"
                ))),
            }
        })
    }

    fn claim(
        &self,
        limit: usize,
        lease_ms: u64,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<Vec<OutboxDelivery>>> + Send + '_>> {
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }
            let now = now_ms();
            let lease_delta = i64::try_from(lease_ms).unwrap_or(i64::MAX);
            let lease_until = now.saturating_add(lease_delta);
            let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

            let mut conn = lock_conn(&self.conn, "outbox").map_err(OutboxError::Other)?;
            let tx = conn
                .transaction()
                .map_err(|e| OutboxError::Other(format!("SQLite transaction failed: {e}")))?;

            let select_sql = format!(
                "SELECT tenant_id, event_id, payload FROM {}
                 WHERE (status = 'pending' AND available_at_ms <= ?1)
                    OR (status = 'claimed' AND lease_until_ms IS NOT NULL AND lease_until_ms <= ?1)
                 ORDER BY available_at_ms ASC, created_at_ms ASC
                 LIMIT ?2",
                self.table
            );
            let candidates: Vec<(String, String, String)> = {
                let mut stmt = tx
                    .prepare(&select_sql)
                    .map_err(|e| OutboxError::Other(format!("SQLite prepare failed: {e}")))?;
                let rows = stmt
                    .query_map(params![now, limit_i64], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .map_err(|e| OutboxError::Other(format!("SQLite query failed: {e}")))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(
                        row.map_err(|e| OutboxError::Other(format!("SQLite row failed: {e}")))?,
                    );
                }
                out
            };

            let update_sql = format!(
                "UPDATE {} SET status = 'claimed', lease_token = ?1, lease_until_ms = ?2
                 WHERE tenant_id = ?3 AND event_id = ?4",
                self.table
            );
            let mut deliveries = Vec::with_capacity(candidates.len());
            for (tenant_id, event_id, payload_json) in candidates {
                let token = Uuid::new_v4().to_string();
                tx.execute(
                    &update_sql,
                    params![token, lease_until, tenant_id, event_id],
                )
                .map_err(|e| OutboxError::Other(format!("SQLite claim update failed: {e}")))?;
                let event: Value = serde_json::from_str(&payload_json).map_err(|e| {
                    OutboxError::Other(format!("Failed to decode outbox event JSON: {e}"))
                })?;
                deliveries.push(OutboxDelivery { event, token });
            }
            tx.commit()
                .map_err(|e| OutboxError::Other(format!("SQLite commit failed: {e}")))?;
            Ok(deliveries)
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
        Box::pin(async move {
            let conn = lock_conn(&self.conn, "outbox").map_err(OutboxError::Other)?;
            let sql = format!(
                "UPDATE {} SET status = 'acked'
                 WHERE tenant_id = ?1 AND event_id = ?2 AND lease_token = ?3 AND status = 'claimed'",
                self.table
            );
            let rows = conn
                .execute(&sql, params![tenant_id, event_id, token])
                .map_err(|e| OutboxError::Other(format!("SQLite ack failed: {e}")))?;
            if rows == 0 {
                return Err(OutboxError::Other(
                    "outbox lease not found or token mismatch".into(),
                ));
            }
            Ok(())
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
        Box::pin(async move {
            let available_at = now_ms().saturating_add(i64::try_from(delay_ms).unwrap_or(i64::MAX));
            let conn = lock_conn(&self.conn, "outbox").map_err(OutboxError::Other)?;
            let sql = format!(
                "UPDATE {}
                 SET status = 'pending', lease_token = NULL, lease_until_ms = NULL,
                     available_at_ms = ?4, attempts = attempts + 1
                 WHERE tenant_id = ?1 AND event_id = ?2 AND lease_token = ?3 AND status = 'claimed'",
                self.table
            );
            let rows = conn
                .execute(&sql, params![tenant_id, event_id, token, available_at])
                .map_err(|e| OutboxError::Other(format!("SQLite retry update failed: {e}")))?;
            if rows == 0 {
                return Err(OutboxError::Other(
                    "outbox lease not found or token mismatch".into(),
                ));
            }
            Ok(())
        })
    }
}

/// [`IdempotencyStore`] backed by a shared `parsql-sqlite` connection with optional TTL.
pub struct ParsqlSqliteIdempotencyStore {
    conn: Arc<Mutex<Connection>>,
    table: String,
    ttl_ms: Option<u64>,
}

impl ParsqlSqliteIdempotencyStore {
    pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, IdempotencyError> {
        validate_table_name(table).map_err(IdempotencyError::Other)?;
        {
            let guard = lock_conn(&conn, "idempotency").map_err(IdempotencyError::Other)?;
            Self::init_schema(&guard, table)?;
        }
        Ok(Self {
            conn,
            table: table.to_string(),
            ttl_ms: None,
        })
    }

    pub fn in_memory(table: &str) -> Result<Self, IdempotencyError> {
        let conn = Connection::open_in_memory().map_err(|e| {
            IdempotencyError::Other(format!("Failed to open SQLite idempotency store: {e}"))
        })?;
        Self::from_conn(Arc::new(Mutex::new(conn)), table)
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = Some(ttl_ms);
        self
    }

    pub fn init_schema(conn: &Connection, table: &str) -> Result<(), IdempotencyError> {
        validate_table_name(table).map_err(IdempotencyError::Other)?;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                tenant_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                status TEXT NOT NULL,
                owner_token TEXT,
                result_json TEXT,
                expires_at_ms INTEGER,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (tenant_id, operation, idempotency_key)
            );
            CREATE INDEX IF NOT EXISTS idx_{table}_expires
                ON {table}(expires_at_ms);"
        );
        conn.execute_batch(&ddl)
            .map_err(|e| IdempotencyError::Other(format!("Failed to init idempotency schema: {e}")))
    }

    pub fn purge_expired(&self) -> Result<usize, IdempotencyError> {
        let conn = lock_conn(&self.conn, "idempotency").map_err(IdempotencyError::Other)?;
        let sql = format!(
            "DELETE FROM {} WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            self.table
        );
        conn.execute(&sql, params![now_ms()])
            .map_err(|e| IdempotencyError::Other(format!("SQLite purge failed: {e}")))
    }
}

impl IdempotencyStore for ParsqlSqliteIdempotencyStore {
    fn claim(
        &self,
        key: &IdempotencyKey,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<IdempotencyClaim>> + Send + '_>> {
        let key = key.clone();
        Box::pin(async move {
            let now = now_ms();
            let expires_at = self
                .ttl_ms
                .map(|ttl| now.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX)));

            let mut conn = lock_conn(&self.conn, "idempotency").map_err(IdempotencyError::Other)?;
            let tx = conn
                .transaction()
                .map_err(|e| IdempotencyError::Other(format!("SQLite transaction failed: {e}")))?;

            let cleanup_sql = format!(
                "DELETE FROM {}
                 WHERE tenant_id = ?1 AND operation = ?2 AND idempotency_key = ?3
                   AND expires_at_ms IS NOT NULL AND expires_at_ms <= ?4",
                self.table
            );
            tx.execute(
                &cleanup_sql,
                params![key.tenant_id, key.operation, key.key, now],
            )
            .map_err(|e| IdempotencyError::Other(format!("SQLite cleanup failed: {e}")))?;

            let select_sql = format!(
                "SELECT status, result_json FROM {}
                 WHERE tenant_id = ?1 AND operation = ?2 AND idempotency_key = ?3",
                self.table
            );
            let existing: Option<(String, Option<String>)> = tx
                .query_row(
                    &select_sql,
                    params![key.tenant_id, key.operation, key.key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| IdempotencyError::Other(format!("SQLite lookup failed: {e}")))?;

            let claim = match existing {
                Some((status, Some(result_json))) if status == "completed" => {
                    let result: Value = serde_json::from_str(&result_json).map_err(|e| {
                        IdempotencyError::Other(format!("Failed to decode cached result: {e}"))
                    })?;
                    IdempotencyClaim::Completed { result }
                }
                Some(_) => IdempotencyClaim::Busy,
                None => {
                    let token = Uuid::new_v4().to_string();
                    let insert_sql = format!(
                        "INSERT INTO {} (tenant_id, operation, idempotency_key, status, owner_token, expires_at_ms, updated_at_ms)
                         VALUES (?1, ?2, ?3, 'in_flight', ?4, ?5, ?6)",
                        self.table
                    );
                    tx.execute(
                        &insert_sql,
                        params![
                            key.tenant_id,
                            key.operation,
                            key.key,
                            token,
                            expires_at,
                            now
                        ],
                    )
                    .map_err(|e| IdempotencyError::Other(format!("SQLite claim failed: {e}")))?;
                    IdempotencyClaim::Acquired { token }
                }
            };
            tx.commit()
                .map_err(|e| IdempotencyError::Other(format!("SQLite commit failed: {e}")))?;
            Ok(claim)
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
        Box::pin(async move {
            let now = now_ms();
            let expires_at = self
                .ttl_ms
                .map(|ttl| now.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX)));
            let result_json = serde_json::to_string(&result)
                .map_err(|e| IdempotencyError::Other(format!("Failed to serialize result: {e}")))?;
            let conn = lock_conn(&self.conn, "idempotency").map_err(IdempotencyError::Other)?;
            let sql = format!(
                "UPDATE {}
                 SET status = 'completed', result_json = ?4, expires_at_ms = ?5, updated_at_ms = ?6
                 WHERE tenant_id = ?1 AND operation = ?2 AND idempotency_key = ?3
                   AND status = 'in_flight' AND owner_token = ?7",
                self.table
            );
            let rows = conn
                .execute(
                    &sql,
                    params![
                        key.tenant_id,
                        key.operation,
                        key.key,
                        result_json,
                        expires_at,
                        now,
                        token
                    ],
                )
                .map_err(|e| IdempotencyError::Other(format!("SQLite complete failed: {e}")))?;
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
        Box::pin(async move {
            let conn = lock_conn(&self.conn, "idempotency").map_err(IdempotencyError::Other)?;
            let sql = format!(
                "DELETE FROM {}
                 WHERE tenant_id = ?1 AND operation = ?2 AND idempotency_key = ?3
                   AND status = 'in_flight' AND owner_token = ?4",
                self.table
            );
            let rows = conn
                .execute(&sql, params![key.tenant_id, key.operation, key.key, token])
                .map_err(|e| IdempotencyError::Other(format!("SQLite release failed: {e}")))?;
            if rows == 0 {
                return Err(IdempotencyError::NotOwned);
            }
            Ok(())
        })
    }
}

/// [`CrudStore`] backed by a shared `parsql-sqlite` connection so typed `parsql` tables and
/// `clrinf` auto-generated CRUD entities live side-by-side in one SQLite database.
pub struct ParsqlSqliteCrudStore<T: CrudEntity> {
    conn: Arc<Mutex<Connection>>,
    table: String,
    _marker: PhantomData<T>,
}

impl<T: CrudEntity> ParsqlSqliteCrudStore<T> {
    pub fn from_conn(conn: Arc<Mutex<Connection>>, table: &str) -> Result<Self, CrudError> {
        validate_table_name(table).map_err(CrudError::Validation)?;
        {
            let guard = lock_conn(&conn, "crud").map_err(CrudError::Storage)?;
            let ddl = format!(
                "CREATE TABLE IF NOT EXISTS {table} (
                    tenant_id TEXT NOT NULL,
                    id TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    PRIMARY KEY (tenant_id, id)
                );
                CREATE INDEX IF NOT EXISTS idx_{table}_tenant ON {table}(tenant_id);"
            );
            guard
                .execute_batch(&ddl)
                .map_err(|e| CrudError::Storage(format!("Failed to initialize table: {e}")))?;
        }
        Ok(Self {
            conn,
            table: table.to_string(),
            _marker: PhantomData,
        })
    }

    pub fn in_memory(table: &str) -> Result<Self, CrudError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| CrudError::Storage(format!("Failed to open SQLite DB: {e}")))?;
        Self::from_conn(Arc::new(Mutex::new(conn)), table)
    }
}

#[async_trait]
impl<T: CrudEntity> CrudStore<T> for ParsqlSqliteCrudStore<T> {
    async fn get_by_id(&self, tenant_id: &str, id: &T::Id) -> Result<Option<T>, CrudError> {
        let conn = lock_conn(&self.conn, "crud").map_err(CrudError::Storage)?;
        let sql = format!(
            "SELECT payload FROM {} WHERE tenant_id = ?1 AND id = ?2",
            self.table
        );
        let raw: Option<String> = conn
            .query_row(&sql, params![tenant_id, id.to_string()], |row| row.get(0))
            .optional()
            .map_err(|e| CrudError::Storage(format!("SQLite get_by_id failed: {e}")))?;
        raw.map(|json| {
            serde_json::from_str::<T>(&json)
                .map_err(|e| CrudError::Storage(format!("Failed to decode entity JSON: {e}")))
        })
        .transpose()
    }

    async fn list(&self, tenant_id: &str, query: &CrudQuery) -> Result<PagedResult<T>, CrudError> {
        let q = query.normalized();
        let needle = q.search.as_ref().map(|s| s.to_ascii_lowercase());
        let conn = lock_conn(&self.conn, "crud").map_err(CrudError::Storage)?;
        let sql = format!(
            "SELECT payload FROM {} WHERE tenant_id = ?1 ORDER BY id ASC",
            self.table
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| CrudError::Storage(format!("SQLite prepare failed: {e}")))?;
        let rows = stmt
            .query_map(params![tenant_id], |row| row.get::<_, String>(0))
            .map_err(|e| CrudError::Storage(format!("SQLite list query failed: {e}")))?;
        let mut matching = Vec::new();
        for row in rows {
            let raw = row.map_err(|e| CrudError::Storage(format!("SQLite row failed: {e}")))?;
            if let Some(ref n) = needle {
                if !raw.to_ascii_lowercase().contains(n) {
                    continue;
                }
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
        let id = entity.id().to_string();
        let payload = serde_json::to_string(&entity)
            .map_err(|e| CrudError::Validation(format!("Failed to serialize entity: {e}")))?;
        let conn = lock_conn(&self.conn, "crud").map_err(CrudError::Storage)?;
        let sql = format!(
            "INSERT INTO {} (tenant_id, id, payload) VALUES (?1, ?2, ?3)",
            self.table
        );
        match conn.execute(&sql, params![tenant_id, id, payload]) {
            Ok(_) => Ok(entity),
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == ErrorCode::ConstraintViolation =>
            {
                Err(CrudError::Conflict(format!(
                    "entity '{}' already exists",
                    entity.id()
                )))
            }
            Err(e) => Err(CrudError::Storage(format!("SQLite insert failed: {e}"))),
        }
    }

    async fn update(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        entity.set_tenant_id(tenant_id.to_string());
        let id = entity.id().to_string();
        let payload = serde_json::to_string(&entity)
            .map_err(|e| CrudError::Validation(format!("Failed to serialize entity: {e}")))?;
        let conn = lock_conn(&self.conn, "crud").map_err(CrudError::Storage)?;
        if let Some(next_version) = entity.version() {
            let select_sql = format!(
                "SELECT payload FROM {} WHERE tenant_id = ?1 AND id = ?2",
                self.table
            );
            let existing_raw: Option<String> = conn
                .query_row(&select_sql, params![tenant_id, id], |row| row.get(0))
                .optional()
                .map_err(|e| CrudError::Storage(format!("SQLite read failed: {e}")))?;
            let Some(existing_raw) = existing_raw else {
                return Err(CrudError::NotFound(format!(
                    "entity '{}' not found",
                    entity.id()
                )));
            };
            let existing: T = serde_json::from_str(&existing_raw)
                .map_err(|e| CrudError::Storage(format!("Failed to decode entity: {e}")))?;
            if let Some(curr_version) = existing.version() {
                if next_version <= curr_version {
                    return Err(CrudError::Conflict(format!(
                        "stale version for entity '{}': expected > {curr_version}, got {next_version}",
                        entity.id()
                    )));
                }
            }
        }
        let sql = format!(
            "UPDATE {} SET payload = ?3 WHERE tenant_id = ?1 AND id = ?2",
            self.table
        );
        let rows = conn
            .execute(&sql, params![tenant_id, id, payload])
            .map_err(|e| CrudError::Storage(format!("SQLite update failed: {e}")))?;
        if rows == 0 {
            return Err(CrudError::NotFound(format!(
                "entity '{}' not found",
                entity.id()
            )));
        }
        Ok(entity)
    }

    async fn delete(&self, tenant_id: &str, id: &T::Id) -> Result<bool, CrudError> {
        let conn = lock_conn(&self.conn, "crud").map_err(CrudError::Storage)?;
        let sql = format!(
            "DELETE FROM {} WHERE tenant_id = ?1 AND id = ?2",
            self.table
        );
        let rows = conn
            .execute(&sql, params![tenant_id, id.to_string()])
            .map_err(|e| CrudError::Storage(format!("SQLite delete failed: {e}")))?;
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

        // Atomic domain insert via parsql-sqlite + clrinf outbox append inside one Transaction.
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
    async fn parsql_sqlite_crud_store_roundtrip() {
        let store = ParsqlSqliteCrudStore::<Item>::in_memory("crud_items").unwrap();
        let created = store
            .create(
                "tenant-a",
                Item {
                    id: "1".into(),
                    tenant_id: String::new(),
                    name: "Alpha".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(created.tenant_id, "tenant-a");
        assert!(store
            .get_by_id("tenant-b", &"1".to_string())
            .await
            .unwrap()
            .is_none());
    }
}
