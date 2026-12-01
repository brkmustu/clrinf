//! Environment and guardrails diagnostic checks for `clrinf doctor`.

use crate::agents::{self, Status};
use crate::hook;
use crate::rules::{Rules, DEFAULT_SCHEMA_DIR, RULES_FILE};
use crate::topology::IssueSeverity;
use crate::validator;
use crate::verify;
use crate::worker::WorkerManager;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: String,
    pub summary: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed: Vec<String>,
}

impl DoctorReport {
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        if !self.fixed.is_empty() {
            out.push_str("Fixed:\n");
            for item in &self.fixed {
                out.push_str(&format!("  * {item}\n"));
            }
            out.push('\n');
        }
        for check in &self.checks {
            let tag = match check.status.as_str() {
                "pass" => "[PASS]",
                "warn" => "[WARN]",
                _ => "[FAIL]",
            };
            out.push_str(&format!("{tag} {}: {}\n", check.name, check.summary));
            if let Some(hint) = &check.hint {
                out.push_str(&format!("       hint: {hint}\n"));
            }
        }
        let fails = self.checks.iter().filter(|c| c.status == "fail").count();
        let warns = self.checks.iter().filter(|c| c.status == "warn").count();
        let icon = if self.ok { "✅" } else { "❌" };
        out.push_str(&format!(
            "\n{icon} clrinf doctor: {} check(s), {fails} failure(s), {warns} warning(s).\n",
            self.checks.len()
        ));
        out
    }
}

pub fn run(root: &Path) -> DoctorReport {
    run_with_fix(root, false)
}

