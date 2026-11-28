# Çekirdek, adaptör ve örnek uygulama

## Bağımlılık yönü

```text
Uygulama / iş alanı örneği
        |
        v
Dilin alan-bağımsız çekirdeği <--- HTTP / mesajlaşma / depolama adaptörü
        |
        v
Ortak JSON Schema ve wire-format kuralları
```

Çekirdek belirli bir ürün, kullanıcı personası, kupon, stok veya eğitim modeli
içermez. Sözleşme üreticisi iş alanını şemadan öğrenir. Örnek alanlar
`examples/contracts/schemas` altında tutulur; dosya taşıma wire-format
kimliklerini değiştirmez.

Diller monorepo içinde `core/` altında bağımsız modüller olarak yer alır.
Bir dil çekirdeğinin .NET üreticisi veya Inspector gibi ek araçlar sunması,
onun her API'sinin dört dilde birebir bulunduğu anlamına gelmez.
[Yetenek matrisi](parity-matrix.md) kapsamı görünür yapar.

## Kullanım seviyeleri

1. **Sözleşme:** Şema ve üretilmiş modeller mevcut uygulamaya eklenir.
2. **Çekirdek:** Context, hata zarfı, olay zarfı ve yerel işlem arayüzleri kullanılır.
3. **Adaptör:** Gereken HTTP, depolama veya mesajlaşma teknolojisi seçilir.
4. **Uygulama:** İş kuralları, yetkilendirme politikaları, retry/Saga kararları uygulanır.

Temel çekirdeği kullanmak için PostgreSQL, Cedar, NATS, Nomad veya Docker
gerekmemelidir. Çok kiracılı kullanımda tenant izolasyonu zorunlu sonuçtur;
RLS bunun PostgreSQL'e özgü uygulama seçeneklerinden biridir. Rust tarafında
`clrinf-adapters` SQLite ve PostgreSQL (`--features sqlite`, `--features postgres`)
kalıcılık/güvenlik/HTTP adaptörleri sağlarken,
[`clrinf-parsql`](../../core/rust/crates/clrinf-parsql/README.md) paketi `parsql`
(SQLite / deadpool-postgres / ScramDB) kullanan projeler için doğal birleştirilmiş
outbox, idempotency, CRUD ve hata eşleme adaptörleri sunar.

> **Doğrulanmış Veritabanı Sürümleri (`0.1.3` canlı entegrasyon testleri):**
> - **PostgreSQL:** `PostgreSQL 19.0` (`postgres:latest`; ek olarak `postgres:16-alpine` ile de doğrulandı)
> - **ScramDB:** `PostgreSQL 18.6 (ScramDB 1.0.0)` (`scramdb/scramdb:latest`)
> - **SQLite:** Gömülü `rusqlite 0.32` (`clrinf-adapters/sqlite`) ve `rusqlite 0.37` (`clrinf-parsql/sqlite` / `parsql-sqlite 0.6.0`)

## CLI sorumlulukları

Root `clrinf-codegen` çok dilli sözleşme üretimi ve manifest tabanlı şablon
kataloğudur. .NET çekirdeği (`core/csharp`) .NET proje/özellik iskeletlerine odaklanır.
Geçmiş deneysel TypeScript CLI snapshot'tır; çalışır CLI olarak sunulmaz ve
bozuk bin kayıtları kaldırılır. Komutlar aynı ürün adı altında eşdeğer işlevler
sunuyormuş gibi belgelenmez.
