//! LSP backend transport, open-document buffer tracking (full + incremental UTF-16
//! edits), and protobuf/edge DTO to LSP Diagnostics, Hover, and CodeAction conversion.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use aa_edge::{
    CodeActionJson, DiagnosticJson, EdgeError, EvaluateDocumentHttpRequest,
    EvaluateDocumentHttpResponse, RequestContextJson, ServerGrpcClient, TextPositionJson,
    TextRangeJson, edge_ws_call_with_reload, load_edge_bearer_token, load_grpc_bearer_token,
    resolve_edge_ca_path, resolve_edge_endpoint,
};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AssistantConfig, AuthMode};
use aa_protocol::enums::{HarnessKind, SeverityCode};
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Abstract evaluation backend enabling deterministic unit tests without live WSS/gRPC endpoints.
#[async_trait]
pub trait LspBackend: Send + Sync {
    /// Evaluates a source or documentation file for diagnostics, hover, and code actions.
    async fn evaluate(
        &self,
        req: EvaluateDocumentHttpRequest,
    ) -> Result<EvaluateDocumentHttpResponse, EdgeError>;
}

/// Live [`LspBackend`] querying `aia edge` WSS route `"evaluate"` first and falling back
/// to direct `aa-server` `EvaluateDocument` gRPC only when `aia edge` is unreachable.
#[derive(Debug, Clone)]
pub struct EdgeOrGrpcLspBackend {
    edge_endpoint: String,
    edge_ca_path: PathBuf,
    auth_mode: AuthMode,
    explicit_edge_token: Option<Option<String>>,
    grpc: ServerGrpcClient,
    default_harness: HarnessKind,
    timeout: Duration,
}

impl EdgeOrGrpcLspBackend {
    /// Constructs an [`EdgeOrGrpcLspBackend`] from resolved [`AssistantConfig`] and an
    /// optional gRPC bearer token. Edge WSS JWTs reload dynamically per call unless
    /// explicitly pinned via [`Self::with_edge_token`].
    pub fn new(config: &AssistantConfig, bearer_token: Option<String>) -> Self {
        Self {
            edge_endpoint: resolve_edge_endpoint(Some(&config.wrapper)),
            edge_ca_path: resolve_edge_ca_path(Some(&config.wrapper)),
            auth_mode: config.auth.mode,
            explicit_edge_token: None,
            grpc: ServerGrpcClient::new(config.wrapper.clone(), bearer_token),
            default_harness: config.wrapper.default_harness,
            timeout: Duration::from_millis(config.wrapper.request_timeout_ms.max(1_000)),
        }
    }

    /// Overrides the edge `wss://` endpoint URL (useful in tests).
    pub fn with_edge_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.edge_endpoint = endpoint.into();
        self
    }

    /// Overrides the trusted edge CA certificate PEM path (useful in tests).
    pub fn with_edge_ca_path(mut self, ca_path: PathBuf) -> Self {
        self.edge_ca_path = ca_path;
        self
    }

    /// Overrides the edge bearer JWT (useful in tests).
    pub fn with_edge_token(mut self, token: Option<String>) -> Self {
        self.explicit_edge_token = Some(token.filter(|t| !t.trim().is_empty()));
        self
    }

    fn active_edge_token(&self) -> Option<String> {
        match &self.explicit_edge_token {
            Some(explicit) => explicit.clone(),
            None => load_edge_bearer_token(self.auth_mode),
        }
    }

    fn grpc_client(&self) -> ServerGrpcClient {
        if self.auth_mode == AuthMode::Oidc
            && let Some(tok) = load_grpc_bearer_token(AuthMode::Oidc)
        {
            return self.grpc.with_bearer_token(Some(tok));
        }
        self.grpc.clone()
    }
}

#[async_trait]
impl LspBackend for EdgeOrGrpcLspBackend {
    async fn evaluate(
        &self,
        req: EvaluateDocumentHttpRequest,
    ) -> Result<EvaluateDocumentHttpResponse, EdgeError> {
        match edge_ws_call_with_reload::<_, EvaluateDocumentHttpResponse, _>(
            &self.edge_endpoint,
            Some(&self.edge_ca_path),
            || self.active_edge_token(),
            self.explicit_edge_token.is_none(),
            "evaluate",
            &req,
            self.timeout,
        )
        .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) if err.is_unavailable() => {
                tracing::debug!(error = %err, "aia edge WSS unavailable for LSP; falling back to direct gRPC");
            }
            Err(err) => return Err(err),
        }

        let resp = self
            .grpc_client()
            .evaluate_document(req.into_proto(self.default_harness), Some(self.timeout))
            .await?;
        Ok(resp.into())
    }
}

