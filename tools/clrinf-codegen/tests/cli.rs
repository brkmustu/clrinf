use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "clrinf-codegen-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_clrinf-codegen"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}
fn failure(output: Output, text: &str) {
    assert!(!output.status.success(), "Unexpected success: {:?}", output);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(text),
        "{:?}",
        output
    );
}
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut result = Vec::new();
    for entry in walkdir::WalkDir::new(dir).sort_by_file_name() {
        let e = entry.unwrap();
        if e.file_type().is_file() {
            let bytes = std::fs::read(e.path()).unwrap();
            let normalized: Vec<u8> = bytes
                .into_iter()
                .filter(|&b| b != b'\r')
                .collect();
            result.push((
                e.path().strip_prefix(dir).unwrap().to_path_buf(),
                normalized,
            ));
        }
    }
    result
}

#[test]
fn all_languages_match_golden_and_are_deterministic_outside_checkout() {
    let scratch = Scratch::new();
    let schema = root().join("tests/fixtures");
    let templates = root().join("templates");
    for name in ["first", "second"] {
        let output = scratch.0.join(name);
        let result = run(
            &[
                "generate",
                "--schema-dir",
                schema.to_str().unwrap(),
                "--templates-dir",
                templates.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
            ],
            &scratch.0,
        );
        assert!(result.status.success(), "{:?}", result);
    }
    assert_eq!(
        files(&scratch.0.join("first")),
        files(&scratch.0.join("second"))
    );
    assert_eq!(
        files(&scratch.0.join("first")),
        files(&root().join("tests/golden"))
    );
}

#[test]
fn rejects_missing_inputs_unknown_languages_and_fake_catalogs() {
    let scratch = Scratch::new();
    failure(
        run(&["validate", "--schema-dir", "missing"], &scratch.0),
        "Input path not found",
    );
    failure(run(&["template", "list"], &scratch.0), "--templates-dir");
    failure(
        run(&["new", "project", "--template", "../escape"], &scratch.0),
        "single directory name",
    );
    let templates = root().join("templates");
    failure(
        run(
            &[
                "generate",
                "--lang",
                "unknown",
                "--output",
                "out",
                "--templates-dir",
                templates.to_str().unwrap(),
            ],
            &scratch.0,
        ),
        "Unsupported language",
    );
}

#[test]
fn check_rejects_unsupported_shapes_and_invalid_schemas() {
    let scratch = Scratch::new();
    let path = scratch.0.join("Invalid.schema.json");
    for unsupported in [
        serde_json::json!({"$ref":"#/definitions/Thing"}),
        serde_json::json!({"type":["string","null"]}),
        serde_json::json!({"type":"string","oneOf":[{"const":"a"},{"const":"b"}]}),
        serde_json::json!({"type":"array","prefixItems":[{"type":"string"}]}),
    ] {
        let schema = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id":"https://example.test/Invalid",
            "type":"object",
            "properties":{"value":unsupported}
        });
        std::fs::write(&path, serde_json::to_vec(&schema).unwrap()).unwrap();
        failure(
            run(
                &["check", "--schema-dir", path.to_str().unwrap()],
                &scratch.0,
            ),
            "Unsupported model schema",
        );
    }
    std::fs::write(
        &path,
        r#"{"$id":"https://example.test/Invalid","type":"nonsense"}"#,
    )
    .unwrap();
    failure(
        run(
            &["validate", "--schema-dir", path.to_str().unwrap()],
            &scratch.0,
        ),
        "Invalid JSON Schema",
    );
}

#[test]
fn detects_duplicate_ids_and_normalized_names() {
    let scratch = Scratch::new();
    let fixture = std::fs::read(root().join("tests/fixtures/Record.v1.schema.json")).unwrap();
    std::fs::write(scratch.0.join("One.json"), &fixture).unwrap();
    std::fs::write(scratch.0.join("Two.json"), &fixture).unwrap();
    failure(
        run(
            &["check", "--schema-dir", scratch.0.to_str().unwrap()],
            &scratch.0,
        ),
        "Duplicate schema",
    );
}

