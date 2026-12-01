# clrinf — AI-Native Ekipler İçin Mimari & Olay Sözleşmesi Koruyucusu

[![CI](https://github.com/brkmustu/clrinf/actions/workflows/ci.yml/badge.svg)](https://github.com/brkmustu/clrinf/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[English README](README.md)

**clrinf**, yapay zeka kodlama ajanlarının (Claude Code, Cursor, Antigravity) ve dağıtık ekiplerin **olay sözleşmelerini kırmasını, beyan edilen topolojiden sapmasını (drift) ve domain katmanına altyapı bağımlılığı sızdırmasını deterministik olarak engelleyen** tek binary'lik bir Rust CLI ve Meta MCP sunucusudur — düşük parametreli veya yerel modellerde (SLM) dahi mimari tutarlılığı korur.

Varsayılan olarak **Modüler Monolith** ve yerel ACID işlemlerle başlarsınız; mevcut kodunuza **5 dakikada, sıfır çalışma zamanı kilitlenmesiyle (zero lock-in)** eklenir ve yalnızca ihtiyaç duyduğunuzda çok servisli olay topolojisine ölçeklenir.

---

## Neden clrinf?

`AGENTS.md` veya `CLAUDE.md` içindeki metin kuralları uzun oturumlarda unutulur:
- Ajanlar servisler arası olay şemalarını sessizce kırar veya `x-published-by` / `x-subscribed-by` beyanıyla çelişir.
- Domain katmanına `Infrastructure` import'ları sızdırılır.
- Üretilen publisher atlanıp doğrudan outbox yazımı yapılır.
- Ajanlar basit bir CRUD veya tek bir olay değişikliği için tüm repo boyunca onlarca gereksiz dosyayı okuyup token tüketir.

`clrinf`, aynı kural kaynağından (`clrinf.rules.toml`) ajan talimatlarını, **post-edit hook'larını**, dar bağlam planlarını, derleme anı CRUD üretimini ve **CI `verify` kapılarını** çalıştırır.

---

## 5 Dakikada Kurulum (Mevcut Repoda Sıfır Kilitlenme)

**Linux & macOS:**
```bash
curl -fsSL https://raw.githubusercontent.com/brkmustu/clrinf/master/install.sh | bash
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/brkmustu/clrinf/master/install.ps1 | iex
```

**Projeye ekleme:**
```bash
clrinf init --guardrails --ci      # Yapıyı algılar, clrinf.rules.toml, hook ve CI'ı kurar
clrinf doctor --fix                # Kural, talimat, hook, şema ve verify denetimini yapar
# Veya adım adım:
clrinf agents sync                 # AGENTS.md / CLAUDE.md / GEMINI.md / Cursor kurallarını üret
clrinf hook install --agent all    # Claude Code + Cursor + Antigravity + git pre-commit
clrinf verify                      # Topoloji + drift + import/boundary + [parsql] kontrolleri
clrinf verify --format sarif --output clrinf.sarif  # GitHub Code Scanning için SARIF 2.1.0
clrinf lsp                         # IDE'ler için sıfır bağımlılıklı LSP 3.17 stdio sunucusu
```

**GitHub Actions:**
```yaml
- uses: brkmustu/clrinf@v0.2.1
  with:
    report-base-ref: origin/main
    sarif-file: clrinf.sarif
```

---

## Temel Yetenekler

### 1. Deterministik AI Ajan Korumaları (`clrinf.rules.toml`)
- **Dil-farkında `[[forbid]]` & `[[boundaries]]` kuralları:** `scope = "imports"` ile yorum satırları veya string sabitleri yerine yalnızca gerçek `use` / `using` / `import` / `alias` deyimlerini denetler (C#, TypeScript, Rust, Elixir). `[[boundaries]]` modüler monolith sınırlarını korur; `[generated] protect = true` üretilen dosyalara elle müdahaleyi engeller ve `[parsql]` / `[[parsql]]` migration/şema doğrulamalarını `clrinf verify` kapısına bağlar.
- **Düzenleme sonrası anlık geri bildirim (`clrinf hook install`, `clrinf lsp`):** Ajan dosya düzenlediğinde yalnızca etkilenen kontroller çalışır; ihlal ajana geri bildirilir ve kendi kendini düzeltir.
- **Boşluk doldurma planı (`clrinf plan`):** Mekanik şema/kayıt/kabuk işlerini yapar, ajana yalnızca doldurulacak sembolleri ve okunacak dar dosya dilimini verir.
- **Dar MCP yüzeyi (`clrinf mcp --profile lean`):** Oturum başına sabit araç şeması maliyetini düşürür (`lean`: `clrinf_crud_map` ve `clrinf_crud_eject` dahil 10 araç, `events`: 15 araç, `full`: 28 araç).
- **Ayrıntılar:** [Ajan Korumaları](docs/guides/agent-guardrails.md), [Benchmark Protokolü](docs/benchmarks/README.md).

### 2. Sıfır Şablon Maliyetli Derleme Anı CRUD (.NET 10 Native AOT & Rust Proc-Macro)
Diskte yalnızca entity ve yaşam döngüsü kuralları tutularak ajan bağlamındaki dosya karmaşasını azaltır:
- **C# (.NET 10):** Entity'lere `[GenerateCrudEndpoints]` eklenir (`ClrinfCS.Generators` derleme anında DTO'ları, operasyon başına handler ve Minimal API `RequestDelegate` endpoint'lerini, sıfır-yansımalı `Utf8JsonWriter`/`JsonDocument` serileştirmesini ve AOT uyumlu `ClrinfCS.OpenApi` bilgisini üretir; `PublishAot=true` altında **0 uyarı / 0 hata**). İş kuralları `clrinf rule new ActiveProductsCheck --lang csharp --entity Category --on before-delete` (`IBefore{Create|Update|Delete}Rule<T>` + `CrudRuleRunner`) ile eklenir; `clrinf crud-map --json` / `clrinf eject Category --operation Update` ile incelenir veya çıkarılır.
- **Rust (`core/rust`, Edition 2024):** `#[derive(ClrinfCrud)]` (`clrinf-macros`, `#[crud_version]` iyimser kilitleme dahil) + `clrinf_adapters::CrudRouterBuilder` / `crud_router` (Axum `0.8`) + `Before{Create|Update|Delete}Rule<T>` ve `AfterCommitHook<T>` kullanılır (`InMemoryCrudStore`, `--features sqlite,postgres` ile `SqliteCrudStore` / `PostgresCrudStore` veya resmi [`clrinf-parsql`](core/rust/crates/clrinf-parsql/README.md) SQLite/PostgreSQL/ScramDB adaptörleri). Bkz. [`core/csharp/examples/AotCrud/`](core/csharp/examples/AotCrud/README.md) ve [`core/rust/examples/aot-crud/`](core/rust/examples/aot-crud/README.md).

### 3. Çok Dilli Olay Sözleşmesi & Topoloji Yönetişimi (İsteğe Bağlı Ölçeklenme)
- **Kod ↔ Sözleşme Drift Tespiti (`topology drift`):** Şemadaki `x-published-by` / `x-subscribed-by` beyanlarını gerçek kaynak kodu ile karşılaştırır ve doğrudan outbox yazımlarını (`DRIFT_RAW_OUTBOX_WRITE`) yakalar.
- **Kırıcı Değişiklik & Upcaster Analizi (`topology check` / `report`):** Ölü olayları (`TOPOLOGY_DEAD_EVENT`), yetim aboneleri (`TOPOLOGY_ORPHAN_SUBSCRIBER`) ve eksik upcaster'ları (`TOPOLOGY_UPCASTER_MISSING`) bulur; PR'lar için `--fail-on-breaking` raporu üretir.
- **Dar Bağlam Etki Analizi (`topology impact`):** Bir olayı değiştirmeden önce yalnızca etkilenen servisleri, sürümleri ve ilgili el yazımı dosyaları listeler.
- **Kod Üretimi (`generate`, `generate-pubsub`, `generate-upcasters`, `event subscribe|publish`):** JSON Schema (Draft 2020-12) ve CloudEvents 1.0 uyumlu DTO'lar, publisher'lar ve idempotent subscriber kabukları üretir.

### 4. Sıfır Bağımlılıklı Modül İskeletleri (`clrinf catalog` / `clrinf module adopt`)
Yerleşik modülleri (CRM Deals, Contacts, Activities, CRM Suite, Authz/Cedar, Caching, Outbox, Idempotency) mevcut `.csproj`, `Cargo.toml` veya `package.json` projelerine **iki felsefede** aktarabilirsiniz:
- `--mode raw`: Sıfır harici paket bağımlılığıyla saf kaynak kod.
- `--mode wired`: Hedef dilin DI / modül ağacına ve çok kiracılı Amazon Cedar politikalarına bağlı olarak.

### 5. İsteğe Bağlı Referans Çekirdekler & Dil Linter'ları
`core/` dizini zorunlu runtime değildir; dağıtık sistem ve modüler monolith referansları sunar:
- **Tier-1:** [`core/rust/`](core/rust/README.md) (Edition 2024, Syn `RUST_ARCH001`, Axum `0.8`/CQRS, `clrinf-macros` CRUD, güvenlik/kimlik/health/limit katmanları, SQLite/PostgreSQL ve `clrinf-parsql` adaptörleri), [`core/csharp/`](core/csharp/README.md) (.NET 10, Roslyn `ARCH001–ARCH005`, `ClrinfCS.Generators` AOT CRUD, `EfCrudStore` / SQLite), [`core/typescript/`](core/typescript/README.md) (Bun, TS AST `ARCH_TS_001`, Event Inspector).
- **Deneysel / Akış Köprüsü:** [`core/elixir/`](core/elixir/README.md) (OTP çekirdek, AST `ARCH_EX_001-004`, NATS canlı akış köprüsü).

### 6. İsteğe Bağlı `parsql` Sinerjisi (Sıfır Kilitlenme, Üretim Çarpanı)
`clrinf`, **`parsql`'i hiçbir zaman zorunlu tutmaz** — projelerinizde SQLx, Diesel, SeaORM, EF Core, Prisma, Ecto veya bellek içi adaptörlerle bağımsız şekilde çalışır. Ancak isteğe bağlı olarak **`parsql 0.6.1`** ile eşleştirildiğinde (`clrinf-parsql` + `[parsql]`), birlikte uçtan uca bir üretim ve güvenlik çarpanı üretir:
- **Kaçışı olmayan derleme zamanı kullanıcı/kiracı izolasyonu:** `parsql.toml` içindeki `[scope.tables]` politikası derive struct'larını ve inline `sql_query!` / `sql_exec!` çağrılarını daha `cargo check` aşamasında korur; `clrinf doctor` varsa bu politikayı algılayıp `parsql_scope_policy` olarak raporlar.
- **Birleşik IDE, SARIF ve hook teşhisleri:** `clrinf verify` ve `clrinf lsp` (v2 canlı overlay desteği), `parsql --format json` şema/migration bulgularını `[[forbid]]`, `[[boundaries]]` ve olay drift kontrolleriyle tek çıktıda birleştirir.
- **Tip-güvenli sütunlar ve ACID Outbox:** `#[clrinf_crud(storage = "columns")]` tip-güvenli `parsql` CRUD struct'ları üretir; `clrinf_parsql::migrations::embedded()` SQLite/PostgreSQL/ScramDB outbox/idempotency/replay tablolarını getirir ve `CloudEventContract` olay sözleşmelerini doğrudan ACID transaction (`OutboxRelay`, `idempotency_middleware`) içine bağlar.
- **Gözlemlenebilirlik ve gecikme uyarılı health probe'ları:** `QueryObserver` kilitsiz `AtomicU64` `QueryMetrics` / `QueryMetricsSnapshot` metriklerini toplar; `AsyncSqliteProbe`, `PgPoolProbe` ve `ScramDbProbe` eşik üzeri gecikmelerde `with_degraded_threshold(Duration)` ile `HealthState::Degraded` bildirir.

---

## Depo Yapısı

| Dizin | Kapsam |
|---|---|
| [`tools/clrinf-codegen/`](tools/clrinf-codegen/README.md) | Tek-binary Rust CLI, AST/import analizörü, topoloji & drift motoru, modül adaptörü ve Meta MCP sunucusu |
| [`core/`](docs/architecture/core-and-adapters.md) | İsteğe bağlı Rust, C#, TypeScript ve Elixir referans çekirdekleri, AOT CRUD üreteci ve adaptörler |
| [`templates/`](templates/) | Minimal başlangıç şablonları ve `eticaret-showcase` referans monoliti |
| [`examples/guardrails-benchmark/`](examples/guardrails-benchmark/) | Tekrarlanabilir çok-dilli guardrail ve bağlam maliyeti benchmark örneği |
| [`tests/conformance/`](tests/conformance/README.md) | Tüm dillerin paylaştığı kanonik wire-format uyumluluk test verileri |

---

## Lisans

Bu proje [Apache License 2.0](LICENSE) altında lisanslanmıştır.
