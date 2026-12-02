---
name: clrinf-typescript
description: >-
  clrinf TypeScript / Bun (Bun 1.3.14) kullanım rehberi: @clrinf/core çalışma zamanı
  doğrulayıcıları, pipeRules & Result fonksiyonel kural motoru, bellek adaptörleri,
  Event Inspector ve ARCH_TS_001 / ARCH_TS_003 mimari linter.
  Use when building or auditing TypeScript / Bun services, rules, or Event Inspector integrations with clrinf.
---

# clrinf — TypeScript / Bun (1.3.14) Kullanım Özeti

`core/typescript` (`clrinfjs`), dışa aktarılan noktalarını doğrudan TypeScript kaynak kodu olarak sunar. Çekirdek import edildiğinde HTTP sunucusu veya NATS aboneliği başlatmaz.

## 1. Giriş Noktaları (Entry Points) ve Yan Etki Sınırları

| Giriş Noktası | Sorumluluk | Import Yan Etkisi |
| --- | --- | --- |
| `@clrinf/core` (`/core`) | `parseContext`, `parseError`, `parseEvent`, `createEvent`, `contextFromEvent`, `pipeRules`, `Result`, outbox/idempotency portları | Yok |
| `@clrinf/core/adapters` | Sınırlı, süreç içi bellek `IdempotencyStore` / `OutboxStore` adaptörleri | Yok |
| `@clrinf/core/inspector` | Inspector motoru ve açık `startInspector()` çağrısı | Çağrılana kadar yok |
| `@clrinf/core/linter` | TypeScript Compiler API AST linter (`ARCH_TS_001`, `ARCH_TS_003`) | Yok |
| `@clrinf/core/generator` | İzole AI iş kuralı + test üreticisi | Yok |
| `@clrinf/core/mcp` | JSON-RPC 2.0 stdio MCP sunucusu | Başlatılana kadar yok |

## 2. Çalışma Zamanı Doğrulaması ve Fonksiyonel Kural Motoru

- **`JSON.parse(...) as CloudEvent` yasaktır:** Gelen her dış veriyi `parseContext`, `parseError`, `parseEvent` ile doğrulayın (hatalı girdide `ValidationError`, maks. 64 iç içe seviye).
- **`throw` yerine `pipeRules` & `Result<T, E>`:** Servis ve kural dosyalarında ham `throw` kullanmayın; `rulePassed()` / `ruleFailed(...)` dönün ve `violationToErrorEnvelope(result.error, context)` ile kanonik hata zarfına çevirin.
- **Sayı sınırı:** JSON `number` tam sayı kesinliğini aşan kimlik/tutarlar için sözleşmede string tabanlı wire-format seçin.

```ts
import { pipeRules, rulePassed, ruleFailed, violationToErrorEnvelope, type Rule } from "@clrinf/core";

const checkPositiveTotal: Rule<{ id: string; total: number }> = (order) =>
  order.total <= 0 ? ruleFailed("INVALID_TOTAL", "Order total must be positive") : rulePassed();

const validateOrder = pipeRules(checkPositiveTotal);
const result = await validateOrder({ id: "ord-1", total: -10 });
if (result.isErr) {
  const errorEnvelope = violationToErrorEnvelope(result.error, context);
}
```

## 3. TypeScript AST Mimari Linter (`bun run lint:arch`)

- **`ARCH_TS_001`:** Kural ve servis dosyalarında ham `throw` ifadelerini yasaklar; monadik `Result<T, RuleViolation>` zorunludur.
- **`ARCH_TS_003`:** Ağır sınıf tabanlı MediatR/Dispatcher portlarını yasaklar; doğrudan fonksiyonel bileşimi (`pipeRules`) teşvik eder.

## 4. Detaylı Referans

- **Bellek Adaptör Sınırları, Brownfield Benimseme ve Event Inspector:** [reliability-and-inspector.md](./references/reliability-and-inspector.md)

## 5. Doğrulama Komutları

```bash
export CLRINF_CONFORMANCE_DIR="$PWD/tests/conformance/fixtures"
cd core/typescript
bun install --frozen-lockfile
bun run typecheck
bun run lint:arch
bun test
```
