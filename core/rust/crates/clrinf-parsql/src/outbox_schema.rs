//! Configurable table and column mapping for SQL outbox stores.

use std::collections::BTreeSet;

#[cfg(any(feature = "postgres", feature = "sqlite"))]
use clrinf_core::outbox::OutboxError;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "postgres", feature = "sqlite"))]
use serde_json::Value;

/// Placeholder style for generated SQL statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(feature = "postgres", feature = "sqlite", test))]
#[cfg_attr(not(feature = "postgres"), allow(dead_code))]
pub(crate) enum SqlDialectStyle {
    /// PostgreSQL / ScramDB (`$1`, `$2`, ...).
    Postgres,
    /// SQLite (`?1`, `?2`, ...).
    Sqlite,
}

#[cfg(any(feature = "postgres", feature = "sqlite", test))]
#[cfg_attr(not(any(feature = "postgres", feature = "sqlite")), allow(dead_code))]
impl SqlDialectStyle {
    const fn placeholder(self, idx: usize) -> (&'static str, usize) {
        match self {
            Self::Postgres => ("$", idx),
            Self::Sqlite => ("?", idx),
        }
    }

    pub(crate) fn ph(self, idx: usize) -> String {
        let (prefix, n) = self.placeholder(idx);
        format!("{prefix}{n}")
    }
}

/// Validates a plain SQL identifier (`[A-Za-z_][A-Za-z0-9_]*`, max 63 chars) with a domain label.
pub(crate) fn validate_sql_identifier_named(
    ident: &str,
    domain: &str,
    kind: &str,
) -> Result<(), String> {
    if ident.is_empty() || ident.len() > 63 {
        return Err(format!("Invalid {domain} {kind} name '{ident}'"));
    }
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return Err(format!("Empty {domain} {kind} name"));
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(format!("Invalid {domain} {kind} name '{ident}'"));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!("Invalid {domain} {kind} name '{ident}'"));
    }
    Ok(())
}

/// Validates a plain SQL identifier (`[A-Za-z_][A-Za-z0-9_]*`, max 63 chars).
pub(crate) fn validate_sql_identifier(ident: &str, kind: &str) -> Result<(), String> {
    validate_sql_identifier_named(ident, "outbox", kind)
}

/// Extracted JSON fields prepared for an outbox `INSERT`.
#[cfg(any(feature = "postgres", feature = "sqlite"))]
pub(crate) struct ExtractedOutboxEvent {
    pub tenant_id: Option<String>,
    pub event_id: String,
    pub payload: String,
}

/// Configurable table and column layout for `clrinf-parsql` outbox stores.
///
/// Use [`OutboxSchema::default_for`] to match the standard `clrinf` schema
/// (`tenant_id`, `event_id`, `payload`, `status`, `lease_token`,
/// `lease_until_ms`, `available_at_ms`, `attempts`, `created_at_ms`), and chain
/// `.without_tenant_column()` or `.with_*_column(...)` to adapt existing tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxSchema {
    pub table: String,
    pub tenant_column: Option<String>,
    pub event_id_column: String,
    pub payload_column: String,
    pub status_column: String,
    pub lease_token_column: String,
    pub lease_until_ms_column: String,
    pub available_at_ms_column: String,
    pub attempts_column: String,
    pub created_at_ms_column: String,
}

impl Default for OutboxSchema {
    fn default() -> Self {
        Self::default_for("clrinf_outbox")
    }
}

