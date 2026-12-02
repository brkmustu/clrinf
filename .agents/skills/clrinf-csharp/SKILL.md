---
name: clrinf-csharp
description: >-
  clrinf C# (.NET 10, Native AOT) kullanım rehberi: ClrinfCS.Core, ClrinfCS.Generators
  ([GenerateCrudEndpoints]), Native FrozenDictionary Dispatcher, IBusinessRule,
  SqliteStore / EfCrudStore ve Roslyn ARCH001-ARCH005 analizörleri.
  Use when building, scaffolding, or auditing .NET 10 / C# services or modular monoliths with clrinf.
---

# clrinf — C# (.NET 10, Native AOT) Kullanım Özeti

`core/csharp` (`clrinfcs`), **.NET 10** hedefleyen yeniden kullanılabilir çekirdek/adaptörleri, derleme zamanı AOT CRUD kaynak üretecini ve Roslyn mimari analizörlerini içerir. Çekirdeği kullanmak kod üretimi, CQRS, EF Core veya servis bölünmesi gerektirmez.

## 1. Proje Haritası

| Proje | Sorumluluk |
| --- | --- |
| `src/ClrinfCS.Core` | `RequestContext`, `ErrorEnvelope`, `CloudEvent`, `Dispatcher.Builder`, `IBusinessRule<T>`, tenant/inbox/outbox portları |
| `src/ClrinfCS.Generators` | Native AOT uyumlu derleme zamanı CRUD handler, DTO, Minimal API endpoint ve JSON/OpenAPI üreteci |
| `src/ClrinfCS.Adapters.Sqlite` | `Microsoft.Data.Sqlite` ile dayanıklı tek-transaction state + inbox + outbox adaptörü |
| `src/ClrinfCS.Adapters.EfCore` | `EfCrudStore<TEntity, TKey, TDbContext>` (tenant kapsamlı okuma/yazma) |
| `src/ClrinfCS` / `ClrinfCS.OpenApi` | Roslyn AST worker CLI (`clrinfcs lint`, `eject`, `crud-map`) ve native OpenAPI desteği |

Projeye ekleme:
```bash
dotnet add YourApp.csproj reference /path/to/core/csharp/src/ClrinfCS.Core/ClrinfCS.Core.csproj
dotnet add YourApp.csproj reference /path/to/core/csharp/src/ClrinfCS.Adapters.Sqlite/ClrinfCS.Adapters.Sqlite.csproj
```

## 2. Sözleşmeler, Dispatcher ve İş Kuralları

- **Giriş doğrulaması:** Gelen JSON için her zaman `ContractJson.Deserialize<T>` kullanın; payload kopyalanır ve ortak sözleşme değişmezleri denetlenir.
- **Bağlam üretimi:** `RequestContext(authenticatedTenant, correlationId, requestId)` **doğrulanmış kimlikten** oluşturulmalıdır (güvenilmeyen header'dan değil). `CloudEvent.ToContext()` tüketilen olayın ID'sini yeni `causation_id` yapar.
- **İş kuralları (`IBusinessRule<T>`):** Kurallar `Priority` sırasıyla `BusinessRulePipelineBehavior` içinde çalışır; ilk hatada kısa devre yaparak `BusinessRuleViolationException` fırlatır ve `ToErrorEnvelope(context)` ile standart hata zarfına dönüşür.

## 3. Roslyn Mimari Analizörleri (`clrinfcs lint`)

| Kod | Kural |
| --- | --- |
| `ARCH001` | `Domain` katmanında EF Core, ASP.NET Core veya Infrastructure bağımlılığı yasaktır |
| `ARCH002` | `Rules/` altındaki kural sınıfları `IBusinessRule<T>` veya `IBefore{Create\|Update\|Delete}Rule<T>` uygulamalıdır |
| `ARCH003` | Controller/endpoint içine doğrudan `DbContext` enjekte edilemez; `IDispatcher` veya uygulama servisi zorunludur |
| `ARCH004` | CQRS Command/Query sınıfları `IRequest<TResponse>` uygulamalıdır |
| `ARCH005` | Hook sınıfları `Rules/` altında bulunmalı ve bir hook arayüzü uygulamalıdır |

## 4. Detaylı Referans

- **AOT CRUD (`[GenerateCrudEndpoints]`), `SqliteStore`, EF Core ve Modüler Yerleşim:** [aot-crud-and-persistence.md](./references/aot-crud-and-persistence.md)

## 5. Doğrulama Komutları

```bash
export CLRINF_CONFORMANCE_DIR="$PWD/tests/conformance/fixtures"
dotnet build core/csharp/clrinf.slnx -c Release
dotnet test core/csharp/tests/ClrinfCS.Tests/ClrinfCS.Tests.csproj -c Release
clrinf-codegen lint --lang csharp
```
