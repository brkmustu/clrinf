# clrinf-parsql

Official `parsql` persistence companion crate for the `clrinf` Rust ecosystem.

## What it provides

- **Error mapping (`ParsqlResultExt`, `parsql_to_app_error`, `parsql_to_crud_error`)** — converts `parsql_core::error::ParsqlError` variants (`NotFound`, unique constraint violations, connection pool errors, invalid sort/query errors) directly into `clrinf_adapters::AppError` and `clrinf_core::crud::CrudError`.
- **SQLite integration (`feature = "sqlite"`, powered by `parsql-sqlite`)**
  - `ParsqlSqliteOutboxStore`: `OutboxStore` sharing `Arc<Mutex<parsql_sqlite::Connection>>` plus `append_in_tx(&tx, ...)` so `parsql` domain writes and `clrinf` outbox events commit atomically in the same SQLite transaction.
  - `ParsqlSqliteIdempotencyStore`: `IdempotencyStore` with optional TTL cleanup sharing the same `parsql-sqlite` connection.
  - `ParsqlSqliteCrudStore<T>`: `CrudStore<T>` with tenant isolation and optimistic concurrency (`CrudEntity::version`).
- **PostgreSQL integration (`feature = "postgres"`, powered by `parsql-deadpool-postgres`)**
  - `ParsqlPostgresOutboxStore`: `OutboxStore` using `FOR UPDATE SKIP LOCKED` and `append_in_tx(&tx, ...)`.
  - `ParsqlPostgresIdempotencyStore`: transactional `IdempotencyStore` with optional TTL cleanup.
  - `ParsqlPostgresCrudStore<T>`: `CrudStore<T>` with `tenant_id` partitioning and `FOR UPDATE` optimistic concurrency control.
- **ScramDB integration (`feature = "scramdb"` / `"scramdb-tls"`, powered by `parsql-scramdb`)**
  - `ParsqlScramDbOutboxStore`, `ParsqlScramDbIdempotencyStore`, and `ParsqlScramDbCrudStore<T>` with `from_config`, `from_url` (`scramdb://`), and branch-scoped `ScramDbConfig`.

## Usage

```toml
[dependencies]
clrinf-core = { version = "0.1.3", registry = "local" }
clrinf-adapters = { version = "0.1.3", registry = "local" }
clrinf-parsql = { version = "0.1.3", registry = "local", features = ["sqlite", "postgres", "scramdb"] }
parsql = { version = "0.6.0", registry = "local", features = ["sqlite", "scramdb-pool"] }
```

> Note: Keep `clrinf-adapters` with `default-features = false` when using `clrinf-parsql/sqlite`, because `clrinf-parsql` uses `parsql-sqlite`'s `rusqlite` version directly instead of activating `clrinf-adapters/sqlite`.

## Verified Database Versions

Integration suites (`tests/live_pg_scramdb.rs` and `clrinf-adapters/tests/postgres_live.rs`) are verified against:

- **PostgreSQL:** `PostgreSQL 19.0` (`postgres:latest`, digest `sha256:4ea94de574c17f0372722806c949757050fbb1cd7648410fe45d6bba275cc00e`, also verified on `postgres:16-alpine`)
- **ScramDB:** `PostgreSQL 18.6 (ScramDB 1.0.0)` (`scramdb/scramdb:latest`, digest `sha256:6a38aa5af3ddf8bdb30c36cdc51f37d0eee84aeaa674169ddf54e9b04800bb59`)
- **SQLite:** Bundled SQLite via `rusqlite 0.37` (`clrinf-parsql/sqlite` + `parsql-sqlite 0.6.0`) and `rusqlite 0.32` (`clrinf-adapters/sqlite`)
