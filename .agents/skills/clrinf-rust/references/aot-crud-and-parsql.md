# Derleme Zamanı CRUD (`ClrinfCrud`) ve İsteğe Bağlı `clrinf-parsql`

## 1. Sıfır-Boilerplate Derleme Zamanı CRUD

Disk üzerinde yalnızca entity (`src/domain/*.rs`) ve yaşam döngüsü kuralları (`src/rules/*.rs`) tutulur:

- **Makrolar (`clrinf-macros`):** `#[derive(ClrinfCrud)]`, `#[clrinf_crud(..., storage = "columns")]` (tiplenmiş `parsql` eşlikçi struct'ları üretir), `#[crud_ignore]`, `#[crud_version]` (iyimser kilitleme + `If-Match`/`ETag`).
- **Router ve Kurallar (`clrinf-adapters::crud`):** `CrudRouterBuilder` / `crud_router` (Axum `0.8`), `Before{Create|Update|Delete}Rule<T>` ve `AfterCommitHook<T>`.
- **Denetim ve Ejection (`clrinf-cli`):**
  - `clrinfrs crud-map .` — üretilen vs eject edilen işlemleri listeler.
  - `clrinfrs eject Category --operation Update` — `#[clrinf_crud(skip(update))]` ekler ve tek handler'ı `src/features/category/update.rs` içine çıkarır.

## 2. İsteğe Bağlı `clrinf-parsql` (`0.2.1` + `parsql 0.6.1`)

`clrinf` hiçbir zaman `parsql` gerektirmez; ancak birlikte kullanıldığında uçtan uca güvenlik ve gözlemlenebilirlik sağlar.

```toml
[dependencies]
clrinf-core = "0.2.1"
clrinf-adapters = { version = "0.2.1", features = ["sqlite", "postgres", "jwt-ed25519-rust-crypto"] }
clrinf-parsql = { version = "0.2.1", features = ["sqlite", "postgres", "scramdb"] }
parsql = { version = "0.6.1", features = ["sqlite", "scramdb-pool"] }
```

- **HTTP'siz Worker Modu:** CLI araçları veya worker crate'lerinde `axum` çekmemek için `clrinf-parsql` üzerinde `default-features = false` kullanın (`http` varsayılan feature'dır).
- **Hata Eşleme & Gözlemlenebilirlik:** `ParsqlResultExt`, `ParsqlErrorExt`, `ParsqlErrorBuilder`, `ParsqlErrorMapper`, `ReplayResultExt`; dahili DB hatalarını sunucuda `tracing::error!` ile loglar, dışa `CrudError` veya `AppError` döner. `QueryObserver` / `observe_query` lock-free `AtomicU64` `QueryMetrics` / `QueryMetricsSnapshot` üretir.
- **SQLite (`feature = "sqlite"`):** `ParsqlSqliteOutboxStore`, `ParsqlSqliteIdempotencyStore`, `ParsqlSqliteCrudStore<T>`, `ParsqlSqliteReplayGuard` (`from_conn` ve non-blocking `from_async_pool`), `SqliteUnitOfWork` / `run_sqlite_uow`, `AsyncSqliteProbe`.
- **PostgreSQL (`feature = "postgres"`):** `ParsqlPostgres*Store` (`FOR UPDATE SKIP LOCKED` + `append_in_tx`), `PgUnitOfWork`, `PgPoolProbe`.
- **ScramDB (`feature = "scramdb"` / `"scramdb-tls"`):** Lock-free CAS SQL (`UPDATE ... RETURNING`, `INSERT ... ON CONFLICT DO NOTHING`), `ParsqlScramDb*Store`, `PgUnitOfWork`, `ScramDbProbe`.
- **Gömülü Şema Tanımları & Typed Olaylar:** `clrinf_parsql::migrations::embedded()` kütüphanesi yalnızca **salt okunur SQL şema tanımları (`EmbeddedMigration`)** sağlar (`clrinf_outbox`, `clrinf_idempotency`, `clrinf_replay`); uygulama ekipleri bu tanımları inceleyip kendi kontrollü dağıtım süreçlerinde kullanıcı onayıyla uygular (otomatik DB tablosu değişikliği yapılmaz). `CloudEventContract` ile `uow.publish::<E>` / `append_event_in_tx::<E>` tiplenmiş olay yayını sunar.
- **Auth İptal & Gecikmeli Sağlık:** `ScopedRevocationChecker` (`ReplaySchema::unscoped(...)` desteği) ve `with_degraded_threshold(Duration)` ile `HealthState::Degraded`.
- **`parsql.toml` Sinerjisi:** `[scope.tables]` ile derleme zamanı `#[scope]` izolasyonu; `clrinf doctor` `[PASS] parsql_scope_policy` kontrolünü, `clrinf verify` ve `clrinf lsp` ise `parsql --format json` tanılarını gösterir.
- **Doğrulanmış DB sürümleri (`0.2.1`):** PostgreSQL `19.0` (`postgres:latest` & `16-alpine`), ScramDB `PostgreSQL 18.6 (ScramDB 1.0.0)`, SQLite (`rusqlite 0.37`).
