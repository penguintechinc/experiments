//! Lightweight JSON-RPC 2.0 stdio MCP server for `agentic-kanban`.

use std::io::{self, BufRead, Write};
use std::str::FromStr;

use agentic_kanban_db::{
    CreateBoard, CreateNote, CreateTask, Database, NoteKind, TaskFilter, TaskPriority, TaskStatus,
    UpdateTask,
};
use agentic_kanban_sync::{GhCliClient, sync_board};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use tracing::{debug, warn};

const PROTOCOL_VERSION: &str = "2024-11-05";

/// Runs the JSON-RPC 2.0 MCP server over stdin/stdout until EOF.
pub fn run_stdio(db: Database) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line.context("failed to read line from stdin")?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                warn!(%err, "failed to parse JSON-RPC request");
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("parse error: {err}")
                    }
                });
                writeln!(out, "{resp}")?;
                out.flush()?;
                continue;
            }
        };

        if let Some(resp) = handle_request(&db, req) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }

    Ok(())
}

/// Handles a single JSON-RPC 2.0 MCP request and returns an optional JSON-RPC response.
pub fn handle_request(db: &Database, req: Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    debug!(method, "handling MCP request");

    match method {
        "initialize" => Some(ok_response(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "agentic-kanban",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )),
        "notifications/initialized" => None,
        "ping" => Some(ok_response(id, json!({}))),
        "tools/list" => Some(ok_response(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = match dispatch_tool(db, name, &args) {
                Ok(payload) => json!({
                    "content": [
                        {
                            "type": "text",
                            "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
                        }
                    ],
                    "isError": false
                }),
                Err(err) => json!({
                    "content": [
                        {
                            "type": "text",
                            "text": err.to_string()
                        }
                    ],
                    "isError": true
                }),
            };
            Some(ok_response(id, result))
        }
        other => {
            // Notifications (no id) do not receive error responses per JSON-RPC 2.0.
            id.as_ref()?;
            Some(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap_or(Value::Null),
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {other}")
                }
            }))
        }
    }
}

fn ok_response(id: Option<Value>, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(Value::Null),
        "result": result
    })
}

fn dispatch_tool(db: &Database, name: &str, args: &Value) -> Result<Value> {
    match name {
        "list_boards" => {
            let boards = db.list_boards()?;
            Ok(json!({ "boards": boards }))
        }
        "create_board" => {
            let board = db.create_board(CreateBoard {
                name: required_str(args, "name")?,
                repo: opt_str(args, "repo"),
                gh_project_number: args.get("gh_project_number").and_then(Value::as_i64),
                gh_org: opt_str(args, "gh_org"),
            })?;
            Ok(json!({ "board": board }))
        }
        "list_tasks" => {
            let status = opt_str(args, "status")
                .map(|s| TaskStatus::from_str(&s))
                .transpose()?;
            let tasks = db.list_tasks(TaskFilter {
                board_id: opt_str(args, "board_id"),
                status,
                assigned_to: opt_str(args, "assigned_to"),
            })?;
            Ok(json!({ "tasks": tasks }))
        }
        "create_task" => {
            let status = opt_str(args, "status")
                .map(|s| TaskStatus::from_str(&s))
                .transpose()?;
            let priority = opt_str(args, "priority")
                .map(|p| TaskPriority::from_str(&p))
                .transpose()?;
            let task = db.create_task(CreateTask {
                board_id: required_str(args, "board_id")?,
                title: required_str(args, "title")?,
                description: opt_str(args, "description"),
                plan: opt_str(args, "plan"),
                status,
                priority,
                assigned_to: opt_str(args, "assigned_to"),
                branch: opt_str(args, "branch"),
                gh_item_id: opt_str(args, "gh_item_id"),
                gh_issue_number: args.get("gh_issue_number").and_then(Value::as_i64),
            })?;
            Ok(json!({ "task": task }))
        }
        "update_task" => {
            let task_id = required_str(args, "task_id")?;
            let status = opt_str(args, "status")
                .map(|s| TaskStatus::from_str(&s))
                .transpose()?;
            let priority = opt_str(args, "priority")
                .map(|p| TaskPriority::from_str(&p))
                .transpose()?;
            let task = db.update_task(
                &task_id,
                UpdateTask {
                    title: opt_str(args, "title"),
                    description: opt_str(args, "description"),
                    plan: opt_str(args, "plan"),
                    status,
                    priority,
                    assigned_to: opt_str(args, "assigned_to"),
                    branch: opt_str(args, "branch"),
                },
            )?;
            Ok(json!({ "task": task }))
        }
        "get_task" => {
            let task_id = required_str(args, "task_id")?;
            let task = db.get_task(&task_id)?;
            let notes = db.list_notes(&task_id)?;
            Ok(json!({ "task": task, "notes": notes }))
        }
        "add_note" => {
            let kind = opt_str(args, "kind")
                .map(|k| NoteKind::from_str(&k))
                .transpose()?;
            let note = db.create_note(CreateNote {
                task_id: required_str(args, "task_id")?,
                author: required_str(args, "author")?,
                kind,
                content: required_str(args, "content")?,
            })?;
            Ok(json!({ "note": note }))
        }
        "list_notes" => {
            let task_id = required_str(args, "task_id")?;
            let notes = db.list_notes(&task_id)?;
            Ok(json!({ "notes": notes }))
        }
        "sync_github" => {
            let board_id = required_str(args, "board_id")?;
            let client = GhCliClient;
            let report = sync_board(db, &board_id, &client)?;
            Ok(json!({ "report": report }))
        }
        other => Err(anyhow!("unknown tool: {other}")),
    }
}

