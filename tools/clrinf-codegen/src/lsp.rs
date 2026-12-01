//! Minimal pure-Rust LSP 3.17 diagnostics server for `clrinf lsp`.
//!
//! Communicates over stdio using JSON-RPC 2.0 + `Content-Length` framing and
//! publishes live architecture/drift diagnostics on `textDocument/didOpen`,
//! `textDocument/didChange` (in-memory overlays), and `textDocument/didSave`.

use crate::rules::{Rules, RULES_FILE};
use crate::scan::paths_match;
use crate::topology::IssueSeverity;
use crate::verify;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Maximum allowed LSP `Content-Length` header size (16 MiB).
pub const MAX_LSP_CONTENT_LENGTH: usize = 16 * 1024 * 1024;

/// Read one `Content-Length`-framed LSP message (`Ok(None)` cleanly at EOF).
pub fn read_message<R: BufRead>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut header_seen = false;

    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            if !header_seen {
                return Ok(None);
            }
            bail!("Unexpected EOF while reading LSP headers");
        }
        header_seen = true;
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let len: usize = value
                .trim()
                .parse()
                .context("Invalid LSP Content-Length header")?;
            content_length = Some(len);
        }
    }

    let len = content_length.context("Missing Content-Length header in LSP message")?;
    if len > MAX_LSP_CONTENT_LENGTH {
        bail!(
            "LSP Content-Length {len} exceeds maximum allowed size of {MAX_LSP_CONTENT_LENGTH} bytes"
        );
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let msg: Value = serde_json::from_slice(&buf).context("Invalid JSON in LSP payload")?;
    Ok(Some(msg))
}

/// Write one `Content-Length`-framed LSP message and flush.
pub fn write_message<W: Write>(writer: &mut W, msg: &Value) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes())?;
    writer.write_all(&body)?;
    writer.flush()?;
    Ok(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Convert a `file://` URI to a local filesystem `PathBuf`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else {
        rest.to_string()
    };
    let mut decoded = percent_decode(&rest);
    let b = decoded.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        decoded.remove(0);
    }
    Some(PathBuf::from(decoded))
}

fn same_file(root: &Path, issue_file: &str, target_file: &Path) -> bool {
    paths_match(&root.join(issue_file), target_file)
}

struct CachedRules {
    mtime: Option<SystemTime>,
    rules: Option<Rules>,
}

struct LspState {
    workspace_root: PathBuf,
    overlays: HashMap<PathBuf, String>,
    open_uris: HashMap<PathBuf, String>,
    rules_cache: Option<CachedRules>,
}

impl LspState {
    fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            overlays: HashMap::new(),
            open_uris: HashMap::new(),
            rules_cache: None,
        }
    }

    fn set_root(&mut self, root: PathBuf) {
        self.workspace_root = root;
        self.rules_cache = None;
    }

    fn invalidate_rules_cache(&mut self) {
        self.rules_cache = None;
    }

    fn rules_mtime(&self) -> Option<SystemTime> {
        std::fs::metadata(self.workspace_root.join(RULES_FILE))
            .and_then(|m| m.modified())
            .ok()
    }

    fn load_rules_cached(&mut self) -> Result<Option<&Rules>> {
        let mtime = self.rules_mtime();
        let cache_hit = self
            .rules_cache
            .as_ref()
            .is_some_and(|cached| cached.mtime == mtime);
        if !cache_hit {
            let loaded = Rules::load(&self.workspace_root)?;
            self.rules_cache = Some(CachedRules {
                mtime,
                rules: loaded,
            });
        }
        Ok(self
            .rules_cache
            .as_ref()
            .and_then(|cached| cached.rules.as_ref()))
    }

    fn remove_overlay_for(&mut self, path: &Path) {
        self.overlays.retain(|k, _| !paths_match(k, path));
    }

    fn remove_open_uri_for(&mut self, path: &Path) {
        self.open_uris.retain(|k, _| !paths_match(k, path));
    }

    fn set_overlay(&mut self, path: PathBuf, text: String) {
        self.remove_overlay_for(&path);
        self.overlays.insert(path, text);
    }

    fn diagnostics_notifications_for(&mut self, uri: &str) -> Vec<Value> {
        let Some(target_path) = uri_to_path(uri) else {
            return Vec::new();
        };
        let verify_result = (|| -> Result<verify::VerifyReport> {
            let rules = self.load_rules_cached()?.cloned();
            verify::run_with_rules_and_overlays(
                &self.workspace_root,
                rules.as_ref(),
                Some(std::slice::from_ref(&target_path)),
                &self.overlays,
            )
        })();

        match verify_result {
            Ok(report) => {
                let diagnostics = report
                    .issues
                    .into_iter()
                    .filter(|issue| {
                        issue
                            .file
                            .as_deref()
                            .is_some_and(|f| same_file(&self.workspace_root, f, &target_path))
                    })
                    .map(|issue| {
                        let line0 = issue.line.unwrap_or(1).saturating_sub(1);
                        let severity = match issue.severity {
                            IssueSeverity::Error => 1,
                            IssueSeverity::Warning => 2,
                        };
                        json!({
                            "range": {
                                "start": { "line": line0, "character": 0 },
                                "end": { "line": line0, "character": 1000 }
                            },
                            "severity": severity,
                            "code": issue.code,
                            "source": "clrinf",
                            "message": issue.message
                        })
                    })
                    .collect::<Vec<_>>();

                vec![json!({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": uri,
                        "diagnostics": diagnostics
                    }
                })]
            }
            Err(err) => vec![json!({
                "jsonrpc": "2.0",
                "method": "window/showMessage",
                "params": {
                    "type": 1,
                    "message": format!("clrinf verify error: {err:#}")
                }
            })],
        }
    }
}

