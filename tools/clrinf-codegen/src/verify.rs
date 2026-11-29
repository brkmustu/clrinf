//! Unified project verification: topology, drift, dependency rules.
//!
//! Used by `clrinf verify` (CI / pre-commit), by the agent edit hook (single
//! changed file) and by the MCP `clrinf_verify` tool. With `only` set, just
//! the checks relevant to those files run, which keeps it fast enough to run
//! after every agent edit.

use crate::drift::{self, ServiceSource};
use crate::rules::{self, ParsqlVerifyConfig, Rules, DEFAULT_SCHEMA_DIR};
use crate::scan::load_source;
use crate::topology::{IssueSeverity, TopologyValidator};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyIssue {
    pub source: String,
    pub severity: IssueSeverity,
    pub code: String,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub is_valid: bool,
    pub checks: Vec<String>,
    pub issues: Vec<VerifyIssue>,
}

impl VerifyReport {
    pub fn errors_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == IssueSeverity::Error)
            .count()
    }

    pub fn format_text(&self, errors_only: bool) -> String {
        let mut out = String::new();
        for i in &self.issues {
            if errors_only && i.severity != IssueSeverity::Error {
                continue;
            }
            let icon = match i.severity {
                IssueSeverity::Warning => "WARN",
                IssueSeverity::Error => "FAIL",
            };
            let loc = match (&i.file, i.line) {
                (Some(f), Some(l)) => format!(" ({f}:{l})"),
                (Some(f), None) => format!(" ({f})"),
                _ => String::new(),
            };
            out.push_str(&format!("[{icon}] {} {}{loc}\n", i.code, i.message));
        }
        out
    }

    /// Emit a SARIF 2.1.0 report suitable for GitHub Code Scanning (`upload-sarif`).
    pub fn to_sarif(&self) -> serde_json::Value {
        let mut seen_rules = HashSet::new();
        let mut rules = Vec::new();
        let mut results = Vec::new();

        for issue in &self.issues {
            let level = match issue.severity {
                IssueSeverity::Error => "error",
                IssueSeverity::Warning => "warning",
            };
            if seen_rules.insert(issue.code.as_str()) {
                rules.push(serde_json::json!({
                    "id": issue.code,
                    "name": issue.code,
                    "shortDescription": { "text": sarif_rule_description(&issue.code) },
                    "defaultConfiguration": { "level": level }
                }));
            }

            let mut result = serde_json::json!({
                "ruleId": issue.code,
                "level": level,
                "message": { "text": issue.message }
            });
            if let Some(file) = &issue.file {
                let uri = file.replace('\\', "/");
                let start_line = issue.line.unwrap_or(1).max(1);
                result["locations"] = serde_json::json!([{
                    "physicalLocation": {
                        "artifactLocation": { "uri": uri },
                        "region": { "startLine": start_line }
                    }
                }]);
            }
            results.push(result);
        }

        serde_json::json!({
            "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
            "version": "2.1.0",
            "runs": [{
                "tool": {
                    "driver": {
                        "name": "clrinf",
                        "version": env!("CARGO_PKG_VERSION"),
                        "informationUri": "https://github.com/brkmustu/clrinf",
                        "rules": rules
                    }
                },
                "results": results
            }]
        })
    }
}

fn sarif_rule_description(code: &str) -> &str {
    match code {
        "RULE_FORBIDDEN_DEPENDENCY" => "Architectural dependency rule violation",
        "RULE_MODULE_BOUNDARY_VIOLATION" => "Cross-module boundary violation",
        "RULE_GENERATED_FILE_MODIFIED" => "Manual edit to generated file",
        "DRIFT_UNDECLARED_PUBLISH" => "Service publishes an event not declared in x-published-by",
        "DRIFT_UNDECLARED_SUBSCRIBE" => "Service handles an event not declared in x-subscribed-by",
        "DRIFT_MISSING_PUBLISHER_USAGE" => "Declared publisher has no matching code usage",
        "DRIFT_MISSING_SUBSCRIBER_IMPL" => "Declared subscriber has no matching handler usage",
        "DRIFT_RAW_OUTBOX_WRITE" => "Direct outbox write bypassing generated publisher",
        "DRIFT_UNKNOWN_ANNOTATED_EVENT" => "Source annotation references an unknown event schema",
        "TOPOLOGY_DEAD_EVENT" => "Event is missing a publisher or subscriber",
        "TOPOLOGY_ORPHAN_SUBSCRIBER" => "Subscriber listens to an event with no publisher",
        "TOPOLOGY_UPCASTER_MISSING" => {
            "Multiple schema versions exist without a registered upcaster"
        }
        "VERIFY_SCHEMA_ERROR" => "Schema loading or topology validation error",
        other => other,
    }
}