pub fn run_with_fix(root: &Path, fix: bool) -> DoctorReport {
    let mut fixed = Vec::new();
    if fix {
        let rules_pre = Rules::load(root).ok().flatten();
        if let Ok(dry) = agents::sync(root, rules_pre.as_ref(), true)
            && dry.iter().any(|(_, s)| *s != Status::Unchanged)
            && let Ok(applied) = agents::sync(root, rules_pre.as_ref(), false)
        {
            for (path, status) in applied {
                if status != Status::Unchanged {
                    fixed.push(format!(
                        "Synced agent instruction file: {}",
                        path.strip_prefix(root).unwrap_or(&path).display()
                    ));
                }
            }
        }
        let has_any_hook = [
            ".claude/settings.json",
            ".cursor/hooks.json",
            ".agents/hooks.json",
            ".git/hooks/pre-commit",
        ]
        .iter()
        .any(|rel| {
            let p = root.join(rel);
            p.is_file() && std::fs::read_to_string(&p).is_ok_and(|c| c.contains("clrinf"))
        });
        if !has_any_hook && root.join(RULES_FILE).is_file() {
            if hook::install_claude(root, "clrinf").unwrap_or(false) {
                fixed.push("Installed hook: .claude/settings.json".into());
            }
            if hook::install_cursor(root, "clrinf").unwrap_or(false) {
                fixed.push("Installed hook: .cursor/hooks.json".into());
            }
            if hook::install_antigravity(root, "clrinf").unwrap_or(false) {
                fixed.push("Installed hook: .agents/hooks.json".into());
            }
            if root.join(".git").is_dir() && hook::install_git(root, "clrinf", false).is_ok() {
                fixed.push("Installed hook: .git/hooks/pre-commit".into());
            }
        }
    }

    let mut checks = Vec::new();

    // 1. clrinf.rules.toml
    let rules = match Rules::load(root) {
        Ok(Some(r)) => {
            checks.push(DoctorCheck {
                name: "rules_file".into(),
                status: "pass".into(),
                summary: format!(
                    "clrinf.rules.toml valid ({} forbid, {} boundaries, {} services)",
                    r.file.forbid.len(),
                    r.file.boundaries.len(),
                    r.file.events.services.len()
                ),
                hint: None,
            });
            Some(r)
        }
        Ok(None) => {
            checks.push(DoctorCheck {
                name: "rules_file".into(),
                status: "warn".into(),
                summary: "clrinf.rules.toml not found".into(),
                hint: Some("Run 'clrinf init --guardrails' to bootstrap rules, hooks, and agent instructions.".into()),
            });
            None
        }
        Err(e) => {
            checks.push(DoctorCheck {
                name: "rules_file".into(),
                status: "fail".into(),
                summary: format!("Failed to parse clrinf.rules.toml: {e:#}"),
                hint: Some("Fix syntax or field names in clrinf.rules.toml.".into()),
            });
            None
        }
    };

    // 2. Agent instruction sync status (check-only)
    match agents::sync(root, rules.as_ref(), true) {
        Ok(results) => {
            let stale: Vec<String> = results
                .iter()
                .filter(|(_, s)| *s != Status::Unchanged)
                .map(|(p, _)| p.strip_prefix(root).unwrap_or(p).display().to_string())
                .collect();
            if stale.is_empty() {
                checks.push(DoctorCheck {
                    name: "agents_sync".into(),
                    status: "pass".into(),
                    summary: format!("Agent instruction files are in sync ({} checked)", results.len()),
                    hint: None,
                });
            } else {
                checks.push(DoctorCheck {
                    name: "agents_sync".into(),
                    status: "warn".into(),
                    summary: format!(
                        "{} agent instruction file(s) need sync: {}",
                        stale.len(),
                        stale.join(", ")
                    ),
                    hint: Some("Run 'clrinf agents sync' to refresh managed blocks.".into()),
                });
            }
        }
        Err(e) => checks.push(DoctorCheck {
            name: "agents_sync".into(),
            status: "fail".into(),
            summary: format!("Agent sync check failed: {e:#}"),
            hint: None,
        }),
    }

    // 3. Installed hooks
    let hook_targets = [
        (".claude/settings.json", "claude"),
        (".cursor/hooks.json", "cursor"),
        (".agents/hooks.json", "antigravity"),
        (".git/hooks/pre-commit", "git"),
    ];
    let mut installed = Vec::new();
    for (rel, label) in hook_targets {
        let p = root.join(rel);
        if p.is_file() && std::fs::read_to_string(&p).is_ok_and(|c| c.contains("clrinf")) {
            installed.push(label);
        }
    }
    if installed.is_empty() {
        checks.push(DoctorCheck {
            name: "hooks".into(),
            status: "warn".into(),
            summary: "No agent or git hooks installed".into(),
            hint: Some("Run 'clrinf hook install --agent all' (or claude|cursor|antigravity|git).".into()),
        });
    } else {
        checks.push(DoctorCheck {
            name: "hooks".into(),
            status: "pass".into(),
            summary: format!("Installed hooks: {}", installed.join(", ")),
            hint: None,
        });
    }

    // 4. Schema directory validation
    let schema_dir = rules
        .as_ref()
        .map(Rules::schema_dir)
        .unwrap_or_else(|| root.join(DEFAULT_SCHEMA_DIR));
    if !schema_dir.is_dir() {
        checks.push(DoctorCheck {
            name: "schemas".into(),
            status: "warn".into(),
            summary: format!(
                "Schema directory '{}' not found; event contract checks skipped.",
                schema_dir.display()
            ),
            hint: Some("Create schemas or configure [events] schema_dir in clrinf.rules.toml.".into()),
        });
    } else {
        match validator::check_schemas_quiet(&schema_dir) {
            Ok(n) => checks.push(DoctorCheck {
                name: "schemas".into(),
                status: "pass".into(),
                summary: format!("{n} valid Draft 2020-12 schema(s) in {}", schema_dir.display()),
                hint: None,
            }),
            Err(e) => checks.push(DoctorCheck {
                name: "schemas".into(),
                status: "fail".into(),
                summary: format!("Schema validation failed: {e:#}"),
                hint: Some(format!(
                    "Run 'clrinf check --schema-dir {}' for details.",
                    schema_dir.display()
                )),
            }),
        }
    }

    // 5. Full verify gate
    match verify::run(root, None) {
        Ok(rep) if rep.is_valid => {
            let warns = rep
                .issues
                .iter()
                .filter(|i| i.severity == IssueSeverity::Warning)
                .count();
            checks.push(DoctorCheck {
                name: "verify".into(),
                status: "pass".into(),
                summary: format!("verify passed ({} check(s), {warns} warning(s))", rep.checks.len()),
                hint: None,
            });
        }
        Ok(rep) => checks.push(DoctorCheck {
            name: "verify".into(),
            status: "fail".into(),
            summary: format!(
                "verify failed with {} error(s) across {} check(s)",
                rep.errors_count(),
                rep.checks.len()
            ),
            hint: Some("Run 'clrinf verify' to inspect and fix violations.".into()),
        }),
        Err(e) => checks.push(DoctorCheck {
            name: "verify".into(),
            status: "fail".into(),
            summary: format!("verify failed to execute: {e:#}"),
            hint: None,
        }),
    }

    // 6. parsql CLI vs Cargo.lock version check (when [parsql] / [[parsql]] is configured)
    if let Some(r) = &rules
        && !r.file.parsql.is_empty()
    {
        let cli_ver = detect_parsql_cli_version(root);
        let lock_ver = find_cargo_lock_parsql_version(root, r);
        checks.push(evaluate_parsql_version_check(
            cli_ver.as_deref(),
            lock_ver.as_deref(),
        ));
    }

    if let Some(scope_check) = evaluate_parsql_scope_policy_check(root) {
        checks.push(scope_check);
    }

    // 7. Federated workers
    let workers = WorkerManager::new().resolve_all_workers();
    let available: Vec<String> = workers
        .iter()
        .filter(|w| w.is_available)
        .map(|w| w.name.clone())
        .collect();
    let missing: Vec<String> = workers
        .iter()
        .filter(|w| !w.is_available)
        .map(|w| w.name.clone())
        .collect();
    if available.is_empty() {
        checks.push(DoctorCheck {
            name: "workers".into(),
            status: "warn".into(),
            summary: "No federated language workers found on PATH or workspace (guardrails work standalone)".into(),
            hint: Some("Optional: install language workers (clrinfcs, clrinfts, clrinfex, clrinfrs) if using code generation.".into()),
        });
    } else {
        let summary = if missing.is_empty() {
            format!("All federated workers available: {}", available.join(", "))
        } else {
            format!(
                "Available workers: {} (missing: {})",
                available.join(", "),
                missing.join(", ")
            )
        };
        checks.push(DoctorCheck {
            name: "workers".into(),
            status: "pass".into(),
            summary,
            hint: None,
        });
    }

    let ok = !checks.iter().any(|c| c.status == "fail");
    DoctorReport { ok, checks, fixed }
}

