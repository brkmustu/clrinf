//! Versioned embedded SQL migrations for `clrinf-parsql` persistence tables.
//!
//! These migrations match [`crate::OutboxSchema::default()`] (`clrinf_outbox`),
//! [`crate::IdempotencySchema::default()`] (`clrinf_idempotency`), and
//! [`crate::ReplaySchema::default()`] (`clrinf_replay`), while runtime `ensure_schema`
//! (`CREATE TABLE IF NOT EXISTS`) remains intact for zero-setup quickstarts.

/// A single versioned up/down SQL migration embedded in `clrinf-parsql`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedMigration {
    pub version: i64,
    pub name: &'static str,
    pub up_sql: &'static str,
    pub down_sql: &'static str,
}

/// Target database dialect for [`embedded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationDialect {
    Sqlite,
    Postgres,
    ScramDb,
}

const SQLITE_OUTBOX_UP: &str = "\
CREATE TABLE IF NOT EXISTS clrinf_outbox (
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
CREATE INDEX IF NOT EXISTS idx_clrinf_outbox_claim
    ON clrinf_outbox(status, available_at_ms, lease_until_ms);";

const PG_OUTBOX_UP: &str = "\
CREATE TABLE IF NOT EXISTS clrinf_outbox (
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
CREATE INDEX IF NOT EXISTS idx_clrinf_outbox_claim
    ON clrinf_outbox(status, available_at_ms, lease_until_ms);";

const OUTBOX_DOWN: &str = "\
DROP INDEX IF EXISTS idx_clrinf_outbox_claim;
DROP TABLE IF EXISTS clrinf_outbox;";

const SQLITE_IDEMPOTENCY_UP: &str = "\
CREATE TABLE IF NOT EXISTS clrinf_idempotency (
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
CREATE INDEX IF NOT EXISTS idx_clrinf_idempotency_expires
    ON clrinf_idempotency(expires_at_ms);";

const PG_IDEMPOTENCY_UP: &str = "\
CREATE TABLE IF NOT EXISTS clrinf_idempotency (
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
CREATE INDEX IF NOT EXISTS idx_clrinf_idempotency_expires
    ON clrinf_idempotency(expires_at_ms);";

const IDEMPOTENCY_DOWN: &str = "\
DROP INDEX IF EXISTS idx_clrinf_idempotency_expires;
DROP TABLE IF EXISTS clrinf_idempotency;";

const SQLITE_REPLAY_UP: &str = "\
CREATE TABLE IF NOT EXISTS clrinf_replay (
    scope TEXT NOT NULL,
    entry_key TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (scope, entry_key)
);
CREATE INDEX IF NOT EXISTS idx_clrinf_replay_exp
    ON clrinf_replay(expires_at_ms);";

const PG_REPLAY_UP: &str = "\
CREATE TABLE IF NOT EXISTS clrinf_replay (
    scope TEXT NOT NULL,
    entry_key TEXT NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (scope, entry_key)
);
CREATE INDEX IF NOT EXISTS idx_clrinf_replay_exp
    ON clrinf_replay(expires_at_ms);";

const REPLAY_DOWN: &str = "\
DROP INDEX IF EXISTS idx_clrinf_replay_exp;
DROP TABLE IF EXISTS clrinf_replay;";

