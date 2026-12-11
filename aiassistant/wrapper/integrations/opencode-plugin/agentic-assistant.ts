import { tool, type Plugin, type PluginModule } from "@opencode-ai/plugin"
import { Buffer } from "node:buffer"
import { spawn } from "node:child_process"
import { createHash } from "node:crypto"
import http from "node:http"
import { tmpdir } from "node:os"
import { isAbsolute, join, resolve } from "node:path"
import process from "node:process"
import { clearTimeout, setTimeout } from "node:timers"

const DEFAULT_TIMEOUT_MS = 1_200
const ACTION_TIMEOUT_MS = 5_000
const CLI_MISSING_COOLDOWN_MS = 15_000
const MAX_PROMPT_SNIPPET = 1_600
const MAX_OUTPUT_SNIPPET = 400
const LOCAL_MEMORY_FILE_RE = /(?:^|[/\\])(?:MEMORY\.md|\.claude[/\\]projects[/\\][^/\\]+[/\\]memory[/\\][^/\\]+\.md|\.codex[/\\]memories[/\\][^/\\]+)$/i

const z = tool.schema

export type HookContext = {
  workspace_root: string
  session_id: string
  pane_id: string
  harness: "opencode"
}

export type HookDiagnostic = {
  rule_code?: string
  severity?: string
  file_path?: string
  message: string
}

export type HookDocWatchHit = {
  doc_path: string
  trigger_file_path?: string
  reason?: string
  is_stale?: boolean
}

export type HookHandoff = {
  id: string
  title: string
  summary: string
  from_pane_id?: string
  to_pane_id?: string
  next_steps?: string[]
  open_files?: string[]
}

export type HookMemory = {
  id?: string
  title?: string
  content: string
}

export type HookTask = {
  id: string
  title: string
  status?: string
  assigned_to?: string | null
}

export type HookPeerActivity = {
  pane_id: string
  harness_kind?: string | number
  active_file_path?: string
  summary?: string
}

export type HookResponse = {
  allow?: boolean
  block_reason?: string
  injected_context?: string
  state_anchor?: string
  warnings?: string[]
  recalled_memories?: HookMemory[]
  diagnostics?: HookDiagnostic[]
  doc_watch_hits?: HookDocWatchHit[]
  active_handoffs?: HookHandoff[]
  suggested_tasks?: HookTask[]
  peer_activities?: HookPeerActivity[]
  degraded?: boolean
  error?: string
}

export type UniversalActionResponse = {
  ok: boolean
  summary: string
  total_count?: number
  [key: string]: unknown
}

type SessionState = {
  lastContextHash: string
  pendingWarnings: string[]
  recalledMemories: HookMemory[]
  activeHandoffs: HookHandoff[]
  suggestedTasks: HookTask[]
  openDiagnostics: HookDiagnostic[]
  injectedContext: string
  touchedFiles: Set<string>
  lastPrompt: string
}

const sessions = new Map<string, SessionState>()
const loggedErrors = new Set<string>()
let cliUnavailableUntil = 0

/**
 * Resolves the Unix Domain Socket path for the local `aa edge` daemon,
 * preferring `AA_EDGE_SOCKET`, then `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`.
 */
export function resolveEdgeSocketPath(): string {
  const explicit = process.env.AA_EDGE_SOCKET?.trim()
  if (explicit) {
    return explicit
  }
  const runtimeDir = process.env.XDG_RUNTIME_DIR?.trim()
  if (runtimeDir) {
    return join(runtimeDir, "agentic-assistant-edge.sock")
  }
  const uid = typeof process.getuid === "function" ? String(process.getuid()) : "user"
  return join(tmpdir(), `agentic-assistant-${uid}-edge.sock`)
}

function getOrCreateSession(sessionID: string): SessionState {
  let state = sessions.get(sessionID)
  if (!state) {
    state = {
      lastContextHash: "",
      pendingWarnings: [],
      recalledMemories: [],
      activeHandoffs: [],
      suggestedTasks: [],
      openDiagnostics: [],
      injectedContext: "",
      touchedFiles: new Set<string>(),
      lastPrompt: "",
    }
    sessions.set(sessionID, state)
  }
  return state
}