fn major_minor(version: &str) -> Option<(u64, u64)> {
    let trimmed = version.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor_raw = parts
        .next()?
        .split(['-', '+'])
        .next()
        .unwrap_or_default();
    let minor = minor_raw.parse::<u64>().ok()?;
    Some((major, minor))
}

fn parse_parsql_cli_version_from_json(raw: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    if val.get("tool").and_then(|t| t.as_str()) != Some("parsql") {
        return None;
    }
    val.get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_parsql_cli_version_from_text(raw: &str) -> Option<String> {
    raw.split_whitespace()
        .find(|tok| major_minor(tok).is_some())
        .map(|tok| tok.trim_start_matches('v').to_string())
}

fn detect_parsql_cli_version(root: &Path) -> Option<String> {
    if let Ok(out) = std::process::Command::new("parsql")
        .args(["version", "--json"])
        .current_dir(root)
        .output()
        && out.status.success()
        && let Some(ver) = parse_parsql_cli_version_from_json(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(ver);
    }

    if let Ok(out) = std::process::Command::new("parsql")
        .arg("--version")
        .current_dir(root)
        .output()
        && out.status.success()
    {
        return parse_parsql_cli_version_from_text(&String::from_utf8_lossy(&out.stdout));
    }

    None
}

fn parse_cargo_lock_parsql_version(lock_content: &str) -> Option<String> {
    let parsed: toml::Value = toml::from_str(lock_content).ok()?;
    let packages = parsed.get("package")?.as_array()?;
    let mut fallback: Option<String> = None;
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        let Some(ver) = pkg.get("version").and_then(|v| v.as_str()) else {
            continue;
        };
        if name == "parsql-core" {
            return Some(ver.to_string());
        }
        if (name == "parsql" || name.starts_with("parsql-")) && fallback.is_none() {
            fallback = Some(ver.to_string());
        }
    }
    fallback
}

fn find_cargo_lock_parsql_version(root: &Path, rules: &Rules) -> Option<String> {
    let mut candidates = Vec::new();
    let mut push_unique = |path: std::path::PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };

    for cfg in &rules.file.parsql {
        if let Some(manifest) = &cfg.cargo_manifest
            && let Some(parent) = root.join(manifest).parent()
        {
            for ancestor in parent.ancestors() {
                if !ancestor.starts_with(root) {
                    break;
                }
                push_unique(ancestor.join("Cargo.lock"));
                if ancestor == root {
                    break;
                }
            }
        }
    }
    for rel in [
        "Cargo.lock",
        "core/rust/Cargo.lock",
        "core/rust/crates/clrinf-parsql/Cargo.lock",
    ] {
        push_unique(root.join(rel));
    }

    for lock_path in candidates {
        if lock_path.is_file()
            && let Ok(content) = std::fs::read_to_string(&lock_path)
            && let Some(ver) = parse_cargo_lock_parsql_version(&content)
        {
            return Some(ver);
        }
    }
    None
}

