use async_trait::async_trait;
use clrinf_core::{
    crud::{CrudEntity, CrudError, CrudQuery, CrudStore, PagedResult},
    idempotency::{
        IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyResult, IdempotencyStore,
    },
    outbox::{OutboxDelivery, OutboxError, OutboxResult, OutboxStore},
};
use parsql_deadpool_postgres::{Pool, Transaction};
use serde_json::Value;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn validate_table_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("PostgreSQL table name cannot be empty".into());
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!(
            "Invalid PostgreSQL table name '{name}'; expected [a-zA-Z_][a-zA-Z0-9_]*"
        ));
    }
    Ok(())
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub(crate) fn is_pg_unique_violation(err: &tokio_postgres::Error) -> bool {
    err.as_db_error()
        .map(|db| db.code().code() == "23505")
        .unwrap_or(false)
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

/// PostgreSQL [`OutboxStore`] backed by `parsql-deadpool-postgres` [`Pool`], using
/// `FOR UPDATE SKIP LOCKED` for multi-worker claim safety and providing [`Self::append_in_tx`]
/// for transactional writes alongside `parsql` domain mutations.
#[derive(Clone)]
pub struct ParsqlPostgresOutboxStore {
    pool: Pool,
    table: String,
}

impl ParsqlPostgresOutboxStore {
    pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, OutboxError> {
        let table = table.into();
        validate_table_name(&table).map_err(OutboxError::Other)?;
        Ok(Self { pool, table })
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    pub(crate) fn table(&self) -> &str {
        &self.table
    }

    pub async fn ensure_schema(&self) -> Result<(), OutboxError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| OutboxError::Other(format!("PostgreSQL pool error: {e}")))?;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                tenant_id TEXT NOT NULL,
                event_id TEXT NOT NULL,
                payload TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                lease_token TEXT,
                lease_until_ms BIGINT,
                available_at_ms BIGINT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                created_at_ms BIGINT NOT NULL,
                PRIMARY KEY (tenant_id, event_id)
            );
            CREATE INDEX IF NOT EXISTS idx_{table}_claim
                ON {table}(status, available_at_ms, lease_until_ms);",
            table = self.table
        );
        client
            .batch_execute(&ddl)
            .await
            .map_err(|e| OutboxError::Other(format!("Failed to create PG outbox table: {e}")))
    }

    /// Appends an outbox event inside an active `parsql-deadpool-postgres` [`Transaction`].
    pub async fn append_in_tx(
        tx: &Transaction<'_>,
        table: &str,
        event: &Value,
    ) -> Result<(), OutboxError> {
        validate_table_name(table).map_err(OutboxError::Other)?;
        let (tenant_id, event_id, payload) = extract_outbox_fields(event)?;
        let now = now_ms();
        let sql = format!(
            "INSERT INTO {table} (tenant_id, event_id, payload, status, available_at_ms, created_at_ms)
             VALUES ($1, $2, $3, 'pending', $4, $4)"
        );
        match tx
            .execute(&sql, &[&tenant_id, &event_id, &payload, &now])
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if is_pg_unique_violation(&e) => Err(OutboxError::Duplicate(event_id)),
            Err(e) => Err(OutboxError::Other(format!(
                "PostgreSQL outbox append failed: {e}"
            ))),
        }
    }
}