function resolvePaneId(sessionID: string): string {
  const explicit = process.env.ORCA_PANE_KEY?.trim() || process.env.AA_PANE_ID?.trim()
  return explicit || `opencode:${sessionID}`
}

function trimSnippet(value: unknown, maxLen: number): string {
  const text = String(value ?? "").replace(/\s+/g, " ").trim()
  return text.length > maxLen ? `${text.slice(0, maxLen - 1)}…` : text
}

function extractFilePaths(args: unknown, baseDir: string): string[] {
  if (!args || typeof args !== "object") {
    return []
  }
  const record = args as Record<string, unknown>
  const candidates = [
    record.filePath,
    record.file_path,
    record.path,
    record.notebook_path,
    record.target_file,
  ]
  const found: string[] = []
  for (const raw of candidates) {
    if (typeof raw === "string" && raw.trim().length > 0) {
      const trimmed = raw.trim()
      found.push(isAbsolute(trimmed) ? trimmed : resolve(baseDir, trimmed))
    }
  }
  if (Array.isArray(record.paths)) {
    for (const item of record.paths) {
      if (typeof item === "string" && item.trim().length > 0) {
        const trimmed = item.trim()
        found.push(isAbsolute(trimmed) ? trimmed : resolve(baseDir, trimmed))
      }
    }
  }
  return [...new Set(found)]
}

function extractCommandLine(args: unknown): string | undefined {
  if (!args || typeof args !== "object") {
    return undefined
  }
  const cmd = (args as Record<string, unknown>).command
  return typeof cmd === "string" && cmd.trim().length > 0 ? trimSnippet(cmd, 500) : undefined
}

function isLocalMemoryWrite(toolName: string, filePaths: string[], commandLine?: string): string | null {
  const lowerTool = toolName.toLowerCase()
  const isFileMutation = lowerTool.includes("write") || lowerTool.includes("edit") || lowerTool.includes("patch")
  if (isFileMutation) {
    for (const path of filePaths) {
      if (LOCAL_MEMORY_FILE_RE.test(path)) {
        return `Local memory file write blocked/warned (${path}): store cross-session memory via the \`assistant\` tool instead of MEMORY.md.`
      }
    }
  }
  if (lowerTool === "bash" && commandLine) {
    if (/(?:>|tee\s+|cp\s+|mv\s+).*?(?:MEMORY\.md|\.claude\/projects\/[^/]+\/memory\/|\.codex\/memories\/)/i.test(commandLine)) {
      return "Shell command touches local MEMORY.md/memory markdown files: store cross-session memory via the `assistant` tool instead."
    }
  }
  return null
}

class EdgeTransportError extends Error {
  readonly code: string

  constructor(code: string, message: string) {
    super(message)
    this.name = "EdgeTransportError"
    this.code = code
  }
}

function isSocketUnavailableError(err: unknown): boolean {
  if (err instanceof EdgeTransportError) {
    return (
      err.code === "ENOENT" ||
      err.code === "ECONNREFUSED" ||
      err.code === "ENOTSOCK" ||
      err.code === "ECONNRESET" ||
      err.code === "EACCES"
    )
  }
  return false
}

/**
 * Sends a JSON POST request over the `aa edge` Unix Domain Socket with zero
 * child-process spawns on the hot path.
 */
