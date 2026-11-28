# clrinf-parsql

Official `parsql` persistence companion crate for the `clrinf` Rust ecosystem.

## What it provides

- **Error mapping (`ParsqlResultExt`, `ParsqlErrorMapper`, `parsql_to_app_error`, `parsql_to_app_error_detailed`, `parsql_to_crud_error`)** — logs raw DB internals server-side via `tracing::error!` and maps `parsql_core::error::ParsqlError` variants into safe, client-ready `clrinf_adapters::AppError` (with fluent domain message/code overrides via `.map_parsql_err()`) and `clrinf_core::crud::CrudError`.
- **SQLite integration (`feature = "sqlite"`, powered by `parsql-sqlite/tokio`)**
  - `ParsqlSqliteOutboxStore`, `ParsqlSqliteIdempotencyStore`, `ParsqlSqliteCrudStore<T>`, and `ParsqlSqliteReplayGuard`: accept both `from_conn(Arc<Mutex<Connection>>, ...)` and non-blocking `from_async_pool(AsyncSqlitePool, ...)`, plus `append_in_tx(&tx, ...)`.
  - `SqliteUnitOfWork` / `run_sqlite_uow`: `RequestContext`-stamped transactional Unit of Work with automatic outbox publishing.
  - `AsyncSqliteProbe`: `HealthProbe` for `AsyncSqlitePool`.
- **PostgreSQL integration (`feature = "postgres"`, powered by `parsql-deadpool-postgres`)**
  - `ParsqlPostgresOutboxStore` (`FOR UPDATE SKIP LOCKED` + `append_in_tx`), `ParsqlPostgresIdempotencyStore`, `ParsqlPostgresCrudStore<T>`, `ParsqlPostgresReplayGuard`, `PgUnitOfWork`, and `PgPoolProbe`.
- **ScramDB integration (`feature = "scramdb"` / `"scramdb-tls"`, powered by `parsql-scramdb`)**
  - `ParsqlScramDbOutboxStore`, `ParsqlScramDbIdempotencyStore`, `ParsqlScramDbCrudStore<T>`, `ParsqlScramDbReplayGuard`, `PgUnitOfWork` (shared PostgreSQL tx wrapper), and `ScramDbProbe` with `from_config`, `from_url` (`scramdb://`), and branch-scoped `ScramDbConfig`.
- **Auth Revocation Bridge (`ScopedRevocationChecker`)** — adapts any `ReplayGuard` into `clrinf_core::auth::RevocationChecker` for stateful JWT/token revocation checks in `AuthConfig` / `TypedAuthConfig`.

## Usage

```toml
[dependencies]
clrinf-core = { version = "0.1.3", registry = "local" }
clrinf-adapters = { version = "0.1.3", registry = "local", features = ["sqlite", "postgres"] }
clrinf-parsql = { version = "0.1.3", registry = "local", features = ["sqlite", "postgres", "scramdb"] }
parsql = { version = "0.6.0", registry = "local", features = ["sqlite", "scramdb-pool"] }
```

> `clrinf-adapters` and `clrinf-parsql` both target `rusqlite 0.37`, so enabling `sqlite` on both in the same dependency graph resolves cleanly to a single `libsqlite3-sys` crate.

## Verified Database Versions

Integration suites (`tests/live_pg_scramdb.rs` and `clrinf-adapters/tests/postgres_live.rs`) are verified against:

- **PostgreSQL:** `PostgreSQL 19.0` (`postgres:latest`, digest `sha256:4ea94de574c17f0372722806c949757050fbb1cd7648410fe45d6bba275cc00e`, also verified on `postgres:16-alpine`)
- **ScramDB:** `PostgreSQL 18.6 (ScramDB 1.0.0)` (`scramdb/scramdb:latest`, digest `sha256:6a38aa5af3ddf8bdb30c36cdc51f37d0eee84aeaa674169ddf54e9b04800bb59`)
- **SQLite:** Bundled SQLite via `rusqlite 0.37` (`clrinf-adapters/sqlite` + `clrinf-parsql/sqlite` + `parsql-sqlite 0.6.0`)