impl OutboxStore for ParsqlPostgresOutboxStore {
    fn append(&self, event: Value) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        Box::pin(async move {
            let (tenant_id, event_id, payload) = extract_outbox_fields(&event)?;
            let now = now_ms();
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL pool error: {e}")))?;
            let sql = format!(
                "INSERT INTO {} (tenant_id, event_id, payload, status, available_at_ms, created_at_ms)
                 VALUES ($1, $2, $3, 'pending', $4, $4)",
                self.table
            );
            match client
                .execute(&sql, &[&tenant_id, &event_id, &payload, &now])
                .await
            {
                Ok(_) => Ok(()),
                Err(e) if is_pg_unique_violation(&e) => Err(OutboxError::Duplicate(event_id)),
                Err(e) => Err(OutboxError::Other(format!(
                    "PostgreSQL outbox append failed: {e}"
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
            let lease_until = now.saturating_add(i64::try_from(lease_ms).unwrap_or(i64::MAX));
            let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

            let mut client = self
                .pool
                .get()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL pool error: {e}")))?;
            let tx = client
                .transaction()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL transaction failed: {e}")))?;

            let select_sql = format!(
                "SELECT tenant_id, event_id, payload
                 FROM {table}
                 WHERE (status = 'pending' AND available_at_ms <= $1)
                    OR (status = 'claimed' AND lease_until_ms IS NOT NULL AND lease_until_ms <= $1)
                 ORDER BY available_at_ms ASC, created_at_ms ASC
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED",
                table = self.table
            );
            let rows = tx
                .query(&select_sql, &[&now, &limit_i64])
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL outbox claim failed: {e}")))?;

            let update_sql = format!(
                "UPDATE {table}
                 SET status = 'claimed', lease_token = $1, lease_until_ms = $2
                 WHERE tenant_id = $3 AND event_id = $4",
                table = self.table
            );
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let tenant_id: String = row.try_get(0).map_err(|e| {
                    OutboxError::Other(format!("Failed to read outbox tenant_id: {e}"))
                })?;
                let event_id: String = row.try_get(1).map_err(|e| {
                    OutboxError::Other(format!("Failed to read outbox event_id: {e}"))
                })?;
                let payload_json: String = row.try_get(2).map_err(|e| {
                    OutboxError::Other(format!("Failed to read outbox payload: {e}"))
                })?;
                let token = Uuid::new_v4().to_string();
                tx.execute(&update_sql, &[&token, &lease_until, &tenant_id, &event_id])
                    .await
                    .map_err(|e| {
                        OutboxError::Other(format!("PostgreSQL outbox claim update failed: {e}"))
                    })?;
                let event: Value = serde_json::from_str(&payload_json).map_err(|e| {
                    OutboxError::Other(format!("Failed to decode outbox event JSON: {e}"))
                })?;
                out.push(OutboxDelivery { event, token });
            }
            tx.commit()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL outbox commit failed: {e}")))?;
            Ok(out)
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
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL pool error: {e}")))?;
            let sql = format!(
                "UPDATE {} SET status = 'acked'
                 WHERE tenant_id = $1 AND event_id = $2 AND lease_token = $3 AND status = 'claimed'",
                self.table
            );
            let rows = client
                .execute(&sql, &[&tenant_id, &event_id, &token])
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL outbox ack failed: {e}")))?;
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
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL pool error: {e}")))?;
            let sql = format!(
                "UPDATE {}
                 SET status = 'pending', lease_token = NULL, lease_until_ms = NULL,
                     available_at_ms = $4, attempts = attempts + 1
                 WHERE tenant_id = $1 AND event_id = $2 AND lease_token = $3 AND status = 'claimed'",
                self.table
            );
            let rows = client
                .execute(&sql, &[&tenant_id, &event_id, &token, &available_at])
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL outbox retry failed: {e}")))?;
            if rows == 0 {
                return Err(OutboxError::Other(
                    "outbox lease not found or token mismatch".into(),
                ));
            }
            Ok(())
        })
    }
}

/// PostgreSQL [`IdempotencyStore`] backed by `parsql-deadpool-postgres` [`Pool`].
#[derive(Clone)]
pub struct ParsqlPostgresIdempotencyStore {
    pool: Pool,
    table: String,
    ttl_ms: Option<u64>,
}

impl ParsqlPostgresIdempotencyStore {
    pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, IdempotencyError> {
        let table = table.into();
        validate_table_name(&table).map_err(IdempotencyError::Other)?;
        Ok(Self {
            pool,
            table,
            ttl_ms: None,
        })
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = Some(ttl_ms);
        self
    }

    pub(crate) fn ttl_ms(&self) -> Option<u64> {
        self.ttl_ms
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    pub(crate) fn table(&self) -> &str {
        &self.table
    }

    pub async fn ensure_schema(&self) -> Result<(), IdempotencyError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| IdempotencyError::Other(format!("PostgreSQL pool error: {e}")))?;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                tenant_id TEXT NOT NULL,
                operation TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                status TEXT NOT NULL,
                owner_token TEXT,
                result_json TEXT,
                expires_at_ms BIGINT,
                updated_at_ms BIGINT NOT NULL,
                PRIMARY KEY (tenant_id, operation, idempotency_key)
            );
            CREATE INDEX IF NOT EXISTS idx_{table}_expires
                ON {table}(expires_at_ms);",
            table = self.table
        );
        client.batch_execute(&ddl).await.map_err(|e| {
            IdempotencyError::Other(format!("Failed to create PG idempotency table: {e}"))
        })
    }

    pub async fn purge_expired(&self) -> Result<u64, IdempotencyError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| IdempotencyError::Other(format!("PostgreSQL pool error: {e}")))?;
        let sql = format!(
            "DELETE FROM {} WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= $1",
            self.table
        );
        client
            .execute(&sql, &[&now_ms()])
            .await
            .map_err(|e| IdempotencyError::Other(format!("PostgreSQL purge failed: {e}")))
    }
}

