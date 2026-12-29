//! `aa-mcp`: strict newline-delimited JSON-RPC 2.0 stdio MCP server exposing the
//! universal `assistant` tool and optional Mem0-compatible aliases (`add_memory`,
//! `search_memories`, `get_all_memories`, `update_memory`, `delete_memory`).
//! Notifications without a non-null `id` are silently dropped with zero stdout output.

pub mod tools;
pub mod transport;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use aa_edge::{Mem0CompatHttpRequest, RequestContextJson, UniversalActionHttpRequest};
use aa_protocol::SUPPORTED_API_VERSION;
use aa_protocol::config::{AssistantConfig, McpConfig};
use aa_protocol::enums::HarnessKind;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::tools::{advertised_tools, discover_catalog};
pub use crate::transport::{EdgeOrGrpcBackend, McpBackend};

const SUPPORTED_MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Errors returned while running the MCP stdio transport loop.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// Standard input/output I/O failure.
    #[error("MCP stdio I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization error.
    #[error("MCP JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Runtime metadata attached to MCP tool calls.
#[derive(Debug, Clone)]
pub struct McpServerContext {
    /// Workspace root associated with this MCP server process.
    pub workspace_root: String,
    /// Session identifier assigned to this MCP server process.
    pub session_id: String,
    /// Pane identifier derived from `ORCA_PANE_KEY`, `AA_PANE_ID`, or process UUID.
    pub pane_id: String,
    /// Default harness kind when not specified explicitly.
    pub default_harness: HarnessKind,
    /// Active MCP tool-exposure settings.
    pub mcp_config: McpConfig,
}

impl McpServerContext {
    /// Builds [`McpServerContext`] from [`AssistantConfig`] and current process environment.
    pub fn from_config(config: &AssistantConfig, workspace_root: Option<PathBuf>) -> Self {
        let root = workspace_root
            .or_else(|| std::env::current_dir().ok())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let pane_id = std::env::var("ORCA_PANE_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("AA_PANE_ID")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| format!("mcp:{}", uuid::Uuid::new_v4()));
        Self {
            workspace_root: root,
            session_id: std::env::var("AA_SESSION_ID")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            pane_id,
            default_harness: config.wrapper.default_harness,
            mcp_config: config.mcp.clone(),
        }
    }

    fn request_context(&self) -> RequestContextJson {
        RequestContextJson {
            workspace_root: self.workspace_root.clone(),
            session_id: self.session_id.clone(),
            pane_id: self.pane_id.clone(),
            harness_kind: Some(self.default_harness.as_i32()),
            request_id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        }
    }
}

/// Runs the strict newline-delimited JSON-RPC 2.0 MCP server on process `stdin`/`stdout`.
pub async fn run_stdio(
    config: AssistantConfig,
    bearer_token: Option<String>,
) -> Result<(), McpError> {
    aa_edge::ensure_rustls_crypto_provider();
    let backend = Arc::new(EdgeOrGrpcBackend::new(&config, bearer_token));
    let ctx = McpServerContext::from_config(&config, std::env::current_dir().ok());
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    serve_stdio_streams(stdin, stdout, backend, ctx).await
}

/// Serves newline-delimited JSON-RPC 2.0 MCP requests across arbitrary async reader
/// and writer streams (used by production stdio and deterministic unit tests).
pub async fn serve_stdio_streams<R, W>(
    mut reader: R,
    mut writer: W,
    backend: Arc<dyn McpBackend>,
    ctx: McpServerContext,
) -> Result<(), McpError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                // Never emit `"id": null` parse errors onto stdout; log to stderr only.
                tracing::warn!(error = %err, "ignoring malformed JSON-RPC line on MCP stdin");
                continue;
            }
        };

        // Strict JSON-RPC 2.0 notification rule: if `id` is missing or `null`,
        // process silently and NEVER write a response or error frame to stdout.
        let req_id = match msg.get("id") {
            Some(Value::Null) | None => {
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                tracing::debug!(method = %method, "dropped MCP notification without response");
                continue;
            }
            Some(id) => id.clone(),
        };

        let method = match msg.get("method").and_then(Value::as_str) {
            Some(m) => m,
            None => {
                write_error(
                    &mut writer,
                    &req_id,
                    -32600,
                    "Invalid Request: missing method",
                )
                .await?;
                continue;
            }
        };
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                let requested_proto = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|v| *v == "2024-11-05" || v.starts_with("2025-"))
                    .unwrap_or(SUPPORTED_MCP_PROTOCOL_VERSION);
                write_response(
                    &mut writer,
                    &req_id,
                    json!({
                        "protocolVersion": requested_proto,
                        "capabilities": {
                            "tools": { "listChanged": false }
                        },
                        "serverInfo": {
                            "name": "agentic-assistant",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }),
                )
                .await?;
            }
            "ping" => {
                write_response(&mut writer, &req_id, json!({})).await?;
            }
            "tools/list" => {
                let tools = advertised_tools(&ctx.mcp_config);
                write_response(&mut writer, &req_id, json!({ "tools": tools })).await?;
            }
            "tools/call" => {
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match dispatch_tool_call(tool_name, &args, &backend, &ctx).await {
                    Ok(call_result) => {
                        write_response(&mut writer, &req_id, call_result).await?;
                    }
                    Err((code, msg)) => {
                        write_error(&mut writer, &req_id, code, &msg).await?;
                    }
                }
            }
            other => {
                write_error(
                    &mut writer,
                    &req_id,
                    -32601,
                    &format!("Method not found: {other}"),
                )
                .await?;
            }
        }
    }
    Ok(())
}

