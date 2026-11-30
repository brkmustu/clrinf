# Changelog

All notable changes are documented here.
Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

---

## [0.2.4] - 2026-11-29

### Changed
- **Layered `signed-token` Feature (`clrinf-adapters`):**
  - Added the `signed-token` feature (`hmac-auth`, `dep:base64`) and layered `jwt-hs256-rust-crypto` on top of `signed-token` with zero new crate dependencies.

### Added
- **Multi-Tenant Subdomain Allowlist (`clrinf-adapters::security`):**
  - Added `OriginAllowlist::allow_subdomains(bool)` and `OriginAllowlist::is_empty()` supporting scheme-locked subdomain matching while excluding `www.` fallback roots and rejecting path, userinfo, query, fragment, whitespace, and empty subdomain inputs.
- **Zero-Panic `SignedPayloadToken` (`clrinf-adapters::security`):**
  - Added `SignedPayloadToken` under `feature = "signed-token"` with volatile-scrubbed `SecretBytes` storage, `from_secret`, `from_derived_key` (HMAC-SHA256 domain separation), `sign_bytes`, `verify_bytes`, `sign_mac_hex`, and `verify_mac_hex`.
- **Multi-Source Token Extraction Helpers (`clrinf-adapters::security`):**
  - Added always-available `extract_header_token`, `extract_strict_bearer_token`, and `extract_query_param`.

## [0.2.3] - 2026-11-29

### Changed
- **Modern RustCrypto Alignment (`clrinf-adapters`):**
  - Updated optional RustCrypto dependencies to `ed25519-dalek 3.0`, `hmac 0.13`, `sha2 0.11`, and `getrandom 0.4` (`getrandom::fill` + `hmac::KeyInit`), resolving RustCrypto ecosystem splits (`digest 0.11` / `hmac 0.13` / `sha2 0.11`).
  - Added the `hmac-auth` feature (`dep:hmac`, `dep:sha2`) and layered `jwt-hs256-rust-crypto` on top of `hmac-auth`.
- **`parsql 0.6.6` Alignment (`clrinf-parsql`):**
  - Updated `parsql-*` dependencies from `0.6.5` to `0.6.6`.

### Added
- **Brownfield Internal-Service Security Primitives (`clrinf-adapters::security`):**
  - Always available: `normalize_ip`, `normalize_ip_str`, `CidrAllowlist` (supporting IPv4, IPv6, IPv4-mapped IPv6 `::ffff:a.b.c.d` canonicalization, `/0`, `/32`, `/128`, and safe ignoring of invalid rules), `EMPTY_SHA256_HEX`, `is_valid_sha256_hex`, and `constant_time_eq`.
  - Under `feature = "hmac-auth"`: `canonical_signing_string` and `HmacRequestAuth` (with volatile-scrubbed secret storage, configurable clock skew & nonce length, `Clock` injection, `sign_hex`, `verify_hex_at`, and `verify_hex`).
- **Configurable `IdempotencySchema` (`clrinf-parsql`):**
  - Added `IdempotencySchema` (with `default_for`, `without_tenant_column`, `without_operation_column`, `without_updated_at_ms_column`, per-column builders, `validate`, and PostgreSQL/SQLite SQL builders) across `ParsqlPostgresIdempotencyStore`, `ParsqlScramDbIdempotencyStore`, and `ParsqlSqliteIdempotencyStore` (`with_schema`, `from_pool_with_schema`, `from_config_with_schema`, `from_url_with_schema`, `from_conn_with_schema`, `from_async_pool_with_schema`, `in_memory_with_schema`, and `schema()`).

## [0.2.2] - 2026-11-29

### Added
- **Pure-Rust HS256 JWT & Optional Auth Middleware (`clrinf-adapters`):**
  - Added `jwt-hs256-rust-crypto` feature (`hmac 0.12` + `sha2 0.10` + `base64`) and `PureHs256TokenService<C>` implementing `TypedTokenService<C>` with `kid`, `leeway_secs`, `issuer`, `audience`, and constant-time MAC verification.
  - Added `optional_typed_auth_middleware`, `OptionalAuthenticated<C>`, and `OptionalVerifiedSession<C>` extractors for soft/optional authentication routes.
- **Tracing-Only HTTP Context Mode (`clrinf-adapters`):**
  - Added `ContextMode::TracingOnly { default_tenant: String }`, `ContextConfig::tracing_only(...)`, and `with_passthrough_all_errors(...)` so apps can propagate `RequestContext`, `x-request-id`, and `x-correlation-id` without breaking existing error envelopes or tenant rules.