export async function postEdgeUds<T>(
  path: string,
  body: unknown,
  timeoutMs = DEFAULT_TIMEOUT_MS,
): Promise<T> {
  const socketPath = resolveEdgeSocketPath()
  const payload = Buffer.from(JSON.stringify(body), "utf8")

  return new Promise<T>((resolvePromise, rejectPromise) => {
    let settled = false
    const finish = (fn: () => void) => {
      if (!settled) {
        settled = true
        fn()
      }
    }

    const req = http.request(
      {
        socketPath,
        path,
        method: "POST",
        headers: {
          "content-type": "application/json",
          "content-length": String(payload.byteLength),
          accept: "application/json",
        },
      },
      res => {
        const chunks: Buffer[] = []
        res.on("data", (chunk: Buffer) => chunks.push(chunk))
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8")
          const status = res.statusCode ?? 0
          if (status < 200 || status >= 300) {
            finish(() =>
              rejectPromise(
                new EdgeTransportError(
                  `HTTP_${status}`,
                  `aa edge ${path} failed with HTTP ${status}: ${trimSnippet(text, 160)}`,
                ),
              ),
            )
            return
          }
          try {
            const parsed = JSON.parse(text || "{}") as T
            finish(() => resolvePromise(parsed))
          } catch (err) {
            finish(() =>
              rejectPromise(
                new EdgeTransportError(
                  "INVALID_JSON",
                  `Invalid JSON from aa edge ${path}: ${String(err)}`,
                ),
              ),
            )
          }
        })
      },
    )

    req.setTimeout(timeoutMs, () => {
      req.destroy(new EdgeTransportError("TIMEOUT", `aa edge ${path} timed out after ${timeoutMs}ms`))
    })

    req.on("error", err => {
      const code = (err as { code?: string }).code ?? "SOCKET_ERROR"
      finish(() => rejectPromise(new EdgeTransportError(code, err.message)))
    })

    req.write(payload)
    req.end()
  })
}

async function runAaCliFallback<T>(
  args: string[],
  stdinPayload: unknown,
  timeoutMs: number,
): Promise<T> {
  if (Date.now() < cliUnavailableUntil) {
    throw new EdgeTransportError("CLI_COOLDOWN", "aa binary unavailable (cooldown active)")
  }

  return new Promise<T>((resolvePromise, rejectPromise) => {
    const child = spawn("aa", args, {
      stdio: ["pipe", "pipe", "pipe"],
      env: process.env,
    })

    let stdout = ""
    let stderr = ""
    let settled = false
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true
        child.kill("SIGKILL")
        rejectPromise(new EdgeTransportError("CLI_TIMEOUT", `aa ${args.join(" ")} timed out`))
      }
    }, timeoutMs)

    child.stdout.on("data", (chunk: Buffer) => {
      stdout += chunk.toString("utf8")
    })
    child.stderr.on("data", (chunk: Buffer) => {
      stderr += chunk.toString("utf8")
    })
    child.on("error", err => {
      clearTimeout(timer)
      if (!settled) {
        settled = true
        const code = (err as { code?: string }).code ?? "SPAWN_ERROR"
        if (code === "ENOENT") {
          cliUnavailableUntil = Date.now() + CLI_MISSING_COOLDOWN_MS
        }
        rejectPromise(new EdgeTransportError(code, err.message))
      }
    })
    child.on("close", code => {
      clearTimeout(timer)
      if (settled) {
        return
      }
      settled = true
      if (code !== 0) {
        rejectPromise(
          new EdgeTransportError(
            `EXIT_${String(code)}`,
            `aa ${args.join(" ")} exited ${String(code)}: ${trimSnippet(stderr || stdout, 160)}`,
          ),
        )
        return
      }
      try {
        resolvePromise(JSON.parse(stdout.trim() || "{}") as T)
      } catch (err) {
        rejectPromise(
          new EdgeTransportError("CLI_INVALID_JSON", `Invalid JSON from aa CLI: ${String(err)}`),
        )
      }
    })

    child.stdin.write(JSON.stringify(stdinPayload))
    child.stdin.end()
  })
}

/**
 * Dispatches an OpenCode lifecycle hook to `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`
 * over HTTP-over-UDS, falling back to `aa hook opencode <Event>` only if the edge socket is absent.
 */
export async function dispatchHook(
  event: string,
  payload: Record<string, unknown>,
  timeoutMs = DEFAULT_TIMEOUT_MS,
): Promise<HookResponse> {
  const envelope = {
    api_version: "v1",
    harness: "opencode",
    hook_event: event,
    timestamp_unix_ms: Date.now(),
    ...payload,
  }
  try {
    return await postEdgeUds<HookResponse>("/v1/hook", envelope, timeoutMs)
  } catch (udsErr) {
    if (!isSocketUnavailableError(udsErr)) {
      return {
        allow: true,
        degraded: true,
        error: udsErr instanceof Error ? udsErr.message : String(udsErr),
      }
    }
    try {
      return await runAaCliFallback<HookResponse>(["hook", "opencode", event], envelope, timeoutMs)
    } catch (cliErr) {
      return {
        allow: true,
        degraded: true,
        error: `edge UDS (${udsErr instanceof Error ? udsErr.message : String(udsErr)}); fallback (${cliErr instanceof Error ? cliErr.message : String(cliErr)})`,
      }
    }
  }
}

