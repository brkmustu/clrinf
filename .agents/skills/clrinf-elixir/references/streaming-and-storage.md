# Elixir HTTP/NATS Streaming Köprüsü ve Depolama Sınırları

## 1. HTTP Adaptörü (`Clrinfex.Adapters.HTTP`) ve Boyut Sınırları

- `POST /api/example/documents/approve`: `x-tenant-id`, `x-correlation-id`, `x-causation-id` başlıkları ile saf işlemi çağırır (kimlik doğrulamalı üretim API'si değildir).
- `POST /api/broadcast`: Tam kanonik CloudEvent zarfı kabul eder (`{"type":...}` tek başına reddedilir). Geçerli yayın için `202` (`{"status":"broadcasted","event":...}`), geçersiz olayda `400`, NATS kesintisinde yeniden denenebilir `503 BUS_UNAVAILABLE` döner.
- **Boyut Sınırları:** HTTP JSON gövdesi ve kanonik olaylar `262.144 bayt (256 KiB)` ile sınırlıdır. Yayınlarken NATS broker `max_payload` değeri `HPUB` başlıkları + 12 bayt çerçeveleme dahil kontrol edilir; aşılırsa `413 PAYLOAD_TOO_LARGE` döner.

## 2. NATS Köprü Davranışı ve Sınırları

| Durum | `GET /health` | Yayınlama |
| --- | --- | --- |
| `NATS_URL=""` | `200`, `standalone` | Yalnızca yerel aboneler |
| NATS bağlı | `200`, `connected` | NATS + yerel aboneler |
| NATS yapılandırılmış ama erişilemiyor | `503`, `disconnected` | `503`, retryable standart hata |

- **Core NATS Sınırı:** Kalıcı JetStream tüketimi, disk saklama veya kaçan mesaj replay'i yoktur; `202` yanıtı tüketici işlemesinin kanıtı değildir.
- `CLRINF_NATS_SUBJECT` varsayılanı `com.clrinf.>` şeklindedir; gelen NATS mesajlarının `type` alanı subject ile eşleşmelidir.
- Presence / WebRTC sinyallemesi `NatsBridge.broadcast_local/1` üzerinden yerel iletilir.
- Gerçek NATS entegrasyon testleri `NATS_TEST_URL=nats://127.0.0.1:4222 mix test --no-start` ile koşulur; verilmezse açıkça dışlanır.

## 3. Depolama Portları (`Clrinfex.Adapters.Memory`)

- `Clrinfex.Core.Outbox` ve `Clrinfex.Core.Idempotency` portları tek bir `GenServer` içinde bellek tabanlı referans uygulamaya sahiptir.
- **Kalıcı değildir:** Yalnız tek BEAM süreci içinde atomiktir; iş verisi transaction'ına katılmaz, yeniden başlatmada tüm olaylar ve claim'ler kaybolur.
- Üretimde iş verisi, inbox ve outbox aynı veritabanı transaction'ında commit edilmeli; dispatcher yalnızca transport onayı sonrası acknowledge etmelidir.