impl OutboxSchema {
    /// Creates an [`OutboxSchema`] using the default `clrinf` column names on `table`.
    #[must_use]
    pub fn default_for(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            tenant_column: Some("tenant_id".to_string()),
            event_id_column: "event_id".to_string(),
            payload_column: "payload".to_string(),
            status_column: "status".to_string(),
            lease_token_column: "lease_token".to_string(),
            lease_until_ms_column: "lease_until_ms".to_string(),
            available_at_ms_column: "available_at_ms".to_string(),
            attempts_column: "attempts".to_string(),
            created_at_ms_column: "created_at_ms".to_string(),
        }
    }

    /// Disables the tenant partition column for single-tenant or pre-existing schemas
    /// keyed solely by `event_id_column`.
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

    /// Sets the unique event identifier column name.
    #[must_use]
    pub fn with_event_id_column(mut self, col: impl Into<String>) -> Self {
        self.event_id_column = col.into();
        self
    }

    /// Sets the serialized JSON payload column name.
    #[must_use]
    pub fn with_payload_column(mut self, col: impl Into<String>) -> Self {
        self.payload_column = col.into();
        self
    }

    /// Sets the delivery status column name.
    #[must_use]
    pub fn with_status_column(mut self, col: impl Into<String>) -> Self {
        self.status_column = col.into();
        self
    }

    /// Sets the lease token column name.
    #[must_use]
    pub fn with_lease_token_column(mut self, col: impl Into<String>) -> Self {
        self.lease_token_column = col.into();
        self
    }

    /// Sets the lease expiration timestamp column name (epoch ms).
    #[must_use]
    pub fn with_lease_until_ms_column(mut self, col: impl Into<String>) -> Self {
        self.lease_until_ms_column = col.into();
        self
    }

    /// Sets the next-available timestamp column name (epoch ms).
    #[must_use]
    pub fn with_available_at_ms_column(mut self, col: impl Into<String>) -> Self {
        self.available_at_ms_column = col.into();
        self
    }

    /// Sets the attempt counter column name.
    #[must_use]
    pub fn with_attempts_column(mut self, col: impl Into<String>) -> Self {
        self.attempts_column = col.into();
        self
    }

    /// Sets the creation timestamp column name (epoch ms).
    #[must_use]
    pub fn with_created_at_ms_column(mut self, col: impl Into<String>) -> Self {
        self.created_at_ms_column = col.into();
        self
    }

    /// Validates table and column identifiers and ensures column names are distinct.
    pub fn validate(&self) -> Result<(), String> {
        parsql_core::dialect::validate_identifier(&self.table).map_err(|e| e.to_string())?;
        let mut seen = BTreeSet::new();
        let required = [
            ("event_id", self.event_id_column.as_str()),
            ("payload", self.payload_column.as_str()),
            ("status", self.status_column.as_str()),
            ("lease_token", self.lease_token_column.as_str()),
            ("lease_until_ms", self.lease_until_ms_column.as_str()),
            ("available_at_ms", self.available_at_ms_column.as_str()),
            ("attempts", self.attempts_column.as_str()),
            ("created_at_ms", self.created_at_ms_column.as_str()),
        ];
        if let Some(ref tenant) = self.tenant_column {
            validate_sql_identifier(tenant, "tenant column")?;
            seen.insert(tenant.as_str());
        }
        for (kind, col) in required {
            validate_sql_identifier(col, kind)?;
            if !seen.insert(col) {
                return Err(format!("Duplicate outbox column name '{col}'"));
            }
        }
        Ok(())
    }

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    pub(crate) fn extract_event_fields(
        &self,
        event: &Value,
    ) -> Result<ExtractedOutboxEvent, OutboxError> {
        let tenant_id = match &self.tenant_column {
            Some(col) => {
                let raw = event
                    .get(col)
                    .or_else(|| event.get("tenant_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        OutboxError::Other(format!("outbox event missing string '{col}'"))
                    })?;
                Some(raw.to_string())
            }
            None => None,
        };
        let event_id = event
            .get(&self.event_id_column)
            .or_else(|| event.get("event_id"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OutboxError::Other(format!(
                    "outbox event missing string '{}'",
                    self.event_id_column
                ))
            })?
            .to_string();
        let payload = serde_json::to_string(event)
            .map_err(|e| OutboxError::Other(format!("Failed to serialize outbox event: {e}")))?;
        Ok(ExtractedOutboxEvent {
            tenant_id,
            event_id,
            payload,
        })
    }
}