/**
 * Formats a compact `<state_anchor>` block preserving active tasks, inbound handoffs,
 * open diagnostics, touched files, and server anchor text across session compaction.
 */
export function buildStateAnchor(
  sessionID: string,
  directory: string,
  state: SessionState,
  hookResponse: HookResponse,
): string {
  const lines: string[] = [
    `<state_anchor session_id="${sessionID}" workspace="${directory}">`,
  ]
  if (hookResponse.state_anchor) {
    lines.push(hookResponse.state_anchor.trim())
  } else if (hookResponse.injected_context) {
    lines.push(hookResponse.injected_context.trim())
  }

  const tasks = hookResponse.suggested_tasks?.length
    ? hookResponse.suggested_tasks
    : state.suggestedTasks
  if (tasks.length > 0) {
    lines.push("Active Tasks:")
    for (const task of tasks.slice(0, 6)) {
      const owner = task.assigned_to ? ` [${task.assigned_to}]` : ""
      lines.push(`- (${task.status ?? "open"}) ${task.title}${owner}`)
    }
  }

  const handoffs = hookResponse.active_handoffs?.length
    ? hookResponse.active_handoffs
    : state.activeHandoffs
  if (handoffs.length > 0) {
    lines.push("Inbound Handoffs:")
    for (const h of handoffs.slice(0, 4)) {
      lines.push(`- ${h.title}: ${trimSnippet(h.summary, 140)}`)
    }
  }

  const diags = hookResponse.diagnostics?.length
    ? hookResponse.diagnostics
    : state.openDiagnostics
  if (diags.length > 0) {
    lines.push("Open Diagnostics:")
    for (const d of diags.slice(0, 5)) {
      lines.push(`- [${d.rule_code ?? "rule"}] ${trimSnippet(d.message, 120)}`)
    }
  }

  if (state.touchedFiles.size > 0) {
    lines.push(`Touched Files: ${[...state.touchedFiles].slice(-15).join(", ")}`)
  }
  lines.push("</state_anchor>")
  return lines.join("\n")
}

function collectHookWarnings(res: HookResponse): string[] {
  const out: string[] = []
  if (Array.isArray(res.warnings)) {
    for (const w of res.warnings) {
      if (typeof w === "string" && w.trim()) {
        out.push(w.trim())
      }
    }
  }
  if (Array.isArray(res.peer_activities) && res.peer_activities.length > 0) {
    for (const peer of res.peer_activities.slice(0, 3)) {
      const fileLabel = peer.active_file_path ? ` on ${peer.active_file_path}` : ""
      const summary = peer.summary ? ` (${trimSnippet(peer.summary, 80)})` : ""
      out.push(`Cross-pane collision with ${peer.pane_id}${fileLabel}${summary}`)
    }
  }
  if (Array.isArray(res.diagnostics)) {
    for (const diag of res.diagnostics.slice(0, 3)) {
      const loc = diag.file_path ? ` (${diag.file_path})` : ""
      out.push(`Rule ${diag.rule_code ?? "check"}${loc}: ${trimSnippet(diag.message, 120)}`)
    }
  }
  if (Array.isArray(res.doc_watch_hits)) {
    for (const hit of res.doc_watch_hits.slice(0, 3)) {
      if (hit.is_stale !== false) {
        out.push(`Doc watch stale: ${hit.doc_path} (${trimSnippet(hit.reason ?? "code changed", 80)})`)
      }
    }
  }
  return out
}

function applyRecallToSession(state: SessionState, res: HookResponse): void {
  if (typeof res.injected_context === "string" && res.injected_context.trim().length > 0) {
    state.injectedContext = res.injected_context.trim()
  }
  if (Array.isArray(res.recalled_memories)) {
    state.recalledMemories = res.recalled_memories
  }
  if (Array.isArray(res.active_handoffs)) {
    state.activeHandoffs = res.active_handoffs
  }
  if (Array.isArray(res.suggested_tasks)) {
    state.suggestedTasks = res.suggested_tasks
  }
  if (Array.isArray(res.diagnostics)) {
    state.openDiagnostics = res.diagnostics
  }
}