- **Configurable `OutboxSchema` & `parsql 0.6.5` Alignment (`clrinf-parsql`):**
  - Added `OutboxSchema` (with optional `tenant_column` via `.without_tenant_column()` and per-column builders) across `ParsqlPostgresOutboxStore`, `ParsqlScramDbOutboxStore`, and `ParsqlSqliteOutboxStore`.
  - Updated `parsql-*` dependencies to `0.6.5`.
- **Multi-DB `[[parsql]]` Verification (`clrinf-codegen` / `clrinf` CLI):**
  - `clrinf.rules.toml` now accepts both `[parsql]` and an array of named `[[parsql]]` blocks (`parsql[<name>]:*` verification scopes).

## [0.2.1] - 2026-11-29

### Added
- **Unified `clrinf` CLI Binary (`tools/clrinf-codegen`):**
  - Added explicit `[[bin]] name = "clrinf"` (`default-run = "clrinf"`) alongside backwards-compatible `clrinf-codegen`, so `cargo install --path tools/clrinf-codegen` installs `clrinf` directly onto `PATH`.
- **`clrinf verify` `[parsql]` Alignment with `parsql 0.6.3`:**
  - Passes `--dir <migrations_dir>` and optional `--since <version>` to `parsql migrate lint --strict`.
  - Added opt-in `migrate_validate = true` under `[parsql]` in `clrinf.rules.toml` to execute `parsql migrate validate` (`--config`, `--dir`, `--profile`) as part of full `clrinf verify`.

## [0.2.0] - 2026-11-29

### Changed (Breaking / Ecosystem Alignment)
- **Axum `0.8` & `tower-http 0.6` Upgrade (`clrinf-adapters`, `clrinf-cli`, examples):**
  - Upgraded `clrinf-adapters` and all workspace examples from `axum 0.7` to `axum 0.8` (`/{id}` route syntax and native `async fn from_request_parts`), eliminating duplicate `axum 0.7` + `axum 0.8` trees in Axum `0.8` services.
- **Optional `http` Feature on `clrinf-parsql`:**
  - `clrinf-adapters` is now behind `feature = "http"` (enabled by default); database-only workers/crates can depend on `clrinf-parsql = { version = "0.2.0", default-features = false, features = ["scramdb"] }` with **zero** Axum or HTTP dependencies.
- **ScramDB Pure-CAS Stores (`clrinf-parsql/src/scramdb.rs`):**
  - Replaced `FOR UPDATE SKIP LOCKED` and `FOR UPDATE` in `ParsqlScramDbOutboxStore`, `ParsqlScramDbIdempotencyStore`, and `ParsqlScramDbCrudStore` with lock-free compare-and-swap SQL (`UPDATE ... WHERE ... RETURNING`, `INSERT ... ON CONFLICT DO NOTHING`, payload CAS `UPDATE`).

### Added
- **Deterministic Time & Structured Replay Diagnostics (`clrinf-core` `0.2.0`):**
  - Added `Clock`, `SystemClock`, and `ManualClock` (`clrinf_core::clock`) for deterministic TTL/JWT expiration testing without sleeping.
  - Added `SessionValidator<C>`, `AuthError::SessionRevoked`, `AuthError::Forbidden`, and structured `ReplayError::Database { message, sqlstate, retryable }`.
- **Fail-Closed Session Extraction, Pure-Rust Ed25519 JWT, Limits & Runtime (`clrinf-adapters` `0.2.0`):**
  - Added `VerifiedSession<C>` extractor + `TypedAuthConfig::with_session_validator` (fails closed unless stateful `SessionValidator<C>` or `RevocationChecker` verified the session).
  - Added `jwt-ed25519-rust-crypto` feature exporting `PureEd25519TokenService<C>` powered by `ed25519-dalek` (zero `ring`/`jsonwebtoken` dependencies) with `Clock` support.
  - Added `SessionCookieBuilder` (`HttpOnly`, `Secure`, `SameSite=Strict` by default), `apply_no_store_headers`, `with_no_store`, `no_store_middleware`, `ConcurrencyGuard`, `KeyedConnectionLimiter`, `ServiceBuilder`, and `graceful_shutdown_signal`.
