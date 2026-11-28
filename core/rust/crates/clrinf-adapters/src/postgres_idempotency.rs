use clrinf_core::idempotency::{
    IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyResult, IdempotencyStore,
};
use deadpool_postgres::Pool;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn validate_table_name(name: &str) -> Result<(), IdempotencyError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(IdempotencyError::Other(
            "PostgreSQL idempotency table name cannot be empty".into(),
        ));
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(IdempotencyError::Other(format!(
            "Invalid PostgreSQL idempotency table name '{name}'"
        )));
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Durable PostgreSQL implementation of [`IdempotencyStore`] with optional TTL expiration
/// and row-locked `FOR UPDATE` claims.
#[derive(Clone)]
pub struct PostgresIdempotencyStore {
    pool: Pool,
    table: String,
    ttl_ms: Option<u64>,
}

impl PostgresIdempotencyStore {
    pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, IdempotencyError> {
        let table = table.into();
        validate_table_name(&table)?;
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

    pub fn pool(&self) -> &Pool {
        &self.pool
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
            IdempotencyError::Other(format!("Failed to init PG idempotency schema: {e}"))
        })
    }

    /// Deletes all expired idempotency records and returns the count removed.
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

impl IdempotencyStore for PostgresIdempotencyStore {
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

#[cfg(test)]
mod tests {
    use super::*;
    use deadpool_postgres::{Manager, ManagerConfig, RecyclingMethod};

    fn offline_pool() -> Pool {
        let cfg = "host=localhost user=postgres dbname=test"
            .parse::<tokio_postgres::Config>()
            .unwrap();
        let mgr = Manager::from_config(
            cfg,
            tokio_postgres::NoTls,
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        Pool::builder(mgr).build().unwrap()
    }

    #[test]
    fn postgres_idempotency_validates_table_and_ttl() {
        let pool = offline_pool();
        assert!(PostgresIdempotencyStore::new(pool.clone(), "").is_err());
        let store = PostgresIdempotencyStore::new(pool, "clrinf_idem")
            .unwrap()
            .with_ttl_ms(60_000);
        assert_eq!(store.ttl_ms, Some(60_000));
    }
}