fn evaluate_parsql_version_check(cli_ver: Option<&str>, lock_ver: Option<&str>) -> DoctorCheck {
    match (cli_ver, lock_ver) {
        (None, _) => DoctorCheck {
            name: "parsql".into(),
            status: "fail".into(),
            summary: "PARSQL_VERSION_MISMATCH: parsql CLI not found or failed to report version"
                .into(),
            hint: Some(
                "Install parsql CLI (cargo install parsql-cli) matching your Cargo.lock version."
                    .into(),
            ),
        },
        (Some(cli), Some(lock)) => {
            if let (Some(cli_mm), Some(lock_mm)) = (major_minor(cli), major_minor(lock))
                && cli_mm == lock_mm
            {
                DoctorCheck {
                    name: "parsql".into(),
                    status: "pass".into(),
                    summary: format!("parsql CLI {cli} matches Cargo.lock parsql {lock}"),
                    hint: None,
                }
            } else {
                DoctorCheck {
                    name: "parsql".into(),
                    status: "fail".into(),
                    summary: format!(
                        "PARSQL_VERSION_MISMATCH: parsql CLI {cli} does not match Cargo.lock parsql {lock}"
                    ),
                    hint: Some(format!(
                        "Install parsql CLI matching major.minor of {lock} (e.g. cargo install parsql-cli --version \"^{lock}\")."
                    )),
                }
            }
        }
        (Some(cli), None) => DoctorCheck {
            name: "parsql".into(),
            status: "pass".into(),
            summary: format!("parsql CLI {cli} available"),
            hint: None,
        },
    }
}

