//! Configurable table and column mapping for SQL idempotency stores.

use std::collections::BTreeSet;

#[cfg(any(feature = "postgres", feature = "sqlite"))]
use clrinf_core::idempotency::{IdempotencyClaim, IdempotencyKey, IdempotencyResult};
use clrinf_core::idempotency::IdempotencyError;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "postgres", feature = "sqlite"))]
use serde_json::Value;

use crate::outbox_schema::validate_sql_identifier_named;
#[cfg(any(feature = "postgres", feature = "sqlite", test))]
use crate::outbox_schema::SqlDialectStyle;

/// Configurable table and column layout for `clrinf-parsql` idempotency stores.
///
/// Use [`IdempotencySchema::default_for`] to match the standard `clrinf` schema
/// (`tenant_id`, `operation`, `idempotency_key`, `status`, `owner_token`, `result_json`,
/// `expires_at_ms`, `updated_at_ms`), and chain `.without_tenant_column()`,
/// `.without_operation_column()`, `.without_updated_at_ms_column()`, or `.with_*_column(...)`
/// to adapt existing brownfield tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotencySchema {
    pub table: String,
    pub tenant_column: Option<String>,
    pub operation_column: Option<String>,
    pub key_column: String,
    pub status_column: String,
    pub owner_token_column: String,
    pub result_column: String,
    pub expires_at_ms_column: String,
    pub updated_at_ms_column: Option<String>,
}

impl Default for IdempotencySchema {
    fn default() -> Self {
        Self::default_for("clrinf_idempotency")
    }
}

impl IdempotencySchema {
    /// Creates an [`IdempotencySchema`] using the default `clrinf` column names on `table`.
    #[must_use]
    pub fn default_for(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            tenant_column: Some("tenant_id".to_string()),
            operation_column: Some("operation".to_string()),
            key_column: "idempotency_key".to_string(),
            status_column: "status".to_string(),
            owner_token_column: "owner_token".to_string(),
            result_column: "result_json".to_string(),
            expires_at_ms_column: "expires_at_ms".to_string(),
            updated_at_ms_column: Some("updated_at_ms".to_string()),
        }
    }

    /// Disables the tenant partition column for single-tenant or pre-existing schemas.
    #[must_use]
    pub fn without_tenant_column(mut self) -> Self {
        self.tenant_column = None;
        self
    }

    /// Sets the tenant partition column name.
    #[must_use]
    pub fn with_tenant_column(mut self, col: impl Into<String>) -> Self {
        self.tenant_column = Some(col.into());
        self
    }

    /// Disables the operation discriminator column for schemas keyed without an operation column.
    #[must_use]
    pub fn without_operation_column(mut self) -> Self {
        self.operation_column = None;
        self
    }

    /// Sets the operation discriminator column name.
    #[must_use]
    pub fn with_operation_column(mut self, col: impl Into<String>) -> Self {
        self.operation_column = Some(col.into());
        self
    }

    /// Sets the idempotency key column name.
    #[must_use]
    pub fn with_key_column(mut self, col: impl Into<String>) -> Self {
        self.key_column = col.into();
        self
    }

    /// Sets the state/status column name.
    #[must_use]
    pub fn with_status_column(mut self, col: impl Into<String>) -> Self {
        self.status_column = col.into();
        self
    }

    /// Sets the claim owner token column name.
    #[must_use]
    pub fn with_owner_token_column(mut self, col: impl Into<String>) -> Self {
        self.owner_token_column = col.into();
        self
    }

    /// Sets the cached serialized JSON response column name.
    #[must_use]
    pub fn with_result_column(mut self, col: impl Into<String>) -> Self {
        self.result_column = col.into();
        self
    }

    /// Sets the expiration timestamp column name (epoch ms).
    #[must_use]
    pub fn with_expires_at_ms_column(mut self, col: impl Into<String>) -> Self {
        self.expires_at_ms_column = col.into();
        self
    }

    /// Disables the last-updated timestamp column for schemas without an `updated_at_ms` column.
    #[must_use]
    pub fn without_updated_at_ms_column(mut self) -> Self {
        self.updated_at_ms_column = None;
        self
    }

    /// Sets the last-updated timestamp column name (epoch ms).
    #[must_use]
    pub fn with_updated_at_ms_column(mut self, col: impl Into<String>) -> Self {
        self.updated_at_ms_column = Some(col.into());
        self
    }

    /// Validates table and column identifiers and ensures active column names are distinct.
    pub fn validate(&self) -> Result<(), IdempotencyError> {
        parsql_core::dialect::validate_identifier(&self.table)
            .map_err(|e| IdempotencyError::Other(e.to_string()))?;
        let mut seen = BTreeSet::new();
        let mut check_col = |kind: &str, col: &str| -> Result<(), IdempotencyError> {
            validate_sql_identifier_named(col, "idempotency", kind)
                .map_err(IdempotencyError::Other)?;
            if !seen.insert(col.to_string()) {
                return Err(IdempotencyError::Other(format!(
                    "Duplicate idempotency column name '{col}'"
                )));
            }
            Ok(())
        };

        if let Some(ref tenant) = self.tenant_column {
            check_col("tenant column", tenant)?;
        }
        if let Some(ref op) = self.operation_column {
            check_col("operation column", op)?;
        }
        for (kind, col) in [
            ("key column", self.key_column.as_str()),
            ("status column", self.status_column.as_str()),
            ("owner_token column", self.owner_token_column.as_str()),
            ("result column", self.result_column.as_str()),
            ("expires_at_ms column", self.expires_at_ms_column.as_str()),
        ] {
            check_col(kind, col)?;
        }
        if let Some(ref upd) = self.updated_at_ms_column {
            check_col("updated_at_ms column", upd)?;
        }
        Ok(())
    }
}

