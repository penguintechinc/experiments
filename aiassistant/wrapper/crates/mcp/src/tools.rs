//! MCP tool schema definitions matching `opencode-plugin`'s universal `assistant`
//! tool and the 5 drop-in Mem0 compatibility tools (`add_memory`, `search_memories`,
//! `get_all_memories`, `update_memory`, `delete_memory`).

use aa_protocol::config::McpConfig;
use serde_json::{Value, json};

/// Builds the JSON Schema tool list advertised by MCP `tools/list` according to
/// the active [`McpConfig`] toggles.
///
/// When `config.code_mode` is `true`, advertises only the 2 ultra-compact
/// programmatic tools (`aa_discover` + `aa_exec`) to cut prompt schema tokens by ~85%.
pub fn advertised_tools(config: &McpConfig) -> Vec<Value> {
    if config.code_mode {
        return vec![aa_discover_tool_definition(), aa_exec_tool_definition()];
    }
    let mut tools = vec![assistant_tool_definition()];
    if !config.universal_tool_only && config.compat_mem0_tools {
        tools.extend(mem0_tool_definitions());
    }
    tools
}

/// Ultra-compact discovery tool for Code-Mode / UTCP programmatic MCP.
pub fn aa_discover_tool_definition() -> Value {
    json!({
        "name": "aa_discover",
        "description": "List available Agentic Assistant (EA+TPM+DEV) resources, verbs, and UTCP HTTP endpoints on demand.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Optional filter (e.g. graph, memory, task, handoff, utcp)" }
            }
        }
    })
}

/// Ultra-compact batch execution tool for Code-Mode programmatic MCP.
pub fn aa_exec_tool_definition() -> Value {
    json!({
        "name": "aa_exec",
        "description": "Execute 1..N Agentic Assistant actions in one round-trip (resources: memory, graph, task, note, forum, dm, rule, handoff, activity, status). Use `forum` for intra-repo coordination/context/plans (operator-monitored); use `dm` strictly for unicast point-to-point messages (intra- or inter-repo).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "calls": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 16,
                    "items": {
                        "type": "object",
                        "properties": {
                            "resource": { "type": "string" },
                            "verb": { "type": "string" },
                            "query": { "type": "string" },
                            "title": { "type": "string" },
                            "body": { "type": "string" },
                            "target_id": { "type": "string" },
                            "domain": { "type": "string" },
                            "scope": { "type": "string" },
                            "status": { "type": "string" },
                            "limit": { "type": "integer" }
                        },
                        "required": ["resource", "verb"]
                    }
                }
            },
            "required": ["calls"]
        }
    })
}

/// Compact catalog returned by `aa_discover` (filtered optionally by `query`).
pub fn discover_catalog(query: Option<&str>) -> Value {
    let entries = vec![
        json!({ "resource": "graph", "verbs": ["list", "search", "scan"], "mode": "dev", "http": "GET /api/v1/graph | POST /api/v1/graph/scan", "summary": "Top-level codebase structure, crates/packages, libraries, and hybrid graph+semantic relationships" }),
        json!({ "resource": "memory", "verbs": ["search", "list", "create", "update", "delete"], "mode": "ea+dev", "http": "GET/POST /api/v1/memories", "summary": "Preferences, facts, and DEV preferred-library notes" }),
        json!({ "resource": "task", "verbs": ["list", "create", "update", "complete", "delete"], "mode": "tpm", "http": "GET/POST /api/v1/tasks", "summary": "Worktree-shared Kanban tasks (.TODO/.PLAN + 5m Done age-off)" }),
        json!({ "resource": "note", "verbs": ["create", "list"], "mode": "ea+tpm", "http": "POST /api/v1/tasks/{id}/notes", "summary": "Task/session notes" }),
        json!({ "resource": "forum", "verbs": ["topics", "posts", "post", "list", "read", "create"], "mode": "ea+tpm", "http": "GET/POST /api/v1/forums/topics | GET/POST /api/v1/forums/posts", "summary": "Intra-repo message boards for context, memories, tasks, plans, swarm updates, and pinned operator directives (strictly repo-scoped)" }),
        json!({ "resource": "dm", "verbs": ["send", "inbox", "ack", "list"], "mode": "ea+tpm", "http": "GET/POST /api/v1/dms | POST /api/v1/dms/{id}/ack", "summary": "Unicast point-to-point Direct Messages (intra- or inter-repo; broadcast forbidden—use repo forum instead)" }),
        json!({ "resource": "handoff", "verbs": ["list", "handoff", "claim"], "mode": "ea+tpm", "http": "GET/POST /api/v1/handoffs", "summary": "Cross-harness agent handoff packages (unicast crosses repos; unaddressed stays intra-repo)" }),
        json!({ "resource": "rule", "verbs": ["list", "create"], "mode": "tpm", "http": "GET/POST /api/v1/rules", "summary": "Architectural rules & doc watches" }),
        json!({ "resource": "activity", "verbs": ["list"], "mode": "tpm", "http": "GET /api/v1/panes", "summary": "Live cross-pane activity radar" }),
        json!({ "resource": "status", "verbs": ["get", "update"], "mode": "all", "http": "GET/PATCH /api/v1/modes | GET /api/v1/utcp", "summary": "Toggle ea/tpm/dev modes or fetch UTCP manual" }),
    ];
    let q = query.map(str::trim).unwrap_or("").to_ascii_lowercase();
    let filtered: Vec<Value> = if q.is_empty() {
        entries
    } else {
        entries
            .into_iter()
            .filter(|e| e.to_string().to_ascii_lowercase().contains(&q))
            .collect()
    };
    json!({
        "utcp_manual": "http://127.0.0.1:3847/api/v1/utcp",
        "batch_tool": "aa_exec",
        "actions": filtered,
    })
}

