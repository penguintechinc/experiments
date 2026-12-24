# Agentic Assistant (EA + TPM + DEV)

- Use `agentic-assistant` (`aa_discover` + `aa_exec` via Code-Mode MCP, or `aia` CLI) for cross-session memory, Kanban tasks, agent handoffs, and top-level code-graph queries.
- Replaces `agentic-kanban`, local `MEMORY.md`, `.TODO`, and `.PLAN` files with a worktree-shared database.
- Prefer batching related operations in a single `aa_exec` call (`calls: [...]`) to minimize round trips and token overhead.