#[cfg(any(feature = "postgres", feature = "sqlite"))]
impl OutboxSchema {
    pub(crate) fn ddl_sql(&self, style: SqlDialectStyle) -> String {
        let int_ty = match style {
            SqlDialectStyle::Postgres => "BIGINT",
            SqlDialectStyle::Sqlite => "INTEGER",
        };
        let (tenant_def, pk_cols) = match &self.tenant_column {
            Some(t) => (format!("{t} TEXT NOT NULL,\n            "), format!("{t}, {}", self.event_id_column)),
            None => (String::new(), self.event_id_column.clone()),
        };
        let idx_table = self.table.replace('.', "_");
        format!(
            "CREATE TABLE IF NOT EXISTS {table} (
            {tenant_def}{event_id} TEXT NOT NULL,
            {payload} TEXT NOT NULL,
            {status} TEXT NOT NULL DEFAULT 'pending',
            {lease_token} TEXT,
            {lease_until} {int_ty},
            {available_at} {int_ty} NOT NULL,
            {attempts} INTEGER NOT NULL DEFAULT 0,
            {created_at} {int_ty} NOT NULL,
            PRIMARY KEY ({pk_cols})
        );
        CREATE INDEX IF NOT EXISTS idx_{idx_table}_claim
            ON {table}({status}, {available_at}, {lease_until});",
            table = self.table,
            tenant_def = tenant_def,
            event_id = self.event_id_column,
            payload = self.payload_column,
            status = self.status_column,
            lease_token = self.lease_token_column,
            lease_until = self.lease_until_ms_column,
            available_at = self.available_at_ms_column,
            attempts = self.attempts_column,
            created_at = self.created_at_ms_column,
            int_ty = int_ty,
            pk_cols = pk_cols,
        )
    }

    pub(crate) fn insert_sql(&self, style: SqlDialectStyle) -> String {
        let (p1, p2, p3, p4) = (style.ph(1), style.ph(2), style.ph(3), style.ph(4));
        if let Some(ref tenant) = self.tenant_column {
            format!(
                "INSERT INTO {table} ({tenant}, {event_id}, {payload}, {status}, {available_at}, {created_at})
                 VALUES ({p1}, {p2}, {p3}, 'pending', {p4}, {p4})",
                table = self.table,
                event_id = self.event_id_column,
                payload = self.payload_column,
                status = self.status_column,
                available_at = self.available_at_ms_column,
                created_at = self.created_at_ms_column,
            )
        } else {
            format!(
                "INSERT INTO {table} ({event_id}, {payload}, {status}, {available_at}, {created_at})
                 VALUES ({p1}, {p2}, 'pending', {p3}, {p3})",
                table = self.table,
                event_id = self.event_id_column,
                payload = self.payload_column,
                status = self.status_column,
                available_at = self.available_at_ms_column,
                created_at = self.created_at_ms_column,
            )
        }
    }

    pub(crate) fn select_claim_candidates_sql(
        &self,
        style: SqlDialectStyle,
        include_payload: bool,
        for_update_skip_locked: bool,
    ) -> String {
        let (p1, p2) = (style.ph(1), style.ph(2));
        let mut cols = Vec::with_capacity(3);
        if let Some(ref tenant) = self.tenant_column {
            cols.push(tenant.as_str());
        }
        cols.push(&self.event_id_column);
        if include_payload {
            cols.push(&self.payload_column);
        }
        let lock_clause = if for_update_skip_locked {
            "\n                 FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        format!(
            "SELECT {cols}
             FROM {table}
             WHERE ({status} = 'pending' AND {available_at} <= {p1})
                OR ({status} = 'claimed' AND {lease_until} IS NOT NULL AND {lease_until} <= {p1})
             ORDER BY {available_at} ASC, {created_at} ASC
             LIMIT {p2}{lock_clause}",
            cols = cols.join(", "),
            table = self.table,
            status = self.status_column,
            available_at = self.available_at_ms_column,
            lease_until = self.lease_until_ms_column,
            created_at = self.created_at_ms_column,
        )
    }

    pub(crate) fn claim_update_sql(&self, style: SqlDialectStyle, guarded_cas: bool) -> String {
        let (p1, p2, p3, p4, p5) = (
            style.ph(1),
            style.ph(2),
            style.ph(3),
            style.ph(4),
            style.ph(5),
        );
        let key_where = match &self.tenant_column {
            Some(tenant) => format!("{tenant} = {p3} AND {} = {p4}", self.event_id_column),
            None => format!("{} = {p3}", self.event_id_column),
        };
        if guarded_cas {
            let now_ph = if self.tenant_column.is_some() { p5 } else { p4 };
            format!(
                "UPDATE {table}
                 SET {status} = 'claimed', {lease_token} = {p1}, {lease_until} = {p2}
                 WHERE {key_where}
                   AND (({status} = 'pending' AND {available_at} <= {now_ph})
                        OR ({status} = 'claimed' AND {lease_until} IS NOT NULL AND {lease_until} <= {now_ph}))
                 RETURNING {payload}",
                table = self.table,
                status = self.status_column,
                lease_token = self.lease_token_column,
                lease_until = self.lease_until_ms_column,
                available_at = self.available_at_ms_column,
                payload = self.payload_column,
            )
        } else {
            format!(
                "UPDATE {table}
                 SET {status} = 'claimed', {lease_token} = {p1}, {lease_until} = {p2}
                 WHERE {key_where}",
                table = self.table,
                status = self.status_column,
                lease_token = self.lease_token_column,
                lease_until = self.lease_until_ms_column,
            )
        }
    }

    fn lease_where_clause(&self, style: SqlDialectStyle) -> String {
        let (p1, p2, p3) = (style.ph(1), style.ph(2), style.ph(3));
        match &self.tenant_column {
            Some(tenant) => format!(
                "{tenant} = {p1} AND {ev} = {p2} AND {tok} = {p3} AND {status} = 'claimed'",
                ev = self.event_id_column,
                tok = self.lease_token_column,
                status = self.status_column,
            ),
            None => format!(
                "{ev} = {p1} AND {tok} = {p2} AND {status} = 'claimed'",
                ev = self.event_id_column,
                tok = self.lease_token_column,
                status = self.status_column,
            ),
        }
    }

    pub(crate) fn ack_sql(&self, style: SqlDialectStyle) -> String {
        let where_clause = self.lease_where_clause(style);
        format!(
            "UPDATE {table} SET {status} = 'acked' WHERE {where_clause}",
            table = self.table,
            status = self.status_column,
        )
    }

    pub(crate) fn dead_letter_sql(&self, style: SqlDialectStyle) -> String {
        let where_clause = self.lease_where_clause(style);
        format!(
            "UPDATE {table}
             SET {status} = 'dead_letter', {tok} = NULL, {lease_until} = NULL
             WHERE {where_clause}",
            table = self.table,
            status = self.status_column,
            tok = self.lease_token_column,
            lease_until = self.lease_until_ms_column,
        )
    }

    pub(crate) fn retry_sql(&self, style: SqlDialectStyle) -> String {
        let (p1, p2, p3, p4) = (style.ph(1), style.ph(2), style.ph(3), style.ph(4));
        let (avail_ph, where_clause) = match &self.tenant_column {
            Some(tenant) => (
                p4,
                format!(
                    "{tenant} = {p1} AND {ev} = {p2} AND {tok} = {p3} AND {status} = 'claimed'",
                    ev = self.event_id_column,
                    tok = self.lease_token_column,
                    status = self.status_column,
                ),
            ),
            None => (
                p3,
                format!(
                    "{ev} = {p1} AND {tok} = {p2} AND {status} = 'claimed'",
                    ev = self.event_id_column,
                    tok = self.lease_token_column,
                    status = self.status_column,
                ),
            ),
        };
        format!(
            "UPDATE {table}
             SET {status} = 'pending', {tok} = NULL, {lease_until} = NULL,
                 {avail} = {avail_ph}, {attempts} = {attempts} + 1
             WHERE {where_clause}",
            table = self.table,
            status = self.status_column,
            tok = self.lease_token_column,
            lease_until = self.lease_until_ms_column,
            avail = self.available_at_ms_column,
            attempts = self.attempts_column,
        )
    }
}
