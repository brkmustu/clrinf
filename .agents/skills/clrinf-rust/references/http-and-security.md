# Rust HTTP, Güvenlik, Sağlık ve Kalıcılık Adaptörleri (`clrinf-adapters`)

`clrinf-adapters`, **Axum `0.8`** (`/{param}` yol sözdizimi) üzerinde çalışır; iş modellerine sızmadan sınır güvenliği, hata zarflama ve dayanıklılık sağlar.

## 1. Bağlam, Hata Zarfı ve Servis Yaşam Döngüsü

- **`ContextConfig`:** `Strict` | `Permissive` | `TracingOnly`. Opsiyonel `passthrough_json_errors` / `passthrough_all_errors`.
- **`RequestContext` değişmezleri:** `tenant_id`, `correlation_id`, `causation_id` (1–128 ASCII alfanümerik + `.`, `_`, `:`, `-`). Transport başlıkları yalnızca talep edilen tenant'ı bildirir; kimlik doğrulama kanıtı değildir.
- **`ErrorWireFormat`:** `ErrorFieldWithContext`, `PreserveErrorBody` destekli; `AppError` kodlu kurucuları güvenilmeyen başlıkları asla geri yansıtmaz.
- **`ServiceBuilder` & Sınırlar:** `graceful_shutdown_signal`, `ConcurrencyGuard`, `KeyedConnectionLimiter`.

## 2. Güvenlik ve Kimlik Doğrulama Middleware'leri

- **Origin & Ağ Koruması:**
  - `OriginAllowlist` (`allow_subdomains`, `validate_headers`, çoklu `Origin` başlığında fail-closed, `MissingOriginPolicy`)
  - `CidrAllowlist`
  - `HmacRequestAuth`, `SignedPayloadToken`
- **JWT ve Oturum Doğrulama:**
  - `TypedAuthConfig` + `with_session_validator` + `optional_typed_auth_middleware`
  - Extractor'lar: `Authenticated<C>`, `OptionalAuthenticated<C>`, `VerifiedSession<C>`, `OptionalVerifiedSession<C>`
  - Çerez ve önbellek: `SessionCookieBuilder`, `no_store_middleware`
  - Feature bayrakları: `jwt-hs256-rust-crypto`, `jwt-ed25519`, `jwt-ed25519-rust-crypto` (saf Rust Ed25519)

## 3. Dayanıklılık, Sağlık ve Yerleşik Depolama

- **`OutboxRelay` & `idempotency_middleware`:** `IdempotencyStore`, `OutboxStore` ve `WorkflowStore` asenkron `Send + Sync` portlarıdır.
  - `claim`: `(tenant, operation, idempotency_key)` için kira süresi (lease) ve token fencing kullanır; ölü worker'ın veriyi ezmesini engeller.
  - `commit`: Tek kalıcılık sınırında tekrar yanıtını ve outbox olaylarını atomik yazar.
- **`health_router`:** `HealthProbe` bileşenlerini toplar.
- **Depolama feature'ları:** `sqlite` (`rusqlite 0.37`) ve `postgres` adaptörleri (`InMemory*` adaptörleri yalnızca geliştirme/tek süreç içindir, kalıcı değildir).