#[cfg(any(feature = "postgres", feature = "sqlite", test))]
#[cfg_attr(not(any(feature = "postgres", feature = "sqlite")), allow(dead_code))]
impl IdempotencySchema {
    fn pk_columns(&self) -> String {
        let mut cols = Vec::with_capacity(3);
        if let Some(ref tenant) = self.tenant_column {
            cols.push(tenant.as_str());
        }
        if let Some(ref op) = self.operation_column {
            cols.push(op.as_str());
        }
        cols.push(self.key_column.as_str());
        cols.join(", ")
    }

    fn key_where(&self, style: SqlDialectStyle, start_idx: usize) -> (String, usize) {
        let mut idx = start_idx;
        let mut parts = Vec::with_capacity(3);
        if let Some(ref tenant) = self.tenant_column {
            parts.push(format!("{tenant} = {}", style.ph(idx)));
            idx += 1;
        }
        if let Some(ref op) = self.operation_column {
            parts.push(format!("{op} = {}", style.ph(idx)));
            idx += 1;
        }
        parts.push(format!("{} = {}", self.key_column, style.ph(idx)));
        idx += 1;
        (parts.join(" AND "), idx)
    }

    pub(crate) fn ddl_sql(&self, style: SqlDialectStyle) -> String {
        let int_ty = match style {
            SqlDialectStyle::Postgres => "BIGINT",
            SqlDialectStyle::Sqlite => "INTEGER",
        };
        let mut defs = Vec::with_capacity(9);
        if let Some(ref tenant) = self.tenant_column {
            defs.push(format!("{tenant} TEXT NOT NULL"));
        }
        if let Some(ref op) = self.operation_column {
            defs.push(format!("{op} TEXT NOT NULL"));
        }
        defs.push(format!("{} TEXT NOT NULL", self.key_column));
        defs.push(format!("{} TEXT NOT NULL", self.status_column));
        defs.push(format!("{} TEXT", self.owner_token_column));
        defs.push(format!("{} TEXT", self.result_column));
        defs.push(format!("{} {int_ty}", self.expires_at_ms_column));
        if let Some(ref upd) = self.updated_at_ms_column {
            defs.push(format!("{upd} {int_ty} NOT NULL"));
        }
        defs.push(format!("PRIMARY KEY ({})", self.pk_columns()));
        let idx_table = self.table.replace('.', "_");
        format!(
            "CREATE TABLE IF NOT EXISTS {table} (\n    {cols}\n);\nCREATE INDEX IF NOT EXISTS idx_{idx_table}_expires\n    ON {table}({expires});",
            table = self.table,
            cols = defs.join(",\n    "),
            expires = self.expires_at_ms_column,
        )
    }

