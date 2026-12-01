use clrinf_core::outbox::{OutboxDelivery, OutboxError, OutboxResult, OutboxStore};
use rusqlite::{Connection, ErrorCode, params};
use serde_json::Value;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn validate_table_name(name: &str) -> Result<(), OutboxError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(OutboxError::Other(
            "SQLite outbox table name cannot be empty".into(),
        ));
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(OutboxError::Other(format!(
            "Invalid SQLite outbox table name '{name}'"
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

/// Durable SQLite implementation of [`OutboxStore`] supporting transactional claim leases,
/// acknowledgements, and delayed retries.
pub struct SqliteOutboxStore {
    conn: Mutex<Connection>,
    table: String,
}

impl SqliteOutboxStore {
    pub fn open(path: impl AsRef<Path>, table: &str) -> Result<Self, OutboxError> {
        validate_table_name(table)?;
        if let Some(parent) = path.as_ref().parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| {
                OutboxError::Other(format!("Failed to create SQLite directory: {e}"))
            })?;
        }
        let conn = Connection::open(path)
            .map_err(|e| OutboxError::Other(format!("Failed to open SQLite outbox: {e}")))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(|e| OutboxError::Other(format!("Failed to configure SQLite WAL: {e}")))?;
        Self::init(conn, table)
    }

    pub fn in_memory(table: &str) -> Result<Self, OutboxError> {
        validate_table_name(table)?;
        let conn = Connection::open_in_memory()
            .map_err(|e| OutboxError::Other(format!("Failed to open in-memory outbox: {e}")))?;
        Self::init(conn, table)
    }

    fn init(conn: Connection, table: &str) -> Result<Self, OutboxError> {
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
            .map_err(|e| OutboxError::Other(format!("Failed to initialize outbox schema: {e}")))?;
        Ok(Self {
            conn: Mutex::new(conn),
            table: table.to_string(),
        })
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, OutboxError> {
        self.conn
            .lock()
            .map_err(|_| OutboxError::Other("SQLite outbox lock poisoned".into()))
    }
}

impl OutboxStore for SqliteOutboxStore {
    fn append(&self, event: Value) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        Box::pin(async move {
            let tenant_id = event
                .get("tenant_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    OutboxError::Other("outbox event missing string 'tenant_id'".into())
                })?
                .to_string();
            let event_id = event
                .get("event_id")
                .and_then(Value::as_str)
                .ok_or_else(|| OutboxError::Other("outbox event missing string 'event_id'".into()))?
                .to_string();
            let payload = serde_json::to_string(&event).map_err(|e| {
                OutboxError::Other(format!("Failed to serialize outbox event: {e}"))
            })?;
            let now = now_ms();

            let conn = self.lock_conn()?;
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
            let lease_until = now.saturating_add(lease_ms.min(i64::MAX as u64) as i64);

            let mut conn = self.lock_conn()?;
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
                    .query_map(params![now, limit as i64], |row| {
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
            let conn = self.lock_conn()?;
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
            let available_at = now_ms().saturating_add(delay_ms.min(i64::MAX as u64) as i64);
            let conn = self.lock_conn()?;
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
            let conn = self.lock_conn()?;
            let sql = format!(
                "UPDATE {}
                 SET status = 'dead_letter', lease_token = NULL, lease_until_ms = NULL
                 WHERE tenant_id = ?1 AND event_id = ?2 AND lease_token = ?3 AND status = 'claimed'",
                self.table
            );
            let rows = conn
                .execute(&sql, params![tenant_id, event_id, token])
                .map_err(|e| {
                    OutboxError::Other(format!("SQLite dead_letter update failed: {e}"))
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
    use serde_json::json;

    #[tokio::test]
    async fn sqlite_outbox_append_claim_retry_and_ack() {
        let store = SqliteOutboxStore::in_memory("clrinf_outbox").unwrap();
        let ev = json!({
            "tenant_id": "tenant-1",
            "event_id": "evt-1",
            "type": "WidgetCreated"
        });
        store.append(ev.clone()).await.unwrap();
        assert!(matches!(
            store.append(ev).await,
            Err(OutboxError::Duplicate(_))
        ));

        let batch = store.claim(10, 5_000).await.unwrap();
        assert_eq!(batch.len(), 1);
        let token = batch[0].token.clone();

        store.retry("tenant-1", "evt-1", &token, 0).await.unwrap();
        let batch2 = store.claim(10, 5_000).await.unwrap();
        assert_eq!(batch2.len(), 1);
        store
            .acknowledge("tenant-1", "evt-1", &batch2[0].token)
            .await
            .unwrap();
        assert!(store.claim(10, 5_000).await.unwrap().is_empty());

        let ev2 = json!({
            "tenant_id": "tenant-1",
            "event_id": "evt-2",
            "type": "WidgetFailed"
        });
        store.append(ev2).await.unwrap();
        let batch3 = store.claim(10, 5_000).await.unwrap();
        assert_eq!(batch3.len(), 1);
        store
            .dead_letter("tenant-1", "evt-2", &batch3[0].token, "permanent")
            .await
            .unwrap();
        assert!(store.claim(10, 5_000).await.unwrap().is_empty());
    }
}