async fn dispatch_tool_call(
    tool_name: &str,
    args: &Value,
    backend: &Arc<dyn McpBackend>,
    ctx: &McpServerContext,
) -> Result<Value, (i64, String)> {
    let mem0_enabled = !ctx.mcp_config.universal_tool_only && ctx.mcp_config.compat_mem0_tools;

    match tool_name {
        "aa_discover" => {
            let query = args.get("query").and_then(Value::as_str);
            let catalog = discover_catalog(query);
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string(&catalog).unwrap_or_default() }],
                "isError": false
            }))
        }
        "aa_exec" => handle_code_mode_batch(args, backend, ctx).await,
        "assistant" => handle_assistant_tool(args, backend, ctx).await,
        "add_memory" | "search_memories" | "get_all_memories" | "update_memory"
        | "delete_memory"
            if mem0_enabled =>
        {
            handle_mem0_tool(tool_name, args, backend, ctx).await
        }
        unknown => Err((-32601, format!("Unknown tool: {unknown}"))),
    }
}

async fn handle_code_mode_batch(
    args: &Value,
    backend: &Arc<dyn McpBackend>,
    ctx: &McpServerContext,
) -> Result<Value, (i64, String)> {
    let calls = args
        .get("calls")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty() && arr.len() <= 16)
        .ok_or_else(|| {
            (
                -32602,
                "aa_exec requires a non-empty `calls` array (1..=16 items)".to_string(),
            )
        })?;

    let mut results = Vec::with_capacity(calls.len());
    let mut any_error = false;
    for call in calls {
        match handle_assistant_tool(call, backend, ctx).await {
            Ok(res) => {
                if res.get("isError").and_then(Value::as_bool).unwrap_or(false) {
                    any_error = true;
                }
                let text = res
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|c| c.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let parsed = serde_json::from_str::<Value>(text)
                    .unwrap_or_else(|_| Value::String(text.to_string()));
                results.push(parsed);
            }
            Err((code, msg)) => {
                any_error = true;
                results.push(json!({ "ok": false, "code": code, "error": msg }));
            }
        }
    }

    Ok(json!({
        "content": [{ "type": "text", "text": serde_json::to_string(&json!({ "results": results })).unwrap_or_default() }],
        "isError": any_error
    }))
}

async fn handle_assistant_tool(
    args: &Value,
    backend: &Arc<dyn McpBackend>,
    ctx: &McpServerContext,
) -> Result<Value, (i64, String)> {
    let resource = args
        .get("resource")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (-32602, "assistant requires `resource`".to_string()))?;
    let verb = args
        .get("verb")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (-32602, "assistant requires `verb`".to_string()))?;

    let req = UniversalActionHttpRequest {
        api_version: SUPPORTED_API_VERSION.to_string(),
        context: Some(ctx.request_context()),
        resource: resource.to_string(),
        verb: verb.to_string(),
        target_id: opt_str(args, "target_id"),
        query: opt_str(args, "query"),
        scope: opt_str(args, "scope"),
        domain: opt_str(args, "domain"),
        status: opt_str(args, "status"),
        priority: opt_str(args, "priority"),
        title: opt_str(args, "title"),
        body: opt_str(args, "body"),
        tags: str_array(args, "tags"),
        file_refs: str_array(args, "file_refs"),
        limit: args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok()),
        ..Default::default()
    };

    match backend.universal_action(req).await {
        Ok(resp) => {
            let is_error = !resp.ok;
            let text = serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.summary.clone());
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": is_error
            }))
        }
        Err(err) => Ok(json!({
            "content": [{ "type": "text", "text": format!("Error: {err}") }],
            "isError": true
        })),
    }
}

