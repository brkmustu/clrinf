use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{ItemUse, UseTree};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchViolation {
    pub rule_id: String,
    pub severity: String,
    pub message: String,
    pub file_path: String,
    pub line_number: usize,
}

pub struct Linter;

impl Linter {
    pub fn lint_directory(dir: &Path) -> Vec<ArchViolation> {
        let mut violations = Vec::new();

        for entry in WalkDir::new(dir)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "rs"))
        {
            let path = entry.path();
            let path_str = path.to_string_lossy();

            // Skip target directory
            if path_str.contains("/target/") || path_str.contains("\\target\\") {
                continue;
            }

            if let Ok(content) = fs::read_to_string(path) {
                Self::lint_file(path, &content, &mut violations);
            }
        }

        violations
    }

    pub fn lint_file(path: &Path, content: &str, violations: &mut Vec<ArchViolation>) {
        let path_str = path.to_string_lossy().replace('\\', "/");
        let is_domain = path_str.contains("-domain/src") || path_str.contains("/domain/");

        let parsed = match syn::parse_file(content) {
            Ok(f) => f,
            Err(_) => return,
        };

        struct UseVisitor<'a> {
            violations: &'a mut Vec<ArchViolation>,
            path_str: String,
            is_domain: bool,
        }

        impl<'ast, 'a> Visit<'ast> for UseVisitor<'a> {
            fn visit_item_use(&mut self, node: &'ast ItemUse) {
                if self.is_domain {
                    let mut imports = Vec::new();
                    collect_use_paths(&node.tree, "", &mut imports);

                    let forbidden = ["axum", "sqlx", "actix", "reqwest", "tokio::net"];
                    for (path_prefix, line_number) in imports {
                        for f in forbidden {
                            if path_prefix.starts_with(f) {
                                self.violations.push(ArchViolation {
                                    rule_id: "RUST_ARCH001".into(),
                                    severity: "Error".into(),
                                    message: format!(
                                        "Domain layer cannot contain framework dependency: '{path_prefix}'"
                                    ),
                                    file_path: self.path_str.clone(),
                                    line_number,
                                });
                            }
                        }
                    }
                }
                syn::visit::visit_item_use(self, node);
            }
        }

        let mut visitor = UseVisitor {
            violations,
            path_str: path_str.clone(),
            is_domain,
        };
        visitor.visit_file(&parsed);
    }
}

fn collect_use_paths(tree: &UseTree, prefix: &str, out: &mut Vec<(String, usize)>) {
    match tree {
        UseTree::Path(p) => {
            let seg = p.ident.to_string();
            let next_prefix = if prefix.is_empty() {
                seg
            } else {
                format!("{prefix}::{seg}")
            };
            collect_use_paths(&p.tree, &next_prefix, out);
        }
        UseTree::Name(n) => {
            let seg = n.ident.to_string();
            let full = if prefix.is_empty() {
                seg
            } else {
                format!("{prefix}::{seg}")
            };
            out.push((full, n.span().start().line));
        }
        UseTree::Rename(r) => {
            let seg = r.ident.to_string();
            let full = if prefix.is_empty() {
                seg
            } else {
                format!("{prefix}::{seg}")
            };
            out.push((full, r.span().start().line));
        }
        UseTree::Group(g) => {
            for item in &g.items {
                collect_use_paths(item, prefix, out);
            }
        }
        UseTree::Glob(g) => {
            let full = if prefix.is_empty() {
                "*".to_string()
            } else {
                format!("{prefix}::*")
            };
            out.push((full, g.span().start().line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lint_file_checks_all_group_imports_and_reports_real_line_numbers() {
        let content = r#"use std::collections::HashMap;
use tokio::{
    sync::Mutex,
    net::TcpListener,
};
use reqwest::Client;
"#;
        let mut violations = Vec::new();
        Linter::lint_file(
            Path::new("crates/orders-domain/src/lib.rs"),
            content,
            &mut violations,
        );

        assert_eq!(violations.len(), 2, "{violations:?}");
        assert_eq!(violations[0].rule_id, "RUST_ARCH001");
        assert_eq!(violations[0].line_number, 4);
        assert!(violations[0].message.contains("tokio::net::TcpListener"));
        assert!(
            violations[0]
                .message
                .contains("Domain layer cannot contain framework dependency")
        );

        assert_eq!(violations[1].rule_id, "RUST_ARCH001");
        assert_eq!(violations[1].line_number, 6);
        assert!(violations[1].message.contains("reqwest::Client"));
    }

    #[test]
    fn lint_file_ignores_non_domain_and_allows_safe_grouped_imports() {
        let content = r#"use tokio::sync::Mutex;
use std::{fmt, io};
"#;
        let mut domain_violations = Vec::new();
        Linter::lint_file(
            Path::new("services/orders/domain/model.rs"),
            content,
            &mut domain_violations,
        );
        assert!(domain_violations.is_empty());

        let mut infra_violations = Vec::new();
        Linter::lint_file(
            Path::new("crates/orders-infra/src/lib.rs"),
            "use axum::Router;\n",
            &mut infra_violations,
        );
        assert!(infra_violations.is_empty());
    }
}