    pub(crate) fn purge_expired_sql(&self, style: SqlDialectStyle) -> String {
        let p1 = style.ph(1);
        format!(
            "DELETE FROM {table} WHERE {expires} IS NOT NULL AND {expires} <= {p1}",
            table = self.table,
            expires = self.expires_at_ms_column,
        )
    }

    pub(crate) fn cleanup_one_expired_sql(&self, style: SqlDialectStyle) -> String {
        let (where_key, next_idx) = self.key_where(style, 1);
        let now_ph = style.ph(next_idx);
        format!(
            "DELETE FROM {table}
             WHERE {where_key}
               AND {expires} IS NOT NULL AND {expires} <= {now_ph}",
            table = self.table,
            expires = self.expires_at_ms_column,
        )
    }

    pub(crate) fn select_status_sql(&self, style: SqlDialectStyle, for_update: bool) -> String {
        let (where_key, _) = self.key_where(style, 1);
        let lock = if for_update { "\n             FOR UPDATE" } else { "" };
        format!(
            "SELECT {status}, {result} FROM {table}
             WHERE {where_key}{lock}",
            status = self.status_column,
            result = self.result_column,
            table = self.table,
        )
    }

    pub(crate) fn insert_in_flight_sql(
        &self,
        style: SqlDialectStyle,
        on_conflict_do_nothing: bool,
    ) -> String {
        let mut cols = Vec::with_capacity(8);
        let mut vals = Vec::with_capacity(8);
        let mut idx = 1usize;

        if let Some(ref tenant) = self.tenant_column {
            cols.push(tenant.as_str());
            vals.push(style.ph(idx));
            idx += 1;
        }
        if let Some(ref op) = self.operation_column {
            cols.push(op.as_str());
            vals.push(style.ph(idx));
            idx += 1;
        }
        cols.push(self.key_column.as_str());
        vals.push(style.ph(idx));
        idx += 1;

        cols.push(self.status_column.as_str());
        vals.push("'in_flight'".to_string());

        cols.push(self.owner_token_column.as_str());
        vals.push(style.ph(idx));
        idx += 1;

        cols.push(self.expires_at_ms_column.as_str());
        vals.push(style.ph(idx));
        idx += 1;

        if let Some(ref upd) = self.updated_at_ms_column {
            cols.push(upd.as_str());
            vals.push(style.ph(idx));
        }

        let conflict = if on_conflict_do_nothing {
            format!("\n             ON CONFLICT ({}) DO NOTHING", self.pk_columns())
        } else {
            String::new()
        };

        format!(
            "INSERT INTO {table} ({cols})
             VALUES ({vals}){conflict}",
            table = self.table,
            cols = cols.join(", "),
            vals = vals.join(", "),
        )
    }

    pub(crate) fn complete_sql(&self, style: SqlDialectStyle) -> String {
        let (where_key, next_idx) = self.key_where(style, 1);
        let result_ph = style.ph(next_idx);
        let expires_ph = style.ph(next_idx + 1);
        let (upd_set, token_idx) = match &self.updated_at_ms_column {
            Some(upd) => (format!(", {upd} = {}", style.ph(next_idx + 2)), next_idx + 3),
            None => (String::new(), next_idx + 2),
        };
        let token_ph = style.ph(token_idx);
        format!(
            "UPDATE {table}
             SET {status} = 'completed', {result} = {result_ph}, {expires} = {expires_ph}{upd_set}
             WHERE {where_key}
               AND {status} = 'in_flight' AND {owner_token} = {token_ph}",
            table = self.table,
            status = self.status_column,
            result = self.result_column,
            expires = self.expires_at_ms_column,
            owner_token = self.owner_token_column,
        )
    }

