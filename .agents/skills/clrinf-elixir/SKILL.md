---
name: clrinf-elixir
description: >-
  clrinf Elixir / OTP (Elixir 1.16+, clrinfex — Deneysel / Streaming Bridge) kullanım rehberi:
  Clrinfex.Core.{Context, Error, CloudEvent, Result}, CLRINF_MODE=core, HTTP/NATS köprüsü,
  GenServer bellek adaptörü ve ARCH_EX_001-ARCH_EX_004 mimari kuralları.
  Use when working with core/elixir or clrinfex OTP modules, streaming bridges, or Elixir architectural linting.
---

# clrinf — Elixir / OTP (1.16+) Kullanım Özeti

`core/elixir` (`clrinfex`, **Experimental / Streaming Bridge**), modüler monolith'ler ve dağıtık uygulamalar için Elixir çekirdeği ve isteğe bağlı canlı NATS akış köprüsü sağlar. Çekirdek; veritabanı, kimlik sağlayıcı veya saga motoru zorunlu kılmaz. Tam Erlang/OTP kurulumu (`public_key`, `ssl`, `inets`) gereklidir.

## 1. Çekirdek API (`Clrinfex.Core`)

`Context`, `Error` ve `CloudEvent` string-anahtarlı JSON haritalarını doğrular ve `{:ok, value}` veya `{:error, standard_error_envelope}` döner (`Result.map/2`, `Result.bind/2` veya `with`):

```elixir
alias Clrinfex.Core.{Context, CloudEvent}

with {:ok, context} <- Context.new("tenant-1", "workflow-1", "request-1"),
     {:ok, event} <- CloudEvent.new(
       context, "clrinf/documents", "com.clrinf.documents.Changed.v1",
       %{"document_id" => "doc-1"}
     ) do
  CloudEvent.encode(event)
end
```

- Hatalı veya eksik üst veride doğrulama hataları açıkça `"unknown"` tanımlayıcıları kullanır; bunlar iş bağlamı değildir.
- Üst veri kimlik doğrulama değildir; tenant kimliği giriş ve depolama katmanında doğrulanmalıdır.

## 2. Çalışma Modları

- **Saf Süreç İçi (`CLRINF_MODE=core`):** HTTP dinleyicisi, presence ve NATS köprüsü olmadan boş supervisor başlatır:
  `CLRINF_MODE=core mix run examples/monolith.exs`
- **HTTP ve Canlı Akış (`NATS_URL=''` veya broker URL):** `mix run --no-halt`

## 3. Elixir AST Mimari Kuralları (`mix clrinfex.lint`)

| Kod | Kural |
| --- | --- |
| `ARCH_EX_001` | `GenServer` callback'lerinde `@impl true` (veya `@impl GenServer`) zorunludur |
| `ARCH_EX_002` | Saf domain ve handler'larda `raise`/`throw` yasaktır; `{:ok, _} \| {:error, _}` dönülmelidir |
| `ARCH_EX_003` | Domain/handler/worker içinde gözetimsiz çıplak `spawn` veya `Task.start` yasaktır |
| `ARCH_EX_004` | Saf domain içinde `IO.puts`, `Process.sleep`, `:timer.sleep`, `System.cmd` yan etkileri yasaktır |

## 4. Detaylı Referans & Bağımlılık Uyarısı

- **HTTP/NATS Streaming Köprüsü ve Depolama Sınırları:** [streaming-and-storage.md](./references/streaming-and-storage.md)
- **Güvenlik Notu:** `core/elixir` içindeki kilitli `cowlib 2.20.0` için `mix hex.audit` üzerinde çözümlenmemiş `EEF-CVE-2026-43971`, `EEF-CVE-2026-43966`, `EEF-CVE-2026-43969` uyarıları bulunmaktadır; uyumlu kararlı sürüm çıktığında güncellenmelidir.

## 5. Doğrulama Komutları

```bash
export CLRINF_CONFORMANCE_DIR="$PWD/tests/conformance/fixtures"
cd core/elixir
mix deps.get
mix compile --warnings-as-errors
mix test --no-start --warnings-as-errors
mix clrinfex.lint
```
