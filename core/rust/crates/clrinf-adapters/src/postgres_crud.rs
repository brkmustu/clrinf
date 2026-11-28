use async_trait::async_trait;
use clrinf_core::crud::{CrudEntity, CrudError, CrudQuery, CrudStore, PagedResult};
use deadpool_postgres::Pool;
use std::marker::PhantomData;

/// Durable PostgreSQL implementation of [`CrudStore`] partitioned strictly by `tenant_id`.
pub struct PostgresCrudStore<T: CrudEntity> {
    pool: Pool,
    table: String,
    _marker: PhantomData<T>,
}

fn validate_table_name(name: &str) -> Result<(), CrudError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(CrudError::Validation(
            "PostgreSQL table name cannot be empty".into(),
        ));
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(CrudError::Validation(format!(
            "Invalid PostgreSQL table name '{name}'; expected [a-zA-Z_][a-zA-Z0-9_]*"
        )));
    }
    Ok(())
}

fn is_pg_unique_violation(err: &tokio_postgres::Error) -> bool {
    err.as_db_error()
        .map(|db| db.code().code() == "23505")
        .unwrap_or(false)
}

impl<T: CrudEntity> PostgresCrudStore<T> {
    pub fn new(pool: Pool, table: impl Into<String>) -> Result<Self, CrudError> {
        let table = table.into();
        validate_table_name(&table)?;
        Ok(Self {
            pool,
            table,
            _marker: PhantomData,
        })
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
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
            .map_err(|e| CrudError::Storage(format!("Failed to initialize table schema: {e}")))
    }
}

#[async_trait]
impl<T: CrudEntity> CrudStore<T> for PostgresCrudStore<T> {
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
    use deadpool_postgres::{Manager, ManagerConfig, RecyclingMethod};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Item {
        id: String,
        tenant_id: String,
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
    fn postgres_crud_store_validates_table_names() {
        let pool = offline_pool();
        assert!(PostgresCrudStore::<Item>::new(pool.clone(), "").is_err());
        assert!(PostgresCrudStore::<Item>::new(pool.clone(), "widgets; DROP TABLE").is_err());
        assert!(PostgresCrudStore::<Item>::new(pool, "widgets_v2").is_ok());
    }
}
