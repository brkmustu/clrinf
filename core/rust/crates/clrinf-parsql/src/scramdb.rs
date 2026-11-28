use crate::error::parsql_to_crud_error;
use crate::postgres::{
    ParsqlPostgresCrudStore, ParsqlPostgresIdempotencyStore, ParsqlPostgresOutboxStore,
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

/// ScramDB [`OutboxStore`] built on `parsql-scramdb` pooling (supporting `scramdb://` URIs,
/// `rustls` TLS via `scramdb-tls`, database branching via `ScramDbConfig::branch`, and
/// `FOR UPDATE SKIP LOCKED` multi-worker claims).
#[derive(Clone)]
pub struct ParsqlScramDbOutboxStore {
    inner: ParsqlPostgresOutboxStore,
}

impl ParsqlScramDbOutboxStore {
    pub fn from_pool(pool: Pool, table: impl Into<String>) -> Result<Self, OutboxError> {
        Ok(Self {
            inner: ParsqlPostgresOutboxStore::new(pool, table)?,
        })
    }

    pub fn from_config(
        config: &ScramDbConfig,
        table: impl Into<String>,
    ) -> Result<Self, OutboxError> {
        let pool = create_pool(config).map_err(|e| OutboxError::Other(e.to_string()))?;
        Self::from_pool(pool, table)
    }

    pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, OutboxError> {
        let cfg = ScramDbConfig::from_url(url);
        Self::from_config(&cfg, table)
    }

    pub fn pool(&self) -> &Pool {
        self.inner.pool()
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
        self.inner.claim(limit, lease_ms)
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
}

/// ScramDB [`IdempotencyStore`] built on `parsql-scramdb` pooling with optional TTL expiration.
#[derive(Clone)]
pub struct ParsqlScramDbIdempotencyStore {
    inner: ParsqlPostgresIdempotencyStore,
}

impl ParsqlScramDbIdempotencyStore {
    pub fn from_pool(pool: Pool, table: impl Into<String>) -> Result<Self, IdempotencyError> {
        Ok(Self {
            inner: ParsqlPostgresIdempotencyStore::new(pool, table)?,
        })
    }

    pub fn from_config(
        config: &ScramDbConfig,
        table: impl Into<String>,
    ) -> Result<Self, IdempotencyError> {
        let pool = create_pool(config).map_err(|e| IdempotencyError::Other(e.to_string()))?;
        Self::from_pool(pool, table)
    }

    pub fn from_url(url: &str, table: impl Into<String>) -> Result<Self, IdempotencyError> {
        let cfg = ScramDbConfig::from_url(url);
        Self::from_config(&cfg, table)
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.inner = self.inner.with_ttl_ms(ttl_ms);
        self
    }

    pub fn pool(&self) -> &Pool {
        self.inner.pool()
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
        self.inner.claim(key)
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
/// partitioning, ScramDB branch targeting, and `FOR UPDATE` optimistic concurrency control.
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

    async fn update(&self, tenant_id: &str, entity: T) -> Result<T, CrudError> {
        self.inner.update(tenant_id, entity).await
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
    }
}