fn inside(file: &Path, dir: &Path) -> bool {
    match (file.canonicalize(), dir.canonicalize()) {
        (Ok(f), Ok(d)) => f.starts_with(d),
        _ => file.starts_with(dir),
    }
}

pub fn run(root: &Path, only: Option<&[PathBuf]>) -> Result<VerifyReport> {
    let rules = Rules::load(root)?;
    let schema_dir = rules
        .as_ref()
        .map(Rules::schema_dir)
        .unwrap_or_else(|| root.join(DEFAULT_SCHEMA_DIR));
    let relevant = |dir: &Path| only.is_none_or(|files| files.iter().any(|f| inside(f, dir)));
    let mut issues = Vec::new();
    let mut checks = Vec::new();

    if schema_dir.is_dir() && relevant(&schema_dir) {
        checks.push("topology".to_string());
        match TopologyValidator::validate(&schema_dir, Some(&schema_dir)) {
            Ok(report) => {
                for i in report.issues {
                    issues.push(VerifyIssue {
                        source: "topology".into(),
                        severity: i.severity,
                        code: i.code,
                        message: i.message,
                        file: None,
                        line: None,
                    });
                }
            }
            Err(e) => issues.push(VerifyIssue {
                source: "topology".into(),
                severity: IssueSeverity::Error,
                code: "VERIFY_SCHEMA_ERROR".into(),
                message: format!("{e:#}"),
                file: None,
                line: None,
            }),
        }
    }

    let mut covered_dirs = Vec::new();
    if let Some(r) = &rules {
        if schema_dir.is_dir() {
            for (name, dir) in r.service_dirs() {
                covered_dirs.push(dir.clone());
                if !relevant(&dir) {
                    continue;
                }
                checks.push(format!("drift:{name}"));
                let report = drift::detect(
                    &schema_dir,
                    &[ServiceSource {
                        name: name.clone(),
                        dir: dir.clone(),
                    }],
                )?;
                for i in report.issues {
                    issues.push(VerifyIssue {
                        source: format!("drift:{name}"),
                        severity: i.severity,
                        code: i.code,
                        message: i.message,
                        file: i
                            .file
                            .map(|f| format!("{}/{}", r.file.events.services[&name], f)),
                        line: i.line,
                    });
                }
            }
        }
        if !r.file.forbid.is_empty() {
            checks.push("forbid".to_string());
            for i in rules::check_forbid(r, only)? {
                issues.push(VerifyIssue {
                    source: "forbid".into(),
                    severity: i.severity,
                    code: i.code,
                    message: i.message,
                    file: Some(i.file),
                    line: Some(i.line),
                });
            }
        }
        if !r.file.boundaries.is_empty() {
            checks.push("boundaries".to_string());
            for i in rules::check_boundaries(r, only)? {
                issues.push(VerifyIssue {
                    source: "boundaries".into(),
                    severity: i.severity,
                    code: i.code,
                    message: i.message,
                    file: Some(i.file),
                    line: Some(i.line),
                });
            }
        }
        if only.is_none() {
            for parsql_cfg in &r.file.parsql {
                check_parsql(root, parsql_cfg, &mut checks, &mut issues);
            }
        }
    }

    // Protect generated files from hand edits on incremental checks (`--changed` / agent edit hook).
    let protect_generated = rules.as_ref().is_none_or(|r| r.file.generated.protect);
    if let (Some(files), true) = (only, protect_generated) {
        checks.push("generated-files".to_string());
        for f in files {
            if !f.is_file() {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(f) {
                if content.contains("Code generated by clrinf-codegen") {
                    issues.push(VerifyIssue {
                        source: "generated-files".into(),
                        severity: IssueSeverity::Error,
                        code: "RULE_GENERATED_FILE_MODIFIED".into(),
                        message: "Do not edit generated files by hand; update the schema or manifest and re-run clrinf generate.".into(),
                        file: Some(f.strip_prefix(root).unwrap_or(f).display().to_string()),
                        line: Some(1),
                    });
                }
            }
        }
    }

    // Raw outbox writes in changed files that no configured service covers.
    if let Some(files) = only {
        for f in files {
            if covered_dirs.iter().any(|d| inside(f, d)) {
                continue;
            }
            if let Some(src) = load_source(f) {
                if src.generated {
                    continue;
                }
                for line in drift::raw_outbox_writes(&src) {
                    issues.push(VerifyIssue {
                        source: "outbox".into(),
                        severity: IssueSeverity::Error,
                        code: "DRIFT_RAW_OUTBOX_WRITE".into(),
                        message: "Direct outbox write; use the generated publisher so the CloudEvent envelope stays canonical.".into(),
                        file: Some(f.strip_prefix(root).unwrap_or(f).display().to_string()),
                        line: Some(line),
                    });
                }
            }
        }
    }

    let is_valid = !issues.iter().any(|i| i.severity == IssueSeverity::Error);
    Ok(VerifyReport {
        is_valid,
        checks,
        issues,
    })
}

fn parsql_prefix(cfg: &ParsqlVerifyConfig) -> String {
    match cfg.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => format!("parsql[{name}]"),
        _ => "parsql".to_string(),
    }
}