/// In-memory synchronized editor document state keyed by LSP URI.
#[derive(Debug, Clone)]
pub struct OpenDocument {
    /// Original LSP document URI (`file:///...`).
    pub uri: String,
    /// Resolved filesystem path for glob and doc-watch matching.
    pub file_path: String,
    /// Editor language identifier (`rust`, `python`, `typescript`, etc.).
    pub language_id: String,
    /// Latest LSP document version number.
    pub version: i64,
    /// Full document text.
    pub text: String,
}

/// Manages open LSP text documents and workspace root context.
#[derive(Debug, Default)]
pub struct DocumentStore {
    workspace_root: String,
    session_id: String,
    pane_id: String,
    default_harness: Option<HarnessKind>,
    docs: HashMap<String, OpenDocument>,
}

impl DocumentStore {
    /// Creates an empty [`DocumentStore`].
    pub fn new(workspace_root: String, default_harness: HarnessKind) -> Self {
        let pane_id = std::env::var("ORCA_PANE_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("AA_PANE_ID")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| format!("lsp:{}", uuid::Uuid::new_v4()));
        Self {
            workspace_root,
            session_id: uuid::Uuid::new_v4().to_string(),
            pane_id,
            default_harness: Some(default_harness),
            docs: HashMap::new(),
        }
    }

    /// Updates `workspace_root` from `initialize` `rootUri` / `rootPath` when provided.
    pub fn set_workspace_root(&mut self, root: String) {
        if !root.trim().is_empty() {
            self.workspace_root = root;
        }
    }

    /// Inserts or replaces an opened document and returns a clone of its entry.
    pub fn open(
        &mut self,
        uri: String,
        language_id: String,
        version: i64,
        text: String,
    ) -> OpenDocument {
        let file_path = uri_to_relative_or_abs(&uri, &self.workspace_root);
        let doc = OpenDocument {
            uri: uri.clone(),
            file_path,
            language_id,
            version,
            text,
        };
        self.docs.insert(uri, doc.clone());
        doc
    }

    /// Applies one or more LSP `contentChanges` (full replacement or incremental UTF-16
    /// range edits) to an open document.
    pub fn apply_changes(
        &mut self,
        uri: &str,
        version: Option<i64>,
        changes: &[Value],
    ) -> Option<OpenDocument> {
        let doc = self.docs.get_mut(uri)?;
        if let Some(v) = version {
            doc.version = v;
        }
        for change in changes {
            let Some(new_text) = change.get("text").and_then(Value::as_str) else {
                continue;
            };
            if let Some(range) = change.get("range").filter(|r| !r.is_null()) {
                apply_incremental_edit(&mut doc.text, range, new_text);
            } else {
                doc.text = new_text.to_string();
            }
        }
        Some(doc.clone())
    }

    /// Updates an open document on `didSave` if `text` was supplied, or reads from
    /// disk when `uri` points to a local file.
    pub fn on_save(&mut self, uri: &str, text_opt: Option<&str>) -> Option<OpenDocument> {
        if let Some(doc) = self.docs.get_mut(uri) {
            if let Some(t) = text_opt {
                doc.text = t.to_string();
            } else if let Some(abs) = uri_to_fs_path(uri)
                && let Ok(disk_text) = std::fs::read_to_string(&abs)
            {
                doc.text = disk_text;
            }
            return Some(doc.clone());
        }
        None
    }

    /// Removes a document on `didClose`.
    pub fn close(&mut self, uri: &str) -> Option<OpenDocument> {
        self.docs.remove(uri)
    }

    /// Returns a reference to an open document by URI.
    pub fn get(&self, uri: &str) -> Option<&OpenDocument> {
        self.docs.get(uri)
    }

    /// Builds an [`EvaluateDocumentHttpRequest`] for `doc`.
    pub fn build_eval_request(
        &self,
        doc: &OpenDocument,
        include_hover: bool,
        cursor: Option<TextPositionJson>,
        include_code_actions: bool,
        check_doc_watches: bool,
    ) -> EvaluateDocumentHttpRequest {
        let mut hasher = Sha256::new();
        hasher.update(doc.text.as_bytes());
        let content_sha256 = hex::encode(hasher.finalize());

        EvaluateDocumentHttpRequest {
            api_version: SUPPORTED_API_VERSION.to_string(),
            context: Some(RequestContextJson {
                workspace_root: self.workspace_root.clone(),
                session_id: self.session_id.clone(),
                pane_id: self.pane_id.clone(),
                harness_kind: Some(
                    self.default_harness
                        .unwrap_or(HarnessKind::GenericMcp)
                        .as_i32(),
                ),
                request_id: uuid::Uuid::new_v4().to_string(),
                ..Default::default()
            }),
            file_path: doc.file_path.clone(),
            language_id: doc.language_id.clone(),
            content: doc.text.clone(),
            content_sha256,
            include_hover,
            cursor,
            include_code_actions,
            check_doc_watches,
        }
    }
}

/// Converts a `file://` URI into an absolute filesystem path when possible.
pub fn uri_to_fs_path(uri: &str) -> Option<PathBuf> {
    url::Url::parse(uri).ok()?.to_file_path().ok()
}

/// Normalizes an LSP `uri` relative to `workspace_root` when inside it, so glob rules
/// like `crates/**/*.rs` or `wrapper/**/*.rs` match consistently.
pub fn uri_to_relative_or_abs(uri: &str, workspace_root: &str) -> String {
    let Some(abs_path) = uri_to_fs_path(uri) else {
        return uri.to_string();
    };
    if !workspace_root.trim().is_empty() {
        let root_path = PathBuf::from(workspace_root);
        if let Ok(rel) = abs_path.strip_prefix(&root_path) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    abs_path.to_string_lossy().replace('\\', "/")
}

/// Maps `EvaluateDocumentHttpResponse` diagnostics (and stale doc watches) into
/// an LSP `textDocument/publishDiagnostics` notification payload.
pub fn to_publish_diagnostics_notification(
    uri: &str,
    version: Option<i64>,
    resp: &EvaluateDocumentHttpResponse,
) -> Value {
    let mut diags: Vec<Value> = resp.diagnostics.iter().map(diagnostic_to_lsp).collect();
    for hit in &resp.doc_watch_hits {
        if hit.is_stale {
            diags.push(json!({
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": 0, "character": 0 }
                },
                "severity": severity_to_lsp(hit.severity_code),
                "code": "DOC-WATCH",
                "source": "aa-doc-watch",
                "message": hit.reason
            }));
        }
    }

    let mut params = json!({
        "uri": uri,
        "diagnostics": diags,
    });
    if let Some(v) = version
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("version".to_string(), json!(v));
    }

    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": params
    })
}

