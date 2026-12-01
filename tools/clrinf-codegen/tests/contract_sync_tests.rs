use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("clrinf-codegen must live at <repo>/tools/clrinf-codegen")
        .to_path_buf()
}

fn collect_shared_schemas(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read schema dir {}: {e}", dir.display()))
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_string();
            if name.starts_with('_') && name.ends_with(".schema.json") {
                let bytes = fs::read(&path)
                    .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
                Some((name, bytes))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

#[test]
fn language_contract_schemas_match_canonical_source_byte_for_byte() {
    let root = repo_root();
    let canonical_dir = root.join("tools/clrinf-codegen/schemas");
    let canonical = collect_shared_schemas(&canonical_dir);
    assert!(
        !canonical.is_empty(),
        "expected at least one _*.schema.json in {}",
        canonical_dir.display()
    );

    for lang in ["rust", "csharp", "typescript", "elixir"] {
        let lang_dir = root.join(format!("core/{lang}/contracts/schemas"));
        assert!(
            lang_dir.is_dir(),
            "missing language contracts schema directory: {}",
            lang_dir.display()
        );
        let lang_schemas = collect_shared_schemas(&lang_dir);

        let canonical_names: Vec<&str> = canonical.iter().map(|(n, _)| n.as_str()).collect();
        let lang_names: Vec<&str> = lang_schemas.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            lang_names,
            canonical_names,
            "schema file set mismatch in {}",
            lang_dir.display()
        );

        for ((name, expected_bytes), (_, actual_bytes)) in canonical.iter().zip(lang_schemas.iter())
        {
            assert_eq!(
                actual_bytes,
                expected_bytes,
                "contract schema '{}' in '{}' has drifted from '{}'",
                name,
                lang_dir.display(),
                canonical_dir.display()
            );
        }
    }
}