async fn handle_mem0_tool(
    tool_name: &str,
    args: &Value,
    backend: &Arc<dyn McpBackend>,
    ctx: &McpServerContext,
) -> Result<Value, (i64, String)> {
    let mut req = Mem0CompatHttpRequest {
        api_version: SUPPORTED_API_VERSION.to_string(),
        context: Some(ctx.request_context()),
        user_id: opt_str(args, "user_id"),
        ..Default::default()
    };

    match tool_name {
        "add_memory" => {
            let content = opt_str(args, "content")
                .ok_or_else(|| (-32602, "add_memory requires `content`".to_string()))?;
            req.operation = "add".to_string();
            req.content = Some(content);
            if let Some(meta_obj) = args.get("metadata").and_then(Value::as_object) {
                let mut map = BTreeMap::new();
                for (k, v) in meta_obj {
                    map.insert(k.clone(), v.clone());
                }
                req.metadata = map;
            }
        }
        "search_memories" => {
            let query = opt_str(args, "query")
                .ok_or_else(|| (-32602, "search_memories requires `query`".to_string()))?;
            req.operation = "search".to_string();
            req.query = Some(query);
            req.limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .or(Some(10));
        }
        "get_all_memories" => {
            req.operation = "get_all".to_string();
            req.limit = Some(100);
        }
        "update_memory" => {
            let memory_id = opt_str(args, "memory_id")
                .ok_or_else(|| (-32602, "update_memory requires `memory_id`".to_string()))?;
            let content = opt_str(args, "content")
                .ok_or_else(|| (-32602, "update_memory requires `content`".to_string()))?;
            req.operation = "update".to_string();
            req.memory_id = Some(memory_id);
            req.content = Some(content);
        }
        "delete_memory" => {
            let memory_id = opt_str(args, "memory_id")
                .ok_or_else(|| (-32602, "delete_memory requires `memory_id`".to_string()))?;
            req.operation = "delete".to_string();
            req.memory_id = Some(memory_id);
        }
        other => return Err((-32601, format!("Unknown tool: {other}"))),
    }

    match backend.mem0_compat(req).await {
        Ok(resp) => {
            let is_error = !resp.ok;
            let text = if tool_name == "delete_memory" && resp.ok {
                resp.message
            } else {
                serde_json::to_string(&resp).unwrap_or(resp.message)
            };
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": is_error
            }))
        }
        Err(err) => Ok(json!({
            "content": [{ "type": "text", "text": format!("Error: {err}") }],
            "isError": true
        })),
    }
}

