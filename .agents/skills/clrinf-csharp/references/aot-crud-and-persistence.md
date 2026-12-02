# C# AOT CRUD Üreteci, Kalıcılık ve Modüler Yerleşim

## 1. Derleme Zamanı AOT CRUD (`[GenerateCrudEndpoints]`)

Disk üzerinde yalnızca entity sınıfı, hook kuralları ve eject edilmiş işlemler kalır (sıfır reflection, 0 trim/AOT uyarısı):

```csharp
[GenerateCrudEndpoints]
public class Category : ITenantScoped
{
    public int Id { get; set; }
    public string Name { get; set; } = string.Empty;
    [CrudIgnore] public string TenantId { get; set; } = "default";
}
```

- **Hook Kuralı Ekleme:** `clrinf rule new ActiveProductsCheck --lang csharp --entity Category --on before-delete` (`IBeforeDeleteRule<Category>` üretir; `CrudRuleRunner` hatayı HTTP 422 `ErrorEnvelope` olarak döner).
- **Eject & Harita:**
  - `clrinfcs crud-map --json` (veya `clrinf-codegen crud-map --json`)
  - `clrinfcs eject Category --operation Update` (`UpdateCategoryHandler.cs` / `UpdateCategoryEndpoint.cs` dosyalarını çıkarır ve öznitelikten işlemi düşürür)
- **Dispatcher Seçimi:** `[GenerateCrudEndpoints(Dispatcher = ...)]` > `Directory.Build.props` içindeki `ClrinfCrudDispatcher` > `Native` (`FrozenDictionary`, zero-allocation). Seçenekler: `native`, `mediatr`, `mediatornet`.
- **HTTP Eşlemeleri & Tanılar:** Not found → `404`, `BusinessRuleViolationException` → `422`, `CrudConflictException` → `409`. Derleyici tanıları: `CLRCRUD001` (eksik `Id`), `CLRCRUD002` (hariç tutulan işlem elle tanımlanmamış), `CLRCRUD003` (seçilen `Mediator.Net` paketi çözülemiyor).

## 2. Dayanıklı Yerel İşlemler (`SqliteStore` ve `EfCrudStore`)

`SqliteStore.Execute(context, tx => ...)` tek SQLite bağlantısı ve tek immediate transaction içinde **tenant kapsamlı durum**, **inbox** ve **outbox** yazar:

```csharp
store.Execute(context, tx =>
{
    if (!tx.TryAccept("projection", incoming))
        return false; // Bu tenant ve tüketici tarafından zaten uygulanmış.
    tx.Set("documents/42", "approved");
    tx.Enqueue(CloudEvent.Create(context, "clrinf/documents",
        "com.clrinf.documents.DocumentApproved.v1",
        JsonSerializer.SerializeToElement(new { document_id = "42" })));
    return true;
});
```

- **Senkron Callback Kuralı:** `Execute` geri çağrısı bilerek senkrondur — içine **asla `async` callback geçmeyin**, `tx` nesnesini dışarı sızdırmayın, iç içe transaction açmayın ve ağ I/O yapmayın.
- **İçerik Farklılığı (`TryAccept`):** `TryAccept(consumer, envelope)` yapısal JSON eşitliği kontrol eder (alan sırasını ve UTC offset'ini normalize eder). Farklı payload gelirse `InboxConflictException` (HTTP `409 IDEMPOTENCY_CONFLICT`) fırlatarak işlemi geri alır.
- **Outbox Yayınlama (`At-Least-Once`):** Commit sonrası `Claim(context, limit, lease)` ile al → transport'a gönder → `Complete(context, delivery)` veya hata için `Abandon(context, delivery, retryDelay)`.
- **EF Core Sınırı:** `SqliteStore` harici bir EF Core veritabanıyla transaction paylaşmaz; ilişkisel veritabanında iş verisi ve outbox kayıtları aynı veritabanı transaction'ına yazılmalıdır. AOT CRUD için `EfCrudStore<TEntity, TKey, TDbContext>` tenant izolasyonlu okuma/yazma sunar.

## 3. Modüler Monolith Yerleşim Stratejileri

- **Containerized Modules:** `codegen.toml` içinde `[backend.structure] folder_name = "Modules"` ayarıyla modüller `Modules/<Module>/` altında toplanır (`CrmMonolith` örneği).
- **Direct Bounded Contexts:** `folder_name` verilmezse bounded context'ler doğrudan kökte (`Catalog/`, `Inventory/`, `Orders/`) yer alır (`EcommerceMonolith` örneği).
- **Modül Desenleri (`--pattern`):** `flat` (varsayılan: `<Module>Objects.cs`, `<Module>Rules.cs`, `<Module>Handlers.cs`, `<Module>Module.cs`) veya `basic` (tek `<Module>Module.cs`).