fn evaluate_parsql_scope_policy_check(root: &Path) -> Option<DoctorCheck> {
    let config_path = root.join("parsql.toml");
    let raw = std::fs::read_to_string(&config_path).ok()?;
    let parsed: toml::Value = toml::from_str(&raw).ok()?;
    let tables = parsed
        .get("scope")
        .and_then(|s| s.get("tables"))
        .and_then(|t| t.as_table())?;
    if tables.is_empty() {
        return None;
    }
    Some(DoctorCheck {
        name: "parsql_scope_policy".into(),
        status: "pass".into(),
        summary: format!(
            "{} table(s) protected by compile-time [scope.tables] in parsql.toml",
            tables.len()
        ),
        hint: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guardrails_init;

    #[test]
    fn empty_dir_warns_without_failing() {
        let dir = std::env::temp_dir().join(format!("clrinf-doctor-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let report = run(&dir);
        assert!(report.ok, "{:?}", report.checks);
        let status = |name: &str| {
            report
                .checks
                .iter()
                .find(|c| c.name == name)
                .unwrap()
                .status
                .as_str()
        };
        assert_eq!(status("rules_file"), "warn");
        assert_eq!(status("agents_sync"), "warn");
        assert_eq!(status("hooks"), "warn");
        assert_eq!(status("schemas"), "warn");
        assert_eq!(status("verify"), "pass");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn initialized_repo_passes_core_health_checks() {
        let dir = std::env::temp_dir().join(format!("clrinf-doctor-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("services/orders/src/domain")).unwrap();
        std::fs::write(
            dir.join("services/orders/src/domain/order.rs"),
            "pub struct Order { pub id: String }\n",
        )
        .unwrap();

        guardrails_init::init_guardrails(&dir, "claude", false, false).unwrap();

        let report = run(&dir);
        assert!(report.ok, "{:?}", report.checks);
        for name in ["rules_file", "agents_sync", "hooks", "verify"] {
            let c = report.checks.iter().find(|c| c.name == name).unwrap();
            assert_eq!(c.status, "pass", "expected pass for {name}: {:?}", c);
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_rules_file_causes_doctor_failure() {
        let dir = std::env::temp_dir().join(format!("clrinf-doctor-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clrinf.rules.toml"), "not valid = toml [[\n").unwrap();

        let report = run(&dir);
        assert!(!report.ok);
        let rules_check = report.checks.iter().find(|c| c.name == "rules_file").unwrap();
        assert_eq!(rules_check.status, "fail");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn doctor_fix_syncs_agents_and_installs_hooks() {
        let dir = std::env::temp_dir().join(format!("clrinf-doctor-fix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clrinf.rules.toml"), "[generated]\nprotect = true\n").unwrap();

        let before = run(&dir);
        assert_eq!(
            before.checks.iter().find(|c| c.name == "agents_sync").unwrap().status,
            "warn"
        );
        assert_eq!(
            before.checks.iter().find(|c| c.name == "hooks").unwrap().status,
            "warn"
        );

        let after = run_with_fix(&dir, true);
        assert!(after.ok, "{:?}", after.checks);
        assert!(!after.fixed.is_empty());
        assert_eq!(
            after.checks.iter().find(|c| c.name == "agents_sync").unwrap().status,
            "pass"
        );
        assert_eq!(
            after.checks.iter().find(|c| c.name == "hooks").unwrap().status,
            "pass"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsql_version_check_detects_match_mismatch_and_missing() {
        assert_eq!(
            parse_parsql_cli_version_from_json(r#"{"tool":"parsql","version":"0.6.0"}"#).as_deref(),
            Some("0.6.0")
        );
        assert_eq!(
            parse_parsql_cli_version_from_text("parsql 0.6.4").as_deref(),
            Some("0.6.4")
        );

        let lock = r#"
[[package]]
name = "parsql-core"
version = "0.6.0"
"#;
        assert_eq!(
            parse_cargo_lock_parsql_version(lock).as_deref(),
            Some("0.6.0")
        );

        let matched = evaluate_parsql_version_check(Some("0.6.4"), Some("0.6.0"));
        assert_eq!(matched.status, "pass");

        let mismatched = evaluate_parsql_version_check(Some("0.5.9"), Some("0.6.0"));
        assert_eq!(mismatched.status, "fail");
        assert!(mismatched.summary.contains("PARSQL_VERSION_MISMATCH"));
        assert!(
            mismatched
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("--version \"^0.6.0\"")),
            "{:?}",
            mismatched.hint
        );

        let missing = evaluate_parsql_version_check(None, Some("0.6.0"));
        assert_eq!(missing.status, "fail");
        assert!(missing.summary.contains("PARSQL_VERSION_MISMATCH"));
    }

    #[test]
    fn find_cargo_lock_walks_ancestors_for_nested_manifest_and_prefers_parsql_core() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-doctor-ancestor-lock-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("services/billing/crates/api")).unwrap();
        std::fs::write(
            dir.join("services/billing/crates/api/Cargo.toml"),
            "[package]\nname = \"billing-api\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("services/billing/Cargo.lock"),
            concat!(
                "[[package]]\nname = \"parsql-sqlite\"\nversion = \"0.6.1\"\n\n",
                "[[package]]\nname = \"parsql-core\"\nversion = \"0.6.3\"\n",
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join(RULES_FILE),
            "[parsql]\ncargo_manifest = \"services/billing/crates/api/Cargo.toml\"\n",
        )
        .unwrap();

        let rules = Rules::load(&dir).unwrap().unwrap();
        let found = find_cargo_lock_parsql_version(&dir, &rules);
        assert_eq!(found.as_deref(), Some("0.6.3"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsql_scope_policy_check_is_optional_and_counts_protected_tables() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-doctor-scope-policy-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Without parsql.toml, no scope policy check is emitted.
        assert!(evaluate_parsql_scope_policy_check(&dir).is_none());

        // With parsql.toml lacking [scope.tables], still None.
        std::fs::write(dir.join("parsql.toml"), "[migrations]\ndirectory = \"migrations\"\n")
            .unwrap();
        assert!(evaluate_parsql_scope_policy_check(&dir).is_none());

        // With [scope.tables], reports pass check with exact table count.
        std::fs::write(
            dir.join("parsql.toml"),
            "[scope.tables]\nvaults = \"user_id\"\nsessions = [\"tenant_id\", \"user_id\"]\n",
        )
        .unwrap();
        let check = evaluate_parsql_scope_policy_check(&dir).expect("scope check expected");
        assert_eq!(check.name, "parsql_scope_policy");
        assert_eq!(check.status, "pass");
        assert_eq!(
            check.summary,
            "2 table(s) protected by compile-time [scope.tables] in parsql.toml"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
