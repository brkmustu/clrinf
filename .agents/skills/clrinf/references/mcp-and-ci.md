# Meta MCP Profilleri, Kaynaklar, Federe Worker'lar ve CI

## 1. Meta MCP Sunucusu (`clrinf mcp`)

`clrinf`, JSON-RPC 2.0 stdio üzerinden çalışan merkezi bir Meta MCP sunucusu sağlar.

| Profil | Araç Sayısı | Kullanım Senaryosu |
| --- | ---: | --- |
| `full` (varsayılan) | 28 | Tüm ekosistem, modül kataloğu, kod üretimi ve yönetişim araçları (`clrinf_doctor`, `clrinf_verify`, `clrinf_list_catalog`, `clrinf_adopt_module`, `clrinf_lint_architecture`, ...) |
| `events` | 15 | Olay sözleşmeleri, topoloji ve `clrinf_doctor` araçları |
| `lean` | 10 | Küçük / yerel modeller (SLM) için niyet odaklı dar araç seti (`clrinf_plan_change`, `clrinf_verify`, `clrinf_crud_map`, `clrinf_crud_eject`, ...) |

- **Öncelik sırası:** `--profile` > `CLRINF_MCP_PROFILE` > `clrinf.rules.toml` `[mcp]` > `full`.
- Etkin profil dışındaki bir aracı çağırmak açık hata döndürür.

### Salt Okunur MCP Kaynakları (`resources/list`, `resources/read`)
- `clrinf://rules` — Etkin `clrinf.rules.toml` kısıtları
- `clrinf://health` — `clrinf doctor` canlı JSON sağlık raporu
- `clrinf://topology` — Servisler arası olay topolojisi ASCII grafiği ve tanıları

## 2. Federe Dil Worker Modeli

`clrinf-codegen` (veya `clrinf`) dil bazlı AST linter ve üretici işlemlerini ilgili worker'a devreder:
- **Rust:** `clrinf-cli` (`clrinfrs`)
- **C#:** `ClrinfCS` (.NET 10 / Roslyn)
- **TypeScript:** Bun + `@clrinf/core/linter`

```bash
clrinf worker check                        # PATH ve yerel checkout worker'larını denetler
clrinf lint --lang all                     # Roslyn, Syn ve TS AST mimari taraması
clrinf rule new CheckMaxDiscount --lang all --entity Order
```

## 3. GitHub Actions CI ve Code Scanning (SARIF)

```yaml
- uses: brkmustu/clrinf@v0.2.1
  with:
    report-base-ref: origin/main
    sarif-file: clrinf.sarif

- uses: github/codeql-action/upload-sarif@v3
  if: always()
  with:
    sarif_file: clrinf.sarif
```

Manuel CI adımları için:
1. `clrinf agents sync --check` (talimat drift kontrolü)
2. `clrinf verify --format sarif --output clrinf.sarif`
3. `clrinf topology report --fail-on-breaking`