impl IdempotencyStore for ParsqlPostgresIdempotencyStore {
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

            let mut client = self
                .pool
                .get()
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL pool error: {e}")))?;
            let tx = client.transaction().await.map_err(|e| {
                IdempotencyError::Other(format!("PostgreSQL transaction failed: {e}"))
            })?;

            let cleanup_sql = format!(
                "DELETE FROM {}
                 WHERE tenant_id = $1 AND operation = $2 AND idempotency_key = $3
                   AND expires_at_ms IS NOT NULL AND expires_at_ms <= $4",
                self.table
            );
            tx.execute(
                &cleanup_sql,
                &[&key.tenant_id, &key.operation, &key.key, &now],
            )
            .await
            .map_err(|e| IdempotencyError::Other(format!("PostgreSQL cleanup failed: {e}")))?;

            let select_sql = format!(
                "SELECT status, result_json FROM {}
                 WHERE tenant_id = $1 AND operation = $2 AND idempotency_key = $3
                 FOR UPDATE",
                self.table
            );
            let existing = tx
                .query_opt(&select_sql, &[&key.tenant_id, &key.operation, &key.key])
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL lookup failed: {e}")))?;

            let claim = match existing {
                Some(row) => {
                    let status: String = row.try_get(0).map_err(|e| {
                        IdempotencyError::Other(format!("PostgreSQL status decode failed: {e}"))
                    })?;
                    let result_json: Option<String> = row.try_get(1).map_err(|e| {
                        IdempotencyError::Other(format!("PostgreSQL result decode failed: {e}"))
                    })?;
                    match (status.as_str(), result_json) {
                        ("completed", Some(raw)) => {
                            let result: Value = serde_json::from_str(&raw).map_err(|e| {
                                IdempotencyError::Other(format!(
                                    "Failed to decode cached result: {e}"
                                ))
                            })?;
                            IdempotencyClaim::Completed { result }
                        }
                        _ => IdempotencyClaim::Busy,
                    }
                }
                None => {
                    let token = Uuid::new_v4().to_string();
                    let insert_sql = format!(
                        "INSERT INTO {} (tenant_id, operation, idempotency_key, status, owner_token, expires_at_ms, updated_at_ms)
                         VALUES ($1, $2, $3, 'in_flight', $4, $5, $6)",
                        self.table
                    );
                    tx.execute(
                        &insert_sql,
                        &[
                            &key.tenant_id,
                            &key.operation,
                            &key.key,
                            &token,
                            &expires_at,
                            &now,
                        ],
                    )
                    .await
                    .map_err(|e| {
                        IdempotencyError::Other(format!("PostgreSQL claim failed: {e}"))
                    })?;
                    IdempotencyClaim::Acquired { token }
                }
            };