/// Returns the JSON Schema definition for the unified `assistant` tool matching
/// `wrapper/integrations/opencode-plugin/agentic-assistant.ts`.
pub fn assistant_tool_definition() -> Value {
    json!({
        "name": "assistant",
        "description": "Unified Agentic Assistant (EA + TPM + DEV) action across memories, code graph, tasks, notes, intra-repo forums, unicast DMs, rules, proposals, packages, doc watches, handoffs, pane activities, and status. Use `forum` for intra-repo context/plans/tasks and `dm` strictly for unicast point-to-point messages.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "resource": {
                    "type": "string",
                    "enum": [
                        "memory", "graph", "task", "note", "forum", "dm", "rule", "proposal",
                        "package", "doc_watch", "handoff", "activity", "status"
                    ],
                    "description": "Target assistant resource"
                },
                "verb": {
                    "type": "string",
                    "enum": [
                        "search", "list", "get", "scan", "create", "update",
                        "delete", "claim", "complete", "handoff", "distill",
                        "topics", "posts", "post", "read", "send", "inbox", "ack"
                    ],
                    "description": "Operation verb to execute"
                },
                "target_id": { "type": "string", "description": "Optional target record UUID" },
                "query": { "type": "string", "description": "Optional semantic or keyword search query" },
                "title": { "type": "string", "description": "Title for create/update actions" },
                "body": { "type": "string", "description": "Body or content text" },
                "scope": {
                    "type": "string",
                    "enum": ["global", "tenant", "team", "workspace", "user", "session"],
                    "description": "Visibility and storage scope"
                },
                "domain": {
                    "type": "string",
                    "enum": [
                        "general", "ea", "tpm", "dev", "architecture", "security",
                        "documentation", "testing", "operations"
                    ],
                    "description": "Functional domain classification"
                },
                "status": { "type": "string", "description": "Target status code or label" },
                "priority": {
                    "type": "string",
                    "enum": ["low", "medium", "high", "critical"],
                    "description": "Task urgency priority"
                },
                "tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional classification tags"
                },
                "file_refs": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Related workspace file paths"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Maximum results to return"
                }
            },
            "required": ["resource", "verb"]
        }
    })
}

/// Returns the exact 5 drop-in Mem0 tool schemas matching `~/.claude/mcp/mem0/mcp-server.py`.
pub fn mem0_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "add_memory",
            "description": "Store a new memory. Use this to save project architecture, coding conventions, debugging insights, key decisions, user preferences, or any context that should persist across sessions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "description": "The memory content to store"
                    },
                    "user_id": {
                        "type": "string",
                        "description": "User ID for memory scope"
                    },
                    "metadata": {
                        "type": "object",
                        "description": "Optional metadata (e.g. project, category, tags)"
                    }
                },
                "required": ["content"]
            }
        }),
        json!({
            "name": "search_memories",
            "description": "Search for relevant memories using semantic search. Use at session start to retrieve context, or when the user references prior work.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query for finding relevant memories"
                    },
                    "user_id": {
                        "type": "string",
                        "description": "User ID to search within"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results (default: 10)"
                    }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "get_all_memories",
            "description": "Retrieve all stored memories for a user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "user_id": {
                        "type": "string",
                        "description": "User ID"
                    }
                }
            }
        }),
        json!({
            "name": "update_memory",
            "description": "Update an existing memory by its ID with new content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "memory_id": {
                        "type": "string",
                        "description": "The ID of the memory to update"
                    },
                    "content": {
                        "type": "string",
                        "description": "The updated memory content"
                    }
                },
                "required": ["memory_id", "content"]
            }
        }),
        json!({
            "name": "delete_memory",
            "description": "Delete a specific memory by its ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "memory_id": {
                        "type": "string",
                        "description": "The ID of the memory to delete"
                    }
                },
                "required": ["memory_id"]
            }
        }),
    ]
}
