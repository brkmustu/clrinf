use crate::error::{parsql_to_crud_error, parsql_to_outbox_error, pg_pool_to_outbox_error, pg_to_outbox_error};
use crate::idempotency_schema::{decode_claim_row, IdempotencySchema};
use crate::outbox_schema::{OutboxSchema, SqlDialectStyle};
use crate::postgres::{
    is_pg_unique_violation, now_ms, ParsqlPostgresCrudStore, ParsqlPostgresIdempotencyStore,
    ParsqlPostgresOutboxStore,
};
use async_trait::async_trait;
use clrinf_core::{
    crud::{CrudEntity, CrudError, CrudQuery, CrudStore, PagedResult},
    idempotency::{
        IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyResult, IdempotencyStore,
    },
    outbox::{OutboxDelivery, OutboxError, OutboxResult, OutboxStore},
};
use parsql_deadpool_postgres::{Pool, Transaction};
pub use parsql_scramdb::{create_pool, normalize_scramdb_url, ScramDbConfig, ScramDbSslMode};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use uuid::Uuid;

/// ScramDB [`OutboxStore`] built on `parsql-scramdb` pooling (supporting `scramdb://` URIs,
/// `rustls` TLS via `scramdb-tls`, database branching via `ScramDbConfig::branch`, and
/// ScramDB-native atomic CAS `UPDATE ... RETURNING` claiming without `FOR UPDATE SKIP LOCKED`).
#[derive(Clone)]
pub struct ParsqlScramDbOutboxStore {
    inner: ParsqlPostgresOutboxStore,
}

impl ParsqlScramDbOutboxStore {
    pub fn from_pool(pool: Pool, table: impl Into<String>) -> Result<Self, OutboxError> {
        Self::from_pool_with_schema(pool, OutboxSchema::default_for(table))
    }

    pub fn from_pool_with_schema(pool: Pool, schema: OutboxSchema) -> Result<Self, OutboxError> {
        Ok(Self {
            inner: ParsqlPostgresOutboxStore::with_schema(pool, schema)?,
        })
    }

    pub fn from_config(
        config: &ScramDbConfig,
        table: impl Into<String>,
    ) -> Result<Self, OutboxError> {
        Self::from_config_with_schema(config, OutboxSchema::default_for(table))
    }

    pub fn from_config_with_schema(
        config: &ScramDbConfig,
        schema: OutboxSchema,
    ) -> Result<Self, OutboxError> {
        schema.validate().map_err(OutboxError::Other)?;
        let pool = create_pool(config).map_err(parsql_to_outbox_error)?;
        Self::from_pool_with_schema(pool, schema)
    }

    pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, OutboxError> {
        Self::from_url_with_schema(url, OutboxSchema::default_for(table))
    }

    pub fn from_url_with_schema(url: &str, schema: OutboxSchema) -> Result<Self, OutboxError> {
        let cfg = ScramDbConfig::from_url(url);
        Self::from_config_with_schema(&cfg, schema)
    }

    pub fn pool(&self) -> &Pool {
        self.inner.pool()
    }

    #[must_use]
    pub fn schema(&self) -> &OutboxSchema {
        self.inner.schema()
    }

    pub async fn ensure_schema(&self) -> Result<(), OutboxError> {
        self.inner.ensure_schema().await
    }

    /// Appends an outbox event inside an active ScramDB [`Transaction`].
    pub async fn append_in_tx(
        tx: &Transaction<'_>,
        table: &str,
        event: &Value,
    ) -> Result<(), OutboxError> {
        ParsqlPostgresOutboxStore::append_in_tx(tx, table, event).await
    }

    /// Appends an outbox event using a custom [`OutboxSchema`] inside an active ScramDB [`Transaction`].
    pub async fn append_in_tx_with_schema(
        tx: &Transaction<'_>,
        schema: &OutboxSchema,
        event: &Value,
    ) -> Result<(), OutboxError> {
        ParsqlPostgresOutboxStore::append_in_tx_with_schema(tx, schema, event).await
    }
}

impl OutboxStore for ParsqlScramDbOutboxStore {
    fn append(&self, event: Value) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        self.inner.append(event)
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
            let schema = self.inner.schema();

            let client = self
                .pool()
                .get()
                .await
                .map_err(pg_pool_to_outbox_error)?;

            let select_sql = schema.select_claim_candidates_sql(SqlDialectStyle::Postgres, false, false);
            let candidates = client
                .query(&select_sql, &[&now, &limit_i64])
                .await
                .map_err(pg_to_outbox_error)?;