            tx.commit()
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL commit failed: {e}")))?;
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
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL pool error: {e}")))?;
            let sql = format!(
                "UPDATE {}
                 SET status = 'completed', result_json = $4, expires_at_ms = $5, updated_at_ms = $6
                 WHERE tenant_id = $1 AND operation = $2 AND idempotency_key = $3
                   AND status = 'in_flight' AND owner_token = $7",
                self.table
            );
            let rows = client
                .execute(
                    &sql,
                    &[
                        &key.tenant_id,
                        &key.operation,
                        &key.key,
                        &result_json,
                        &expires_at,
                        &now,
                        &token,
                    ],
                )
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL complete failed: {e}")))?;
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
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL pool error: {e}")))?;
            let sql = format!(
                "DELETE FROM {}
                 WHERE tenant_id = $1 AND operation = $2 AND idempotency_key = $3
                   AND status = 'in_flight' AND owner_token = $4",
                self.table
            );
            let rows = client
                .execute(&sql, &[&key.tenant_id, &key.operation, &key.key, &token])
                .await
                .map_err(|e| IdempotencyError::Other(format!("PostgreSQL release failed: {e}")))?;
            if rows == 0 {
                return Err(IdempotencyError::NotOwned);
            }
            Ok(())
        })
    }
}

/// PostgreSQL [`CrudStore`] backed by a shared `parsql-deadpool-postgres` [`Pool`]
/// with strict `tenant_id` isolation and `FOR UPDATE` optimistic concurrency control.
pub struct ParsqlPostgresCrudStore<T: CrudEntity> {
    pool: Pool,
    table: String,
    _marker: PhantomData<T>,
}

impl<T: CrudEntity> Clone for ParsqlPostgresCrudStore<T> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            table: self.table.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T: CrudEntity> ParsqlPostgresCrudStore<T> {
    pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, CrudError> {
        let table = table.into();
        validate_table_name(&table).map_err(CrudError::Validation)?;
        Ok(Self {
            pool,
            table,
            _marker: PhantomData,
        })
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    pub(crate) fn table(&self) -> &str {
        &self.table
    }

    pub async fn ensure_schema(&self) -> Result<(), CrudError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL pool error: {e}")))?;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                tenant_id TEXT NOT NULL,
                id TEXT NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (tenant_id, id)
            );
            CREATE INDEX IF NOT EXISTS idx_{table}_tenant ON {table}(tenant_id);",
            table = self.table
        );
        client
            .batch_execute(&ddl)
            .await
            .map_err(|e| CrudError::Storage(format!("Failed to initialize PG CRUD table: {e}")))
    }
}

