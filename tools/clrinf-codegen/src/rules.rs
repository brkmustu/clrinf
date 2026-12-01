//! Single source of truth for project architecture rules (`clrinf.rules.toml`).
//!
//! The same file drives (a) dependency-rule enforcement in `verify` and the
//! agent hooks, (b) the event/service topology mapping used by drift checks,
//! (c) the generated instruction blocks for AI agents (`agents sync`), and
//! (d) the default MCP tool profile. Instructions given to the agent and rules
//! enforced by tooling therefore cannot diverge.

use crate::scan::{collect_sources_with_overlays, normalize_path_key, paths_match, SourceFile};
use crate::topology::IssueSeverity;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

pub const RULES_FILE: &str = "clrinf.rules.toml";
pub const DEFAULT_SCHEMA_DIR: &str = "tools/clrinf-codegen/schemas";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsConfig {
    pub schema_dir: Option<String>,
    /// Service name -> source directory (relative to the project root).
    #[serde(default)]
    pub services: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ForbidScope {
    #[default]
    #[serde(alias = "any")]
    Raw,
    Code,
    Imports,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForbidRule {
    pub id: String,
    /// Path prefixes (relative to the project root) the rule applies to.
    pub paths: Vec<String>,
    /// Text pattern that must not appear in the selected scope under `paths`.
    pub pattern: String,
    pub reason: String,
    /// Optional extension filter (e.g. ["cs", "ts"]); empty means all supported.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Matching scope: "raw" (default, strips comments only), "code" (strips comments & strings), or "imports".
    #[serde(default)]
    pub scope: ForbidScope,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryRule {
    pub id: String,
    /// Module root directories (relative to project root) isolated from each other.
    pub modules: Vec<String>,
    /// Optional allowed public segments (e.g. ["contracts", "Contracts", "public", "Public"]).
    #[serde(default)]
    pub public: Vec<String>,
    pub reason: String,
    #[serde(default)]
    pub extensions: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeneratedConfig {
    #[serde(default = "default_true")]
    pub protect: bool,
}

impl Default for GeneratedConfig {
    fn default() -> Self {
        Self { protect: true }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsConfig {
    #[serde(default)]
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    pub profile: Option<String>,
}

/// Optional `parsql` verification settings under `[parsql]` in `clrinf.rules.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsqlVerifyConfig {
    /// Optional database/store identifier when multiple `[[parsql]]` entries are configured.
    #[serde(default)]
    pub name: Option<String>,
    /// Run `parsql migrate lint --strict` during full `clrinf verify`.
    #[serde(default)]
    pub migrate_lint_strict: bool,
    /// Optional `parsql.toml` configuration path passed via `--config` to `parsql` CLI.
    pub config: Option<String>,
    /// Optional migrations directory passed via `--dir` to `parsql migrate lint` /
    /// `parsql migrate validate` and `--from-migrations` to `parsql schema check`.
    pub migrations_dir: Option<String>,
    /// Optional minimum migration version passed via `--since` to `parsql migrate lint`.
    pub since: Option<String>,
    /// Run `parsql migrate validate` during full `clrinf verify`.
    #[serde(default)]
    pub migrate_validate: bool,
    /// Optional SQL dialect passed via `--dialect` to `parsql migrate lint` / `parsql schema check`.
    pub dialect: Option<String>,
    /// Optional named profile from `parsql.toml` passed via `--profile` to `parsql` CLI.
    pub profile: Option<String>,
    /// Schema check mode (`"off"`, `"snapshot"`, or `"live"`).
    pub schema_check: Option<String>,
    /// Snapshot files verified when `schema_check = "snapshot"` (defaults to `["parsql-schema.json"]`).
    #[serde(default)]
    pub schema_snapshots: Vec<String>,
    /// Run `parsql schema check --from-migrations <migrations_dir> -f <snapshot>` to verify snapshot drift.
    #[serde(default)]
    pub schema_drift_check: bool,
    /// Optional Cargo manifest path passed to `cargo check` when `run_cargo_check = true`.
    pub cargo_manifest: Option<String>,
    /// Execute `cargo check` with `PARSQL_SCHEMA_CHECK=<schema_check>` during full `clrinf verify`.
    #[serde(default)]
    pub run_cargo_check: bool,
}

fn deserialize_parsql_configs<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<ParsqlVerifyConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OneOrManyVisitor;

    impl<'de> serde::de::Visitor<'de> for OneOrManyVisitor {
        type Value = Vec<ParsqlVerifyConfig>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a [parsql] table or an array of [[parsql]] tables")
        }

        fn visit_map<A>(self, map: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let single = ParsqlVerifyConfig::deserialize(
                serde::de::value::MapAccessDeserializer::new(map),
            )?;
            Ok(vec![single])
        }

        fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(item) = seq.next_element::<ParsqlVerifyConfig>()? {
                items.push(item);
            }
            Ok(items)
        }
    }

    deserializer.deserialize_any(OneOrManyVisitor)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesFile {
    #[serde(default)]
    pub events: EventsConfig,
    #[serde(default)]
    pub forbid: Vec<ForbidRule>,
    #[serde(default)]
    pub boundaries: Vec<BoundaryRule>,
    #[serde(default)]
    pub generated: GeneratedConfig,
    #[serde(default)]
    pub agents: AgentsConfig,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default, deserialize_with = "deserialize_parsql_configs")]
    pub parsql: Vec<ParsqlVerifyConfig>,
}

#[derive(Debug, Clone)]
pub struct Rules {
    pub root: PathBuf,
    pub file: RulesFile,
}

impl Rules {
    /// Load `<root>/clrinf.rules.toml`; `Ok(None)` when it does not exist.
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let path = root.join(RULES_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("Reading {}", path.display()))?;
        let file: RulesFile =
            toml::from_str(&text).with_context(|| format!("Invalid {}", path.display()))?;
        for rule in &file.forbid {
            if rule.id.trim().is_empty() || rule.pattern.is_empty() || rule.paths.is_empty() {
                bail!(
                    "{}: forbid rule '{}' needs id, pattern and at least one path",
                    RULES_FILE,
                    rule.id
                );
            }
        }
        for rule in &file.boundaries {
            if rule.id.trim().is_empty() || rule.modules.len() < 2 {
                bail!(
                    "{}: boundary rule '{}' needs id and at least two modules",
                    RULES_FILE,
                    rule.id
                );
            }
        }
        let mut seen_parsql_names = std::collections::BTreeSet::new();
        for (idx, parsql) in file.parsql.iter().enumerate() {
            if let Some(name) = &parsql.name {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    bail!("{RULES_FILE}: parsql[{idx}].name cannot be empty");
                }
                if !seen_parsql_names.insert(trimmed.to_string()) {
                    bail!("{RULES_FILE}: duplicate [[parsql]] name '{trimmed}'");
                }
            } else if file.parsql.len() > 1 {
                bail!(
                    "{RULES_FILE}: each [[parsql]] entry must specify a unique `name` when multiple databases are configured"
                );
            }
            if let Some(mode) = &parsql.schema_check
                && !matches!(mode.as_str(), "off" | "snapshot" | "live")
            {
                bail!(
                    "{}: [parsql].schema_check '{}' must be one of \"off\", \"snapshot\", or \"live\"",
                    RULES_FILE,
                    mode
                );
            }
        }
        Ok(Some(Self {
            root: root.to_path_buf(),
            file,
        }))
    }

    pub fn schema_dir(&self) -> PathBuf {
        self.root.join(
            self.file
                .events
                .schema_dir
                .as_deref()
                .unwrap_or(DEFAULT_SCHEMA_DIR),
        )
    }

    pub fn service_dirs(&self) -> Vec<(String, PathBuf)> {
        self.file
            .events
            .services
            .iter()
            .map(|(name, dir)| (name.clone(), self.root.join(dir)))
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleIssue {
    pub severity: IssueSeverity,
    pub code: String,
    pub rule_id: String,
    pub message: String,
    pub file: String,
    pub line: usize,
}

fn rel_file_path(root: &Path, file: &Path) -> String {
    if let Ok(rel) = file.strip_prefix(root) {
        return rel.display().to_string();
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
    file.display().to_string()
}

fn check_file(rule: &ForbidRule, root: &Path, file: &SourceFile, out: &mut Vec<RuleIssue>) {
    if file.generated {
        return;
    }
    if !rule.extensions.is_empty() {
        let ext = file.path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !rule.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
            return;
        }
    }
    let rel_file = rel_file_path(root, &file.path);

    match rule.scope {
        ForbidScope::Imports => {
            for stmt in file.imports() {
                if stmt.target.contains(&rule.pattern) || stmt.raw.contains(&rule.pattern) {
                    out.push(RuleIssue {
                        severity: IssueSeverity::Error,
                        code: "RULE_FORBIDDEN_DEPENDENCY".into(),
                        rule_id: rule.id.clone(),
                        message: format!("[{}] {}", rule.id, rule.reason),
                        file: rel_file.clone(),
                        line: stmt.line,
                    });
                }
            }
        }
        ForbidScope::Code => {
            let code = file.code_only();
            for (i, line) in code.lines().enumerate() {
                if line.contains(&rule.pattern) {
                    out.push(RuleIssue {
                        severity: IssueSeverity::Error,
                        code: "RULE_FORBIDDEN_DEPENDENCY".into(),
                        rule_id: rule.id.clone(),
                        message: format!("[{}] {}", rule.id, rule.reason),
                        file: rel_file.clone(),
                        line: i + 1,
                    });
                }
            }
        }
        ForbidScope::Raw => {
            let no_comments = file.without_comments();
            for (i, line) in no_comments.lines().enumerate() {
                if line.contains(&rule.pattern) {
                    out.push(RuleIssue {
                        severity: IssueSeverity::Error,
                        code: "RULE_FORBIDDEN_DEPENDENCY".into(),
                        rule_id: rule.id.clone(),
                        message: format!("[{}] {}", rule.id, rule.reason),
                        file: rel_file.clone(),
                        line: i + 1,
                    });
                }
            }
        }
    }
}

/// Enforce `[[forbid]]` rules. When `only` is given, restrict to those files.
#[cfg_attr(not(test), allow(dead_code))]
pub fn check_forbid(rules: &Rules, only: Option<&[PathBuf]>) -> Result<Vec<RuleIssue>> {
    check_forbid_with_overlays(rules, only, &HashMap::new())
}

/// Enforce `[[forbid]]` rules, preferring unsaved in-memory `overlays` over disk.
pub fn check_forbid_with_overlays(
    rules: &Rules,
    only: Option<&[PathBuf]>,
    overlays: &HashMap<PathBuf, String>,
) -> Result<Vec<RuleIssue>> {
    let mut issues = Vec::new();
    for rule in &rules.file.forbid {
        for prefix in &rule.paths {
            let dir = rules.root.join(prefix);
            for file in collect_sources_with_overlays(&dir, overlays)? {
                if let Some(only) = only
                    && !only.iter().any(|o| paths_match(o, &file.path))
                {
                    continue;
                }
                check_file(rule, &rules.root, &file, &mut issues);
            }
        }
    }
    issues.sort_by(|a, b| (&a.file, a.line, &a.rule_id).cmp(&(&b.file, b.line, &b.rule_id)));
    issues.dedup_by(|a, b| a.file == b.file && a.line == b.line && a.rule_id == b.rule_id);
    Ok(issues)
}

const GENERIC_MODULE_SEGMENTS: &[&str] = &["src", "lib", "app"];

fn module_segment_name(module_dir: &str) -> String {
    let parts: Vec<&str> = module_dir
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if let Some(&meaningful) = parts
        .iter()
        .rev()
        .find(|seg| !GENERIC_MODULE_SEGMENTS.iter().any(|g| seg.eq_ignore_ascii_case(g)))
    {
        meaningful.to_ascii_lowercase()
    } else {
        parts
            .last()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default()
    }
}

fn split_top_level_commas(inner: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(&inner[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    items.push(&inner[start..]);
    items
}

fn expand_import_targets(target: &str) -> Vec<String> {
    let Some(open) = target.find('{') else {
        return vec![target.to_string()];
    };
    let mut depth = 0usize;
    let mut close_opt = None;
    for (rel_idx, ch) in target[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_opt = Some(open + rel_idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close_opt else {
        return vec![target.to_string()];
    };
    let prefix = &target[..open];
    let inner = &target[open + 1..close];
    let suffix = &target[close + 1..];

    let mut expanded = Vec::new();
    for raw_item in split_top_level_commas(inner) {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let combined = if item == "self" || item.starts_with("self ") {
            format!("{}{}", prefix.trim_end_matches("::"), suffix)
        } else {
            format!("{prefix}{item}{suffix}")
        };
        expanded.extend(expand_import_targets(&combined));
    }
    if expanded.is_empty() {
        vec![target.to_string()]
    } else {
        expanded
    }
}

fn strip_import_alias(target: &str) -> &str {
    let mut prev_ws = false;
    for (idx, ch) in target.char_indices() {
        if prev_ws {
            let rest = &target[idx..];
            if rest.len() >= 2
                && rest.as_bytes()[..2].eq_ignore_ascii_case(b"as")
                && rest[2..].chars().next().is_some_and(char::is_whitespace)
            {
                return target[..idx].trim_end();
            }
        }
        prev_ws = ch.is_whitespace();
    }
    target.trim()
}

fn target_segments(target: &str) -> Vec<String> {
    target
        .split(['/', '\\', '.', ':', ';', ' ', '{', '}', ','])
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Enforce `[[boundaries]]` module isolation rules. When `only` is given, restrict to those files.
#[cfg_attr(not(test), allow(dead_code))]
pub fn check_boundaries(rules: &Rules, only: Option<&[PathBuf]>) -> Result<Vec<RuleIssue>> {
    check_boundaries_with_overlays(rules, only, &HashMap::new())
}

/// Enforce `[[boundaries]]` module isolation rules, preferring unsaved in-memory `overlays` over disk.
pub fn check_boundaries_with_overlays(
    rules: &Rules,
    only: Option<&[PathBuf]>,
    overlays: &HashMap<PathBuf, String>,
) -> Result<Vec<RuleIssue>> {
    let mut issues = Vec::new();
    for rule in &rules.file.boundaries {
        let entries: Vec<(&str, String, String)> = rule
            .modules
            .iter()
            .map(|m| {
                let name = module_segment_name(m);
                let norm = name.replace('-', "_");
                (m.as_str(), name, norm)
            })
            .collect();
        let public_lower: Vec<String> =
            rule.public.iter().map(|p| p.to_ascii_lowercase()).collect();

        for (mod_dir, self_mod, self_mod_norm) in &entries {
            let dir = rules.root.join(mod_dir);
            for file in collect_sources_with_overlays(&dir, overlays)? {
                if file.generated {
                    continue;
                }
                if let Some(only) = only
                    && !only.iter().any(|o| paths_match(o, &file.path))
                {
                    continue;
                }
                if !rule.extensions.is_empty() {
                    let ext = file.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if !rule.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                        continue;
                    }
                }

                let rel_file = rel_file_path(&rules.root, &file.path);

                for stmt in file.imports() {
                    for expanded_target in expand_import_targets(&stmt.target) {
                        let clean_target = strip_import_alias(&expanded_target);
                        let segs = target_segments(clean_target);
                        for (_, other_mod, other_mod_norm) in &entries {
                            if other_mod_norm == self_mod_norm {
                                continue;
                            }
                            if let Some(mod_pos) = segs
                                .iter()
                                .position(|s| s.replace('-', "_") == *other_mod_norm)
                            {
                                let after_mod = &segs[mod_pos + 1..];
                                let is_public = !public_lower.is_empty()
                                    && after_mod
                                        .iter()
                                        .any(|s| public_lower.iter().any(|p| s == p));
                                if !is_public {
                                    issues.push(RuleIssue {
                                        severity: IssueSeverity::Error,
                                        code: "RULE_MODULE_BOUNDARY_VIOLATION".into(),
                                        rule_id: rule.id.clone(),
                                        message: format!(
                                            "[{}] Module '{}' imports internal target '{}' from module '{}': {}",
                                            rule.id, self_mod, expanded_target, other_mod, rule.reason
                                        ),
                                        file: rel_file.clone(),
                                        line: stmt.line,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    issues.sort_by(|a, b| (&a.file, a.line, &a.rule_id).cmp(&(&b.file, b.line, &b.rule_id)));
    issues.dedup_by(|a, b| a.file == b.file && a.line == b.line && a.rule_id == b.rule_id);
    Ok(issues)
}

/// Constraint sentences for agents derived from the rules (used by plans and `agents sync`).
pub fn constraint_lines(rules: Option<&Rules>) -> Vec<String> {
    let mut lines = vec![
        "Never edit files marked `Code generated by clrinf-codegen`; change the schema and regenerate.".to_string(),
        "Never write to the outbox directly; publish through the generated publisher.".to_string(),
    ];
    if let Some(r) = rules {
        for f in &r.file.forbid {
            let scope_note = match f.scope {
                ForbidScope::Imports => " (imports only)",
                ForbidScope::Code => " (code only, strings excluded)",
                ForbidScope::Raw => "",
            };
            lines.push(format!(
                "[{}] `{}` must not contain `{}`{}: {}",
                f.id,
                f.paths.join("`, `"),
                f.pattern,
                scope_note,
                f.reason
            ));
        }
        for b in &r.file.boundaries {
            let pub_note = if b.public.is_empty() {
                String::new()
            } else {
                format!(" (allowed public surfaces: `{}`)", b.public.join("`, `"))
            };
            lines.push(format!(
                "[{}] Modules `{}` are isolated{}: {}",
                b.id,
                b.modules.join("`, `"),
                pub_note,
                b.reason
            ));
        }
        lines.extend(r.file.agents.extra.iter().cloned());
    }
    lines
}

pub const BLOCK_START: &str = "<!-- clrinf:start -->";
pub const BLOCK_END: &str = "<!-- clrinf:end -->";

/// Managed instruction block for AGENTS.md / CLAUDE.md / Cursor rules.
pub fn render_agent_block(rules: Option<&Rules>) -> String {
    let mut out = String::new();
    out.push_str(BLOCK_START);
    out.push_str("\n## clrinf — architecture guardrails (generated)\n\n");
    out.push_str(&format!(
        "Source of truth: `{RULES_FILE}`. Regenerate with `clrinf agents sync`; do not edit this block by hand.\n\n"
    ));
    out.push_str("### Workflow\n");
    out.push_str("- Before changing or adding an event, call `clrinf_plan_change` (or `clrinf topology impact <event>`) and load only the files it lists.\n");
    out.push_str("- Register publishers/subscribers with `clrinf event subscribe|publish`; implement only the handler body or publish call site.\n");
    out.push_str("- C# CRUD: never read generated files under `obj/`. Change behavior with a hook rule (`clrinf rule new --on before-create|before-update|before-delete`) or eject one operation (`clrinfcs eject <Entity> --operation <Op>`).\n");
    out.push_str("- Verify with `clrinf verify --changed` (runs automatically after edits when `clrinf hook install` was used).\n\n");
    out.push_str("### Rules\n");
    for line in constraint_lines(rules) {
        out.push_str(&format!("- {line}\n"));
    }
    if let Some(r) = rules {
        let services = r.service_dirs();
        out.push_str("\n### Event topology\n");
        out.push_str(&format!(
            "- Schemas: `{}`\n",
            r.file
                .events
                .schema_dir
                .as_deref()
                .unwrap_or(DEFAULT_SCHEMA_DIR)
        ));
        for (name, _) in &services {
            let dir = &r.file.events.services[name];
            out.push_str(&format!("- Service `{name}` lives in `{dir}`\n"));
        }
    }
    out.push_str(BLOCK_END);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules_with(toml_text: &str, root: &Path) -> Rules {
        Rules {
            root: root.to_path_buf(),
            file: toml::from_str(toml_text).unwrap(),
        }
    }

    #[test]
    fn parses_and_rejects_unknown_keys() {
        assert!(toml::from_str::<RulesFile>(
            "[events]\nschema_dir = \"s\"\n[events.services]\nbilling = \"b\""
        )
        .is_ok());
        assert!(toml::from_str::<RulesFile>("bogus = 1").is_err());
    }

    #[test]
    fn forbid_rule_flags_code_but_not_comments_or_generated() {
        let dir = std::env::temp_dir().join(format!("clrinf-rules-test-{}", std::process::id()));
        let domain = dir.join("src/domain");
        std::fs::create_dir_all(&domain).unwrap();
        std::fs::write(
            domain.join("a.ts"),
            "import x from \"../Infrastructure/db\";\n// Infrastructure note\n",
        )
        .unwrap();
        std::fs::write(
            domain.join("gen.ts"),
            "// Code generated by clrinf-codegen. DO NOT EDIT.\nimport Infrastructure from \"x\";\n",
        )
        .unwrap();
        let rules = rules_with(
            "[[forbid]]\nid=\"domain-no-infra\"\npaths=[\"src/domain\"]\npattern=\"Infrastructure\"\nreason=\"no infra\"\n",
            &dir,
        );
        let issues = check_forbid(&rules, None).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].line, 1);
        let block = render_agent_block(Some(&rules));
        assert!(block.contains("domain-no-infra") && block.starts_with(BLOCK_START));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn forbid_imports_scope_ignores_non_import_mentions_and_strings() {
        let dir = std::env::temp_dir().join(format!("clrinf-rules-imports-{}", std::process::id()));
        let domain = dir.join("src/domain");
        std::fs::create_dir_all(&domain).unwrap();
        std::fs::write(
            domain.join("order.rs"),
            "/* /* Infrastructure */ */\nuse crate::Infrastructure::Repo;\npub fn label() -> &'static str { \"Infrastructure\" }\npub struct InfrastructureDoc;\n",
        )
        .unwrap();
        std::fs::write(
            domain.join("item.cs"),
            "using System;\nusing var conn = OpenInfrastructure();\nusing App.Infrastructure.Db;\n",
        )
        .unwrap();
        let rules = rules_with(
            "[[forbid]]\nid=\"domain-no-infra\"\nscope=\"imports\"\npaths=[\"src/domain\"]\npattern=\"Infrastructure\"\nreason=\"no infra imports\"\n",
            &dir,
        );
        let issues = check_forbid(&rules, None).unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].file.replace('\\', "/"), "src/domain/item.cs");
        assert_eq!(issues[0].line, 3);
        assert_eq!(issues[1].file.replace('\\', "/"), "src/domain/order.rs");
        assert_eq!(issues[1].line, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn forbid_code_scope_ignores_string_literals_while_raw_keeps_them() {
        let dir = std::env::temp_dir().join(format!("clrinf-rules-scope-{}", std::process::id()));
        let domain = dir.join("src/domain");
        std::fs::create_dir_all(&domain).unwrap();
        std::fs::write(
            domain.join("msg.cs"),
            "var a = @\"Infrastructure\";\n// Infrastructure\n",
        )
        .unwrap();
        let code_rules = rules_with(
            "[[forbid]]\nid=\"no-infra-code\"\nscope=\"code\"\npaths=[\"src/domain\"]\npattern=\"Infrastructure\"\nreason=\"no infra\"\n",
            &dir,
        );
        assert!(check_forbid(&code_rules, None).unwrap().is_empty());

        let raw_rules = rules_with(
            "[[forbid]]\nid=\"no-infra-raw\"\npaths=[\"src/domain\"]\npattern=\"Infrastructure\"\nreason=\"no infra\"\n",
            &dir,
        );
        let issues = check_forbid(&raw_rules, None).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].line, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn boundary_rules_block_internal_cross_module_imports_and_allow_public_contracts() {
        let dir =
            std::env::temp_dir().join(format!("clrinf-rules-boundary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("services/orders/src")).unwrap();
        std::fs::create_dir_all(dir.join("services/billing/src")).unwrap();

        std::fs::write(
            dir.join("services/orders/src/handler.ts"),
            "import { Local } from './domain';\nimport { BillingEvent } from '../../billing/contracts/events';\nimport { Ledger } from '../../billing/src/internal/ledger';\n// import { Fake } from '../../billing/src/secret';\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("services/billing/src/app.rs"),
            "use crate::billing_internal::Calc;\nuse orders::internal::OrderRepo;\n",
        )
        .unwrap();

        let rules = rules_with(
            "[[boundaries]]\nid=\"module-isolation\"\nmodules=[\"services/orders\", \"services/billing\"]\npublic=[\"contracts\", \"Contracts\"]\nreason=\"Import only public contracts across modules\"\n",
            &dir,
        );
        let issues = check_boundaries(&rules, None).unwrap();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0].code, "RULE_MODULE_BOUNDARY_VIOLATION");
        assert_eq!(
            issues[0].file.replace('\\', "/"),
            "services/billing/src/app.rs"
        );
        assert_eq!(issues[0].line, 2);
        assert_eq!(
            issues[1].file.replace('\\', "/"),
            "services/orders/src/handler.ts"
        );
        assert_eq!(issues[1].line, 3);

        let lines = constraint_lines(Some(&rules));
        assert!(lines
            .iter()
            .any(|l| l.contains("module-isolation") && l.contains("contracts")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn boundary_rules_prevent_src_collision_and_grouped_import_bypass() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-rules-boundary-group-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("services/orders/src")).unwrap();
        std::fs::create_dir_all(dir.join("services/billing/src")).unwrap();

        // Mixed grouped import: one public (`contracts::Ev`) + one internal (`internal::Secret`) -> MUST FAIL
        std::fs::write(
            dir.join("services/orders/src/mixed.rs"),
            "use crate::billing::{contracts::Ev, internal::Secret};\n",
        )
        .unwrap();
        // Pure public grouped import -> MUST PASS
        std::fs::write(
            dir.join("services/orders/src/ok.rs"),
            "use crate::billing::{contracts::Ev, contracts::Dto};\n",
        )
        .unwrap();
        // Cross-module from billing/src into orders::internal -> MUST FAIL even though both end in `/src`
        std::fs::write(
            dir.join("services/billing/src/leak.rs"),
            "use crate::orders::repo::OrderRepo;\n",
        )
        .unwrap();

        let rules = rules_with(
            "[[boundaries]]\nid=\"module-isolation\"\nmodules=[\"services/orders/src\", \"services/billing/src\"]\npublic=[\"contracts\", \"Contracts\"]\nreason=\"Import only public contracts across modules\"\n",
            &dir,
        );
        assert_eq!(module_segment_name("services/orders/src"), "orders");
        assert_eq!(module_segment_name("services/billing/src"), "billing");

        let issues = check_boundaries(&rules, None).unwrap();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(
            issues[0].file.replace('\\', "/"),
            "services/billing/src/leak.rs"
        );
        assert_eq!(issues[0].code, "RULE_MODULE_BOUNDARY_VIOLATION");
        assert_eq!(
            issues[1].file.replace('\\', "/"),
            "services/orders/src/mixed.rs"
        );
        assert_eq!(issues[1].code, "RULE_MODULE_BOUNDARY_VIOLATION");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsql_verify_config_validates_schema_check_mode() {
        let dir = std::env::temp_dir().join(format!("clrinf-rules-parsql-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join(RULES_FILE),
            "[parsql]\nmigrate_lint_strict = true\nmigrate_validate = true\nconfig = \"parsql.toml\"\ndialect = \"scramdb\"\nprofile = \"ci\"\nmigrations_dir = \"migrations\"\nsince = \"20260101\"\nschema_drift_check = true\nschema_check = \"snapshot\"\nschema_snapshots = [\"crates/db/parsql-schema.json\"]\n",
        )
        .unwrap();
        let loaded = Rules::load(&dir).unwrap().unwrap();
        assert_eq!(loaded.file.parsql.len(), 1);
        let parsql = &loaded.file.parsql[0];
        assert!(parsql.migrate_lint_strict);
        assert!(parsql.migrate_validate);
        assert!(parsql.schema_drift_check);
        assert_eq!(parsql.config.as_deref(), Some("parsql.toml"));
        assert_eq!(parsql.dialect.as_deref(), Some("scramdb"));
        assert_eq!(parsql.profile.as_deref(), Some("ci"));
        assert_eq!(parsql.migrations_dir.as_deref(), Some("migrations"));
        assert_eq!(parsql.since.as_deref(), Some("20260101"));
        assert_eq!(parsql.schema_check.as_deref(), Some("snapshot"));
        assert_eq!(
            parsql.schema_snapshots,
            vec!["crates/db/parsql-schema.json"]
        );

        std::fs::write(
            dir.join(RULES_FILE),
            "[[parsql]]\nname = \"shared\"\nschema_check = \"snapshot\"\n\n[[parsql]]\nname = \"local\"\nschema_check = \"off\"\n",
        )
        .unwrap();
        let multi = Rules::load(&dir).unwrap().unwrap();
        assert_eq!(multi.file.parsql.len(), 2);
        assert_eq!(multi.file.parsql[0].name.as_deref(), Some("shared"));
        assert_eq!(multi.file.parsql[1].name.as_deref(), Some("local"));

        std::fs::write(
            dir.join(RULES_FILE),
            "[[parsql]]\nname = \"dup\"\n\n[[parsql]]\nname = \"dup\"\n",
        )
        .unwrap();
        assert!(Rules::load(&dir).is_err());

        std::fs::write(dir.join(RULES_FILE), "[parsql]\nschema_check = \"bogus\"\n").unwrap();
        assert!(Rules::load(&dir).is_err());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn boundary_rules_block_alias_bypass_pre_module_public_and_hyphenated_crates() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-rules-boundary-hardening-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("crates/order-service/src")).unwrap();
        std::fs::create_dir_all(dir.join("crates/billing/src")).unwrap();

        // 1. Alias matching public segment MUST fail
        std::fs::write(
            dir.join("crates/order-service/src/alias_bypass.rs"),
            "use crate::billing::internal::Secret as contracts;\n",
        )
        .unwrap();
        // 2. Public segment with internal-looking alias MUST pass
        std::fs::write(
            dir.join("crates/order-service/src/alias_ok.rs"),
            "use crate::billing::contracts::Ev as internal_ev;\n",
        )
        .unwrap();
        // 3. Public segment appearing BEFORE target module MUST fail
        std::fs::write(
            dir.join("crates/order-service/src/pre_mod.rs"),
            "use crate::contracts::billing::internal::Secret;\n",
        )
        .unwrap();
        // 4. Hyphenated module dir `crates/order-service/src` vs snake_case Rust crate `order_service` MUST fail
        std::fs::write(
            dir.join("crates/billing/src/hyphen.rs"),
            "use order_service::internal::Foo;\n",
        )
        .unwrap();

        let rules = rules_with(
            "[[boundaries]]\nid=\"module-isolation\"\nmodules=[\"crates/order-service/src\", \"crates/billing/src\"]\npublic=[\"contracts\", \"Contracts\"]\nreason=\"Import only public contracts across modules\"\n",
            &dir,
        );
        let issues = check_boundaries(&rules, None).unwrap();
        let files: Vec<String> = issues
            .iter()
            .map(|i| i.file.replace('\\', "/"))
            .collect();
        assert_eq!(
            files,
            vec![
                "crates/billing/src/hyphen.rs",
                "crates/order-service/src/alias_bypass.rs",
                "crates/order-service/src/pre_mod.rs",
            ],
            "{issues:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