pub fn run_stdio(default_root: &Path) -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    run_io(default_root, stdin.lock(), stdout.lock())
}

pub fn run_io<R: BufRead, W: Write>(
    default_root: &Path,
    mut reader: R,
    mut writer: W,
) -> Result<()> {
    let mut state = LspState::new(default_root.to_path_buf());
    let mut shutdown_requested = false;

    while let Some(msg) = read_message(&mut reader)? {
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();

        match method {
            "initialize" => {
                if let Some(init_path) = msg
                    .pointer("/params/rootUri")
                    .and_then(|v| v.as_str())
                    .and_then(uri_to_path)
                    .or_else(|| {
                        msg.pointer("/params/workspaceFolders/0/uri")
                            .and_then(|v| v.as_str())
                            .and_then(uri_to_path)
                    })
                    .or_else(|| {
                        msg.pointer("/params/rootPath")
                            .and_then(|v| v.as_str())
                            .map(PathBuf::from)
                    })
                    && init_path.exists()
                {
                    state.set_root(init_path);
                }
                if let Some(req_id) = id {
                    write_message(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "capabilities": {
                                    "textDocumentSync": {
                                        "openClose": true,
                                        "change": 1,
                                        "save": { "includeText": false }
                                    }
                                },
                                "serverInfo": {
                                    "name": "clrinf-lsp",
                                    "version": env!("CARGO_PKG_VERSION")
                                }
                            }
                        }),
                    )?;
                }
            }
            "initialized" => {}
            "shutdown" => {
                shutdown_requested = true;
                if let Some(req_id) = id {
                    write_message(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": Value::Null
                        }),
                    )?;
                }
            }
            "exit" => break,
            "textDocument/didOpen" => {
                if let Some(uri) = msg.pointer("/params/textDocument/uri").and_then(|v| v.as_str()) {
                    if let Some(path) = uri_to_path(uri) {
                        state.remove_open_uri_for(&path);
                        state.open_uris.insert(path.clone(), uri.to_string());
                        if let Some(text) =
                            msg.pointer("/params/textDocument/text").and_then(|v| v.as_str())
                        {
                            state.set_overlay(path, text.to_string());
                        }
                    }
                    for notif in state.diagnostics_notifications_for(uri) {
                        write_message(&mut writer, &notif)?;
                    }
                }
            }
            "textDocument/didChange" => {
                if let Some(uri) = msg.pointer("/params/textDocument/uri").and_then(|v| v.as_str()) {
                    if let Some(path) = uri_to_path(uri)
                        && let Some(changes) =
                            msg.pointer("/params/contentChanges").and_then(|v| v.as_array())
                    {
                        for change in changes {
                            if let Some(text) = change.get("text").and_then(|v| v.as_str()) {
                                state.set_overlay(path.clone(), text.to_string());
                            }
                        }
                    }
                    for notif in state.diagnostics_notifications_for(uri) {
                        write_message(&mut writer, &notif)?;
                    }
                }
            }
            "textDocument/didSave" => {
                if let Some(uri) = msg.pointer("/params/textDocument/uri").and_then(|v| v.as_str()) {
                    if let Some(path) = uri_to_path(uri) {
                        if let Some(text) = msg.pointer("/params/text").and_then(|v| v.as_str()) {
                            state.set_overlay(path, text.to_string());
                        } else {
                            state.remove_overlay_for(&path);
                        }
                    }
                    for notif in state.diagnostics_notifications_for(uri) {
                        write_message(&mut writer, &notif)?;
                    }
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = msg.pointer("/params/textDocument/uri").and_then(|v| v.as_str()) {
                    if let Some(path) = uri_to_path(uri) {
                        state.remove_overlay_for(&path);
                        state.remove_open_uri_for(&path);
                    }
                    write_message(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "textDocument/publishDiagnostics",
                            "params": {
                                "uri": uri,
                                "diagnostics": []
                            }
                        }),
                    )?;
                }
            }
            "workspace/didChangeWatchedFiles" => {
                state.invalidate_rules_cache();
                let mut uris: Vec<String> = state.open_uris.values().cloned().collect();
                uris.sort();
                for uri in uris {
                    for notif in state.diagnostics_notifications_for(&uri) {
                        write_message(&mut writer, &notif)?;
                    }
                }
            }
            _ => {
                if let Some(req_id) = id {
                    let code = if shutdown_requested { -32600 } else { -32601 };
                    write_message(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": code,
                                "message": format!("Method not found: {method}")
                            }
                        }),
                    )?;
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame(msg: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        write_message(&mut out, msg).unwrap();
        out
    }

    fn path_to_uri(path: &Path) -> String {
        let s = path.to_string_lossy();
        let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
        if trimmed.starts_with('/') {
            format!("file://{trimmed}")
        } else {
            format!("file:///{trimmed}")
        }
    }

    #[test]
    fn uri_to_path_decodes_windows_and_unix_uris() {
        assert_eq!(
            uri_to_path("file:///C:/repo/src/order.rs"),
            Some(PathBuf::from("C:/repo/src/order.rs"))
        );
        assert_eq!(
            uri_to_path("file:///c%3A/my%20repo/file.cs"),
            Some(PathBuf::from("c:/my repo/file.cs"))
        );
        assert_eq!(
            uri_to_path("file:///workspace/src/main.rs"),
            Some(PathBuf::from("/workspace/src/main.rs"))
        );
        assert_eq!(uri_to_path("http://example.com"), None);
    }

    #[test]
    fn lsp_publishes_diagnostics_on_open_and_clears_on_close() {
        let dir = std::env::temp_dir().join(format!("clrinf-lsp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/domain")).unwrap();
        std::fs::write(
            dir.join("clrinf.rules.toml"),
            r#"[[forbid]]
id = "domain-no-infra"
scope = "imports"
paths = ["src/domain"]
pattern = "Infrastructure"
reason = "Domain must stay clean"
"#,
        )
        .unwrap();
        let bad_content = "using App.Infrastructure.Db;\npublic class Bad {}\n";
        let bad_file = dir.join("src/domain/bad.cs");
        std::fs::write(&bad_file, bad_content).unwrap();

        let root_uri = path_to_uri(&dir);
        let file_uri = path_to_uri(&bad_file);

        let mut input = Vec::new();
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": file_uri,
                    "languageId": "csharp",
                    "version": 1,
                    "text": bad_content
                }
            }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didClose",
            "params": { "textDocument": { "uri": file_uri } }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "shutdown"
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "exit"
        })));

        let mut output = Vec::new();
        run_io(&dir, Cursor::new(input), &mut output).unwrap();

        let mut out_cursor = Cursor::new(output);
        let mut messages = Vec::new();
        while let Some(m) = read_message(&mut out_cursor).unwrap() {
            messages.push(m);
        }

        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["id"], 1);
        assert_eq!(
            messages[0]["result"]["capabilities"]["textDocumentSync"]["change"],
            1
        );
        assert_eq!(
            messages[0]["result"]["capabilities"]["textDocumentSync"]["openClose"],
            true
        );
        assert_eq!(messages[1]["method"], "textDocument/publishDiagnostics");
        let diags = messages[1]["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["code"], "RULE_FORBIDDEN_DEPENDENCY");
        assert_eq!(diags[0]["severity"], 1);
        assert_eq!(diags[0]["range"]["start"]["line"], 0);

        assert_eq!(messages[2]["method"], "textDocument/publishDiagnostics");
        assert_eq!(messages[2]["params"]["diagnostics"].as_array().unwrap().len(), 0);
        assert_eq!(messages[3]["id"], 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lsp_did_change_evaluates_unsaved_overlay_without_touching_disk() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-lsp-overlay-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/domain")).unwrap();
        std::fs::write(
            dir.join("clrinf.rules.toml"),
            r#"[[forbid]]
id = "domain-no-infra"
scope = "imports"
paths = ["src/domain"]
pattern = "Infrastructure"
reason = "Domain must stay clean"
"#,
        )
        .unwrap();

        let clean_on_disk = "using System;\npublic class Clean {}\n";
        let target_file = dir.join("src/domain/order.cs");
        std::fs::write(&target_file, clean_on_disk).unwrap();

        let root_uri = path_to_uri(&dir);
        let file_uri = path_to_uri(&target_file);

        let mut input = Vec::new();
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": file_uri,
                    "languageId": "csharp",
                    "version": 1,
                    "text": clean_on_disk
                }
            }
        })));
        // Unsaved edit introduces a forbidden import on line 2 (0-based line 1)
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": file_uri, "version": 2 },
                "contentChanges": [{
                    "text": "using System;\nusing App.Infrastructure.Db;\npublic class Dirty {}\n"
                }]
            }
        })));
        // Unsaved edit removes the forbidden import again
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": file_uri, "version": 3 },
                "contentChanges": [{
                    "text": clean_on_disk
                }]
            }
        })));
        // Re-introduce violation and then close document to verify diagnostics clear
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": file_uri, "version": 4 },
                "contentChanges": [{
                    "text": "using App.Infrastructure.Db;\npublic class DirtyAgain {}\n"
                }]
            }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didClose",
            "params": { "textDocument": { "uri": file_uri } }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "shutdown"
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "exit"
        })));

        let mut output = Vec::new();
        run_io(&dir, Cursor::new(input), &mut output).unwrap();

        // Disk contents must remain untouched throughout
        assert_eq!(std::fs::read_to_string(&target_file).unwrap(), clean_on_disk);

        let mut out_cursor = Cursor::new(output);
        let mut messages = Vec::new();
        while let Some(m) = read_message(&mut out_cursor).unwrap() {
            messages.push(m);
        }

        // [0] initialize, [1] didOpen (0 diags), [2] didChange #1 (1 diag on line 1),
        // [3] didChange #2 (0 diags), [4] didChange #3 (1 diag on line 0), [5] didClose (0 diags), [6] shutdown
        assert_eq!(messages.len(), 7, "{messages:?}");
        assert_eq!(messages[1]["params"]["diagnostics"].as_array().unwrap().len(), 0);

        let diags_v2 = messages[2]["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags_v2.len(), 1);
        assert_eq!(diags_v2[0]["code"], "RULE_FORBIDDEN_DEPENDENCY");
        assert_eq!(diags_v2[0]["range"]["start"]["line"], 1);

        assert_eq!(messages[3]["params"]["diagnostics"].as_array().unwrap().len(), 0);

        let diags_v4 = messages[4]["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags_v4.len(), 1);
        assert_eq!(diags_v4[0]["range"]["start"]["line"], 0);

        assert_eq!(messages[5]["method"], "textDocument/publishDiagnostics");
        assert_eq!(messages[5]["params"]["diagnostics"].as_array().unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn read_message_rejects_payload_exceeding_max_content_length() {
        let oversized = MAX_LSP_CONTENT_LENGTH + 1;
        let payload = format!("Content-Length: {oversized}\r\n\r\n{{}}");
        let mut cursor = Cursor::new(payload.as_bytes());
        let err = read_message(&mut cursor).unwrap_err();
        assert!(
            err.to_string().contains("exceeds maximum allowed size"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn lsp_surfaces_verify_errors_via_window_show_message() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-lsp-error-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        // Invalid TOML triggers Rules::load error during verification
        std::fs::write(dir.join("clrinf.rules.toml"), "[[forbid]\nbroken = [").unwrap();
        let file = dir.join("src/order.rs");
        std::fs::write(&file, "pub struct Order;\n").unwrap();

        let root_uri = path_to_uri(&dir);
        let file_uri = path_to_uri(&file);

        let mut input = Vec::new();
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": file_uri,
                    "languageId": "rust",
                    "version": 1,
                    "text": "pub struct Order;\n"
                }
            }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "shutdown"
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "exit"
        })));

        let mut output = Vec::new();
        run_io(&dir, Cursor::new(input), &mut output).unwrap();

        let mut out_cursor = Cursor::new(output);
        let mut messages = Vec::new();
        while let Some(m) = read_message(&mut out_cursor).unwrap() {
            messages.push(m);
        }

        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[1]["method"], "window/showMessage");
        assert_eq!(messages[1]["params"]["type"], 1);
        assert!(messages[1]["params"]["message"]
            .as_str()
            .unwrap()
            .contains("clrinf verify error"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lsp_watched_files_and_overlays_cover_boundaries_generated_and_drift() {
        let dir = std::env::temp_dir().join(format!(
            "clrinf-lsp-watched-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("services/orders/src")).unwrap();
        std::fs::create_dir_all(dir.join("services/billing/src")).unwrap();

        let rules_path = dir.join("clrinf.rules.toml");
        std::fs::write(
            &rules_path,
            concat!(
                "[generated]\nprotect = true\n\n",
                "[[boundaries]]\nid = \"iso\"\n",
                "modules = [\"services/orders\", \"services/billing\"]\n",
                "public = [\"contracts\"]\n",
                "reason = \"Use contracts\"\n",
            ),
        )
        .unwrap();

        let target_file = dir.join("services/orders/src/handler.rs");
        let clean = "pub fn handle() {}\n";
        std::fs::write(&target_file, clean).unwrap();

        let root_uri = path_to_uri(&dir);
        let file_uri = path_to_uri(&target_file);
        let rules_uri = path_to_uri(&rules_path);

        let mut input = Vec::new();
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": file_uri,
                    "languageId": "rust",
                    "version": 1,
                    "text": clean
                }
            }
        })));
        // Unsaved overlay adds generated marker -> RULE_GENERATED_FILE_MODIFIED
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": file_uri, "version": 2 },
                "contentChanges": [{
                    "text": "// Code generated by clrinf-codegen. DO NOT EDIT.\npub fn handle() {}\n"
                }]
            }
        })));
        // Unsaved overlay violates [[boundaries]] and performs a raw outbox write (drift)
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": file_uri, "version": 3 },
                "contentChanges": [{
                    "text": "use billing::internal::Secret;\npub fn handle() {\n    outbox.enqueue(ev);\n}\n"
                }]
            }
        })));
        // didChangeWatchedFiles invalidates cache and re-evaluates open overlay documents
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "workspace/didChangeWatchedFiles",
            "params": {
                "changes": [{ "uri": rules_uri, "type": 2 }]
            }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "shutdown"
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "exit"
        })));

        let mut output = Vec::new();
        run_io(&dir, Cursor::new(input), &mut output).unwrap();

        let mut out_cursor = Cursor::new(output);
        let mut messages = Vec::new();
        while let Some(m) = read_message(&mut out_cursor).unwrap() {
            messages.push(m);
        }

        // [0] initialize, [1] didOpen (0), [2] didChange generated (1),
        // [3] didChange boundary + drift outbox (2), [4] didChangeWatchedFiles re-eval (2), [5] shutdown
        assert_eq!(messages.len(), 6, "{messages:?}");
        assert_eq!(messages[1]["params"]["diagnostics"].as_array().unwrap().len(), 0);
        let gen_diags = messages[2]["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(gen_diags.len(), 1);
        assert_eq!(gen_diags[0]["code"], "RULE_GENERATED_FILE_MODIFIED");

        let v3_codes: Vec<&str> = messages[3]["params"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["code"].as_str())
            .collect();
        assert!(v3_codes.contains(&"RULE_MODULE_BOUNDARY_VIOLATION"), "{v3_codes:?}");
        assert!(v3_codes.contains(&"DRIFT_RAW_OUTBOX_WRITE"), "{v3_codes:?}");

        let watched_codes: Vec<&str> = messages[4]["params"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["code"].as_str())
            .collect();
        assert_eq!(watched_codes, v3_codes);

        // Also verify LspState mtime cache reuse and invalidation directly
        let mut state = LspState::new(dir.clone());
        assert!(state.rules_cache.is_none());
        let first = state.load_rules_cached().unwrap().unwrap().file.boundaries.len();
        assert_eq!(first, 1);
        assert!(state.rules_cache.is_some());
        // Calling again with unchanged mtime reuses cached rules
        let second = state.load_rules_cached().unwrap().unwrap().file.boundaries.len();
        assert_eq!(second, 1);
        // Invalidating drops cache and picks up updated clrinf.rules.toml
        std::fs::write(&rules_path, "[generated]\nprotect = false\n").unwrap();
        state.invalidate_rules_cache();
        assert!(state.rules_cache.is_none());
        let refreshed = state.load_rules_cached().unwrap().unwrap().file.boundaries.len();
        assert_eq!(refreshed, 0);

        let _ = std::fs::remove_dir_all(dir);
    }
}