function formatDeltaRecallBlock(state: SessionState, warnings: string[]): string {
  const sections: string[] = []
  if (state.injectedContext) {
    sections.push(state.injectedContext)
  } else {
    if (state.recalledMemories.length > 0) {
      sections.push(
        "EA/TPM Recalled Memories:\n" +
          state.recalledMemories
            .slice(0, 6)
            .map(m => `- ${m.title ? `${m.title}: ` : ""}${trimSnippet(m.content, 180)}`)
            .join("\n"),
      )
    }
    if (state.suggestedTasks.length > 0) {
      sections.push(
        "Active Kanban Tasks:\n" +
          state.suggestedTasks
            .slice(0, 5)
            .map(t => `- [${t.status ?? "todo"}] ${t.title}${t.assigned_to ? ` (@${t.assigned_to})` : ""}`)
            .join("\n"),
      )
    }
  }

  if (state.activeHandoffs.length > 0) {
    sections.push(
      "Inbound Handoffs:\n" +
        state.activeHandoffs
          .slice(0, 4)
          .map(h => {
            const from = h.from_pane_id ? ` from ${h.from_pane_id}` : ""
            const next = h.next_steps?.length ? ` | Next: ${h.next_steps.slice(0, 2).join("; ")}` : ""
            return `- ${h.title}${from}: ${trimSnippet(h.summary, 160)}${next}`
          })
          .join("\n"),
    )
  }

  if (warnings.length > 0) {
    sections.push("Pre-Tool & Governance Warnings:\n" + warnings.map(w => `- ${w}`).join("\n"))
  }

  if (sections.length === 0) {
    return ""
  }
  return `<agentic_assistant_context>\n${sections.join("\n\n")}\n</agentic_assistant_context>`
}

/**
 * OpenCode 1.18.25 plugin integrating Agentic Assistant EA/TPM hooks, delta system-prompt
 * recall, compaction state anchors, pre-tool rule/collision guards, and the `assistant` tool.
 */
