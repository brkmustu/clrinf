# Changelog

All notable changes are documented here.
Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

---

## [0.2.0] - 2026-11-30

### Changed (Breaking / Ecosystem Alignment)
- **Rust Edition 2024 Upgrade:** Upgraded all workspace crates (`clrinf-core`, `clrinf-macros`, `clrinf-adapters`, `clrinf-parsql`, `clrinf-cli`, `clrinf-codegen`), templates, and examples to `edition = "2024"`.
- **Axum `0.8` & `tower-http 0.6` Upgrade (`clrinf-adapters`, `clrinf-cli`, examples):** Upgraded from `axum 0.7` to `axum 0.8` (`/{id}` route syntax and native `async fn from_request_parts`), eliminating duplicate `axum 0.7` + `axum 0.8` trees in Axum `0.8` services.
- **Structured `ReplayError::Database` & `TypedTokenService<C>` (`clrinf-core`, `clrinf-adapters`):** `ReplayError::Database` now carries `{ message, sqlstate, retryable }`; token services implement `TypedTokenService<C>` cleanly across custom and standard `Claims`.
- **Modern RustCrypto & SQLite `0.37` Alignment (`clrinf-adapters`, `clrinf-parsql`):** Aligned optional RustCrypto crates on `ed25519-dalek 3.0`, `hmac 0.13`, `sha2 0.11`, `getrandom 0.4`, and `rusqlite 0.37` (matching `parsql 0.6.6`).

### Added
- **`clrinf-core` (`0.2.0`):**
  - Added `Clock`, `SystemClock`, and `ManualClock` (`clrinf_core::clock`) for deterministic TTL/JWT expiration testing without sleeping.
  - Added `ReplayGuard`, `SessionValidator<C>`, `AuthError::{SessionRevoked, Forbidden}`, and `HealthProbe` / `HealthState` / `ProbeReport`.
  - Added closure-based `RulePipeline::check`, `check_with_status`, `check_result`, and `check_async`, `CrudRuleRunner::check_before_*`, `CrudEntity::version` / `set_version`, and `AfterCommitHook` / `CrudHookRunner`.
- **`clrinf-macros` (`0.2.0`):**
  - Added `#[crud_version]` attribute for compile-time `If-Match` / `ETag` optimistic locking in `#[derive(ClrinfCrud)]`.
- **`clrinf-adapters` (`0.2.0`):**
  - **HTTP & Error Ergonomics:** Added `AppError::{PayloadTooLarge, TooManyRequests, RateLimited, Custom}`, `status()`, full coded constructors (`unauthorized_code`, `forbidden_code`, `bad_request_code`, `not_found_code`, `conflict_code`, `payload_too_large_code`, `too_many_requests_code`, `unavailable_code`, `internal_code`), `From<BusinessRuleViolation>` honoring `status_hint`, `ErrorWireFormat` (`Canonical`, `ErrorField`, `ErrorFieldWithContext`, `Custom`), `PreserveErrorBody`, and `ContextConfig` (`ContextMode::{Strict, Permissive, TracingOnly}`, `with_passthrough_json_errors`, `with_passthrough_all_errors`).
  - **Origin, Network & Token Security (`clrinf_adapters::security`):** Added `OriginAllowlist` (trailing-slash normalization, scheme-locked `allow_subdomains(bool)` excluding `www.` fallback roots, `is_empty()`, `validate_headers(&HeaderMap)`, fail-closed `403 MULTIPLE_ORIGINS`), `MissingOriginPolicy` (`Deny`, `AllowAll`, `AllowOnlyWithBearerAndNoCookie`), `origin_allowlist_middleware` (CSWSH protection), UTF-8-safe `extract_bearer_token` / `extract_strict_bearer_token` / `extract_bearer_or_cookie` / `extract_header_token` / `extract_query_param`, `CidrAllowlist` (`normalize_ip`, `normalize_ip_str` with IPv4-mapped IPv6 canonicalization), `EMPTY_SHA256_HEX`, `is_valid_sha256_hex`, and `constant_time_eq`.
  - **Authentication & Session Middlewares:** Added `AuthConfig` / `TypedAuthConfig` (`ClaimsContext`, `RevocationChecker`, `SessionValidator<C>`), `optional_typed_auth_middleware`, Axum extractors `Authenticated<C>`, `OptionalAuthenticated<C>`, `VerifiedSession<C>`, `OptionalVerifiedSession<C>`, `SessionCookieBuilder` (`HttpOnly`, `Secure`, `SameSite=Strict` by default), `apply_no_store_headers`, `with_no_store`, and `no_store_middleware`.
  - **Layered Crypto Features:** Added `hmac-auth` (`HmacRequestAuth`, `canonical_signing_string`), `signed-token` (`SignedPayloadToken` with volatile-scrubbed `SecretBytes` & HMAC-SHA256 domain separation), `jwt-hs256-rust-crypto` (`PureHs256TokenService<C>`), `jwt-ed25519-rust-crypto` (`PureEd25519TokenService<C>`, zero `ring`), and `jwt-ed25519` (`Ed25519TokenService<C>`).
  - **Runtime, Limits, Health & Persistence:** Added `ServiceBuilder`, `graceful_shutdown_signal`, `ConcurrencyGuard`, `KeyedConnectionLimiter`, `health_router` / `health_router_at` (`HealthSummary`), `CrudRouterBuilder` (`If-Match`/`ETag` + `AfterCommitHook`), `SqliteOutboxStore` & `SqliteIdempotencyStore` (`--features sqlite`), and `PostgresCrudStore`, `PostgresOutboxStore`, `PostgresIdempotencyStore` (`--features postgres`).