fn required_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| anyhow!("missing required string argument '{key}'"))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_boards",
            "description": "List all kanban boards.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "create_board",
            "description": "Create a new kanban board, optionally linked to a GitHub repo and Projects v2 board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "repo": { "type": "string" },
                    "gh_org": { "type": "string" },
                    "gh_project_number": { "type": "integer" }
                },
                "required": ["name"]
            }
        },
        {
            "name": "list_tasks",
            "description": "List tasks with optional board_id, status, and assigned_to filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "status": { "type": "string", "enum": ["backlog", "todo", "in_progress", "review", "done"] },
                    "assigned_to": { "type": "string" }
                }
            }
        },
        {
            "name": "create_task",
            "description": "Create a new task card on a board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "plan": { "type": "string" },
                    "status": { "type": "string", "enum": ["backlog", "todo", "in_progress", "review", "done"] },
                    "priority": { "type": "string", "enum": ["low", "medium", "high", "urgent"] },
                    "assigned_to": { "type": "string" },
                    "branch": { "type": "string" }
                },
                "required": ["board_id", "title"]
            }
        },
        {
            "name": "update_task",
            "description": "Partially update an existing task (status, plan, assigned_to, priority, branch, etc.).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "plan": { "type": "string" },
                    "status": { "type": "string", "enum": ["backlog", "todo", "in_progress", "review", "done"] },
                    "priority": { "type": "string", "enum": ["low", "medium", "high", "urgent"] },
                    "assigned_to": { "type": "string" },
                    "branch": { "type": "string" }
                },
                "required": ["task_id"]
            }
        },
        {
            "name": "get_task",
            "description": "Fetch a single task along with all of its handoff/plan/review notes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" }
                },
                "required": ["task_id"]
            }
        },
        {
            "name": "add_note",
            "description": "Append a note (handoff, plan, blocker, review, note) to a task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "author": { "type": "string" },
                    "kind": { "type": "string", "enum": ["handoff", "plan", "blocker", "review", "note"] },
                    "content": { "type": "string" }
                },
                "required": ["task_id", "author", "content"]
            }
        },
        {
            "name": "list_notes",
            "description": "List all notes attached to a task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" }
                },
                "required": ["task_id"]
            }
        },
        {
            "name": "sync_github",
            "description": "Run bidirectional GitHub Projects v2 sync for a linked board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" }
                },
                "required": ["board_id"]
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_tool(db: &Database, id: i64, name: &str, arguments: Value) -> Value {
        let resp = handle_request(
            db,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments
                }
            }),
        )
        .expect("response");
        assert_eq!(
            resp["result"]["isError"], false,
            "unexpected tool error: {resp}"
        );
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn initialize_and_tools_list() {
        let db = Database::open_in_memory().unwrap();

        let init = handle_request(
            &db,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "agentic-kanban");

        let notif = handle_request(
            &db,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
        assert!(notif.is_none());

        let list = handle_request(
            &db,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for expected in [
            "list_boards",
            "create_board",
            "list_tasks",
            "create_task",
            "update_task",
            "get_task",
            "add_note",
            "list_notes",
            "sync_github",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
    }

    #[test]
    fn full_board_task_note_lifecycle() {
        let db = Database::open_in_memory().unwrap();

        let created_board = call_tool(
            &db,
            1,
            "create_board",
            json!({"name": "Cross-Agent Board", "repo": "penguintechinc/agentic-kanban"}),
        );
        let board_id = created_board["board"]["id"].as_str().unwrap().to_string();

        let boards = call_tool(&db, 2, "list_boards", json!({}));
        assert_eq!(boards["boards"].as_array().unwrap().len(), 1);

        let created_task = call_tool(
            &db,
            3,
            "create_task",
            json!({
                "board_id": board_id,
                "title": "Implement MCP",
                "plan": "1. JSON-RPC loop\n2. Tools",
                "status": "in_progress",
                "assigned_to": "agy"
            }),
        );
        let task_id = created_task["task"]["id"].as_str().unwrap().to_string();

        let listed = call_tool(
            &db,
            4,
            "list_tasks",
            json!({"board_id": board_id, "status": "in_progress", "assigned_to": "agy"}),
        );
        assert_eq!(listed["tasks"].as_array().unwrap().len(), 1);

        let updated = call_tool(
            &db,
            5,
            "update_task",
            json!({"task_id": task_id, "status": "review", "assigned_to": "claude"}),
        );
        assert_eq!(updated["task"]["status"], "review");
        assert_eq!(updated["task"]["assigned_to"], "claude");

        let note = call_tool(
            &db,
            6,
            "add_note",
            json!({
                "task_id": task_id,
                "author": "agy",
                "kind": "handoff",
                "content": "MCP tools wired and tested."
            }),
        );
        assert_eq!(note["note"]["author"], "agy");

        let fetched = call_tool(&db, 7, "get_task", json!({"task_id": task_id}));
        assert_eq!(fetched["task"]["id"], task_id);
        assert_eq!(fetched["notes"].as_array().unwrap().len(), 1);

        let notes = call_tool(&db, 8, "list_notes", json!({"task_id": task_id}));
        assert_eq!(notes["notes"].as_array().unwrap().len(), 1);
    }
}
