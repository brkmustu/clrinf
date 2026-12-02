---
name: clrinf
description: >-
  clrinf mimari koruma (guardrails), sözleşme öncelikli olay topolojisi, modül adaptasyonu,
  Meta MCP sunucusu ve çok dilli (Rust, C#, TypeScript, Elixir) kullanım rehberi.
  Use when installing or configuring clrinf, writing clrinf.rules.toml, running clrinf init/doctor/verify/plan/lsp/mcp,
  generating polyglot CloudEvents contracts, adopting modules, or choosing a language-specific clrinf skill.
---

# clrinf — Kullanım ve Yönlendirme Özeti

**clrinf**, yapay zeka ajanlarını ve dağıtık/modüler monolith ekiplerini tek kaynaklı (`clrinf.rules.toml`) mimari sınırlar içinde tutan tek ikili (single-binary) Rust CLI ve Meta MCP sunucusudur. Runtime kilitlemesi yoktur; mevcut projeye 5 dakikada eklenir.

## 1. Hızlı Kurulum (5 Dakika)

- **Linux / macOS:** `curl -fsSL https://raw.githubusercontent.com/brkmustu/clrinf/master/install.sh | bash`
- **Windows (PowerShell):** `irm https://raw.githubusercontent.com/brkmustu/clrinf/master/install.ps1 | iex`
- **Kaynaktan derleme (`clrinf` + `clrinf-codegen` ikilileri):**
  `cargo install --path tools/clrinf-codegen` (veya `--manifest-path tools/clrinf-codegen/Cargo.toml`)

```bash
clrinf init --guardrails --ci   # Depoyu tarar; clrinf.rules.toml, ajan kuralları, hook ve CI üretir
clrinf doctor --fix             # Kuralları, sync/hook durumunu, şemaları ve verify'ı denetler/onarır
clrinf verify                   # Tam repo doğrulaması (--changed yalnız değişen dosyalar için)
```

## 2. Hangi Dil / Görev İçin Hangi Skill?

| İhtiyaç / Dil | Yüklenecek Kaynak | Odak |
| --- | --- | --- |
| **Rust** (Edition 2024, Axum 0.8) | Skill: `clrinf-rust` | `clrinf-core`, `clrinf-macros` (`#[derive(ClrinfCrud)]`), `clrinf-adapters`, `clrinf-parsql`, `RUST_ARCH001` |
| **C#** (.NET 10, Native AOT) | Skill: `clrinf-csharp` | `ClrinfCS.Core`, `ClrinfCS.Generators` (`[GenerateCrudEndpoints]`), `SqliteStore`, `ARCH001`–`005` |
| **TypeScript** (Bun 1.3.14) | Skill: `clrinf-typescript` | `@clrinf/core`, `pipeRules`/`Result`, bellek adaptörleri, Event Inspector, `ARCH_TS_001`/`003` |
| **Elixir** (OTP 1.16+, Deneysel) | Skill: `clrinf-elixir` | `Clrinfex.Core`, `CLRINF_MODE=core`, HTTP/NATS köprüsü, `ARCH_EX_001`–`004` |
| **`clrinf.rules.toml`, Hook & LSP** | [guardrails-and-rules.md](./references/guardrails-and-rules.md) | `[[forbid]]`, `[[boundaries]]`, `[generated]`, `[parsql]`, IDE LSP 3.17, SARIF |
| **Olay Sözleşmeleri & Modül Kataloğu** | [events-and-topology.md](./references/events-and-topology.md) | JSON Schema, `generate-pubsub`, `topology drift/impact`, `clrinf plan`, `module adopt` |
| **MCP Profilleri & CI / Worker** | [mcp-and-ci.md](./references/mcp-and-ci.md) | `clrinf mcp --profile lean|events|full`, kaynaklar (`clrinf://...`), GitHub Actions |

## 3. Temel CLI Komut Özeti

| Komut | Amaç |
| --- | --- |
| `clrinf init --guardrails [--ci]` | Mevcut projede otomatik keşif + `clrinf.rules.toml` + `agents sync` + hook + CI |
| `clrinf doctor [--fix] [--json]` | Kurallar, ajan dosyaları, hook'lar, şemalar ve worker'lar için tanı raporu |
| `clrinf agents sync [--check]` | `clrinf.rules.toml` içeriğini `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.cursor/rules/clrinf.mdc` dosyalarına yazar |
| `clrinf hook install --agent all` | Claude Code, Cursor, Antigravity ve `git pre-commit` hook'larını kurar |
| `clrinf verify [--changed]` | Topoloji + drift + `[[forbid]]` + `[[boundaries]]` + `[generated]` + `[parsql]` kapılarını çalıştırır |
| `clrinf lsp` | Editörler için bağımlılıksız LSP 3.17 stdio tanılama sunucusunu başlatır |
| `clrinf plan <event> --service <s> --role publisher|subscriber [--apply]` | Mekanik iskele/şema işini yapıp ajana dar JSON bağlamı (`fill_in`, `read_these`, `do_not_edit`) döner |
| `clrinf mcp --profile lean|events|full` | Token-tasarruflu Meta MCP JSON-RPC 2.0 stdio sunucusunu başlatır |
| `clrinf catalog` / `clrinf module adopt` | Hazır domain/altyapı modüllerini `--mode raw` veya `--mode wired` ile projeye aktarır |
| `clrinf crud-map` / `clrinf eject <Entity> --operation <Op>` | Derleme zamanı CRUD haritasını gösterir veya tek bir işlemi fiziksel dosyaya çıkarır |

## 4. 4 Dilde Ortak Wire-Format Değişmezleri (Invariants)

- **`RequestContext`:** `tenant_id`, `correlation_id`, `causation_id` zorunludur. Kimliği doğrulanmamış HTTP başlığı veya olay yükü tek başına yetki kanıtı değildir; tenant kimliğini giriş katmanında doğrulayın.
- **`ErrorEnvelope`:** `error_code`, `message`, `correlation_id`, `tenant_id`, `retryable` (+ isteğe bağlı `details` JSON nesnesi). Ham stack trace veya dahili DB hatası sızdırılmaz.
- **CloudEvents 1.0:** `specversion: "1.0"`, `datacontenttype: "application/json"`, `id`, `source`, `type`, RFC3339 `time`, `tenantid`, `correlationid`, `causationid`, nesne tipinde `data`. `is_error` ve `is_compensation` bool bayrakları açık taşınır; olay adından çıkarım yapılmaz.

## 5. Doğrulama Kontrol Listesi

Değişikliklerden sonra çalıştırın:
1. `clrinf doctor` (sıfır hata beklenir)
2. `clrinf verify` (tüm kural, topoloji ve opsiyonel `parsql` kapıları geçmeli)
3. `clrinf agents sync --check` (ajan talimat dosyaları güncel olmalı)