    pub(crate) fn release_sql(&self, style: SqlDialectStyle) -> String {
        let (where_key, next_idx) = self.key_where(style, 1);
        let token_ph = style.ph(next_idx);
        format!(
            "DELETE FROM {table}
             WHERE {where_key}
               AND {status} = 'in_flight' AND {owner_token} = {token_ph}",
            table = self.table,
            status = self.status_column,
            owner_token = self.owner_token_column,
        )
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn push_pg_key_params<'a>(
        &self,
        key: &'a IdempotencyKey,
        out: &mut Vec<&'a (dyn tokio_postgres::types::ToSql + Sync)>,
    ) {
        if self.tenant_column.is_some() {
            out.push(&key.tenant_id);
        }
        if self.operation_column.is_some() {
            out.push(&key.operation);
        }
        out.push(&key.key);
    }

    #[cfg(feature = "sqlite")]
    pub(crate) fn push_sqlite_key_params<'a>(
        &self,
        key: &'a IdempotencyKey,
        out: &mut Vec<&'a dyn rusqlite::ToSql>,
    ) {
        if self.tenant_column.is_some() {
            out.push(&key.tenant_id);
        }
        if self.operation_column.is_some() {
            out.push(&key.operation);
        }
        out.push(&key.key);
    }
}

#[cfg(any(feature = "postgres", feature = "sqlite"))]
pub(crate) fn decode_claim_row(
    status: &str,
    result_json: Option<String>,
) -> IdempotencyResult<IdempotencyClaim> {
    match (status, result_json) {
        ("completed", Some(raw)) => {
            let result: Value = serde_json::from_str(&raw).map_err(|e| {
                IdempotencyError::Other(format!("Failed to decode cached result: {e}"))
            })?;
            Ok(IdempotencyClaim::Completed { result })
        }
        _ => Ok(IdempotencyClaim::Busy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_schema_validates_and_matches_standard_columns() {
        let schema = IdempotencySchema::default_for("clrinf_idem");
        schema.validate().unwrap();

        let pg_ddl = schema.ddl_sql(SqlDialectStyle::Postgres);
        assert!(pg_ddl.contains("tenant_id TEXT NOT NULL"));
        assert!(pg_ddl.contains("operation TEXT NOT NULL"));
        assert!(pg_ddl.contains("idempotency_key TEXT NOT NULL"));
        assert!(pg_ddl.contains("PRIMARY KEY (tenant_id, operation, idempotency_key)"));
        assert!(pg_ddl.contains("expires_at_ms BIGINT"));
        assert!(pg_ddl.contains("updated_at_ms BIGINT NOT NULL"));

        let sqlite_insert = schema.insert_in_flight_sql(SqlDialectStyle::Sqlite, false);
        assert!(sqlite_insert.contains("VALUES (?1, ?2, ?3, 'in_flight', ?4, ?5, ?6)"));

        let scram_insert = schema.insert_in_flight_sql(SqlDialectStyle::Postgres, true);
        assert!(scram_insert.contains("ON CONFLICT (tenant_id, operation, idempotency_key) DO NOTHING"));
    }

    #[test]
    fn schema_validation_rejects_bad_identifiers_and_duplicate_columns() {
        assert!(IdempotencySchema::default_for("").validate().is_err());
        assert!(IdempotencySchema::default_for("bad;table").validate().is_err());
        assert!(IdempotencySchema::default_for("good_table")
            .with_key_column("1bad")
            .validate()
            .is_err());
        assert!(IdempotencySchema::default_for("good_table")
            .with_key_column("status")
            .validate()
            .is_err());
        assert!(IdempotencySchema::default_for("good_table")
            .with_tenant_column("result_json")
            .validate()
            .is_err());
    }
}