#[async_trait]
impl<T: CrudEntity> CrudStore<T> for ParsqlPostgresCrudStore<T> {
    async fn get_by_id(&self, tenant_id: &str, id: &T::Id) -> Result<Option<T>, CrudError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL pool error: {e}")))?;
        let id_str = id.to_string();
        let sql = format!(
            "SELECT payload FROM {} WHERE tenant_id = $1 AND id = $2",
            self.table
        );
        let row = client
            .query_opt(&sql, &[&tenant_id, &id_str])
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL get_by_id failed: {e}")))?;
        match row {
            Some(r) => {
                let raw: String = r
                    .try_get(0)
                    .map_err(|e| CrudError::Storage(format!("Failed to decode payload: {e}")))?;
                let entity: T = serde_json::from_str(&raw).map_err(|e| {
                    CrudError::Storage(format!("Failed to decode entity JSON: {e}"))
                })?;
                Ok(Some(entity))
            }
            None => Ok(None),
        }
    }

    async fn list(&self, tenant_id: &str, query: &CrudQuery) -> Result<PagedResult<T>, CrudError> {
        let q = query.normalized();
        let needle = q.search.as_ref().map(|s| s.to_ascii_lowercase());
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL pool error: {e}")))?;
        let sql = format!(
            "SELECT payload FROM {} WHERE tenant_id = $1 ORDER BY id ASC",
            self.table
        );
        let rows = client
            .query(&sql, &[&tenant_id])
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL list query failed: {e}")))?;
        let mut matching = Vec::new();
        for row in rows {
            let raw: String = row
                .try_get(0)
                .map_err(|e| CrudError::Storage(format!("Failed to decode payload: {e}")))?;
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
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL pool error: {e}")))?;
        let sql = format!(
            "INSERT INTO {} (tenant_id, id, payload) VALUES ($1, $2, $3)",
            self.table
        );
        match client.execute(&sql, &[&tenant_id, &id, &payload]).await {
            Ok(_) => Ok(entity),
            Err(e) if is_pg_unique_violation(&e) => Err(CrudError::Conflict(format!(
                "entity '{}' already exists",
                entity.id()
            ))),
            Err(e) => Err(CrudError::Storage(format!("PostgreSQL insert failed: {e}"))),
        }
    }

    async fn update(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        entity.set_tenant_id(tenant_id.to_string());
        let id = entity.id().to_string();
        let payload = serde_json::to_string(&entity)
            .map_err(|e| CrudError::Validation(format!("Failed to serialize entity: {e}")))?;
        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL pool error: {e}")))?;

        if let Some(next_version) = entity.version() {
            let tx = client
                .transaction()
                .await
                .map_err(|e| CrudError::Storage(format!("PostgreSQL transaction failed: {e}")))?;
            let select_sql = format!(
                "SELECT payload FROM {} WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
                self.table
            );
            let existing_row = tx
                .query_opt(&select_sql, &[&tenant_id, &id])
                .await
                .map_err(|e| CrudError::Storage(format!("PostgreSQL read failed: {e}")))?;
            let Some(existing_row) = existing_row else {
                return Err(CrudError::NotFound(format!(
                    "entity '{}' not found",
                    entity.id()
                )));
            };
            let existing_raw: String = existing_row
                .try_get(0)
                .map_err(|e| CrudError::Storage(format!("Failed to decode payload: {e}")))?;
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
            let update_sql = format!(
                "UPDATE {} SET payload = $3 WHERE tenant_id = $1 AND id = $2",
                self.table
            );
            tx.execute(&update_sql, &[&tenant_id, &id, &payload])
                .await
                .map_err(|e| CrudError::Storage(format!("PostgreSQL update failed: {e}")))?;
            tx.commit()
                .await
                .map_err(|e| CrudError::Storage(format!("PostgreSQL commit failed: {e}")))?;
            return Ok(entity);
        }

        let sql = format!(
            "UPDATE {} SET payload = $3 WHERE tenant_id = $1 AND id = $2",
            self.table
        );
        let rows = client
            .execute(&sql, &[&tenant_id, &id, &payload])
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL update failed: {e}")))?;
        if rows == 0 {
            return Err(CrudError::NotFound(format!(
                "entity '{}' not found",
                entity.id()
            )));
        }
        Ok(entity)
    }

    async fn delete(&self, tenant_id: &str, id: &T::Id) -> Result<bool, CrudError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL pool error: {e}")))?;
        let id_str = id.to_string();
        let sql = format!(
            "DELETE FROM {} WHERE tenant_id = $1 AND id = $2",
            self.table
        );
        let rows = client
            .execute(&sql, &[&tenant_id, &id_str])
            .await
            .map_err(|e| CrudError::Storage(format!("PostgreSQL delete failed: {e}")))?;
        Ok(rows > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_table_validation_rejects_invalid_identifiers() {
        assert!(validate_table_name("clrinf_items").is_ok());
        assert!(validate_table_name("").is_err());
        assert!(validate_table_name("123bad").is_err());
        assert!(validate_table_name("bad-name").is_err());
    }
}