- **Lossless Replay Error Bridge & Query Observability (`clrinf-parsql` `0.2.0`):**
  - Added `replay_to_parsql_error`, `replay_to_app_error`, `ReplayResultExt` (preserving SQLSTATE & retryability), `ReplayGuard::with_clock`, and `QueryObserver` / `observe_query` (`db.query` spans + slow-query warnings).
- **Aligned `parsql` CLI Gate (`clrinf-codegen` / `clrinf verify` `0.2.0`):**
  - Updated `[parsql]` in `clrinf.rules.toml` (`config`, `dialect`, `profile`, `migrations_dir`, `schema_drift_check`) to pass real `parsql 0.6+` CLI flags (`parsql migrate lint --strict --config ...` and `parsql schema check --from-migrations ...`).

## [0.1.4] - 2026-11-29

### Added
- **Release & SemVer Tooling:**
  - Added [scripts/publish-local-registry.py](file:///c:/Users/dsi/source/repos/clrinf/scripts/publish-local-registry.py) enforcing strict no-overwrite SemVer patch checks before publishing to the local Cargo registry (pass `--allow-overwrite` only for deliberate local overrides).
- **HTTP, Origin Security & Ed25519 JWT Ergonomics (`clrinf-adapters` `0.1.4`):**
  - Added `AppError::RateLimited`, `AppError::payload_too_large_code`, `AppError::too_many_requests_code` (`429` with `Retry-After` and `retryable: true`), and `AppError::internal_code`.
  - Added `OriginAllowlist::validate_headers(&HeaderMap)` for pure unit testing and fail-closed `403 MULTIPLE_ORIGINS` rejection when multiple `Origin` headers are sent; added Axum extractor `Authenticated<C>`.
  - Added opt-in `jwt-ed25519` feature exporting `Ed25519TokenService<C>` (`from_pem`, `from_public_pem`, `from_pkcs8_der`, `from_public_der`, `from_seed`, `generate_ephemeral`) implementing `TypedTokenService<C>` (compatible with both `auth_middleware` and `typed_auth_middleware`).
- **Value-Based Error Builder & Configurable Replay Schema (`clrinf-parsql` `0.1.4`):**
  - Added `ParsqlErrorExt::into_app_error_builder` and `ParsqlErrorBuilder` for direct value-level error mapping (`parsql_err.into_app_error_builder()...build()`).
  - Added `ReplaySchema` and `ReplayTimeUnit::{Milliseconds, Seconds}` (`ReplaySchema::unscoped("jwt_revocations", "jti", "expires_at")`, `with_schema` / `from_*_with_schema` constructors on SQLite, PostgreSQL, and ScramDB `ReplayGuard`s).
- **Unified `parsql` CI Gate (`clrinf-codegen` / `clrinf verify` `0.1.4`):**
  - Added optional `[parsql]` section in `clrinf.rules.toml` (`migrate_lint_strict`, `migrations_dir`, `schema_check`, `schema_snapshots`, `cargo_manifest`, `run_cargo_check`) run automatically on full `clrinf verify`.

## [0.1.3] - 2026-11-28

### Added
- **Rust HTTP, Security, Health & Error Ergonomics (`clrinf-adapters` / `clrinf-core` `0.1.3`):**
  - Expanded `AppError` with `status()`, coded constructors (`unauthorized_code`, `forbidden_code`, `bad_request_code`, `not_found_code`, `conflict_code`, `unavailable_code`), `PayloadTooLarge` (`413`), `TooManyRequests` (`429` with `Retry-After` header), `Custom`, and `From<BusinessRuleViolation>` (`status_hint`-aware, defaulting to `422 Unprocessable Entity`), plus configurable `ErrorWireFormat` (`Canonical`, `ErrorField`, `ErrorFieldWithContext`, `Custom`), `PreserveErrorBody` (`preserve_error_body`), and `ContextConfig::passthrough_json_errors`
  - Configurable `context_middleware_with` via `ContextConfig` and `ContextMode::{Strict, Permissive { default_tenant }}` and `RequestContext::with_tenant` for public/authenticated API boundaries
  - Added `clrinf_adapters::security` with `OriginAllowlist` (normalized trailing `/`), `MissingOriginPolicy` (`Deny`, `AllowAll`, `AllowOnlyWithBearerAndNoCookie`), `origin_allowlist_middleware` (CSWSH protection), UTF-8-safe `extract_bearer_token` / `extract_bearer_or_cookie`, and `AuthConfig` / `TypedAuthConfig` (`ClaimsContext` + optional `RevocationChecker` returning `401 TOKEN_REVOKED`)
  - Added `clrinf_core::replay::ReplayGuard` and `clrinf_core::health::{HealthProbe, HealthState, ProbeReport}` plus `clrinf_adapters::health::{health_router, health_router_at, HealthSummary}`
  - Added closure-based `RulePipeline::check`, `check_with_status`, `check_result`, and `check_async` (plus `CrudRuleRunner::check_before_*`)
  - Upgraded `clrinf-adapters --features sqlite` to `rusqlite 0.37` (matching `parsql-sqlite 0.6.0`), adding `SqliteOutboxStore` and `SqliteIdempotencyStore`
  - Added `PostgresCrudStore`, `PostgresOutboxStore`, and `PostgresIdempotencyStore` under `clrinf-adapters --features postgres` (`FOR UPDATE SKIP LOCKED` + `append_in_tx` + `FOR UPDATE` optimistic concurrency)
  - Added `#[crud_version]` in `clrinf-macros`, `CrudEntity::version` / `set_version`, `If-Match`/`ETag` optimistic locking, `CrudRouterBuilder`, and `AfterCommitHook` / `CrudHookRunner`
- **Official `parsql` Companion (`clrinf-parsql` `0.1.3`):**
  - Safe `parsql_to_app_error` (hides raw DB errors via `tracing::error!`), `parsql_to_app_error_detailed`, `ParsqlResultExt`, `ParsqlErrorMapper`, and `parsql_to_crud_error`
  - `ParsqlSqlite{Outbox,Idempotency,Crud}Store` with both sync `Connection` and non-blocking `AsyncSqlitePool` (`from_async_pool`), plus `ParsqlPostgres{Outbox,Idempotency,Crud}Store` (`LIMIT ... FOR UPDATE SKIP LOCKED` + `append_in_tx`), and `ParsqlScramDb{Outbox,Idempotency,Crud}Store` (`scramdb` / `scramdb-tls` features with `scramdb://` & branching support)
  - `Parsql{Sqlite,Postgres,ScramDb}ReplayGuard` + `ScopedRevocationChecker` (JWT revocation / nonce replay protection), `SqliteUnitOfWork` / `run_sqlite_uow` / `PgUnitOfWork`, and `AsyncSqliteProbe` / `PgPoolProbe` / `ScramDbProbe`
  - Live persistence integration suites verified against **PostgreSQL 19.0** (`postgres:latest`, also tested on `postgres:16-alpine`), **PostgreSQL 18.6 / ScramDB 1.0.0** (`scramdb/scramdb:latest`), and bundled **SQLite** (`rusqlite 0.37`)

## [0.1.1] - 2026-11-27

### Added
- Durable Rust `SqliteCrudStore<T>` (`clrinf-adapters --features sqlite`) with bundled WAL-mode SQLite persistence, strict `tenant_id` partitioning, parameterized pagination/search, and conflict/not-found mapping
- **Rust Compile-Time CRUD parity:**
  - `clrinf-core::crud` (`CrudId`, `CrudEntity`, `CrudMetadata`, `CrudStore`, `Before{Create|Update|Delete}Rule`, `CrudRuleRunner`)
  - `clrinf-macros` (`#[derive(ClrinfCrud)]`, `#[clrinf_crud(route = ..., skip(...))]`, `#[crud_ignore]`) generating request DTOs & entity metadata at compile time
  - `clrinf-adapters::crud` (`crud_router` for Axum 0.7 + tenant-isolated `InMemoryCrudStore`) and reference example `core/rust/examples/aot-crud` (**2,193 → 203 tokens, 90.7% reduction** in Suite 3 benchmark)
  - `clrinfrs crud-map` & `clrinfrs eject` (`skip(...)` attribute rewriting + physical handler file output), wired into `clrinf-codegen` (`crud-map`, `eject`, `clrinf_crud_map`, `clrinf_crud_eject`) with auto-detection
- `clrinf lsp`: pure-Rust LSP 3.17 stdio diagnostics server publishing `verify` violations on `textDocument/didOpen` and `textDocument/didSave`
- `clrinf doctor --fix`: automatic remediation for stale agent instruction blocks (`clrinf agents sync`) and missing hooks
- MCP server enrichment: `resources/list` & `resources/read` (`clrinf://rules`, `clrinf://health`, `clrinf://topology`), `clrinf_doctor` tool, and `format: "sarif"` option on `clrinf_verify`
- `clrinf doctor [--json]`: environment & guardrails health check across `clrinf.rules.toml`, agent instruction sync, installed hooks, schemas, `verify`, and federated workers
- SARIF 2.1.0 output via `clrinf verify --format sarif --output <path>` and `action.yml` `sarif-file` input for GitHub Code Scanning annotations
- Brownfield `@clrinf:publishes <event>` and `@clrinf:handles <event>` comment annotations integrated into `drift.rs` (including `DRIFT_UNKNOWN_ANNOTATED_EVENT`) and `impact.rs`
- `clrinf init --guardrails [--ci]`: one-command brownfield onboarding wizard detecting schemas, domain folders, and sibling modules
- `[[boundaries]]` cross-module import isolation rules (`RULE_MODULE_BOUNDARY_VIOLATION`) with configurable `public` contract segments
- `[generated] protect = true` incremental protection against hand-editing generated files (`RULE_GENERATED_FILE_MODIFIED`)
- Translated 4 key entry guides (`agent-guardrails.md`, `benchmarks/README.md`, `parity-matrix.md`, `existing-project.md`) to English

### Fixed
- `core/rust` CI greenness: `cargo fmt --all` compliance, workspace clippy cleanups, and lock-free `clrinfrs` CLI integration tests
- Resolved all Rust `clippy --all-targets -- -D warnings` lints in `tools/clrinf-codegen`
- Upgraded `SQLitePCLRaw.bundle_e_sqlite3` to `2.1.13` in `CrmMonolith.csproj` to clear `NU1903`

## [0.1.0] - 2026-11-27

### Added
- Migrated repository and language package manifests (`Cargo.toml`, `package.json`, `mix.exs`, `.csproj`) from BSL 1.1 to Apache License 2.0
- Language-aware pure-Rust AST lexer & structural import analyzer (`ast.rs`) with `ForbidScope` (`raw`, `code`, `imports`) and Elixir scanning support
- English-first CLI output and documentation (`README.md` + `README.tr.md`), Windows `x86_64-pc-windows-msvc` release packaging, and reusable GitHub Action (`action.yml`)
- Reproducible polyglot guardrails & AOT CRUD context-cost benchmark fixture (`examples/guardrails-benchmark/`, `scripts/bench-guardrails.{ps1,sh}`)
- AOT CRUD source generator (`ClrinfCS.Generators`): `[GenerateCrudEndpoints]`, per-operation handlers/endpoints, Native & Mediator.Net dispatchers, Smart Override, `CLRCRUD001-003`
- CRUD runtime contracts (`ClrinfCS.Core`): `CrudOperations`, `CrudQuery`/`PagedResult<T>`, `ICrudStore`, `IBefore{Create|Update|Delete}Rule<T>`, `CrudRuleRunner`
- EF Core CRUD adapter (`ClrinfCS.Adapters.EfCore`) with tenant-scoped reads/writes and 409 conflict mapping
- `clrinfcs eject` and `clrinfcs crud-map`; `clrinf-codegen eject|crud-map` proxies and `clrinf_crud_eject` / `clrinf_crud_map` MCP tools
- `clrinf add entity --pattern aot`, `clrinf rule new --on before-create|before-update|before-delete`
- `ARCH005` hook placement linter and `ARCH002` hook-interface support
- `examples/AotCrud` compile-time CRUD reference with a delete hook
- Contract-first multi-language framework (Rust, C#, TypeScript, Elixir)
- `clrinf-codegen` CLI: schema validation, multi-language codegen, topology validation, Meta MCP server
- Cross-service Pub/Sub topology validation (TOPOLOGY_DEAD_EVENT, TOPOLOGY_ORPHAN_SUBSCRIBER, TOPOLOGY_UPCASTER_MISSING)
- Idiomatic business rule engines per language
- Static architecture linters: Roslyn (ARCH001-ARCH004), Syn AST (RUST_ARCH001), TS Compiler API (ARCH_TS_001)
- Module catalog and adoption engine (`clrinf catalog`, `clrinf module adopt`)
- Cedar ABAC multi-tenant authorization
- Meta MCP Gateway (JSON-RPC 2.0 stdio) for AI coding agents
- Elixir live streaming bridge adapter
- Conformance test suite for cross-language wire format validation