/// Maps an [`EvaluateDocumentHttpResponse`] `hover` into an LSP `Hover` JSON object.
pub fn to_lsp_hover(resp: &EvaluateDocumentHttpResponse) -> Value {
    let Some(ref hover) = resp.hover else {
        return Value::Null;
    };
    let value = if hover.title.trim().is_empty() {
        hover.markdown_body.clone()
    } else {
        format!("### {}\n\n{}", hover.title, hover.markdown_body)
    };
    let mut out = json!({
        "contents": {
            "kind": "markdown",
            "value": value
        }
    });
    if let Some(range) = hover.range
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("range".to_string(), range_to_lsp(range));
    }
    out
}

/// Maps [`CodeActionJson`] items into an LSP `CodeAction[]` JSON array.
pub fn to_lsp_code_actions(doc_uri: &str, resp: &EvaluateDocumentHttpResponse) -> Vec<Value> {
    let diag_lookup: HashMap<&str, Value> = resp
        .diagnostics
        .iter()
        .map(|d| (d.id.as_str(), diagnostic_to_lsp(d)))
        .collect();

    resp.code_actions
        .iter()
        .map(|act| code_action_to_lsp(doc_uri, act, &diag_lookup))
        .collect()
}

fn code_action_to_lsp(
    doc_uri: &str,
    act: &CodeActionJson,
    diag_lookup: &HashMap<&str, Value>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("title".to_string(), json!(act.title));
    let kind = if act.kind.trim().is_empty() {
        "quickfix"
    } else {
        act.kind.as_str()
    };
    obj.insert("kind".to_string(), json!(kind));
    obj.insert("isPreferred".to_string(), json!(act.is_preferred));

    let attached_diags: Vec<Value> = act
        .diagnostic_ids
        .iter()
        .filter_map(|id| diag_lookup.get(id.as_str()).cloned())
        .collect();
    if !attached_diags.is_empty() {
        obj.insert("diagnostics".to_string(), Value::Array(attached_diags));
    }

    if !act.edits.is_empty() {
        let mut changes: HashMap<String, Vec<Value>> = HashMap::new();
        for edit in &act.edits {
            let target_uri = if edit.file_path.trim().is_empty() {
                doc_uri.to_string()
            } else if edit.file_path.starts_with("file://") {
                edit.file_path.clone()
            } else {
                doc_uri.to_string()
            };
            changes.entry(target_uri).or_default().push(json!({
                "range": range_to_lsp(edit.range),
                "newText": edit.new_text
            }));
        }
        obj.insert("edit".to_string(), json!({ "changes": changes }));
    }

    if !act.command_name.trim().is_empty() {
        obj.insert(
            "command".to_string(),
            json!({
                "title": act.title,
                "command": act.command_name,
                "arguments": act.command_args
            }),
        );
    }

    Value::Object(obj)
}