/// Returns the ordered list of versioned embedded migrations for `dialect`.
#[must_use]
pub fn embedded(dialect: MigrationDialect) -> Vec<EmbeddedMigration> {
    let (outbox_up, idem_up, replay_up) = match dialect {
        MigrationDialect::Sqlite => (SQLITE_OUTBOX_UP, SQLITE_IDEMPOTENCY_UP, SQLITE_REPLAY_UP),
        MigrationDialect::Postgres | MigrationDialect::ScramDb => {
            (PG_OUTBOX_UP, PG_IDEMPOTENCY_UP, PG_REPLAY_UP)
        }
    };

    vec![
        EmbeddedMigration {
            version: 1,
            name: "create_clrinf_outbox",
            up_sql: outbox_up,
            down_sql: OUTBOX_DOWN,
        },
        EmbeddedMigration {
            version: 2,
            name: "create_clrinf_idempotency",
            up_sql: idem_up,
            down_sql: IDEMPOTENCY_DOWN,
        },
        EmbeddedMigration {
            version: 3,
            name: "create_clrinf_replay",
            up_sql: replay_up,
            down_sql: REPLAY_DOWN,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_migrations_are_strictly_versioned_for_all_dialects() {
        for dialect in [
            MigrationDialect::Sqlite,
            MigrationDialect::Postgres,
            MigrationDialect::ScramDb,
        ] {
            let list = embedded(dialect);
            assert_eq!(list.len(), 3);
            assert_eq!(list[0].version, 1);
            assert_eq!(list[1].version, 2);
            assert_eq!(list[2].version, 3);
            for m in &list {
                assert!(!m.name.is_empty());
                assert!(!m.up_sql.trim().is_empty());
                assert!(!m.down_sql.trim().is_empty());
            }
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_embedded_migrations_up_and_down_are_compatible_with_stores() {
        use crate::{
            IdempotencySchema, OutboxSchema, ParsqlSqliteIdempotencyStore, ParsqlSqliteOutboxStore,
            ParsqlSqliteReplayGuard, ReplaySchema,
        };
        use clrinf_core::{
            idempotency::{IdempotencyClaim, IdempotencyKey, IdempotencyStore},
            outbox::OutboxStore,
            replay::ReplayGuard,
        };
        use parsql_sqlite::Connection;
        use serde_json::json;
        use std::sync::{Arc, Mutex};

        let conn = Connection::open_in_memory().unwrap();
        let migrations = embedded(MigrationDialect::Sqlite);
        for m in &migrations {
            conn.execute_batch(m.up_sql).unwrap();
        }

        let shared = Arc::new(Mutex::new(conn));
        let outbox = ParsqlSqliteOutboxStore::from_conn_with_schema(
            Arc::clone(&shared),
            OutboxSchema::default(),
        )
        .unwrap();
        let idem = ParsqlSqliteIdempotencyStore::from_conn_with_schema(
            Arc::clone(&shared),
            IdempotencySchema::default(),
        )
        .unwrap()
        .with_ttl_ms(60_000);
        let replay = ParsqlSqliteReplayGuard::from_conn_with_schema(
            Arc::clone(&shared),
            ReplaySchema::default(),
        )
        .unwrap();

        // Outbox roundtrip
        outbox
            .append(json!({ "tenant_id": "t1", "event_id": "e1", "type": "Migrated" }))
            .await
            .unwrap();
        let claimed = outbox.claim(5, 5_000).await.unwrap();
        assert_eq!(claimed.len(), 1);
        outbox
            .acknowledge("t1", "e1", &claimed[0].token)
            .await
            .unwrap();

        // Idempotency roundtrip
        let key = IdempotencyKey {
            tenant_id: "t1".into(),
            operation: "POST:/orders".into(),
            key: "k1".into(),
        };
        let IdempotencyClaim::Acquired { token } = idem.claim(&key).await.unwrap() else {
            panic!("expected Acquired");
        };
        idem.complete(&key, &token, json!({ "ok": true }))
            .await
            .unwrap();
        assert!(matches!(
            idem.claim(&key).await.unwrap(),
            IdempotencyClaim::Completed { .. }
        ));

        // Replay roundtrip
        assert!(replay.claim_once("jwt", "jti-1", 60_000).await.unwrap());
        assert!(!replay.claim_once("jwt", "jti-1", 60_000).await.unwrap());
        assert!(replay.is_revoked("jwt", "jti-1").await.unwrap());

        // Reverse down migrations cleanly remove all tables
        {
            let guard = shared.lock().unwrap();
            for m in migrations.iter().rev() {
                guard.execute_batch(m.down_sql).unwrap();
            }
            for table in ["clrinf_outbox", "clrinf_idempotency", "clrinf_replay"] {
                let exists: i64 = guard
                    .query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [table],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(exists, 0, "table {table} should have been dropped");
            }
        }
    }
}
