//! `aa-lsp`: strict `Content-Length: N\r\n\r\n<json>` stdio JSON-RPC 2.0 Language
//! Server publishing live `aa-edge` / `aa-server` diagnostics, hover cards (pane/task
//! ownership + team lessons), and quick-fix code actions.

pub mod framing;
pub mod handlers;

use std::sync::Arc;

use aa_edge::TextPositionJson;
use aa_protocol::config::AssistantConfig;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, BufReader};

use crate::framing::{FramingError, read_lsp_message, write_lsp_message};
pub use crate::handlers::{
    DocumentStore, EdgeOrGrpcLspBackend, LspBackend, OpenDocument, to_lsp_code_actions,
    to_lsp_hover, to_publish_diagnostics_notification, uri_to_fs_path, uri_to_relative_or_abs,
};

/// Errors returned by the `aa-lsp` stdio server loop.
#[derive(Debug, thiserror::Error)]
pub enum LspError {
    /// Framing or stdio I/O failure.
    #[error("LSP framing error: {0}")]
    Framing(#[from] FramingError),
}

/// Runs the strict `Content-Length` stdio LSP server on process `stdin`/`stdout`,
/// returning `Ok(exit_code)` where `exit_code == 0` if `shutdown` preceded `exit`.
pub async fn run_stdio(
    config: AssistantConfig,
    bearer_token: Option<String>,
) -> Result<i32, LspError> {
    aa_edge::ensure_rustls_crypto_provider();
    let backend = Arc::new(EdgeOrGrpcLspBackend::new(&config, bearer_token));
    let workspace_root = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    serve_lsp_streams(
        stdin,
        stdout,
        backend,
        workspace_root,
        config.wrapper.default_harness,
    )
    .await
}

/// Serves `Content-Length`-framed LSP JSON-RPC 2.0 messages across arbitrary async
/// reader and writer streams, returning `0` on graceful `shutdown` + `exit` and `1`
/// if `exit` arrived without `shutdown`.
pub async fn serve_lsp_streams<R, W>(
    mut reader: R,
    mut writer: W,
    backend: Arc<dyn LspBackend>,
    workspace_root: String,
    default_harness: aa_protocol::enums::HarnessKind,
) -> Result<i32, LspError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut store = DocumentStore::new(workspace_root, default_harness);
    let mut shutdown_requested = false;