export const server: Plugin = async ({ client, directory, worktree }) => {
  const disabled = process.env.AA_DISABLE === "1" || process.env.OC_AA_DISABLE === "1"
  const workspaceRoot = worktree || directory

  const reportDegradedOnce = async (scope: string, errorMsg: string | undefined): Promise<void> => {
    if (!errorMsg || loggedErrors.has(scope)) {
      return
    }
    loggedErrors.add(scope)
    try {
      await client.app.log({
        body: {
          service: "agentic-assistant",
          level: "warn",
          message: `Hook ${scope} degraded: ${errorMsg}`,
        },
      })
    } catch {
      // Ignore secondary logging failure when OpenCode app server is shutting down.
    }
  }

  const notifyWarnings = async (title: string, warnings: string[]): Promise<void> => {
    if (warnings.length === 0) {
      return
    }
    try {
      await client.tui.showToast({
        body: {
          title,
          message: trimSnippet(warnings.join(" | "), 240),
          variant: "warning",
          duration: 6_000,
        },
      })
    } catch {
      // Non-TUI / headless runs have no interactive toast surface; system prompt still receives warnings.
    }
  }

  return {
    event: async ({ event }) => {
      if (disabled) {
        return
      }
      if (event.type === "session.created") {
        const sid = event.properties.info.id
        const dir = event.properties.info.directory || workspaceRoot
        const state = getOrCreateSession(sid)
        const res = await dispatchHook("SessionStart", {
          session_id: sid,
          pane_id: resolvePaneId(sid),
          workspace_root: dir,
        })
        if (res.degraded) {
          await reportDegradedOnce("SessionStart", res.error)
          return
        }
        applyRecallToSession(state, res)
        if (state.activeHandoffs.length > 0) {
          await notifyWarnings(
            "Agentic Assistant Handoff",
            state.activeHandoffs.map(h => `${h.title}: ${trimSnippet(h.summary, 90)}`),
          )
        }
        return
      }

      if (event.type === "session.idle") {
        const sid = event.properties.sessionID
        const state = getOrCreateSession(sid)
        const res = await dispatchHook("Stop", {
          session_id: sid,
          pane_id: resolvePaneId(sid),
          workspace_root: workspaceRoot,
          changed_paths: [...state.touchedFiles],
        })
        if (res.degraded) {
          await reportDegradedOnce("Stop", res.error)
          return
        }
        const warnings = collectHookWarnings(res)
        if (warnings.length > 0) {
          state.pendingWarnings.push(...warnings)
          await notifyWarnings("Agentic Assistant Check", warnings)
        }
        return
      }

      if (event.type === "session.compacted") {
        const sid = event.properties.sessionID
        const state = getOrCreateSession(sid)
        state.lastContextHash = ""
        const res = await dispatchHook("PostCompact", {
          session_id: sid,
          pane_id: resolvePaneId(sid),
          workspace_root: workspaceRoot,
        })
        if (res.degraded) {
          await reportDegradedOnce("PostCompact", res.error)
          return
        }
        applyRecallToSession(state, res)
      }
    },

    "chat.message": async (input, output) => {
      if (disabled) {
        return
      }
      const promptText = output.parts
        .flatMap(part => (part.type === "text" && typeof part.text === "string" ? [part.text] : []))
        .join("\n")
        .trim()
      const state = getOrCreateSession(input.sessionID)
      state.lastPrompt = trimSnippet(promptText, MAX_PROMPT_SNIPPET)

      const res = await dispatchHook("UserPromptSubmit", {
        session_id: input.sessionID,
        pane_id: resolvePaneId(input.sessionID),
        workspace_root: workspaceRoot,
        prompt_text: state.lastPrompt,
      })
      if (res.degraded) {
        await reportDegradedOnce("UserPromptSubmit", res.error)
        return
      }
      applyRecallToSession(state, res)
      const warnings = collectHookWarnings(res)
      if (warnings.length > 0) {
        state.pendingWarnings.push(...warnings)
      }
    },

    "experimental.chat.system.transform": async (input, output) => {
      if (disabled) {
        return
      }
      const sid = input.sessionID ?? "default"
      const state = getOrCreateSession(sid)
      const drainedWarnings = state.pendingWarnings.splice(0, state.pendingWarnings.length)
      const block = formatDeltaRecallBlock(state, drainedWarnings)
      if (!block) {
        return
      }
      const digest = createHash("sha256").update(block).digest("hex")
      if (digest !== state.lastContextHash || drainedWarnings.length > 0) {
        output.system.push(block)
        state.lastContextHash = digest
      }
    },

    "experimental.session.compacting": async (input, output) => {
      if (disabled) {
        return
      }
      const state = getOrCreateSession(input.sessionID)
      const res = await dispatchHook("PreCompact", {
        session_id: input.sessionID,
        pane_id: resolvePaneId(input.sessionID),
        workspace_root: workspaceRoot,
        changed_paths: [...state.touchedFiles],
      })
      if (res.degraded) {
        await reportDegradedOnce("PreCompact", res.error)
      }
      const anchor = buildStateAnchor(input.sessionID, workspaceRoot, state, res)
      output.context.push(anchor)
    },

    "tool.execute.before": async (input, output) => {
      if (disabled) {
        return
      }
      const state = getOrCreateSession(input.sessionID)
      const filePaths = extractFilePaths(output.args, workspaceRoot)
      const commandLine = extractCommandLine(output.args)

      const localMemoryWarning = isLocalMemoryWrite(input.tool, filePaths, commandLine)
      if (localMemoryWarning) {
        state.pendingWarnings.push(localMemoryWarning)
        await notifyWarnings("Memory Hygiene Warning", [localMemoryWarning])
      }

      const res = await dispatchHook("PreToolUse", {
        session_id: input.sessionID,
        pane_id: resolvePaneId(input.sessionID),
        workspace_root: workspaceRoot,
        tool_name: input.tool,
        active_file_path: filePaths[0] ?? "",
        changed_paths: filePaths,
        command_line: commandLine ?? "",
      })

      if (res.degraded) {
        await reportDegradedOnce("PreToolUse", res.error)
        return
      }

      if (res.allow === false) {
        const reason = res.block_reason?.trim() || "Blocked by Agentic Assistant policy rule"
        await notifyWarnings("Blocked Tool Call", [reason])
        throw new Error(`[Agentic Assistant] ${reason}`)
      }

      const warnings = collectHookWarnings(res)
      if (warnings.length > 0) {
        state.pendingWarnings.push(...warnings)
        await notifyWarnings("Agentic Assistant Warning", warnings)
      }
    },

    "tool.execute.after": async (input, output) => {
      if (disabled) {
        return
      }
      const state = getOrCreateSession(input.sessionID)
      const filePaths = extractFilePaths(input.args, workspaceRoot)
      for (const path of filePaths) {
        state.touchedFiles.add(path)
      }

      const res = await dispatchHook("PostToolUse", {
        session_id: input.sessionID,
        pane_id: resolvePaneId(input.sessionID),
        workspace_root: workspaceRoot,
        tool_name: input.tool,
        active_file_path: filePaths[0] ?? "",
        changed_paths: filePaths,
        command_line: extractCommandLine(input.args) ?? "",
        tool_output_summary: trimSnippet(output.output, MAX_OUTPUT_SNIPPET),
      })

      if (res.degraded) {
        await reportDegradedOnce("PostToolUse", res.error)
        return
      }

      const warnings = collectHookWarnings(res)
      if (warnings.length > 0) {
        state.pendingWarnings.push(...warnings)
        await notifyWarnings("Agentic Assistant Post-Tool Notice", warnings)
      }
    },

    tool: {
      assistant: tool({
        description:
          "Unified Agentic Assistant (EA + TPM) action across memories, tasks, notes, rules, proposals, packages, doc watches, handoffs, pane activities, and status.",
        args: {
          resource: z.enum([
            "memory",
            "task",
            "note",
            "rule",
            "proposal",
            "package",
            "doc_watch",
            "handoff",
            "activity",
            "status",
          ]),
          verb: z.enum([
            "search",
            "list",
            "get",
            "create",
            "update",
            "delete",
            "claim",
            "complete",
            "handoff",
            "distill",
          ]),
          target_id: z.string().optional(),
          query: z.string().optional(),
          title: z.string().optional(),
          body: z.string().optional(),
          scope: z
            .enum(["global", "tenant", "team", "workspace", "user", "session"])
            .optional(),
          domain: z
            .enum([
              "general",
              "ea",
              "tpm",
              "architecture",
              "security",
              "documentation",
              "testing",
              "operations",
            ])
            .optional(),
          status: z.string().optional(),
          priority: z.enum(["low", "medium", "high", "critical"]).optional(),
          tags: z.array(z.string()).optional(),
          file_refs: z.array(z.string()).optional(),
          limit: z.number().int().min(1).max(100).optional(),
        },
        async execute(args, ctx) {
          if (disabled) {
            return "Agentic Assistant plugin is disabled (AA_DISABLE=1)."
          }
          const actionPayload = {
            api_version: "v1",
            context: {
              workspace_root: ctx.worktree || ctx.directory || workspaceRoot,
              session_id: ctx.sessionID,
              pane_id: resolvePaneId(ctx.sessionID),
              harness: "opencode",
            },
            ...args,
          }

          let result: UniversalActionResponse
          try {
            result = await postEdgeUds<UniversalActionResponse>(
              "/v1/action",
              actionPayload,
              ACTION_TIMEOUT_MS,
            )
          } catch (udsErr) {
            if (!isSocketUnavailableError(udsErr)) {
              throw new Error(
                `Agentic Assistant action failed: ${udsErr instanceof Error ? udsErr.message : String(udsErr)}`,
              )
            }
            try {
              result = await runAaCliFallback<UniversalActionResponse>(
                ["action", "--json"],
                actionPayload,
                ACTION_TIMEOUT_MS,
              )
            } catch (cliErr) {
              throw new Error(
                `Agentic Assistant unavailable over UDS (${resolveEdgeSocketPath()}) and CLI fallback: ${cliErr instanceof Error ? cliErr.message : String(cliErr)}`,
              )
            }
          }

          if (!result.ok) {
            throw new Error(`Agentic Assistant action rejected: ${result.summary || "unknown error"}`)
          }

          return JSON.stringify(result, null, 2)
        },
      }),
    },
  }
}

export default {
  id: "agentic-assistant",
  server,
} satisfies PluginModule
