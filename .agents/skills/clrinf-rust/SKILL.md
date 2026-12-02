---
name: clrinf-rust
description: >-
  clrinf Rust (Edition 2024, Axum 0.8) kullanım rehberi: clrinf-core, clrinf-macros
  (#[derive(ClrinfCrud)]), clrinf-adapters (HTTP, auth, güvenlik, outbox/idempotency),
  isteğe bağlı clrinf-parsql entegrasyonu ve RUST_ARCH001 mimari linter.
  Use when building, reviewing, or refactoring Rust services or modular monoliths with clrinf.
---

# clrinf — Rust Kullanım Özeti (Edition 2024, Axum 0.8)

`core/rust` (`clrinfrs`) çok paketli bir Cargo workspace'idir. `clrinf-core` sıfır web (Axum) ve sıfır veritabanı bağımlılığı taşır; HTTP, güvenlik ve depolama adaptörleri ayrı katmanlardır.

## 1. Crate Haritası

| Crate | Sorumluluk |
| --- | --- |
| `clrinf-core` | `RequestContext`, `Clock`, `ErrorEnvelope`, `CloudEventEnvelope`, `CloudEventContract`, `RulePipeline<T>`, CRUD/Replay/Outbox/Idempotency/Health trait'leri |
| `clrinf-macros` | `#[derive(ClrinfCrud)]`, `#[clrinf_crud(..., storage = "columns")]`, `#[crud_ignore]`, `#[crud_version]` |
| `clrinf-adapters` | Axum `0.8` middleware, `AppError`, auth/güvenlik (`OriginAllowlist`, JWT, HMAC), `OutboxRelay`, `idempotency_middleware`, `health_router`, `CrudRouterBuilder` |
| `clrinf-parsql` | İsteğe bağlı `parsql 0.6.1` kalıcılık eşlikçisi (`sqlite`, `postgres`, `scramdb`, `scramdb-tls`, `default-features = false` worker modu) |
| `clrinf-cli` (`clrinfrs`) | Syn AST linter (`RUST_ARCH001`), proje üretici (`axum = "0.8"`), `crud-map`, `eject`, AI kural üreteci |

## 2. İş Kuralları ve Mimari Linter (`RUST_ARCH001`)

Domain ve kural dosyalarında `panic!`, `unwrap()` ve `expect()` yerine `RulePipeline<T>` ve `RuleResult` kullanın:

```rust
use async_trait::async_trait;
use clrinf_core::rules::{BusinessRule, RulePipeline, RuleResult};
use clrinf_core::RequestContext;

pub struct CheckMinimumOrderAmount;

#[async_trait]
impl BusinessRule<Order> for CheckMinimumOrderAmount {
    fn priority(&self) -> i32 { 1 }
    async fn evaluate(&self, order: &Order, _ctx: &RequestContext) -> RuleResult {
        if order.total < 50.0 {
            RuleResult::failed("MIN_AMOUNT_NOT_MET", "Order total must be at least 50.00")
        } else {
            RuleResult::success()
        }
    }
}
```

- Hata durumunda `violation.to_error_envelope(&ctx)?` standart `ErrorEnvelope` döner.
- Linter çalıştırma: `clrinf-codegen lint --lang rust` (veya `clrinfrs lint`).

## 3. Detaylı Referanslar

- **HTTP, Auth, Güvenlik ve Adaptörler:** [http-and-security.md](./references/http-and-security.md)
- **Derleme Zamanı CRUD (`ClrinfCrud`) ve İsteğe Bağlı `parsql` Sinerjisi:** [aot-crud-and-parsql.md](./references/aot-crud-and-parsql.md)

## 4. Hızlı Başlangıç ve Doğrulama

- **Güvenli doğrulama sınırı:** Varsayılan doğrulama komutları (`cargo test`, `cargo clippy`, `cargo fmt --check`, `clrinfrs lint`) yerel ve zararsızdır. Canlı/üretim veritabanlarına şema değişikliği veya canlı DB testi kullanıcı onayı olmadan çalıştırılmaz.

```bash
export CLRINF_CONFORMANCE_DIR="$PWD/tests/conformance/fixtures"
cargo test --manifest-path core/rust/Cargo.toml --workspace
cargo clippy --manifest-path core/rust/Cargo.toml --workspace --all-targets -- -D warnings
cargo fmt --manifest-path core/rust/Cargo.toml --all -- --check

# Örnek monolith ve HTTP servisini çalıştırma:
cargo run --manifest-path core/rust/Cargo.toml -p clrinf-generic --bin monolith
cargo run --manifest-path core/rust/Cargo.toml -p clrinf-generic --bin http-service
```