fn check_parsql(
    root: &Path,
    cfg: &ParsqlVerifyConfig,
    checks: &mut Vec<String>,
    issues: &mut Vec<VerifyIssue>,
) {
    let prefix = parsql_prefix(cfg);
    let schema_mode = cfg.schema_check.as_deref();
    if schema_mode == Some("snapshot") || !cfg.schema_snapshots.is_empty() {
        let src = format!("{prefix}:snapshots");
        checks.push(src.clone());
        let snapshots: Vec<&str> = if cfg.schema_snapshots.is_empty() {
            vec!["parsql-schema.json"]
        } else {
            cfg.schema_snapshots.iter().map(String::as_str).collect()
        };
        for rel in snapshots {
            let path = root.join(rel);
            if !path.is_file() {
                issues.push(VerifyIssue {
                    source: src.clone(),
                    severity: IssueSeverity::Error,
                    code: "PARSQL_SCHEMA_SNAPSHOT_MISSING".into(),
                    message: format!("Missing parsql schema snapshot '{rel}'"),
                    file: Some(rel.to_string()),
                    line: Some(1),
                });
                continue;
            }
            match std::fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            {
                Some(json) if json.get("tables").is_some() => {}
                Some(_) => issues.push(VerifyIssue {
                    source: src.clone(),
                    severity: IssueSeverity::Error,
                    code: "PARSQL_SCHEMA_SNAPSHOT_INVALID".into(),
                    message: format!("parsql schema snapshot '{rel}' is missing a 'tables' field"),
                    file: Some(rel.to_string()),
                    line: Some(1),
                }),
                None => issues.push(VerifyIssue {
                    source: src.clone(),
                    severity: IssueSeverity::Error,
                    code: "PARSQL_SCHEMA_SNAPSHOT_INVALID".into(),
                    message: format!("Failed to parse parsql schema snapshot '{rel}' as JSON"),
                    file: Some(rel.to_string()),
                    line: Some(1),
                }),
            }
        }
    }

    if cfg.migrate_lint_strict {
        let src = format!("{prefix}:migrate-lint");
        checks.push(src.clone());
        let mut cmd = std::process::Command::new("parsql");
        cmd.arg("migrate").arg("lint").arg("--strict");
        if let Some(config) = &cfg.config {
            cmd.arg("--config").arg(config);
        }
        if let Some(dir) = &cfg.migrations_dir {
            cmd.arg("--dir").arg(dir);
        }
        if let Some(dialect) = &cfg.dialect {
            cmd.arg("--dialect").arg(dialect);
        }
        if let Some(profile) = &cfg.profile {
            cmd.arg("--profile").arg(profile);
        }
        if let Some(since) = &cfg.since {
            cmd.arg("--since").arg(since);
        }
        cmd.current_dir(root);
        run_parsql_step(
            &mut cmd,
            &src,
            "PARSQL_MIGRATE_LINT_FAILED",
            "`parsql migrate lint --strict`",
            cfg.config.clone().or_else(|| cfg.migrations_dir.clone()),
            None,
            issues,
        );
    }

    if cfg.migrate_validate {
        let src = format!("{prefix}:migrate-validate");
        checks.push(src.clone());
        let mut cmd = std::process::Command::new("parsql");
        cmd.arg("migrate").arg("validate");
        if let Some(config) = &cfg.config {
            cmd.arg("--config").arg(config);
        }
        if let Some(dir) = &cfg.migrations_dir {
            cmd.arg("--dir").arg(dir);
        }
        if let Some(profile) = &cfg.profile {
            cmd.arg("--profile").arg(profile);
        }
        cmd.current_dir(root);
        run_parsql_step(
            &mut cmd,
            &src,
            "PARSQL_MIGRATE_VALIDATE_FAILED",
            "`parsql migrate validate`",
            cfg.config.clone().or_else(|| cfg.migrations_dir.clone()),
            None,
            issues,
        );
    }

    if cfg.schema_drift_check {
        let src = format!("{prefix}:schema-drift");
        checks.push(src.clone());
        let snapshots: Vec<&str> = if cfg.schema_snapshots.is_empty() {
            vec!["parsql-schema.json"]
        } else {
            cfg.schema_snapshots.iter().map(String::as_str).collect()
        };
        for snap in snapshots {
            let mut cmd = std::process::Command::new("parsql");
            cmd.arg("schema").arg("check").arg("-f").arg(snap);
            if let Some(dir) = &cfg.migrations_dir {
                cmd.arg("--from-migrations").arg(dir);
            }
            if let Some(dialect) = &cfg.dialect {
                cmd.arg("--dialect").arg(dialect);
            }
            if let Some(config) = &cfg.config {
                cmd.arg("--config").arg(config);
            }
            if let Some(profile) = &cfg.profile {
                cmd.arg("--profile").arg(profile);
            }
            cmd.current_dir(root);
            run_parsql_step(
                &mut cmd,
                &src,
                "PARSQL_SCHEMA_DRIFT",
                &format!("`parsql schema check` for '{snap}'"),
                Some(snap.to_string()),
                Some(1),
                issues,
            );
        }
    }

    if cfg.run_cargo_check {
        if let Some(mode @ ("snapshot" | "live")) = schema_mode {
            let src = format!("{prefix}:schema-check");
            checks.push(src.clone());
            let mut cmd = std::process::Command::new("cargo");
            cmd.arg("check");
            if let Some(manifest) = &cfg.cargo_manifest {
                cmd.arg("--manifest-path").arg(manifest);
            }
            cmd.env("PARSQL_SCHEMA_CHECK", mode).current_dir(root);
            match cmd.output() {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    issues.push(VerifyIssue {
                        source: src,
                        severity: IssueSeverity::Error,
                        code: "PARSQL_SCHEMA_CHECK_FAILED".into(),
                        message: format!(
                            "`cargo check` with PARSQL_SCHEMA_CHECK={mode} failed: {stderr}"
                        ),
                        file: cfg.cargo_manifest.clone(),
                        line: None,
                    });
                }
                Err(err) => issues.push(VerifyIssue {
                    source: src,
                    severity: IssueSeverity::Error,
                    code: "PARSQL_SCHEMA_CHECK_FAILED".into(),
                    message: format!("Failed to invoke `cargo check`: {err}"),
                    file: cfg.cargo_manifest.clone(),
                    line: None,
                }),
            }
        }
    }
}