    while let Some(msg) = read_lsp_message(&mut reader).await? {
        let req_id = msg.get("id").filter(|v| !v.is_null()).cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                if let Some(root) = extract_workspace_root(&params) {
                    store.set_workspace_root(root);
                }
                if let Some(id) = req_id {
                    let result = json!({
                        "capabilities": {
                            "textDocumentSync": {
                                "openClose": true,
                                "change": 1,
                                "save": { "includeText": true }
                            },
                            "hoverProvider": true,
                            "codeActionProvider": {
                                "codeActionKinds": ["quickfix", "source"]
                            }
                        },
                        "serverInfo": {
                            "name": "aa-lsp",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    });
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    )
                    .await?;
                }
            }
            "initialized" => {
                tracing::info!("aa-lsp client initialized");
            }
            "shutdown" => {
                shutdown_requested = true;
                if let Some(id) = req_id {
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": Value::Null }),
                    )
                    .await?;
                }
            }
            "exit" => {
                return Ok(if shutdown_requested { 0 } else { 1 });
            }
            "textDocument/didOpen" => {
                if let Some(td) = params.get("textDocument")
                    && let (Some(uri), Some(text)) = (
                        td.get("uri").and_then(Value::as_str),
                        td.get("text").and_then(Value::as_str),
                    )
                {
                    let lang = td
                        .get("languageId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let version = td.get("version").and_then(Value::as_i64).unwrap_or(0);
                    let doc = store.open(uri.to_string(), lang, version, text.to_string());
                    publish_doc_diagnostics(&mut writer, &backend, &store, &doc, true).await?;
                }
            }
            "textDocument/didChange" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get("uri").and_then(Value::as_str)
                    && let Some(changes) = params.get("contentChanges").and_then(Value::as_array)
                {
                    let version = td.get("version").and_then(Value::as_i64);
                    if let Some(doc) = store.apply_changes(uri, version, changes) {
                        publish_doc_diagnostics(&mut writer, &backend, &store, &doc, false).await?;
                    }
                }
            }
            "textDocument/didSave" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get("uri").and_then(Value::as_str)
                {
                    let text_opt = params.get("text").and_then(Value::as_str);
                    if let Some(doc) = store.on_save(uri, text_opt) {
                        publish_doc_diagnostics(&mut writer, &backend, &store, &doc, true).await?;
                    }
                }
            }
            "textDocument/didClose" => {
                if let Some(td) = params.get("textDocument")
                    && let Some(uri) = td.get("uri").and_then(Value::as_str)
                {
                    store.close(uri);
                    let clear = json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": uri,
                            "diagnostics": []
                        }
                    });
                    write_lsp_message(&mut writer, &clear).await?;
                }
            }
            "textDocument/hover" => {
                if let Some(id) = req_id {
                    let result = handle_hover(&params, &backend, &store).await;
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    )
                    .await?;
                }
            }
            "textDocument/codeAction" => {
                if let Some(id) = req_id {
                    let result = handle_code_action(&params, &backend, &store).await;
                    write_lsp_message(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    )
                    .await?;
                }
            }
            "$/cancelRequest" => {}
            other => {
                if let Some(id) = req_id {
                    write_lsp_message(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": format!("Method not found: {other}") }
                        }),
                    )
                    .await?;
                }
            }
        }
    }

    Ok(if shutdown_requested { 0 } else { 1 })
}

async fn publish_doc_diagnostics<W: AsyncWrite + Unpin>(
    writer: &mut W,
    backend: &Arc<dyn LspBackend>,
    store: &DocumentStore,
    doc: &OpenDocument,
    check_doc_watches: bool,
) -> Result<(), LspError> {
    let req = store.build_eval_request(doc, false, None, false, check_doc_watches);
    match backend.evaluate(req).await {
        Ok(resp) => {
            let notif = to_publish_diagnostics_notification(&doc.uri, Some(doc.version), &resp);
            write_lsp_message(writer, &notif).await?;
        }
        Err(err) => {
            tracing::warn!(error = %err, uri = %doc.uri, "aa-lsp document evaluation failed");
        }
    }
    Ok(())
}

async fn handle_hover(
    params: &Value,
    backend: &Arc<dyn LspBackend>,
    store: &DocumentStore,
) -> Value {
    let Some(uri) = params
        .get("textDocument")
        .and_then(|td| td.get("uri"))
        .and_then(Value::as_str)
    else {
        return Value::Null;
    };
    let Some(doc) = store.get(uri) else {
        return Value::Null;
    };
    let pos = params.get("position").map(|p| TextPositionJson {
        line: p
            .get("line")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
        character: p
            .get("character")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0),
    });

    let req = store.build_eval_request(doc, true, pos, false, true);
    match backend.evaluate(req).await {
        Ok(resp) => to_lsp_hover(&resp),
        Err(err) => {
            tracing::debug!(error = %err, uri = %uri, "hover evaluation failed");
            Value::Null
        }
    }
}

async fn handle_code_action(
    params: &Value,
    backend: &Arc<dyn LspBackend>,
    store: &DocumentStore,
) -> Value {
    let Some(uri) = params
        .get("textDocument")
        .and_then(|td| td.get("uri"))
        .and_then(Value::as_str)
    else {
        return Value::Array(Vec::new());
    };
    let Some(doc) = store.get(uri) else {
        return Value::Array(Vec::new());
    };

    let cursor = params
        .get("range")
        .and_then(|r| r.get("start"))
        .map(|s| TextPositionJson {
            line: s
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
            character: s
                .get("character")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
        });

    let req = store.build_eval_request(doc, false, cursor, true, true);
    match backend.evaluate(req).await {
        Ok(resp) => Value::Array(to_lsp_code_actions(uri, &resp)),
        Err(err) => {
            tracing::debug!(error = %err, uri = %uri, "codeAction evaluation failed");
            Value::Array(Vec::new())
        }
    }
}

