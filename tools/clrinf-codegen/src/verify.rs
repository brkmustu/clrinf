//! Unified project verification: topology, drift, dependency rules.
//!
//! Used by `clrinf verify` (CI / pre-commit), by the agent edit hook (single
//! changed file) and by the MCP `clrinf_verify` tool. With `only` set, just
//! the checks relevant to those files run, which keeps it fast enough to run
//! after every agent edit.

use crate::drift::{self, ServiceSource};
use crate::rules::{self, ParsqlVerifyConfig, Rules, DEFAULT_SCHEMA_DIR};
use crate::scan::{find_overlay, load_source_with_overlays, normalize_path_key, path_inside};
use crate::topology::{IssueSeverity, TopologyValidator};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
        "PARSQL_SCHEMA_SNAPSHOT_MISSING" => "Missing parsql schema snapshot file",
        "PARSQL_SCHEMA_SNAPSHOT_INVALID" => "Invalid or malformed parsql schema snapshot JSON",
        "PARSQL_MIGRATE_LINT_FAILED" => "parsql migration lint check failed",
        "PARSQL_MIGRATE_VALIDATE_FAILED" => "parsql migration validation failed",
        "PARSQL_SCHEMA_DRIFT" => "parsql schema snapshot has drifted from migrations",
        "PARSQL_SCHEMA_CHECK_FAILED" => "parsql compile-time schema check failed",
        "PARSQL_CLI_NOT_FOUND" => "parsql CLI binary was not found or failed to launch",
        c if c.starts_with("PARSQL_DDL") => "parsql DDL migration lint rule violation",
        c if c.starts_with("PARSQL_SCRAM") => "parsql ScramDB compatibility rule violation",
        other => other,
    }
}

