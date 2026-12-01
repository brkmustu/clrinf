use clrinf_core::outbox::{OutboxDelivery, OutboxError, OutboxResult, OutboxStore};
use deadpool_postgres::{Pool, Transaction};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn validate_table_name(name: &str) -> Result<(), OutboxError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(OutboxError::Other(
            "PostgreSQL outbox table name cannot be empty".into(),
        ));
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(OutboxError::Other(format!(
            "Invalid PostgreSQL outbox table name '{name}'"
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

fn is_pg_unique_violation(err: &tokio_postgres::Error) -> bool {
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

/// Durable PostgreSQL implementation of [`OutboxStore`] supporting multi-worker
/// `FOR UPDATE SKIP LOCKED` claims, lease fencing, and transactional [`Self::append_in_tx`].
#[derive(Clone)]
pub struct PostgresOutboxStore {
    pool: Pool,
    table: String,
}

impl PostgresOutboxStore {
    pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, OutboxError> {
        let table = table.into();
        validate_table_name(&table)?;
        Ok(Self { pool, table })
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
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
            .map_err(|e| OutboxError::Other(format!("Failed to initialize PG outbox schema: {e}")))
    }

    /// Appends an outbox event inside an active PostgreSQL [`Transaction`].
    pub async fn append_in_tx(
        tx: &Transaction<'_>,
        table: &str,
        event: &Value,
    ) -> Result<(), OutboxError> {
        validate_table_name(table)?;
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

impl OutboxStore for PostgresOutboxStore {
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
        Box::pin(async move {
            let client = self
                .pool
                .get()
                .await
                .map_err(|e| OutboxError::Other(format!("PostgreSQL pool error: {e}")))?;
            let sql = format!(
                "UPDATE {}
                 SET status = 'dead_letter', lease_token = NULL, lease_until_ms = NULL
                 WHERE tenant_id = $1 AND event_id = $2 AND lease_token = $3 AND status = 'claimed'",
                self.table
            );
            let rows = client
                .execute(&sql, &[&tenant_id, &event_id, &token])
                .await
                .map_err(|e| {
                    OutboxError::Other(format!("PostgreSQL outbox dead_letter failed: {e}"))
                })?;
            if rows == 0 {
                return Err(OutboxError::Other(
                    "outbox lease not found or token mismatch".into(),
                ));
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

    #[tokio::test]
    async fn postgres_outbox_validates_table_and_event_fields() {
        let pool = offline_pool();
        assert!(PostgresOutboxStore::new(pool.clone(), "bad-name").is_err());
        let store = PostgresOutboxStore::new(pool, "clrinf_outbox").unwrap();
        assert!(
            store
                .append(serde_json::json!({"event_id": "1"}))
                .await
                .is_err()
        );
        assert!(store.claim(0, 5_000).await.unwrap().is_empty());
    }
}