fn extract_workspace_root(params: &Value) -> Option<String> {
    if let Some(root_uri) = params.get("rootUri").and_then(Value::as_str)
        && let Some(path) = uri_to_fs_path(root_uri)
    {
        return Some(path.display().to_string());
    }
    if let Some(root_path) = params.get("rootPath").and_then(Value::as_str)
        && !root_path.trim().is_empty()
    {
        return Some(root_path.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_edge::{
        CodeActionJson, DiagnosticJson, DocWatchHitJson, HoverInfoJson, TextEditJson, TextRangeJson,
    };
    use aa_protocol::enums::HarnessKind;
    use tokio::io::BufReader;

    struct MockLspBackend;

    #[async_trait::async_trait]
    impl LspBackend for MockLspBackend {
        async fn evaluate(
            &self,
            req: aa_edge::EvaluateDocumentHttpRequest,
        ) -> Result<aa_edge::EvaluateDocumentHttpResponse, aa_edge::EdgeError> {
            let has_unwrap = req.content.contains(".unwrap()");
            let mut diags = Vec::new();
            let mut actions = Vec::new();
            if has_unwrap {
                let diag_id = "d-1".to_string();
                let range = TextRangeJson {
                    start: TextPositionJson {
                        line: 0,
                        character: 22,
                    },
                    end: TextPositionJson {
                        line: 0,
                        character: 31,
                    },
                };
                actions.push(CodeActionJson {
                    id: "ca-1".to_string(),
                    title: "Propagate error with `?` instead of `unwrap`".to_string(),
                    kind: "quickfix".to_string(),
                    is_preferred: true,
                    diagnostic_ids: vec![diag_id.clone()],
                    edits: vec![TextEditJson {
                        file_path: req.file_path.clone(),
                        range,
                        new_text: "?".to_string(),
                    }],
                    command_name: String::new(),
                    command_args: Vec::new(),
                    rationale: "Avoid unwrap outside tests".to_string(),
                });
                diags.push(DiagnosticJson {
                    id: diag_id,
                    rule_id: "r-1".to_string(),
                    rule_code: "PT-RUST-NO-UNWRAP".to_string(),
                    file_path: req.file_path.clone(),
                    range: Some(range),
                    severity: "error".to_string(),
                    severity_code: 4,
                    domain_code: 4,
                    source: "aa-edge".to_string(),
                    message: "[PT-RUST-NO-UNWRAP] No unwrap in production code".to_string(),
                    rationale: "Use ?".to_string(),
                    tags: vec!["rust".to_string()],
                    quick_fixes: actions.clone(),
                });
            }

            let hover = if req.include_hover {
                Some(HoverInfoJson {
                    title: "PT-RUST-NO-UNWRAP".to_string(),
                    markdown_body: "Active owner: `pane-2` | Team lesson: propagate errors"
                        .to_string(),
                    range: None,
                    rule_id: "r-1".to_string(),
                    rule_code: "PT-RUST-NO-UNWRAP".to_string(),
                    severity_code: 4,
                    related_memory_ids: vec!["m-1".to_string()],
                    doc_watch_ids: vec!["dw-1".to_string()],
                })
            } else {
                None
            };

            Ok(aa_edge::EvaluateDocumentHttpResponse {
                file_path: req.file_path,
                diagnostics: diags,
                hover,
                code_actions: actions,
                matched_rules: Vec::new(),
                doc_watch_hits: if req.check_doc_watches {
                    vec![DocWatchHitJson {
                        watch_id: "dw-1".to_string(),
                        doc_path: "docs/ARCHITECTURE.md".to_string(),
                        trigger_file_path: "src/lib.rs".to_string(),
                        severity_code: 3,
                        reason: "Check docs/ARCHITECTURE.md".to_string(),
                        is_stale: true,
                    }]
                } else {
                    Vec::new()
                },
                has_blocking_diagnostics: has_unwrap,
                evaluation_ms: 1,
            })
        }
    }

    fn frame(msg: Value) -> Vec<u8> {
        let body = serde_json::to_vec(&msg).unwrap();
        let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        out.extend_from_slice(&body);
        out
    }

    #[tokio::test]
    async fn content_length_framing_diagnostics_hover_and_code_actions_roundtrip() {
        let mut input = Vec::new();
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": "file:///tmp/workspace" }
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": "file:///tmp/workspace/src/lib.rs",
                    "languageId": "rust",
                    "version": 1,
                    "text": "fn demo() { let _ = x.unwrap(); }\n"
                }
            }
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/hover",
            "params": {
                "textDocument": { "uri": "file:///tmp/workspace/src/lib.rs" },
                "position": { "line": 0, "character": 23 }
            }
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/codeAction",
            "params": {
                "textDocument": { "uri": "file:///tmp/workspace/src/lib.rs" },
                "range": { "start": { "line": 0, "character": 22 }, "end": { "line": 0, "character": 31 } },
                "context": { "diagnostics": [] }
            }
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": "file:///tmp/workspace/src/lib.rs", "version": 2 },
                "contentChanges": [{
                    "range": { "start": { "line": 0, "character": 21 }, "end": { "line": 0, "character": 30 } },
                    "text": "?"
                }]
            }
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didClose",
            "params": {
                "textDocument": { "uri": "file:///tmp/workspace/src/lib.rs" }
            }
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "shutdown"
        })));
        input.extend(frame(json!({
            "jsonrpc": "2.0",
            "method": "exit"
        })));

        let mut output = Vec::new();
        let code = serve_lsp_streams(
            BufReader::new(input.as_slice()),
            &mut output,
            Arc::new(MockLspBackend),
            "/tmp/workspace".to_string(),
            HarnessKind::GenericMcp,
        )
        .await
        .unwrap();
        assert_eq!(code, 0);

        let mut out_reader = BufReader::new(output.as_slice());
        let mut messages = Vec::new();
        while let Some(msg) = read_lsp_message(&mut out_reader).await.unwrap() {
            messages.push(msg);
        }

        // Expected: initialize response, didOpen diagnostics, hover response, codeAction response,
        // didChange diagnostics (now clean), didClose clear diagnostics, shutdown response.
        assert_eq!(messages.len(), 7);
        assert_eq!(messages[0]["id"], 1);
        assert_eq!(messages[0]["result"]["capabilities"]["hoverProvider"], true);

        assert_eq!(messages[1]["method"], "textDocument/publishDiagnostics");
        assert_eq!(
            messages[1]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        assert_eq!(messages[2]["id"], 2);
        assert!(
            messages[2]["result"]["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("pane-2")
        );

        assert_eq!(messages[3]["id"], 3);
        let actions = messages[3]["result"].as_array().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["kind"], "quickfix");
        assert!(actions[0]["edit"]["changes"]["file:///tmp/workspace/src/lib.rs"].is_array());

        // After incremental edit replaced `.unwrap()` with `?`, rule diagnostic clears.
        assert_eq!(messages[4]["method"], "textDocument/publishDiagnostics");
        assert_eq!(
            messages[4]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // didClose clears diagnostics.
        assert_eq!(messages[5]["method"], "textDocument/publishDiagnostics");
        assert_eq!(
            messages[5]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // shutdown returns null.
        assert_eq!(messages[6]["id"], 4);
        assert!(messages[6]["result"].is_null());
    }
}