- **`clrinf-parsql` (`0.2.0` — Official `parsql 0.6.6` Companion Crate):**
  - Optional `http` feature (enabled by default; `default-features = false` compiles with zero `axum` / `clrinf-adapters` dependencies).
  - Safe `parsql_to_app_error`, `parsql_to_app_error_detailed`, `ParsqlResultExt`, `ParsqlErrorExt` / `ParsqlErrorBuilder`, `ParsqlErrorMapper`, `parsql_to_crud_error`, lossless `replay_to_parsql_error` / `replay_to_app_error` / `ReplayResultExt`, and `QueryObserver` / `observe_query`.
  - Configurable `OutboxSchema`, `IdempotencySchema`, and `ReplaySchema` / `ReplayTimeUnit::{Milliseconds, Seconds}` with `Clock` injection.
  - `feature = "sqlite"`: sync `Connection` & non-blocking `AsyncSqlitePool` (`from_async_pool`) for `ParsqlSqlite{Outbox,Idempotency,Crud}Store`, `ParsqlSqliteReplayGuard`, `SqliteUnitOfWork` / `run_sqlite_uow`, and `AsyncSqliteProbe`.
  - `feature = "postgres"`: `ParsqlPostgres{Outbox,Idempotency,Crud}Store`, `ParsqlPostgresReplayGuard`, `PgUnitOfWork`, and `PgPoolProbe`.
  - `feature = "scramdb"` / `"scramdb-tls"`: lock-free pure-CAS `ParsqlScramDb{Outbox,Idempotency,Crud}Store`, `ParsqlScramDbReplayGuard`, `PgUnitOfWork`, `ScramDbProbe`, and `ScopedRevocationChecker`.
  - Verified against **PostgreSQL 19.0** (`postgres:latest` & `postgres:16-alpine`), **PostgreSQL 18.6 / ScramDB 1.0.0** (`scramdb/scramdb:latest`), and bundled **SQLite** (`rusqlite 0.37`).
- **Unified `clrinf` CLI Binary & Multi-DB `parsql` Verification (`clrinf-codegen` `0.2.0`):**
  - Added explicit `[[bin]] name = "clrinf"` (`default-run = "clrinf"`) alongside `clrinf-codegen`.
  - Added `[parsql]` and multi-DB `[[parsql]]` verification blocks in `clrinf.rules.toml` (`migrate_lint_strict`, `migrate_validate`, `since`, `config`, `dialect`, `profile`, `migrations_dir`, `schema_check`, `schema_snapshots`, `schema_drift_check`, `cargo_manifest`, `run_cargo_check`) integrated into full `clrinf verify`.
  - Added [scripts/publish-local-registry.py](scripts/publish-local-registry.py) with strict SemVer no-overwrite protection.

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