fn relative_path_slash(root: &Path, file: &Path) -> String {
    if let Ok(rel) = file.strip_prefix(root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let (Ok(canon_root), Ok(canon_file)) = (root.canonicalize(), file.canonicalize())
        && let Ok(rel) = canon_file.strip_prefix(&canon_root)
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let root_key = normalize_path_key(root);
    let root_prefix = root_key.trim_end_matches('/');
    let file_key = normalize_path_key(file);
    if let Some(rel) = file_key
        .strip_prefix(root_prefix)
        .and_then(|r| r.strip_prefix('/'))
    {
        return rel.to_string();
    }
    file.to_string_lossy().replace('\\', "/")
}

fn git_head_contains_generated_marker(root: &Path, rel_slash: &str) -> bool {
    let clean_rel = rel_slash.trim_start_matches("./");
    if clean_rel.is_empty() {
        return false;
    }
    let spec = format!("HEAD:./{clean_rel}");
    let Ok(out) = std::process::Command::new("git")
        .args(["show", &spec])
        .current_dir(root)
        .output()
    else {
        return false;
    };
    out.status.success()
        && String::from_utf8_lossy(&out.stdout).contains("Code generated by clrinf-codegen")
}

pub fn run(root: &Path, only: Option<&[PathBuf]>) -> Result<VerifyReport> {
    run_with_overlays(root, only, &HashMap::new())
}

pub fn run_with_overlays(
    root: &Path,
    only: Option<&[PathBuf]>,
    overlays: &HashMap<PathBuf, String>,
) -> Result<VerifyReport> {
    let rules = Rules::load(root)?;
    run_with_rules_and_overlays(root, rules.as_ref(), only, overlays)
}

pub fn run_with_rules_and_overlays(
    root: &Path,
    rules: Option<&Rules>,
    only: Option<&[PathBuf]>,
    overlays: &HashMap<PathBuf, String>,
) -> Result<VerifyReport> {
    let schema_dir = rules
        .map(Rules::schema_dir)
        .unwrap_or_else(|| root.join(DEFAULT_SCHEMA_DIR));
    let relevant = |dir: &Path| only.is_none_or(|files| files.iter().any(|f| path_inside(f, dir)));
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
    if let Some(r) = rules {
        if schema_dir.is_dir() {
            for (name, dir) in r.service_dirs() {
                covered_dirs.push(dir.clone());
                if !relevant(&dir) {
                    continue;
                }
                checks.push(format!("drift:{name}"));
                let report = drift::detect_with_overlays(
                    &schema_dir,
                    &[ServiceSource {
                        name: name.clone(),
                        dir: dir.clone(),
                    }],
                    overlays,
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
            for i in rules::check_forbid_with_overlays(r, only, overlays)? {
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
            for i in rules::check_boundaries_with_overlays(r, only, overlays)? {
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
        if let Some(files) = only {
            check_parsql_changed_sql_files(root, &r.file.parsql, files, &mut checks, &mut issues);
        } else {
            for parsql_cfg in &r.file.parsql {
                check_parsql(root, parsql_cfg, &mut checks, &mut issues);
            }
        }
    }

    // Protect generated files from hand edits on incremental checks (`--changed` / agent edit hook).
    let protect_generated = rules.is_none_or(|r| r.file.generated.protect);
    if let (Some(files), true) = (only, protect_generated) {
        checks.push("generated-files".to_string());
        for f in files {
            let rel_slash = relative_path_slash(root, f);
            let working_has_marker = if let Some(overlay) = find_overlay(overlays, f) {
                overlay.contains("Code generated by clrinf-codegen")
            } else {
                f.is_file()
                    && std::fs::read_to_string(f)
                        .is_ok_and(|content| content.contains("Code generated by clrinf-codegen"))
            };
            let head_has_marker = git_head_contains_generated_marker(root, &rel_slash);
            if working_has_marker || head_has_marker {
                issues.push(VerifyIssue {
                    source: "generated-files".into(),
                    severity: IssueSeverity::Error,
                    code: "RULE_GENERATED_FILE_MODIFIED".into(),
                    message: "Do not edit generated files by hand; update the schema or manifest and re-run clrinf generate.".into(),
                    file: Some(rel_slash),
                    line: Some(1),
                });
            }
        }
    }

    // Raw outbox writes in changed files that no configured service covers.
    if let Some(files) = only {
        for f in files {
            if covered_dirs.iter().any(|d| path_inside(f, d)) {
                continue;
            }
            if let Some(src) = load_source_with_overlays(f, overlays) {
                if src.generated {
                    continue;
                }
                for line in drift::raw_outbox_writes(&src) {
                    issues.push(VerifyIssue {
                        source: "outbox".into(),
                        severity: IssueSeverity::Error,
                        code: "DRIFT_RAW_OUTBOX_WRITE".into(),
                        message: "Direct outbox write; use the generated publisher so the CloudEvent envelope stays canonical.".into(),
                        file: Some(relative_path_slash(root, f)),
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

#[derive(Debug, Deserialize)]
struct ParsqlJsonReport {
    schema_version: u32,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    diagnostics: Vec<ParsqlJsonDiagnostic>,
}

#[derive(Debug, Deserialize)]
struct ParsqlJsonDiagnostic {
    code: String,
    severity: String,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    line: Option<usize>,
    message: String,
}

fn parse_parsql_json_report(raw: &str) -> Option<ParsqlJsonReport> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: ParsqlJsonReport = serde_json::from_str(trimmed).ok()?;
    if parsed.schema_version == 1 {
        Some(parsed)
    } else {
        None
    }
}

fn push_parsql_json_issues(
    report: ParsqlJsonReport,
    source: &str,
    fail_code: &str,
    label: &str,
    fallback_file: Option<String>,
    fallback_line: Option<usize>,
    issues: &mut Vec<VerifyIssue>,
) {
    let mut has_error = false;
    let mut first_warning_msg: Option<String> = None;
    for diag in report.diagnostics {
        if diag.severity.eq_ignore_ascii_case("info") {
            continue;
        }
        let code = if diag.code.starts_with("PARSQL_") {
            diag.code
        } else {
            format!("PARSQL_{}", diag.code)
        };
        let severity = if diag.severity.eq_ignore_ascii_case("error") {
            has_error = true;
            IssueSeverity::Error
        } else {
            if first_warning_msg.is_none() {
                first_warning_msg = Some(diag.message.clone());
            }
            IssueSeverity::Warning
        };
        issues.push(VerifyIssue {
            source: source.to_string(),
            severity,
            code,
            message: diag.message,
            file: diag.file.or_else(|| fallback_file.clone()),
            line: diag.line.or(fallback_line),
        });
    }
    if !report.ok && !has_error {
        let message = match first_warning_msg {
            Some(msg) => format!("{label} failed: {msg}"),
            None => format!("{label} failed"),
        };
        issues.push(VerifyIssue {
            source: source.to_string(),
            severity: IssueSeverity::Error,
            code: fail_code.to_string(),
            message,
            file: fallback_file,
            line: fallback_line,
        });
    }
}

fn dedup_parsql_issues(issues: &mut Vec<VerifyIssue>) {
    let mut index_by_key: std::collections::HashMap<
        (String, Option<String>, Option<usize>, String),
        usize,
    > = std::collections::HashMap::new();
    let mut deduped: Vec<VerifyIssue> = Vec::with_capacity(issues.len());
    for issue in issues.drain(..) {
        let key = (
            issue.code.clone(),
            issue.file.clone(),
            issue.line,
            issue.message.clone(),
        );
        if let Some(&idx) = index_by_key.get(&key) {
            if issue.severity == IssueSeverity::Error {
                deduped[idx].severity = IssueSeverity::Error;
            }
        } else {
            index_by_key.insert(key, deduped.len());
            deduped.push(issue);
        }
    }
    *issues = deduped;
}

fn build_parsql_migrate_lint_file_args(cfg: &ParsqlVerifyConfig, rel_sql: &str) -> Vec<String> {
    let mut args = vec![
        "migrate".to_string(),
        "lint".to_string(),
        "--strict".to_string(),
    ];
    if let Some(config) = &cfg.config {
        args.push("--config".to_string());
        args.push(config.clone());
    }
    if let Some(dialect) = &cfg.dialect {
        args.push("--dialect".to_string());
        args.push(dialect.clone());
    }
    if let Some(profile) = &cfg.profile {
        args.push("--profile".to_string());
        args.push(profile.clone());
    }
    args.push("--file".to_string());
    args.push(rel_sql.to_string());
    args
}

fn check_parsql_changed_sql_files(
    root: &Path,
    configs: &[ParsqlVerifyConfig],
    files: &[PathBuf],
    checks: &mut Vec<String>,
    issues: &mut Vec<VerifyIssue>,
) {
    for cfg in configs {
        if !cfg.migrate_lint_strict {
            continue;
        }
        let migrations_rel = cfg.migrations_dir.as_deref().unwrap_or("migrations");
        let migrations_dir = root.join(migrations_rel);
        let matching: Vec<&PathBuf> = files
            .iter()
            .filter(|f| {
                f.is_file()
                    && f.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
                    && path_inside(f, &migrations_dir)
            })
            .collect();
        if matching.is_empty() {
            continue;
        }
        let src = format!("{}:migrate-lint", parsql_prefix(cfg));
        if !checks.contains(&src) {
            checks.push(src.clone());
        }
        for sql_file in matching {
            let rel_sql = relative_path_slash(root, sql_file);
            let args = build_parsql_migrate_lint_file_args(cfg, &rel_sql);
            run_parsql_json_step(
                root,
                &args,
                &src,
                "PARSQL_MIGRATE_LINT_FAILED",
                "`parsql migrate lint --strict --file`",
                Some(rel_sql),
                None,
                issues,
            );
        }
    }
}

fn check_parsql(
    root: &Path,
    cfg: &ParsqlVerifyConfig,
    checks: &mut Vec<String>,
    issues: &mut Vec<VerifyIssue>,
) {
    let prefix = parsql_prefix(cfg);
    let mut parsql_issues = Vec::new();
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
                parsql_issues.push(VerifyIssue {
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
                Some(_) => parsql_issues.push(VerifyIssue {
                    source: src.clone(),
                    severity: IssueSeverity::Error,
                    code: "PARSQL_SCHEMA_SNAPSHOT_INVALID".into(),
                    message: format!("parsql schema snapshot '{rel}' is missing a 'tables' field"),
                    file: Some(rel.to_string()),
                    line: Some(1),
                }),
                None => parsql_issues.push(VerifyIssue {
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
        let mut args = vec![
            "migrate".to_string(),
            "lint".to_string(),
            "--strict".to_string(),
        ];
        if let Some(config) = &cfg.config {
            args.push("--config".to_string());
            args.push(config.clone());
        }
        if let Some(dir) = &cfg.migrations_dir {
            args.push("--dir".to_string());
            args.push(dir.clone());
        }
        if let Some(dialect) = &cfg.dialect {
            args.push("--dialect".to_string());
            args.push(dialect.clone());
        }
        if let Some(profile) = &cfg.profile {
            args.push("--profile".to_string());
            args.push(profile.clone());
        }
        if let Some(since) = &cfg.since {
            args.push("--since".to_string());
            args.push(since.clone());
        }
        run_parsql_json_step(
            root,
            &args,
            &src,
            "PARSQL_MIGRATE_LINT_FAILED",
            "`parsql migrate lint --strict`",
            cfg.config.clone().or_else(|| cfg.migrations_dir.clone()),
            None,
            &mut parsql_issues,
        );
    }

    if cfg.migrate_validate {
        let src = format!("{prefix}:migrate-validate");
        checks.push(src.clone());
        let mut args = vec!["migrate".to_string(), "validate".to_string()];
        if let Some(config) = &cfg.config {
            args.push("--config".to_string());
            args.push(config.clone());
        }
        if let Some(dir) = &cfg.migrations_dir {
            args.push("--dir".to_string());
            args.push(dir.clone());
        }
        if let Some(profile) = &cfg.profile {
            args.push("--profile".to_string());
            args.push(profile.clone());
        }
        run_parsql_json_step(
            root,
            &args,
            &src,
            "PARSQL_MIGRATE_VALIDATE_FAILED",
            "`parsql migrate validate`",
            cfg.config.clone().or_else(|| cfg.migrations_dir.clone()),
            None,
            &mut parsql_issues,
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
            let mut args = vec![
                "schema".to_string(),
                "check".to_string(),
                "-f".to_string(),
                snap.to_string(),
            ];
            if let Some(dir) = &cfg.migrations_dir {
                args.push("--from-migrations".to_string());
                args.push(dir.clone());
            }
            if let Some(dialect) = &cfg.dialect {
                args.push("--dialect".to_string());
                args.push(dialect.clone());
            }
            if let Some(config) = &cfg.config {
                args.push("--config".to_string());
                args.push(config.clone());
            }
            if let Some(profile) = &cfg.profile {
                args.push("--profile".to_string());
                args.push(profile.clone());
            }
            run_parsql_json_step(
                root,
                &args,
                &src,
                "PARSQL_SCHEMA_DRIFT",
                &format!("`parsql schema check` for '{snap}'"),
                Some(snap.to_string()),
                Some(1),
                &mut parsql_issues,
            );
        }
    }

    if cfg.run_cargo_check
        && let Some(mode @ ("snapshot" | "live")) = schema_mode
    {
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
                parsql_issues.push(VerifyIssue {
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
            Err(err) => parsql_issues.push(VerifyIssue {
                source: src,
                severity: IssueSeverity::Error,
                code: "PARSQL_SCHEMA_CHECK_FAILED".into(),
                message: format!("Failed to invoke `cargo check`: {err}"),
                file: cfg.cargo_manifest.clone(),
                line: None,
            }),
        }
    }

    dedup_parsql_issues(&mut parsql_issues);
    issues.extend(parsql_issues);
}

#[allow(clippy::too_many_arguments)]
fn run_parsql_json_step(
    root: &Path,
    base_args: &[String],
    source: &str,
    fail_code: &str,
    label: &str,
    file: Option<String>,
    line: Option<usize>,
    issues: &mut Vec<VerifyIssue>,
) {
    let mut json_cmd = std::process::Command::new("parsql");
    json_cmd
        .args(base_args)
        .arg("--format")
        .arg("json")
        .current_dir(root);

    match json_cmd.output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(report) = parse_parsql_json_report(&stdout) {
                push_parsql_json_issues(report, source, fail_code, label, file, line, issues);
                return;
            }
            if out.status.success() {
                return;
            }
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // Graceful fallback when an older `parsql` CLI does not recognize `--format`
            if stderr.contains("--format") {
                let mut legacy_cmd = std::process::Command::new("parsql");
                legacy_cmd.args(base_args).current_dir(root);
                run_parsql_legacy_output(&mut legacy_cmd, source, fail_code, label, file, line, issues);
                return;
            }
            let stdout_trimmed = stdout.trim().to_string();
            let detail = if !stderr.is_empty() {
                stderr
            } else {
                stdout_trimmed
            };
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

fn run_parsql_legacy_output(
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

    #[test]
    fn generated_file_protection_catches_stripped_header_via_git_head() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-verify-gen-git-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();

        let git_ok = std::process::Command::new("git")
            .arg("init")
            .current_dir(&dir)
            .output()
            .is_ok_and(|o| o.status.success());
        if !git_ok {
            return;
        }
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&dir)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "Test User"])
            .current_dir(&dir)
            .output();

        let gen_file = dir.join("src/order_placed.ts");
        std::fs::write(
            &gen_file,
            "// Code generated by clrinf-codegen. DO NOT EDIT.\nexport interface OrderPlaced {}\n",
        )
        .unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "src/order_placed.ts"])
            .current_dir(&dir)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "initial generated"])
            .current_dir(&dir)
            .output();

        // Attacker strips the generated header comment from the working tree
        std::fs::write(&gen_file, "export interface OrderPlaced { hacked: true }\n").unwrap();

        let inc = run(&dir, Some(std::slice::from_ref(&gen_file))).unwrap();
        assert!(!inc.is_valid);
        assert!(
            inc.issues
                .iter()
                .any(|i| i.code == "RULE_GENERATED_FILE_MODIFIED"),
            "{:?}",
            inc.issues
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsql_json_wire_contract_maps_diagnostics_to_verify_issues_and_sarif() {
        let payload = r#"{
            "schema_version": 1,
            "tool": "parsql",
            "version": "0.6.0",
            "command": "migrate lint",
            "ok": false,
            "diagnostics": [
                {
                    "code": "DDL004",
                    "severity": "error",
                    "file": "migrations/002_idx.up.sql",
                    "line": 3,
                    "message": "CREATE INDEX without CONCURRENTLY locks writes"
                },
                {
                    "code": "PARSQL_SCRAM001",
                    "severity": "warning",
                    "file": null,
                    "line": null,
                    "message": "Consider adding shard key"
                }
            ]
        }"#;

        let parsed = parse_parsql_json_report(payload).expect("valid schema_version 1");
        let mut issues = Vec::new();
        push_parsql_json_issues(
            parsed,
            "parsql:migrate-lint",
            "PARSQL_MIGRATE_LINT_FAILED",
            "`parsql migrate lint --strict`",
            None,
            None,
            &mut issues,
        );

        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].code, "PARSQL_DDL004");
        assert_eq!(issues[0].severity, IssueSeverity::Error);
        assert_eq!(issues[0].file.as_deref(), Some("migrations/002_idx.up.sql"));
        assert_eq!(issues[0].line, Some(3));
        assert_eq!(issues[1].code, "PARSQL_SCRAM001");
        assert_eq!(issues[1].severity, IssueSeverity::Warning);

        let report = VerifyReport {
            is_valid: false,
            checks: vec!["parsql:migrate-lint".into()],
            issues,
        };
        let sarif = report.to_sarif();
        let rules = sarif["runs"][0]["tool"]["driver"]["rules"]
            .as_array()
            .unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["id"], "PARSQL_DDL004");
        assert_eq!(
            rules[0]["shortDescription"]["text"],
            "parsql DDL migration lint rule violation"
        );
        assert_eq!(rules[1]["id"], "PARSQL_SCRAM001");
        assert_eq!(
            rules[1]["shortDescription"]["text"],
            "parsql ScramDB compatibility rule violation"
        );

        let results = sarif["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results[0]["ruleId"], "PARSQL_DDL004");
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "migrations/002_idx.up.sql"
        );
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["region"]["startLine"],
            3
        );
    }

    #[test]
    fn incremental_sql_file_lint_builds_per_file_args() {
        let cfg = ParsqlVerifyConfig {
            migrate_lint_strict: true,
            config: Some("parsql.toml".into()),
            dialect: Some("postgres".into()),
            profile: Some("ci".into()),
            migrations_dir: Some("db/migrations".into()),
            ..Default::default()
        };
        let args = build_parsql_migrate_lint_file_args(&cfg, "db/migrations/002_idx.up.sql");
        assert_eq!(
            args,
            vec![
                "migrate",
                "lint",
                "--strict",
                "--config",
                "parsql.toml",
                "--dialect",
                "postgres",
                "--profile",
                "ci",
                "--file",
                "db/migrations/002_idx.up.sql",
            ]
        );
    }

    #[test]
    fn parsql_json_skips_info_diagnostics() {
        let payload = r#"{
            "schema_version": 1,
            "ok": true,
            "diagnostics": [
                {
                    "code": "DDL008",
                    "severity": "info",
                    "file": "migrations/001_init.sql",
                    "line": 1,
                    "message": "Informational DDL notice"
                },
                {
                    "code": "DDL005",
                    "severity": "warning",
                    "file": "migrations/001_init.sql",
                    "line": 2,
                    "message": "Consider adding NOT NULL"
                }
            ]
        }"#;
        let parsed = parse_parsql_json_report(payload).expect("valid report");
        let mut issues = Vec::new();
        push_parsql_json_issues(
            parsed,
            "parsql:migrate-lint",
            "PARSQL_MIGRATE_LINT_FAILED",
            "`parsql migrate lint --strict`",
            None,
            None,
            &mut issues,
        );
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].code, "PARSQL_DDL005");
        assert_eq!(issues[0].severity, IssueSeverity::Warning);
    }

    #[test]
    fn parsql_json_synthesizes_error_when_not_ok_with_only_warnings() {
        let payload = r#"{
            "schema_version": 1,
            "ok": false,
            "diagnostics": [
                {
                    "code": "DDL002",
                    "severity": "warning",
                    "file": "migrations/002_alter.sql",
                    "line": 4,
                    "message": "Strict lint treats warnings as failures"
                }
            ]
        }"#;
        let parsed = parse_parsql_json_report(payload).expect("valid report");
        let mut issues = Vec::new();
        push_parsql_json_issues(
            parsed,
            "parsql:migrate-lint",
            "PARSQL_MIGRATE_LINT_FAILED",
            "`parsql migrate lint --strict`",
            Some("migrations".into()),
            None,
            &mut issues,
        );
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0].severity, IssueSeverity::Warning);
        assert_eq!(issues[1].severity, IssueSeverity::Error);
        assert_eq!(issues[1].code, "PARSQL_MIGRATE_LINT_FAILED");
        assert!(
            issues[1]
                .message
                .contains("Strict lint treats warnings as failures"),
            "{}",
            issues[1].message
        );
    }

    #[test]
    fn parsql_dedup_removes_identical_diagnostics_across_lint_and_validate() {
        let lint_payload = r#"{
            "schema_version": 1,
            "ok": false,
            "diagnostics": [
                {
                    "code": "DDL004",
                    "severity": "error",
                    "file": "migrations/002_idx.up.sql",
                    "line": 3,
                    "message": "Duplicate diagnostic"
                }
            ]
        }"#;
        let validate_payload = lint_payload;

        let mut issues = Vec::new();
        push_parsql_json_issues(
            parse_parsql_json_report(lint_payload).unwrap(),
            "parsql:migrate-lint",
            "PARSQL_MIGRATE_LINT_FAILED",
            "`parsql migrate lint --strict`",
            None,
            None,
            &mut issues,
        );
        push_parsql_json_issues(
            parse_parsql_json_report(validate_payload).unwrap(),
            "parsql:migrate-validate",
            "PARSQL_MIGRATE_VALIDATE_FAILED",
            "`parsql migrate validate`",
            None,
            None,
            &mut issues,
        );
        assert_eq!(issues.len(), 2);

        dedup_parsql_issues(&mut issues);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].code, "PARSQL_DDL004");
        assert_eq!(issues[0].source, "parsql:migrate-lint");
    }
}