fn diagnostic_to_lsp(d: &DiagnosticJson) -> Value {
    let range = d.range.unwrap_or(TextRangeJson {
        start: TextPositionJson {
            line: 0,
            character: 0,
        },
        end: TextPositionJson {
            line: 0,
            character: 0,
        },
    });
    json!({
        "range": range_to_lsp(range),
        "severity": severity_to_lsp(d.severity_code),
        "code": d.rule_code,
        "source": if d.source.trim().is_empty() { "aa-edge" } else { d.source.as_str() },
        "message": if d.rationale.trim().is_empty() {
            d.message.clone()
        } else {
            format!("{} — {}", d.message, d.rationale)
        }
    })
}

fn range_to_lsp(r: TextRangeJson) -> Value {
    json!({
        "start": { "line": r.start.line, "character": r.start.character },
        "end": { "line": r.end.line, "character": r.end.character }
    })
}

fn severity_to_lsp(code: i32) -> u8 {
    match SeverityCode::try_from(code) {
        Ok(SeverityCode::Critical) | Ok(SeverityCode::Error) => 1,
        Ok(SeverityCode::Warning) => 2,
        Ok(SeverityCode::Info) => 3,
        Ok(SeverityCode::Hint) => 4,
        Err(_) => 2,
    }
}

fn apply_incremental_edit(text: &mut String, range: &Value, replacement: &str) {
    let start_line = range
        .get("start")
        .and_then(|s| s.get("line"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let start_char = range
        .get("start")
        .and_then(|s| s.get("character"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let end_line = range
        .get("end")
        .and_then(|s| s.get("line"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(start_line);
    let end_char = range
        .get("end")
        .and_then(|s| s.get("character"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(start_char);

    let start_byte = lsp_pos_to_byte_offset(text, start_line, start_char);
    let end_byte = lsp_pos_to_byte_offset(text, end_line, end_char).max(start_byte);
    text.replace_range(start_byte..end_byte, replacement);
}

fn lsp_pos_to_byte_offset(text: &str, target_line: usize, target_utf16_col: usize) -> usize {
    let mut byte_pos = 0_usize;

    for (current_line, segment) in text.split_inclusive('\n').enumerate() {
        if current_line == target_line {
            let line_body = segment.strip_suffix('\n').unwrap_or(segment);
            let line_body = line_body.strip_suffix('\r').unwrap_or(line_body);
            let mut utf16_seen = 0_usize;
            for (rel_idx, ch) in line_body.char_indices() {
                if utf16_seen >= target_utf16_col {
                    return byte_pos + rel_idx;
                }
                utf16_seen += ch.len_utf16();
            }
            return byte_pos + line_body.len();
        }
        byte_pos += segment.len();
    }

    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_does_not_pin_grpc_bearer_token_as_explicit_edge_token() {
        let cfg = AssistantConfig::default();
        let backend = EdgeOrGrpcLspBackend::new(&cfg, Some("grpc-startup-token".to_string()));
        assert!(backend.explicit_edge_token.is_none());

        let pinned = backend.with_edge_token(Some("pinned-edge-jwt".to_string()));
        assert_eq!(
            pinned.active_edge_token().as_deref(),
            Some("pinned-edge-jwt")
        );

        let cleared = EdgeOrGrpcLspBackend::new(&cfg, None).with_edge_token(None);
        assert_eq!(cleared.active_edge_token(), None);
    }
}
