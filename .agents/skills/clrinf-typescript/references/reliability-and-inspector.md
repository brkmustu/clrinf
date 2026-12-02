# TypeScript Kalıcılık Sınırları ve Event Inspector

## 1. `IdempotencyStore`, `OutboxStore` ve Bellek Adaptörleri

- **`IdempotencyStore.claim({ tenant_id, operation, key })`:** Atomik olarak `acquired` (ownership token ile), `busy` veya `completed` (önbellekli JSON ile) döner. `complete` ve `release` geçerli token gerektirir; aktif claim'ler otomatik süre aşımına uğramaz, başarısız işler açıkça `release` edilmelidir.
- **`OutboxStore.enqueue(event)`:** Aynı `(tenant, event.id)` bekleyen kayıtlarını reddeder. `claim(limit, leaseMs)` kira token'ı verir; `acknowledge` yalnızca süresi dolmamış sahip tarafından çağrılabilir, `retry` gecikmeli serbest bırakır.
- **`dispatchOutbox(store, publisher, options)`:** Sıralı yayınlar ve başarılı olanları onaylar. Teslimat **at-least-once** garantilidir; tüketiciler deduplication yapmalıdır.
- **Bellek Adaptörü Sınırları:**
  - Varsayılan sınır `1.000` kayıt (`CapacityError` ile reddeder) ve idempotency tamamlama sonrası `5 dakika` saklama.
  - **Kalıcı değildir ve transaction paylaşmaz:** Üretimde uygulama veritabanının tek transaction'ı içinde iş verisi, inbox ve outbox yazan kalıcı adaptör yazılmalıdır.

## 2. Örnekler ve Brownfield Benimseme

- `bun examples/monolith.ts`: HTTP ve NATS olmadan saf süreç içi akış.
- `bun examples/http-service.ts`: `POST http://127.0.0.1:4300/documents/approve` üzerinde loopback örneği (kimlik doğrulama ve kalıcı depolama içermez; üretim öncesi bkz. `core/typescript/docs/brownfield.md`).

## 3. Event Inspector (`bun start`)

Event Inspector yalnızca geliştirme aracıdır; uygulama import yoluna eklenmez.

- **Varsayılanlar:** `HOST=127.0.0.1`, `PORT=4200`. `NATS_URL` yoksa standalone modda açılır; `NATS_URL` tanımlıysa başlangıçta bağlantı ve subscription flush zorunludur (aksi halde başlatma başarısız olur). Core NATS kullanır (JetStream kalıcılığı yoktur).
- **Uç Noktalar:** `GET /health` (`200` veya NATS kopuksa `503`), `GET /api/events` (`correlation_id` / `tenant_id` filtreli), `POST /api/events`, `DELETE /api/events`, `GET /api/waterfall`, `POST /api/replay` (yalnız Inspector içi; `publish:true` reddedilir), `POST /api/simulate`, `/ws`.
- **Bellek ve Trafik Sınırları:** Geçmiş en fazla `500` olay ve `1 MiB` serileştirilmiş veri; olay/HTTP/NATS giriş üst sınırı `256 KiB`; maks. `32` WebSocket istemcisi (`2 MiB` backpressure).
- **Güvenlik Sınırı:** Üretim güvenlik sınırı değildir. Loopback dışı bağlama için `INSPECTOR_TOKEN` ayarlayın (`INSPECTOR_ALLOW_UNAUTHENTICATED=true` yalnızca açık geliştirme istisnasıdır).