fn opt_str(obj: &Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn str_array(obj: &Value, key: &str) -> Vec<String> {
    obj.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn write_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: &Value,
    result: Value,
) -> Result<(), McpError> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    });
    let mut line = serde_json::to_string(&payload)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: &Value,
    code: i64,
    message: &str,
) -> Result<(), McpError> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    });
    let mut line = serde_json::to_string(&payload)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_edge::{
        EdgeError, Mem0CompatHttpResponse, MemoryJson, TaskJson, UniversalActionHttpResponse,
    };
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct MockBackend {
        actions: Mutex<Vec<UniversalActionHttpRequest>>,
        mem0s: Mutex<Vec<Mem0CompatHttpRequest>>,
    }

    #[async_trait::async_trait]
    impl McpBackend for MockBackend {
        async fn universal_action(
            &self,
            req: UniversalActionHttpRequest,
        ) -> Result<UniversalActionHttpResponse, EdgeError> {
            self.actions.lock().await.push(req.clone());
            Ok(UniversalActionHttpResponse {
                ok: true,
                summary: format!("ran {}.{}", req.resource, req.verb),
                total_count: 1,
                tasks: vec![TaskJson {
                    id: "t-1".to_string(),
                    title: "Verify MCP".to_string(),
                    description: String::new(),
                    status: "todo".to_string(),
                    task_status: 2,
                    priority: "high".to_string(),
                    priority_code: 3,
                    domain: "ea".to_string(),
                    domain_code: 2,
                    assigned_to: Some("antigravity".to_string()),
                    assignee_user_id: "antigravity".to_string(),
                    tags: Vec::new(),
                    linked_files: Vec::new(),
                    created_at_unix_ms: 0,
                    updated_at_unix_ms: 0,
                }],
                ..Default::default()
            })
        }

        async fn mem0_compat(
            &self,
            req: Mem0CompatHttpRequest,
        ) -> Result<Mem0CompatHttpResponse, EdgeError> {
            self.mem0s.lock().await.push(req.clone());
            Ok(Mem0CompatHttpResponse {
                ok: true,
                message: format!("mem0 {} ok", req.operation),
                memory: Some(MemoryJson {
                    id: req.memory_id.unwrap_or_else(|| "m-1".to_string()),
                    title: String::new(),
                    content: req.content.unwrap_or_else(|| "stored".to_string()),
                    scope: "workspace".to_string(),
                    scope_code: 4,
                    domain: "general".to_string(),
                    domain_code: 1,
                    lesson_kind: "convention".to_string(),
                    lesson_kind_code: 1,
                    tags: Vec::new(),
                    file_refs: Vec::new(),
                    relevance_score: 1.0,
                    created_at_unix_ms: 0,
                    updated_at_unix_ms: 0,
                }),
                memories: Vec::new(),
                degraded: false,
            })
        }
    }

    fn test_ctx(compat_mem0: bool, universal_only: bool) -> McpServerContext {
        let mut cfg = AssistantConfig::default();
        cfg.mcp.compat_mem0_tools = compat_mem0;
        cfg.mcp.universal_tool_only = universal_only;
        McpServerContext::from_config(&cfg, Some(PathBuf::from("/tmp/ws")))
    }

    #[tokio::test]
    async fn notifications_cancelled_and_null_id_produce_zero_bytes_output() {
        let backend: Arc<dyn McpBackend> = Arc::new(MockBackend::default());
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":1}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"unknown/notification\"}\n",
            "{broken-json\n"
        );
        let reader = BufReader::new(input.as_bytes());
        let mut out = Vec::<u8>::new();
        serve_stdio_streams(reader, &mut out, backend, test_ctx(true, false))
            .await
            .unwrap();
        assert_eq!(
            out.len(),
            0,
            "expected 0 bytes stdout, got {:?}",
            String::from_utf8_lossy(&out)
        );
    }

    #[tokio::test]
    async fn lists_and_calls_universal_and_mem0_compat_tools() {
        let mock = Arc::new(MockBackend::default());
        let backend: Arc<dyn McpBackend> = mock.clone();

        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"assistant\",\"arguments\":{\"resource\":\"task\",\"verb\":\"list\",\"domain\":\"ea\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"add_memory\",\"arguments\":{\"content\":\"Prefer rustls\",\"user_id\":\"penguin\",\"metadata\":{\"project\":\"aa\"}}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"search_memories\",\"arguments\":{\"query\":\"rustls\",\"limit\":5}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"get_all_memories\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"update_memory\",\"arguments\":{\"memory_id\":\"m-1\",\"content\":\"Updated\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"delete_memory\",\"arguments\":{\"memory_id\":\"m-1\"}}}\n"
        );
        let reader = BufReader::new(input.as_bytes());
        let mut out = Vec::<u8>::new();
        serve_stdio_streams(reader, &mut out, backend, test_ctx(true, false))
            .await
            .unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 8);

        // Verify tools/list exposes `assistant` + exact 5 Mem0 tools.
        let tool_names: Vec<&str> = lines[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            tool_names,
            vec![
                "assistant",
                "add_memory",
                "search_memories",
                "get_all_memories",
                "update_memory",
                "delete_memory",
            ]
        );

        assert_eq!(lines[2]["result"]["isError"], false);
        assert!(
            lines[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Verify MCP")
        );
        assert_eq!(mock.actions.lock().await.len(), 1);
        assert_eq!(mock.mem0s.lock().await.len(), 5);
    }

    #[tokio::test]
    async fn hides_mem0_tools_when_compat_disabled() {
        let backend: Arc<dyn McpBackend> = Arc::new(MockBackend::default());
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
        let mut out = Vec::<u8>::new();
        serve_stdio_streams(
            BufReader::new(input.as_bytes()),
            &mut out,
            backend,
            test_ctx(false, false),
        )
        .await
        .unwrap();

        let resp: Value = serde_json::from_slice(&out).unwrap();
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["assistant"]);
    }

    #[tokio::test]
    async fn code_mode_advertises_two_compact_tools_and_executes_batches() {
        let mock = Arc::new(MockBackend::default());
        let backend: Arc<dyn McpBackend> = mock.clone();
        let mut ctx = test_ctx(true, false);
        ctx.mcp_config.code_mode = true;

        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"aa_discover\",\"arguments\":{\"query\":\"graph\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"aa_exec\",\"arguments\":{\"calls\":[{\"resource\":\"graph\",\"verb\":\"list\",\"query\":\"aa-daemon\"},{\"resource\":\"task\",\"verb\":\"list\"}]}}}\n"
        );
        let mut out = Vec::<u8>::new();
        serve_stdio_streams(BufReader::new(input.as_bytes()), &mut out, backend, ctx)
            .await
            .unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);

        let tool_names: Vec<&str> = lines[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(tool_names, vec!["aa_discover", "aa_exec"]);

        let disc_text = lines[1]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(disc_text.contains("/api/v1/utcp"));
        assert!(disc_text.contains("\"resource\":\"graph\""));

        let full_catalog = crate::tools::discover_catalog(None).to_string();
        assert!(full_catalog.contains("\"resource\":\"forum\""));
        assert!(full_catalog.contains("\"resource\":\"dm\""));

        assert_eq!(lines[2]["result"]["isError"], false);
        assert_eq!(mock.actions.lock().await.len(), 2);
    }
}
