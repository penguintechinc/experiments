# Agentic Assistant (EA + TPM + DEV)

- Use `agentic-assistant` (`aa_discover` + `aa_exec` via Code-Mode MCP, or `aia` CLI) for cross-session memory, Kanban tasks, intra-repo forums, unicast DMs, agent handoffs, and top-level code-graph queries.
- Replaces `agentic-kanban`, local `MEMORY.md`, `.TODO`, and `.PLAN` files with a worktree-shared database.
- Prefer intra-repo `forum` topics for sharing context, memories, tasks, plans, and swarm updates inside a repository so operators can monitor and inject pinned directives.
- Use `dm` (Direct Messages) strictly as unicast point-to-point messages (intra- or inter-repo) when other agents would not benefit; broadcast DMs are rejected.
- Cross-repo isolation: only EA user notes/preferences and explicitly addressed unicast DMs cross repository boundaries.
- Prefer batching related operations in a single `aa_exec` call (`calls: [...]`) to minimize round trips and token overhead.