            let claim_sql = schema.claim_update_sql(SqlDialectStyle::Postgres, true);
            let has_tenant = schema.tenant_column.is_some();

            let mut out = Vec::with_capacity(candidates.len());
            for row in candidates {
                let token = Uuid::new_v4().to_string();
                let claimed = if has_tenant {
                    let tenant_id: String = row.try_get(0).map_err(pg_to_outbox_error)?;
                    let event_id: String = row.try_get(1).map_err(pg_to_outbox_error)?;
                    client
                        .query_opt(
                            &claim_sql,
                            &[&token, &lease_until, &tenant_id, &event_id, &now],
                        )
                        .await
                } else {
                    let event_id: String = row.try_get(0).map_err(pg_to_outbox_error)?;
                    client
                        .query_opt(&claim_sql, &[&token, &lease_until, &event_id, &now])
                        .await
                }
                .map_err(pg_to_outbox_error)?;
                if let Some(claimed_row) = claimed {
                    let payload_json: String = claimed_row.try_get(0).map_err(pg_to_outbox_error)?;
                    let event: Value = serde_json::from_str(&payload_json).map_err(|e| {
                        OutboxError::Other(format!("Failed to decode outbox event JSON: {e}"))
                    })?;
                    out.push(OutboxDelivery { event, token });
                }
            }
            Ok(out)
        })
    }

    fn acknowledge(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        self.inner.acknowledge(tenant_id, event_id, token)
    }

    fn retry(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
        delay_ms: u64,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        self.inner.retry(tenant_id, event_id, token, delay_ms)
    }

    fn dead_letter(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
        reason: &str,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        self.inner.dead_letter(tenant_id, event_id, token, reason)
    }
}

/// ScramDB [`IdempotencyStore`] built on `parsql-scramdb` pooling with optional TTL expiration
/// and lock-free `INSERT ... ON CONFLICT DO NOTHING` atomic claim semantics.
#[derive(Clone)]
pub struct ParsqlScramDbIdempotencyStore {
    inner: ParsqlPostgresIdempotencyStore,
}

impl ParsqlScramDbIdempotencyStore {
    pub fn from_pool(pool: Pool, table: impl Into<String>) -> Result<Self, IdempotencyError> {
        Self::from_pool_with_schema(pool, IdempotencySchema::default_for(table))
    }

    pub fn from_pool_with_schema(
        pool: Pool,
        schema: IdempotencySchema,
    ) -> Result<Self, IdempotencyError> {
        Ok(Self {
            inner: ParsqlPostgresIdempotencyStore::with_schema(pool, schema)?,
        })
    }

    pub fn from_config(
        config: &ScramDbConfig,
        table: impl Into<String>,
    ) -> Result<Self, IdempotencyError> {
        Self::from_config_with_schema(config, IdempotencySchema::default_for(table))
    }

    pub fn from_config_with_schema(
        config: &ScramDbConfig,
        schema: IdempotencySchema,
    ) -> Result<Self, IdempotencyError> {
        schema.validate()?;
        let pool = create_pool(config).map_err(|e| IdempotencyError::Other(e.to_string()))?;
        Self::from_pool_with_schema(pool, schema)
    }

    pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, IdempotencyError> {
        Self::from_url_with_schema(url, IdempotencySchema::default_for(table))
    }

    pub fn from_url_with_schema(
        url: &str,
        schema: IdempotencySchema,
    ) -> Result<Self, IdempotencyError> {
        let cfg = ScramDbConfig::from_url(url);
        Self::from_config_with_schema(&cfg, schema)
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.inner = self.inner.with_ttl_ms(ttl_ms);
        self
    }

    pub fn pool(&self) -> &Pool {
        self.inner.pool()
    }

    #[must_use]
    pub fn schema(&self) -> &IdempotencySchema {
        self.inner.schema()
    }

    pub async fn ensure_schema(&self) -> Result<(), IdempotencyError> {
        self.inner.ensure_schema().await
    }

    pub async fn purge_expired(&self) -> Result<u64, IdempotencyError> {
        self.inner.purge_expired().await
    }
}

