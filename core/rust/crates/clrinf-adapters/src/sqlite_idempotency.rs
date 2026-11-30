use clrinf_core::idempotency::{
    IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyResult, IdempotencyStore,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn validate_table_name(name: &str) -> Result<(), IdempotencyError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(IdempotencyError::Other(
            "SQLite idempotency table name cannot be empty".into(),
        ));
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(IdempotencyError::Other(format!(
            "Invalid SQLite idempotency table name '{name}'"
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

/// Durable SQLite implementation of [`IdempotencyStore`] with optional TTL expiration.
pub struct SqliteIdempotencyStore {
    conn: Mutex<Connection>,
    table: String,
    ttl_ms: Option<u64>,
}

impl SqliteIdempotencyStore {
    pub fn open(path: impl AsRef<Path>, table: &str) -> Result<Self, IdempotencyError> {
        validate_table_name(table)?;
        if let Some(parent) = path.as_ref().parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| {
                IdempotencyError::Other(format!("Failed to create SQLite directory: {e}"))
            })?;
        }
        let conn = Connection::open(path).map_err(|e| {
            IdempotencyError::Other(format!("Failed to open SQLite idempotency store: {e}"))
        })?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(|e| IdempotencyError::Other(format!("Failed to configure SQLite WAL: {e}")))?;
        Self::init(conn, table, None)
    }

    pub fn in_memory(table: &str) -> Result<Self, IdempotencyError> {
        validate_table_name(table)?;
        let conn = Connection::open_in_memory().map_err(|e| {
            IdempotencyError::Other(format!("Failed to open in-memory idempotency store: {e}"))
        })?;
        Self::init(conn, table, None)
    }

    pub fn with_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = Some(ttl_ms);
        self
    }

    fn init(conn: Connection, table: &str, ttl_ms: Option<u64>) -> Result<Self, IdempotencyError> {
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
        conn.execute_batch(&ddl).map_err(|e| {
            IdempotencyError::Other(format!("Failed to initialize idempotency schema: {e}"))
        })?;
        Ok(Self {
            conn: Mutex::new(conn),
            table: table.to_string(),
            ttl_ms,
        })
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, IdempotencyError> {
        self.conn
            .lock()
            .map_err(|_| IdempotencyError::Other("SQLite idempotency lock poisoned".into()))
    }

    /// Deletes all expired idempotency records and returns the count removed.
    pub fn purge_expired(&self) -> Result<usize, IdempotencyError> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "DELETE FROM {} WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            self.table
        );
        conn.execute(&sql, params![now_ms()])
            .map_err(|e| IdempotencyError::Other(format!("SQLite purge failed: {e}")))
    }
}

impl IdempotencyStore for SqliteIdempotencyStore {
    fn claim(
        &self,
        key: &IdempotencyKey,
    ) -> Pin<Box<dyn Future<Output = IdempotencyResult<IdempotencyClaim>> + Send + '_>> {
        let key = key.clone();
        Box::pin(async move {
            let now = now_ms();
            let expires_at = self
                .ttl_ms
                .map(|ttl| now.saturating_add(ttl.min(i64::MAX as u64) as i64));

            let mut conn = self.lock_conn()?;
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
            .map_err(|e| IdempotencyError::Other(format!("SQLite expiry cleanup failed: {e}")))?;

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
                        IdempotencyError::Other(format!("Failed to decode cached result JSON: {e}"))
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
                    .map_err(|e| {
                        IdempotencyError::Other(format!("SQLite claim insert failed: {e}"))
                    })?;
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
                .map(|ttl| now.saturating_add(ttl.min(i64::MAX as u64) as i64));
            let result_json = serde_json::to_string(&result)
                .map_err(|e| IdempotencyError::Other(format!("Failed to serialize result: {e}")))?;

            let conn = self.lock_conn()?;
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
            let conn = self.lock_conn()?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn sqlite_idempotency_claim_complete_and_release() {
        let store = SqliteIdempotencyStore::in_memory("clrinf_idem")
            .unwrap()
            .with_ttl_ms(60_000);
        let key = IdempotencyKey {
            tenant_id: "tenant-1".into(),
            operation: "upload".into(),
            key: "req-1".into(),
        };

        let IdempotencyClaim::Acquired { token } = store.claim(&key).await.unwrap() else {
            panic!("expected Acquired");
        };
        assert!(matches!(
            store.claim(&key).await.unwrap(),
            IdempotencyClaim::Busy
        ));
        assert!(matches!(
            store.release(&key, "wrong").await,
            Err(IdempotencyError::NotOwned)
        ));

        store
            .complete(&key, &token, json!({ "ok": true }))
            .await
            .unwrap();
        match store.claim(&key).await.unwrap() {
            IdempotencyClaim::Completed { result } => assert_eq!(result["ok"], true),
            other => panic!("expected Completed, got {other:?}"),
        }
    }
}