#[test]
fn catalog_uses_sorted_manifests_and_scaffold_never_runs_quickstart() {
    let scratch = Scratch::new();
    let catalog = scratch.0.join("catalog");
    for name in ["zeta", "alpha"] {
        let entry = catalog.join(name);
        std::fs::create_dir_all(&entry).unwrap();
        let manifest = serde_json::json!({
            "name":name, "description":format!("{name} starter"), "language":"rust", "kind":"service",
            "capabilities":["in-process"], "quickstart":["touch SHOULD_NOT_EXIST"]
        });
        std::fs::write(
            entry.join("clrinf-template.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(entry.join("source.txt"), b"portable source").unwrap();
    }
    let result = run(
        &[
            "template",
            "list",
            "--templates-dir",
            catalog.to_str().unwrap(),
        ],
        &scratch.0,
    );
    assert!(result.status.success(), "{:?}", result);
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(text.find("alpha starter").unwrap() < text.find("zeta starter").unwrap());
    let result = run(
        &[
            "new",
            "new-project",
            "--template",
            "alpha",
            "--templates-dir",
            catalog.to_str().unwrap(),
        ],
        &scratch.0,
    );
    assert!(result.status.success(), "{:?}", result);
    assert_eq!(
        std::fs::read(scratch.0.join("new-project/source.txt")).unwrap(),
        b"portable source"
    );
    assert!(!scratch.0.join("SHOULD_NOT_EXIST").exists());
    assert!(!scratch.0.join("new-project/SHOULD_NOT_EXIST").exists());
    failure(
        run(
            &[
                "new",
                "new-project",
                "--template",
                "alpha",
                "--templates-dir",
                catalog.to_str().unwrap(),
            ],
            &scratch.0,
        ),
        "empty directory",
    );
    failure(
        run(
            &[
                "new",
                catalog.join("alpha/nested").to_str().unwrap(),
                "--template",
                "alpha",
                "--templates-dir",
                catalog.to_str().unwrap(),
            ],
            &scratch.0,
        ),
        "outside source",
    );
    assert!(!catalog.join("alpha/nested").exists());
}

#[test]
fn canonical_schemas_accept_shared_valid_and_reject_all_invalid_fixtures() {
    let repo = root().join("../..");
    let read_json = |path: PathBuf| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    };
    let valid = read_json(repo.join("tests/conformance/fixtures/valid.json"));
    let invalid = read_json(repo.join("tests/conformance/fixtures/invalid.json"));
    for (category, file) in [
        ("context", "_context"),
        ("error", "_error"),
        ("event", "_envelope"),
    ] {
        let schema = read_json(root().join(format!("schemas/{file}.schema.json")));
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        assert!(
            validator.is_valid(valid.get(category).expect("Missing valid fixture")),
            "{category}"
        );
        let cases = invalid
            .get(category)
            .expect("Missing invalid category")
            .as_array()
            .unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let value = case.get("value").expect("Missing invalid value");
            assert!(
                !validator.is_valid(value),
                "{category}: {}",
                case.get("name").unwrap()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_inputs_and_templates() {
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new();
    symlink(root().join("tests/fixtures"), scratch.0.join("schemas")).unwrap();
    failure(
        run(
            &[
                "check",
                "--schema-dir",
                scratch.0.join("schemas").to_str().unwrap(),
            ],
            &scratch.0,
        ),
        "Symlinked schema",
    );
    symlink(root(), scratch.0.join("escape")).unwrap();
    failure(
        run(
            &[
                "new",
                "out",
                "--template",
                "escape",
                "--templates-dir",
                scratch.0.to_str().unwrap(),
            ],
            &scratch.0,
        ),
        "symlink",
    );
    let output = scratch.0.join("output");
    std::fs::create_dir(&output).unwrap();
    let protected = scratch.0.join("protected.txt");
    std::fs::write(&protected, "unchanged").unwrap();
    symlink(&protected, output.join("record_v1.rs")).unwrap();
    failure(
        run(
            &[
                "generate",
                "--schema-dir",
                root().join("tests/fixtures").to_str().unwrap(),
                "--templates-dir",
                root().join("templates").to_str().unwrap(),
                "--lang",
                "rust",
                "--output",
                output.to_str().unwrap(),
            ],
            &scratch.0,
        ),
        "symlinked generation output",
    );
    assert_eq!(std::fs::read_to_string(protected).unwrap(), "unchanged");
}

#[test]
fn init_guardrails_bootstraps_brownfield_repo_and_passes_verify() {
    let scratch = Scratch::new();
    std::fs::create_dir_all(scratch.0.join("services/orders/src/domain")).unwrap();
    std::fs::create_dir_all(scratch.0.join("services/billing/src/domain")).unwrap();
    std::fs::write(
        scratch.0.join("services/orders/src/domain/order.rs"),
        "pub struct Order { pub id: String }\n",
    )
    .unwrap();
    std::fs::write(
        scratch.0.join("services/billing/src/domain/invoice.ts"),
        "export interface Invoice { id: string; }\n",
    )
    .unwrap();

    let init_out = run(&["init", "--guardrails", "--ci", "--path", "."], &scratch.0);
    assert!(
        init_out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&init_out.stdout),
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(scratch.0.join("clrinf.rules.toml").is_file());
    assert!(scratch.0.join("AGENTS.md").is_file());
    assert!(scratch.0.join(".cursor/rules/clrinf.mdc").is_file());
    assert!(scratch.0.join(".claude/settings.json").is_file());
    assert!(scratch.0.join(".github/workflows/clrinf-guardrails.yml").is_file());

    let verify_out = run(&["verify"], &scratch.0);
    assert!(
        verify_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );
}

#[test]
fn verify_sarif_format_and_output_file() {
    let scratch = Scratch::new();
    std::fs::create_dir_all(scratch.0.join("src/domain")).unwrap();
    std::fs::write(
        scratch.0.join("clrinf.rules.toml"),
        r#"[[forbid]]
id = "domain-no-infra"
scope = "imports"
paths = ["src/domain"]
pattern = "Infrastructure"
reason = "Domain must stay clean"
"#,
    )
    .unwrap();
    std::fs::write(
        scratch.0.join("src/domain/bad.cs"),
        "using App.Infrastructure.Db;\npublic class Order {}\n",
    )
    .unwrap();

    let sarif_path = scratch.0.join("reports/out.sarif");
    let out = run(
        &[
            "verify",
            "--path",
            ".",
            "--format",
            "sarif",
            "--output",
            sarif_path.to_str().unwrap(),
        ],
        &scratch.0,
    );
    assert!(!out.status.success(), "expected non-zero exit when verify fails");
    let raw = std::fs::read_to_string(&sarif_path).unwrap();
    let sarif: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    let results = sarif["runs"][0]["results"].as_array().unwrap();
    assert!(!results.is_empty());
    let uri = results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
        .as_str()
        .unwrap();
    assert!(!uri.contains('\\'), "SARIF URI must use forward slashes: {uri}");
    assert_eq!(uri, "src/domain/bad.cs");
}

#[test]
fn doctor_json_reports_health_checks() {
    let scratch = Scratch::new();
    std::fs::create_dir_all(scratch.0.join("services/orders/src/domain")).unwrap();
    std::fs::write(
        scratch.0.join("services/orders/src/domain/order.rs"),
        "pub struct Order { pub id: String }\n",
    )
    .unwrap();

    let init_out = run(&["init", "--guardrails", "--agent", "claude", "--path", "."], &scratch.0);
    assert!(
        init_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let doc_out = run(&["doctor", "--path", ".", "--json"], &scratch.0);
    assert!(
        doc_out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&doc_out.stdout),
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&doc_out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    let checks = report["checks"].as_array().unwrap();
    for expected in ["rules_file", "agents_sync", "hooks", "verify"] {
        let entry = checks
            .iter()
            .find(|c| c["name"] == expected)
            .unwrap_or_else(|| panic!("missing check {expected}"));
        assert_eq!(entry["status"], "pass", "check {expected}: {entry}");
    }
}

#[test]
fn doctor_fix_remediates_missing_agent_sync_and_hooks() {
    let scratch = Scratch::new();
    std::fs::write(
        scratch.0.join("clrinf.rules.toml"),
        "[generated]\nprotect = true\n",
    )
    .unwrap();

    let out = run(&["doctor", "--path", ".", "--fix", "--json"], &scratch.0);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert!(!report["fixed"].as_array().unwrap().is_empty());
    let checks = report["checks"].as_array().unwrap();
    for expected in ["rules_file", "agents_sync", "hooks", "verify"] {
        let entry = checks.iter().find(|c| c["name"] == expected).unwrap();
        assert_eq!(entry["status"], "pass", "check {expected}: {entry}");
    }
}

#[test]
fn lsp_stdio_publishes_forbid_diagnostic_on_did_open() {
    use std::io::Write;
    use std::process::Stdio;

    let scratch = Scratch::new();
    std::fs::create_dir_all(scratch.0.join("src/domain")).unwrap();
    std::fs::write(
        scratch.0.join("clrinf.rules.toml"),
        r#"[[forbid]]
id = "domain-no-infra"
scope = "imports"
paths = ["src/domain"]
pattern = "Infrastructure"
reason = "Domain must stay clean"
"#,
    )
    .unwrap();
    let bad = scratch.0.join("src/domain/bad.cs");
    std::fs::write(&bad, "using App.Infrastructure.Db;\npublic class Bad {}\n").unwrap();

    let to_uri = |p: &Path| {
        let s = p.to_string_lossy();
        let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
        if trimmed.starts_with('/') {
            format!("file://{trimmed}")
        } else {
            format!("file:///{trimmed}")
        }
    };
    let root_uri = to_uri(&scratch.0);
    let file_uri = to_uri(&bad);

    let mut child = Command::new(env!("CARGO_BIN_EXE_clrinf-codegen"))
        .args(["lsp", "--path", "."])
        .current_dir(&scratch.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let send = |w: &mut std::process::ChildStdin, val: serde_json::Value| {
        let body = serde_json::to_vec(&val).unwrap();
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        w.write_all(header.as_bytes()).unwrap();
        w.write_all(&body).unwrap();
        w.flush().unwrap();
    };

    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        }),
    );
    send(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    );
    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": file_uri,
                    "languageId": "csharp",
                    "version": 1,
                    "text": "using App.Infrastructure.Db;\npublic class Bad {}\n"
                }
            }
        }),
    );
    send(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown" }),
    );
    send(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "method": "exit" }),
    );
    drop(stdin);

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("RULE_FORBIDDEN_DEPENDENCY"),
        "expected diagnostic in LSP stdout, got:\n{stdout}"
    );
}

#[test]
fn clrinf_binary_exposes_version_and_verify_help() {
    let ver = std::process::Command::new(env!("CARGO_BIN_EXE_clrinf"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(ver.status.success(), "stderr: {}", String::from_utf8_lossy(&ver.stderr));
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.contains("clrinf"), "unexpected --version output: {ver_out}");

    let help = std::process::Command::new(env!("CARGO_BIN_EXE_clrinf"))
        .args(["verify", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success(), "stderr: {}", String::from_utf8_lossy(&help.stderr));
}