fn run_parsql_step(
    cmd: &mut std::process::Command,
    source: &str,
    fail_code: &str,
    label: &str,
    file: Option<String>,
    line: Option<usize>,
    issues: &mut Vec<VerifyIssue>,
) {
    match cmd.output() {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            issues.push(VerifyIssue {
                source: source.to_string(),
                severity: IssueSeverity::Error,
                code: fail_code.to_string(),
                message: if detail.is_empty() {
                    format!("{label} failed")
                } else {
                    format!("{label} failed: {detail}")
                },
                file,
                line,
            });
        }
        Err(err) => issues.push(VerifyIssue {
            source: source.to_string(),
            severity: IssueSeverity::Error,
            code: "PARSQL_CLI_NOT_FOUND".into(),
            message: format!("Failed to invoke {label}: {err}"),
            file,
            line,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_file_protection_flags_incremental_edits_only_when_enabled() {
        let dir = std::env::temp_dir().join(format!("clrinf-verify-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let gen_file = dir.join("src/order_placed.ts");
        std::fs::write(
            &gen_file,
            "// Code generated by clrinf-codegen. DO NOT EDIT.\nexport interface OrderPlaced {}\n",
        )
        .unwrap();

        // Full repo verify allows committed generated files on disk
        let full = run(&dir, None).unwrap();
        assert!(full.is_valid);

        // Incremental verify / hook flags hand edit of generated file
        let inc = run(&dir, Some(std::slice::from_ref(&gen_file))).unwrap();
        assert!(!inc.is_valid);
        assert!(inc
            .issues
            .iter()
            .any(|i| i.code == "RULE_GENERATED_FILE_MODIFIED"));

        // Opt-out via clrinf.rules.toml [generated] protect = false
        std::fs::write(
            dir.join("clrinf.rules.toml"),
            "[generated]\nprotect = false\n",
        )
        .unwrap();
        let disabled = run(&dir, Some(std::slice::from_ref(&gen_file))).unwrap();
        assert!(disabled.is_valid);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sarif_output_normalizes_paths_deduplicates_rules_and_handles_empty() {
        let empty = VerifyReport {
            is_valid: true,
            checks: vec!["forbid".into()],
            issues: vec![],
        };
        let empty_sarif = empty.to_sarif();
        assert_eq!(empty_sarif["version"], "2.1.0");
        assert_eq!(
            empty_sarif["$schema"],
            "https://json.schemastore.org/sarif-2.1.0.json"
        );
        assert_eq!(
            empty_sarif["runs"][0]["results"].as_array().unwrap().len(),
            0
        );

        let rep = VerifyReport {
            is_valid: false,
            checks: vec!["forbid".into(), "topology".into()],
            issues: vec![
                VerifyIssue {
                    source: "forbid".into(),
                    severity: IssueSeverity::Error,
                    code: "RULE_FORBIDDEN_DEPENDENCY".into(),
                    message: "No Infrastructure in Domain".into(),
                    file: Some(r"src\domain\order.rs".into()),
                    line: Some(12),
                },
                VerifyIssue {
                    source: "forbid".into(),
                    severity: IssueSeverity::Error,
                    code: "RULE_FORBIDDEN_DEPENDENCY".into(),
                    message: "No Infrastructure in Domain 2".into(),
                    file: Some(r"src\domain\user.rs".into()),
                    line: None,
                },
                VerifyIssue {
                    source: "topology".into(),
                    severity: IssueSeverity::Warning,
                    code: "TOPOLOGY_DEAD_EVENT".into(),
                    message: "Dead event".into(),
                    file: None,
                    line: None,
                },
            ],
        };
        let sarif = rep.to_sarif();
        let rules = sarif["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 2);
        let results = sarif["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/domain/order.rs"
        );
        assert_eq!(
            results[1]["locations"][0]["physicalLocation"]["region"]["startLine"],
            1
        );
        assert!(results[2].get("locations").is_none());
    }

    #[test]
    fn parsql_snapshot_gate_validates_on_full_verify_and_skips_incremental() {
        let dir = std::env::temp_dir().join(format!("clrinf-verify-parsql-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let src_file = dir.join("src/lib.rs");
        std::fs::write(&src_file, "pub fn ok() {}\n").unwrap();
        std::fs::write(
            dir.join("clrinf.rules.toml"),
            "[parsql]\nschema_check = \"snapshot\"\n",
        )
        .unwrap();

        // Missing snapshot fails full verify
        let missing = run(&dir, None).unwrap();
        assert!(!missing.is_valid);
        assert!(missing.checks.contains(&"parsql:snapshots".to_string()));
        assert!(missing
            .issues
            .iter()
            .any(|i| i.code == "PARSQL_SCHEMA_SNAPSHOT_MISSING"));

        // Incremental verify skips heavy [parsql] gate
        let incremental = run(&dir, Some(std::slice::from_ref(&src_file))).unwrap();
        assert!(incremental.is_valid);
        assert!(!incremental.checks.contains(&"parsql:snapshots".to_string()));

        // Malformed snapshot fails with PARSQL_SCHEMA_SNAPSHOT_INVALID
        std::fs::write(dir.join("parsql-schema.json"), "{\"wrong\": []}").unwrap();
        let invalid = run(&dir, None).unwrap();
        assert!(!invalid.is_valid);
        assert!(invalid
            .issues
            .iter()
            .any(|i| i.code == "PARSQL_SCHEMA_SNAPSHOT_INVALID"));

        // Valid snapshot passes
        std::fs::write(dir.join("parsql-schema.json"), "{\"tables\": {}}").unwrap();
        let valid = run(&dir, None).unwrap();
        assert!(valid.is_valid, "{:?}", valid.issues);
        assert!(valid.checks.contains(&"parsql:snapshots".to_string()));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsql_cli_lint_validate_and_drift_pass_with_parsql_063() {
        let Ok(ver) = std::process::Command::new("parsql")
            .arg("--version")
            .output()
        else {
            return;
        };
        if !ver.status.success() {
            return;
        }

        let dir =
            std::env::temp_dir().join(format!("clrinf-verify-parsql-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(
            dir.join("migrations/001_init.sql"),
            "CREATE TABLE items (id BIGINT PRIMARY KEY, name TEXT NOT NULL);\n",
        )
        .unwrap();

        let dump = std::process::Command::new("parsql")
            .args([
                "schema",
                "dump",
                "--from-migrations",
                "migrations",
                "--dialect",
                "scramdb",
                "-o",
                "parsql-schema.json",
            ])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            dump.status.success(),
            "parsql schema dump failed: {}",
            String::from_utf8_lossy(&dump.stderr)
        );

        std::fs::write(
            dir.join("clrinf.rules.toml"),
            "[parsql]\nmigrate_lint_strict = true\nmigrate_validate = true\nmigrations_dir = \"migrations\"\ndialect = \"scramdb\"\nsince = \"001\"\nschema_check = \"snapshot\"\nschema_drift_check = true\n",
        )
        .unwrap();

        let rep = run(&dir, None).unwrap();
        assert!(rep.is_valid, "{:?}", rep.issues);
        assert!(rep.checks.contains(&"parsql:snapshots".to_string()));
        assert!(rep.checks.contains(&"parsql:migrate-lint".to_string()));
        assert!(rep.checks.contains(&"parsql:migrate-validate".to_string()));
        assert!(rep.checks.contains(&"parsql:schema-drift".to_string()));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsql_multi_db_array_of_tables_verifies_each_database() {
        let dir =
            std::env::temp_dir().join(format!("clrinf-verify-multi-parsql-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("db-a")).unwrap();
        std::fs::create_dir_all(dir.join("db-b")).unwrap();
        std::fs::write(dir.join("db-a/parsql-schema.json"), "{\"tables\": {}}").unwrap();
        std::fs::write(
            dir.join("clrinf.rules.toml"),
            concat!(
                "[[parsql]]\n",
                "name = \"db-a\"\n",
                "schema_check = \"snapshot\"\n",
                "schema_snapshots = [\"db-a/parsql-schema.json\"]\n\n",
                "[[parsql]]\n",
                "name = \"db-b\"\n",
                "schema_check = \"snapshot\"\n",
                "schema_snapshots = [\"db-b/parsql-schema.json\"]\n",
            ),
        )
        .unwrap();

        let rep = run(&dir, None).unwrap();
        assert!(!rep.is_valid);
        assert!(rep.checks.contains(&"parsql[db-a]:snapshots".to_string()));
        assert!(rep.checks.contains(&"parsql[db-b]:snapshots".to_string()));
        assert_eq!(rep.issues.len(), 1);
        assert_eq!(rep.issues[0].source, "parsql[db-b]:snapshots");
        assert_eq!(rep.issues[0].code, "PARSQL_SCHEMA_SNAPSHOT_MISSING");

        let _ = std::fs::remove_dir_all(dir);
    }
}