impl IdempotencyStore for ParsqlScramDbIdempotencyStore {
    fn claim(
        &self,
        key: &IdempotencyKey,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<IdempotencyClaim>> + Send + '_>> {
        let key = key.clone();
        Box::pin(async move {
            let now = now_ms();
            let expires_at = self
                .inner
                .ttl_ms()
                .map(|ttl| now.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX)));
            let schema = self.inner.schema();

            let mut client = self
                .pool()
                .get()
                .await
                .map_err(|e| IdempotencyError::Other(format!("ScramDB pool error: {e}")))?;
            let tx = client
                .transaction()
                .await
                .map_err(|e| IdempotencyError::Other(format!("ScramDB transaction failed: {e}")))?;

            let cleanup_sql = schema.cleanup_one_expired_sql(SqlDialectStyle::Postgres);
            let mut cleanup_params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
                Vec::with_capacity(4);
            schema.push_pg_key_params(&key, &mut cleanup_params);
            cleanup_params.push(&now);
            tx.execute(&cleanup_sql, &cleanup_params)
                .await
                .map_err(|e| IdempotencyError::Other(format!("ScramDB cleanup failed: {e}")))?;

            let token = Uuid::new_v4().to_string();
            let insert_sql = schema.insert_in_flight_sql(SqlDialectStyle::Postgres, true);
            let mut insert_params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
                Vec::with_capacity(6);
            schema.push_pg_key_params(&key, &mut insert_params);
            insert_params.push(&token);
            insert_params.push(&expires_at);
            if schema.updated_at_ms_column.is_some() {
                insert_params.push(&now);
            }
            let inserted = tx
                .execute(&insert_sql, &insert_params)
                .await
                .map_err(|e| IdempotencyError::Other(format!("ScramDB claim failed: {e}")))?;

            let claim = if inserted == 1 {
                IdempotencyClaim::Acquired { token }
            } else {
                let select_sql = schema.select_status_sql(SqlDialectStyle::Postgres, false);
                let mut key_params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
                    Vec::with_capacity(3);
                schema.push_pg_key_params(&key, &mut key_params);
                match tx
                    .query_opt(&select_sql, &key_params)
                    .await
                    .map_err(|e| IdempotencyError::Other(format!("ScramDB lookup failed: {e}")))?
                {
                    Some(row) => {
                        let status: String = row.try_get(0).map_err(|e| {
                            IdempotencyError::Other(format!("ScramDB status decode failed: {e}"))
                        })?;
                        let result_json: Option<String> = row.try_get(1).map_err(|e| {
                            IdempotencyError::Other(format!("ScramDB result decode failed: {e}"))
                        })?;
                        decode_claim_row(&status, result_json)?
                    }
                    None => IdempotencyClaim::Busy,
                }
            };

            tx.commit()
                .await
                .map_err(|e| IdempotencyError::Other(format!("ScramDB commit failed: {e}")))?;
            Ok(claim)
        })
    }

    fn complete(
        &self,
        key: &IdempotencyKey,
        token: &str,
        result: Value,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<()>> + Send + '_>> {
        self.inner.complete(key, token, result)
    }

    fn release(
        &self,
        key: &IdempotencyKey,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<()>> + Send + '_>> {
        self.inner.release(key, token)
    }
}

/// ScramDB [`CrudStore`] built on `parsql-scramdb` pooling with strict `tenant_id`
/// partitioning, ScramDB branch targeting, and atomic compare-and-swap optimistic concurrency
/// (without `FOR UPDATE`).
pub struct ParsqlScramDbCrudStore<T: CrudEntity> {
    inner: ParsqlPostgresCrudStore<T>,
}

impl<T: CrudEntity> Clone for ParsqlScramDbCrudStore<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T: CrudEntity> ParsqlScramDbCrudStore<T> {
    pub fn from_pool(pool: Pool, table: impl Into<String>) -> Result<Self, CrudError> {
        Ok(Self {
            inner: ParsqlPostgresCrudStore::new(pool, table)?,
        })
    }

    pub fn from_config(
        config: &ScramDbConfig,
        table: impl Into<String>,
    ) -> Result<Self, CrudError> {
        let pool = create_pool(config).map_err(parsql_to_crud_error)?;
        Self::from_pool(pool, table)
    }

    pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, CrudError> {
        let cfg = ScramDbConfig::from_url(url);
        Self::from_config(&cfg, table)
    }

    pub fn pool(&self) -> &Pool {
        self.inner.pool()
    }

    pub async fn ensure_schema(&self) -> Result<(), CrudError> {
        self.inner.ensure_schema().await
    }
}

#[async_trait]
impl<T: CrudEntity> CrudStore<T> for ParsqlScramDbCrudStore<T> {
    async fn get_by_id(&self, tenant_id: &str, id: &T::Id) -> Result<Option<T>, CrudError> {
        self.inner.get_by_id(tenant_id, id).await
    }

    async fn list(&self, tenant_id: &str, query: &CrudQuery) -> Result<PagedResult<T>, CrudError> {
        self.inner.list(tenant_id, query).await
    }

    async fn create(&self, tenant_id: &str, entity: T) -> Result<T, CrudError> {
        self.inner.create(tenant_id, entity).await
    }

    async fn update(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        if entity.version().is_none() {
            return self.inner.update(tenant_id, entity).await;
        }
        entity.set_tenant_id(tenant_id.to_string());
        let id = entity.id().to_string();
        let payload = serde_json::to_string(&entity)
            .map_err(|e| CrudError::Validation(format!("Failed to serialize entity: {e}")))?;
        let table = self.inner.table();
        let client = self
            .pool()
            .get()
            .await
            .map_err(|e| CrudError::Storage(format!("ScramDB pool error: {e}")))?;

        let select_sql = format!("SELECT payload FROM {table} WHERE tenant_id = $1 AND id = $2");
        let existing_row = client
            .query_opt(&select_sql, &[&tenant_id, &id])
            .await
            .map_err(|e| CrudError::Storage(format!("ScramDB read failed: {e}")))?;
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
        if let (Some(next_version), Some(curr_version)) = (entity.version(), existing.version())
            && next_version <= curr_version
        {
            return Err(CrudError::Conflict(format!(
                "stale version for entity '{}': expected > {curr_version}, got {next_version}",
                entity.id()
            )));
        }

        let cas_sql = format!(
            "UPDATE {table} SET payload = $3 WHERE tenant_id = $1 AND id = $2 AND payload = $4"
        );
        let updated_rows = match client
            .execute(&cas_sql, &[&tenant_id, &id, &payload, &existing_raw])
            .await
        {
            Ok(n) => n,
            Err(e) if is_pg_unique_violation(&e) => {
                return Err(CrudError::Conflict(format!(
                    "entity '{}' conflict",
                    entity.id()
                )))
            }
            Err(e) => return Err(CrudError::Storage(format!("ScramDB update failed: {e}"))),
        };
        if updated_rows == 0 {
            return Err(CrudError::Conflict(format!(
                "concurrent update conflict for entity '{}'",
                entity.id()
            )));
        }
        Ok(entity)
    }

    async fn delete(&self, tenant_id: &str, id: &T::Id) -> Result<bool, CrudError> {
        self.inner.delete(tenant_id, id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct BranchItem {
        id: String,
        tenant_id: String,
    }

    impl CrudEntity for BranchItem {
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

    #[test]
    fn scramdb_stores_construct_from_branch_config_and_url_offline() {
        let cfg = ScramDbConfig::new()
            .branch("tenant_preview")
            .ssl_mode(ScramDbSslMode::Disable);
        assert!(ParsqlScramDbOutboxStore::from_config(&cfg, "clrinf_outbox").is_ok());
        assert!(
            ParsqlScramDbIdempotencyStore::from_config(&cfg, "clrinf_idem")
                .unwrap()
                .with_ttl_ms(60_000)
                .inner
                .pool()
                .status()
                .size
                == 0
        );
        assert!(ParsqlScramDbCrudStore::<BranchItem>::from_config(&cfg, "branch_items").is_ok());

        let url = "scramdb://scramdb@localhost:5432/app?sslmode=disable";
        assert!(ParsqlScramDbOutboxStore::from_url(url, "clrinf_outbox").is_ok());
        assert!(ParsqlScramDbIdempotencyStore::from_url(url, "clrinf_idem").is_ok());
        assert!(ParsqlScramDbCrudStore::<BranchItem>::from_url(url, "branch_items").is_ok());

        assert!(ParsqlScramDbCrudStore::<BranchItem>::from_url(url, "bad;table").is_err());
        assert!(ParsqlScramDbOutboxStore::from_url(url, "bad;table").is_err());
        assert!(ParsqlScramDbIdempotencyStore::from_url(url, "bad;table").is_err());
        assert!(ParsqlScramDbOutboxStore::from_url(url, "public.clrinf_outbox").is_ok());

        let custom_idem = IdempotencySchema::default_for("brownfield_idem")
            .without_tenant_column()
            .with_key_column("req_key")
            .with_result_column("payload_json");
        let idem_store =
            ParsqlScramDbIdempotencyStore::from_url_with_schema(url, custom_idem.clone()).unwrap();
        assert_eq!(idem_store.schema(), &custom_idem);

        let dup_col_idem = IdempotencySchema::default_for("bad_idem")
            .with_key_column("status");
        assert!(ParsqlScramDbIdempotencyStore::from_url_with_schema(url, dup_col_idem).is_err());
    }
}
