import { tool, type Plugin, type PluginModule } from "@opencode-ai/plugin"
import { Buffer } from "node:buffer"
import { spawn } from "node:child_process"
import { createHash, randomBytes } from "node:crypto"
import { existsSync, readFileSync } from "node:fs"
import { homedir, tmpdir } from "node:os"
import { isAbsolute, join, resolve } from "node:path"
import process from "node:process"
import { clearTimeout, setTimeout } from "node:timers"
import tls from "node:tls"
import { URL } from "node:url"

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

const DEFAULT_EDGE_ENDPOINT = "wss://127.0.0.1:3848/v1/ws"
const SANDBOX_EDGE_CA_PATH = "/etc/agentic-assistant/edge-ca.pem"
const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
const MAX_WS_HEADER_BYTES = 64 * 1024
const TOKEN_REFRESH_LEEWAY_MS = 60_000
const TOKEN_CMD_TIMEOUT_MS = 1_500

let cachedEdgeToken: string | null = null
let cachedEdgeExpMs = 0
let inFlightEdgeToken: Promise<string> | null = null
let edgeTokenGeneration = 0
let edgeReqSeq = 0

/**
 * Resolves the `aia` CLI binary name/path, checking `AIA_BIN`, then `AA_BIN`, defaulting to `"aia"`.
 */
function resolveCliBin(): string {
  return process.env.AIA_BIN?.trim() || process.env.AA_BIN?.trim() || "aia"
}

/**
 * Resolves the authenticated `wss://` endpoint URL for `aia edge`, checking
 * `AA_EDGE_URL` and defaulting to `wss://127.0.0.1:3848/v1/ws`. Rejects non-`wss://`.
 */
export function resolveEdgeEndpoint(): string {
  const raw = process.env.AA_EDGE_URL?.trim() || DEFAULT_EDGE_ENDPOINT
  let parsed: URL
  try {
    parsed = new URL(raw)
  } catch (err) {
    throw new EdgeTransportError("INVALID_URL", `Invalid AA_EDGE_URL '${raw}': ${String(err)}`)
  }
  if (parsed.protocol !== "wss:") {
    throw new EdgeTransportError(
      "INVALID_URL",
      `aia edge requires wss:// TLS WebSocket URL; got '${parsed.protocol}'`,
    )
  }
  if (!parsed.pathname || parsed.pathname === "/") {
    parsed.pathname = "/v1/ws"
  }
  return parsed.toString()
}

/**
 * Resolves the trusted local CA PEM path for `aia edge`, checking `AA_EDGE_TLS_CA`,
 * `$XDG_STATE_HOME/agentic-assistant/tls/edge-ca.pem`, `~/.local/state/agentic-assistant/tls/edge-ca.pem`,
 * and `/etc/agentic-assistant/edge-ca.pem`.
 */
export function resolveEdgeCaPath(): string {
  const explicit = process.env.AA_EDGE_TLS_CA?.trim()
  if (explicit) {
    return explicit
  }
  const stateHome = process.env.XDG_STATE_HOME?.trim() || join(homedir(), ".local", "state")
  const userCa = join(stateHome, "agentic-assistant", "tls", "edge-ca.pem")
  if (existsSync(userCa)) {
    return userCa
  }
  if (existsSync(SANDBOX_EDGE_CA_PATH)) {
    return SANDBOX_EDGE_CA_PATH
  }
  return userCa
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

function isEdgeUnavailableError(err: unknown): boolean {
  if (err instanceof EdgeTransportError) {
    return (
      err.code === "ENOENT" ||
      err.code === "ECONNREFUSED" ||
      err.code === "ECONNRESET" ||
      err.code === "ETIMEDOUT" ||
      err.code === "EHOSTUNREACH" ||
      err.code === "ENETUNREACH" ||
      err.code === "TIMEOUT" ||
      err.code === "ECONNABORTED" ||
      err.code === "EPIPE"
    )
  }
  return false
}

function isIpLiteral(host: string): boolean {
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(host)) {
    return true
  }
  return host.includes(":")
}

function decodeJwtExpMs(jwt: string): number {
  const parts = jwt.split(".")
  const payloadB64Url = parts[1]
  if (!payloadB64Url) {
    return 0
  }
  try {
    const padLen = (4 - (payloadB64Url.length % 4)) % 4
    const b64 = payloadB64Url.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat(padLen)
    const decoded = Buffer.from(b64, "base64").toString("utf8")
    const parsed = JSON.parse(decoded) as { exp?: unknown }
    return typeof parsed.exp === "number" && Number.isFinite(parsed.exp) ? parsed.exp * 1000 : 0
  } catch {
    return 0
  }
}

async function fetchEdgeTokenViaCli(): Promise<string> {
  const cliBin = resolveCliBin()
  return new Promise<string>((resolvePromise, rejectPromise) => {
    let settled = false
    const finish = (fn: () => void) => {
      if (!settled) {
        settled = true
        clearTimeout(timer)
        fn()
      }
    }

    const child = spawn(cliBin, ["auth", "edge-token", "--raw"], {
      stdio: ["ignore", "pipe", "pipe"],
      env: process.env,
    })

    const stdoutChunks: Buffer[] = []
    const stderrChunks: Buffer[] = []
    child.stdout.on("data", (chunk: Buffer) => stdoutChunks.push(chunk))
    child.stderr.on("data", (chunk: Buffer) => stderrChunks.push(chunk))

    const timer = setTimeout(() => {
      child.kill("SIGKILL")
      finish(() =>
        rejectPromise(new EdgeTransportError("NO_EDGE_TOKEN", "aia auth edge-token timed out")),
      )
    }, TOKEN_CMD_TIMEOUT_MS)

    child.on("error", err => {
      const code = (err as { code?: string }).code ?? "SPAWN_ERROR"
      finish(() => rejectPromise(new EdgeTransportError(code, err.message)))
    })

    child.on("close", code => {
      const stdout = Buffer.concat(stdoutChunks).toString("utf8").trim()
      const stderr = Buffer.concat(stderrChunks).toString("utf8").trim()
      if (code === 0 && stdout.length > 0) {
        finish(() => resolvePromise(stdout))
        return
      }
      finish(() =>
        rejectPromise(
          new EdgeTransportError(
            "NO_EDGE_TOKEN",
            `aia auth edge-token exited ${String(code)}: ${trimSnippet(stderr || "no active token", 160)}`,
          ),
        ),
      )
    })
  })
}

async function resolveEdgeBearerToken(forceRefresh = false): Promise<{ token: string; fromEnv: boolean }> {
  const envJwt = process.env.AA_EDGE_JWT?.trim()
  if (envJwt) {
    return { token: envJwt, fromEnv: true }
  }

  if (
    !forceRefresh &&
    cachedEdgeToken &&
    (cachedEdgeExpMs === 0 || Date.now() < cachedEdgeExpMs - TOKEN_REFRESH_LEEWAY_MS)
  ) {
    return { token: cachedEdgeToken, fromEnv: false }
  }

  const pending =
    forceRefresh || !inFlightEdgeToken
      ? (() => {
          const gen = ++edgeTokenGeneration
          let fetchPromise: Promise<string>
          fetchPromise = fetchEdgeTokenViaCli()
            .then(tok => {
              if (gen === edgeTokenGeneration) {
                cachedEdgeToken = tok
                cachedEdgeExpMs = decodeJwtExpMs(tok)
              }
              return tok
            })
            .finally(() => {
              if (inFlightEdgeToken === fetchPromise) {
                inFlightEdgeToken = null
              }
            })
          inFlightEdgeToken = fetchPromise
          return fetchPromise
        })()
      : inFlightEdgeToken

  const token = await pending
  return { token, fromEnv: false }
}

function encodeClientWsFrame(opcode: number, payload: Buffer): Buffer {
  const len = payload.byteLength
  const mask = randomBytes(4)
  let headerLen = 2
  if (len >= 126 && len <= 65535) {
    headerLen = 4
  } else if (len > 65535) {
    headerLen = 10
  }

  const frame = Buffer.allocUnsafe(headerLen + 4 + len)
  frame[0] = 0x80 | (opcode & 0x0f)
  if (len < 126) {
    frame[1] = 0x80 | len
  } else if (len <= 65535) {
    frame[1] = 0x80 | 126
    frame.writeUInt16BE(len, 2)
  } else {
    frame[1] = 0x80 | 127
    frame.writeUInt32BE(0, 2)
    frame.writeUInt32BE(len, 6)
  }

  frame[headerLen] = mask[0] ?? 0
  frame[headerLen + 1] = mask[1] ?? 0
  frame[headerLen + 2] = mask[2] ?? 0
  frame[headerLen + 3] = mask[3] ?? 0

  const payloadOffset = headerLen + 4
  for (let i = 0; i < len; i += 1) {
    frame[payloadOffset + i] = (payload[i] ?? 0) ^ (mask[i % 4] ?? 0)
  }
  return frame
}

function findHeaderEnd(buf: Buffer): number {
  for (let i = 0; i + 3 < buf.length; i += 1) {
    if (buf[i] === 13 && buf[i + 1] === 10 && buf[i + 2] === 13 && buf[i + 3] === 10) {
      return i
    }
  }
  return -1
}

function routePathToWsRoute(routeOrPath: string): string {
  switch (routeOrPath) {
    case "/v1/health":
      return "health"
    case "/v1/modes":
      return "modes.get"
    case "/v1/hook":
      return "hook"
    case "/v1/action":
      return "action"
    case "/v1/handoffs":
      return "handoffs"
    case "/v1/evaluate":
      return "evaluate"
    case "/v1/mem0":
      return "mem0"
    default:
      return routeOrPath.startsWith("/v1/") ? routeOrPath.slice(4) : routeOrPath
  }
}

async function probeEdgeReachableWithoutAuth(timeoutMs: number): Promise<void> {
  const endpoint = resolveEdgeEndpoint()
  const parsed = new URL(endpoint)
  const rawHost = parsed.hostname
  const host = rawHost.startsWith("[") && rawHost.endsWith("]") ? rawHost.slice(1, -1) : rawHost
  const port = parsed.port ? Number(parsed.port) : 443
  const explicitCa = process.env.AA_EDGE_TLS_CA?.trim()
  const caPath = resolveEdgeCaPath()
  if (explicitCa && !existsSync(caPath)) {
    throw new EdgeTransportError("CA_MISSING", `Configured AA_EDGE_TLS_CA does not exist: ${caPath}`)
  }
  const ca = existsSync(caPath) ? readFileSync(caPath) : undefined
  const connectOpts: {
    host: string
    port: number
    ca?: Buffer
    servername?: string
    minVersion: string
    rejectUnauthorized: boolean
  } = {
    host,
    port,
    minVersion: "TLSv1.2",
    rejectUnauthorized: true,
  }
  if (ca !== undefined) {
    connectOpts.ca = ca
  }
  if (!isIpLiteral(host)) {
    connectOpts.servername = host
  }

  return new Promise<void>((_, rejectPromise) => {
    let settled = false
    const socket = tls.connect(connectOpts)
    const finish = (err: Error) => {
      if (!settled) {
        settled = true
        socket.removeAllListeners()
        socket.destroy()
        rejectPromise(err)
      }
    }
    socket.setTimeout(Math.min(timeoutMs, 800), () => {
      finish(new EdgeTransportError("TIMEOUT", `aia edge ${endpoint} probe timed out`))
    })
    socket.on("error", err => {
      const code = (err as { code?: string }).code ?? "TLS_ERROR"
      finish(new EdgeTransportError(code, err.message))
    })
    socket.on("secureConnect", () => {
      finish(
        new EdgeTransportError(
          "HTTP_401",
          `no active edge JWT found; ${endpoint} requires Bearer JWT authentication`,
        ),
      )
    })
  })
}

async function requestEdgeWsOnce<T>(
  route: string,
  body: unknown,
  token: string,
  timeoutMs: number,
): Promise<T> {
  const endpoint = resolveEdgeEndpoint()
  const parsed = new URL(endpoint)
  const rawHost = parsed.hostname
  const host = rawHost.startsWith("[") && rawHost.endsWith("]") ? rawHost.slice(1, -1) : rawHost
  const port = parsed.port ? Number(parsed.port) : 443
  const path = `${parsed.pathname || "/v1/ws"}${parsed.search || ""}`

  const explicitCa = process.env.AA_EDGE_TLS_CA?.trim()
  const caPath = resolveEdgeCaPath()
  if (explicitCa && !existsSync(caPath)) {
    throw new EdgeTransportError("CA_MISSING", `Configured AA_EDGE_TLS_CA does not exist: ${caPath}`)
  }
  const ca = existsSync(caPath) ? readFileSync(caPath) : undefined

  const reqId = `oc-${++edgeReqSeq}-${Date.now()}`
  const wsKey = randomBytes(16).toString("base64")
  const expectedAccept = createHash("sha1").update(`${wsKey}${WS_GUID}`).digest("base64")
  const hostHeader = host.includes(":") ? `[${host}]:${port}` : `${host}:${port}`

  const connectOpts: {
    host: string
    port: number
    ca?: Buffer
    servername?: string
    minVersion: string
    rejectUnauthorized: boolean
  } = {
    host,
    port,
    minVersion: "TLSv1.2",
    rejectUnauthorized: true,
  }
  if (ca !== undefined) {
    connectOpts.ca = ca
  }
  if (!isIpLiteral(host)) {
    connectOpts.servername = host
  }

  return new Promise<T>((resolvePromise, rejectPromise) => {
    let settled = false
    let upgraded = false
    let recvBuf = Buffer.alloc(0)
    const fragmentedChunks: Buffer[] = []
    const socket = tls.connect(connectOpts)

    const finish = (fn: () => void) => {
      if (!settled) {
        settled = true
        socket.removeAllListeners()
        socket.destroy()
        fn()
      }
    }

    socket.setTimeout(timeoutMs, () => {
      finish(() =>
        rejectPromise(new EdgeTransportError("TIMEOUT", `aia edge ${route} timed out after ${timeoutMs}ms`)),
      )
    })

    socket.on("error", err => {
      const code = (err as { code?: string }).code ?? "SOCKET_ERROR"
      finish(() => rejectPromise(new EdgeTransportError(code, err.message)))
    })

    socket.on("close", () => {
      if (!settled) {
        finish(() =>
          rejectPromise(new EdgeTransportError("ECONNRESET", `aia edge ${route} closed before response`)),
        )
      }
    })

    socket.on("secureConnect", () => {
      if (!socket.authorized) {
        const authErr = socket.authorizationError as (Error & { code?: string }) | undefined
        const code = authErr?.code ?? "TLS_VERIFY_FAILED"
        finish(() =>
          rejectPromise(
            new EdgeTransportError(
              code,
              authErr?.message ?? `TLS certificate verification failed for ${endpoint}`,
            ),
          ),
        )
        return
      }
      const upgradeReq =
        `GET ${path} HTTP/1.1\r\n` +
        `Host: ${hostHeader}\r\n` +
        `Upgrade: websocket\r\n` +
        `Connection: Upgrade\r\n` +
        `Sec-WebSocket-Key: ${wsKey}\r\n` +
        `Sec-WebSocket-Version: 13\r\n` +
        `Authorization: Bearer ${token}\r\n\r\n`
      socket.write(upgradeReq)
    })

    const processFrames = () => {
      while (!settled) {
        if (recvBuf.length < 2) {
          return
        }
        const b0 = recvBuf[0] ?? 0
        const b1 = recvBuf[1] ?? 0
        const fin = (b0 & 0x80) !== 0
        const opcode = b0 & 0x0f
        const masked = (b1 & 0x80) !== 0
        let payloadLen = b1 & 0x7f
        let offset = 2

        if (payloadLen === 126) {
          if (recvBuf.length < offset + 2) return
          payloadLen = recvBuf.readUInt16BE(offset)
          offset += 2
        } else if (payloadLen === 127) {
          if (recvBuf.length < offset + 8) return
          const hi =
            ((recvBuf[offset] ?? 0) << 24) |
            ((recvBuf[offset + 1] ?? 0) << 16) |
            ((recvBuf[offset + 2] ?? 0) << 8) |
            (recvBuf[offset + 3] ?? 0)
          const lo =
            (((recvBuf[offset + 4] ?? 0) << 24) >>> 0) +
            (((recvBuf[offset + 5] ?? 0) << 16) |
              ((recvBuf[offset + 6] ?? 0) << 8) |
              (recvBuf[offset + 7] ?? 0))
          if (hi !== 0 || lo > 16 * 1024 * 1024) {
            finish(() =>
              rejectPromise(new EdgeTransportError("FRAME_TOO_LARGE", `aia edge ${route} frame exceeded size limit`)),
            )
            return
          }
          payloadLen = lo
          offset += 8
        }

        let maskKey: Buffer | null = null
        if (masked) {
          if (recvBuf.length < offset + 4) return
          maskKey = recvBuf.subarray(offset, offset + 4)
          offset += 4
        }

        if (recvBuf.length < offset + payloadLen) {
          return
        }

        const rawPayload = recvBuf.subarray(offset, offset + payloadLen)
        recvBuf = recvBuf.subarray(offset + payloadLen)

        let payload = rawPayload
        if (maskKey) {
          payload = Buffer.allocUnsafe(payloadLen)
          for (let i = 0; i < payloadLen; i += 1) {
            payload[i] = (rawPayload[i] ?? 0) ^ (maskKey[i % 4] ?? 0)
          }
        }

        if (opcode === 0x9) {
          socket.write(encodeClientWsFrame(0xA, payload))
          continue
        }
        if (opcode === 0xA) {
          continue
        }
        if (opcode === 0x8) {
          const closeCode = payload.length >= 2 ? payload.readUInt16BE(0) : 1000
          const closeReason = payload.length > 2 ? payload.subarray(2).toString("utf8") : ""
          const errCode = closeCode === 4401 || closeCode === 4403 ? `HTTP_${closeCode === 4401 ? 401 : 403}` : `WS_${closeCode}`
          finish(() =>
            rejectPromise(
              new EdgeTransportError(
                errCode,
                `aia edge closed (${closeCode}): ${trimSnippet(closeReason || "closed", 160)}`,
              ),
            ),
          )
          return
        }

        if (opcode === 0x1 || opcode === 0x0) {
          fragmentedChunks.push(payload)
          if (!fin) {
            continue
          }
          const fullText = Buffer.concat(fragmentedChunks.splice(0)).toString("utf8")
          let parsedMsg: { id?: string; status?: number; data?: unknown; error?: string }
          try {
            parsedMsg = JSON.parse(fullText) as {
              id?: string
              status?: number
              data?: unknown
              error?: string
            }
          } catch (err) {
            finish(() =>
              rejectPromise(new EdgeTransportError("INVALID_JSON", `Invalid JSON from aia edge ${route}: ${String(err)}`)),
            )
            return
          }
          if (parsedMsg.id && parsedMsg.id !== reqId) {
            continue
          }
          const status = parsedMsg.status ?? 0
          const closeCodeBuf = Buffer.allocUnsafe(2)
          closeCodeBuf.writeUInt16BE(1000, 0)
          socket.write(encodeClientWsFrame(0x8, closeCodeBuf))
          if (status >= 200 && status < 300) {
            finish(() => resolvePromise((parsedMsg.data ?? {}) as T))
          } else {
            const errMsg = parsedMsg.error ?? JSON.stringify(parsedMsg.data ?? {})
            finish(() =>
              rejectPromise(
                new EdgeTransportError(
                  `HTTP_${status}`,
                  `aia edge ${route} failed with HTTP ${status}: ${trimSnippet(errMsg, 160)}`,
                ),
              ),
            )
          }
          return
        }
      }
    }

    socket.on("data", chunk => {
      if (settled) return
      recvBuf = Buffer.concat([recvBuf, chunk])
      if (!upgraded) {
        const hdrEnd = findHeaderEnd(recvBuf)
        if (hdrEnd === -1) {
          if (recvBuf.length > MAX_WS_HEADER_BYTES) {
            finish(() =>
              rejectPromise(new EdgeTransportError("HEADER_TOO_LARGE", "aia edge upgrade header too large")),
            )
          }
          return
        }
        const headerText = recvBuf.subarray(0, hdrEnd).toString("utf8")
        recvBuf = recvBuf.subarray(hdrEnd + 4)
        const lines = headerText.split("\r\n")
        const statusLine = lines[0] ?? ""
        const statusMatch = /^HTTP\/\d+\.\d+\s+(\d{3})/.exec(statusLine)
        const statusCode = statusMatch?.[1] ? Number(statusMatch[1]) : 0
        if (statusCode !== 101) {
          finish(() =>
            rejectPromise(
              new EdgeTransportError(
                `HTTP_${statusCode}`,
                `aia edge ${route} upgrade failed (${statusCode}): ${trimSnippet(statusLine, 160)}`,
              ),
            ),
          )
          return
        }
        let acceptHeader = ""
        for (let i = 1; i < lines.length; i += 1) {
          const line = lines[i] ?? ""
          const colon = line.indexOf(":")
          if (colon > 0 && line.slice(0, colon).trim().toLowerCase() === "sec-websocket-accept") {
            acceptHeader = line.slice(colon + 1).trim()
          }
        }
        if (acceptHeader !== expectedAccept) {
          finish(() =>
            rejectPromise(new EdgeTransportError("INVALID_WS_ACCEPT", "aia edge invalid Sec-WebSocket-Accept")),
          )
          return
        }
        upgraded = true
        const framePayload = Buffer.from(
          JSON.stringify({ id: reqId, route, payload: body ?? {} }),
          "utf8",
        )
        socket.write(encodeClientWsFrame(0x1, framePayload))
      }
      processFrames()
    })
  })
}

/**
 * Sends a JSON request over `aia edge`'s authenticated `wss://` TLS WebSocket
 * with zero child-process spawns on the hot path.
 */
export async function requestEdgeWs<T>(
  routeOrPath: string,
  body: unknown,
  timeoutMs = DEFAULT_TIMEOUT_MS,
): Promise<T> {
  const route = routePathToWsRoute(routeOrPath)
  let tokenMeta: { token: string; fromEnv: boolean }
  try {
    tokenMeta = await resolveEdgeBearerToken(false)
  } catch (err) {
    if (err instanceof EdgeTransportError && (err.code === "NO_EDGE_TOKEN" || err.code === "ENOENT")) {
      await probeEdgeReachableWithoutAuth(timeoutMs)
    }
    throw err
  }

  try {
    return await requestEdgeWsOnce<T>(route, body, tokenMeta.token, timeoutMs)
  } catch (err) {
    if (err instanceof EdgeTransportError && err.code === "HTTP_401" && !tokenMeta.fromEnv) {
      cachedEdgeToken = null
      cachedEdgeExpMs = 0
      const refreshed = await resolveEdgeBearerToken(true)
      return requestEdgeWsOnce<T>(route, body, refreshed.token, timeoutMs)
    }
    throw err
  }
}

async function runAaCliFallback<T>(
  args: string[],
  stdinPayload: unknown,
  timeoutMs: number,
): Promise<T> {
  if (Date.now() < cliUnavailableUntil) {
    throw new EdgeTransportError("CLI_COOLDOWN", "aia binary unavailable (cooldown active)")
  }

  const cliBin = resolveCliBin()
  return new Promise<T>((resolvePromise, rejectPromise) => {
    const child = spawn(cliBin, args, {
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
        rejectPromise(new EdgeTransportError("CLI_TIMEOUT", `aia ${args.join(" ")} timed out`))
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
            `aia ${args.join(" ")} exited ${String(code)}: ${trimSnippet(stderr || stdout, 160)}`,
          ),
        )
        return
      }
      try {
        resolvePromise(JSON.parse(stdout.trim() || "{}") as T)
      } catch (err) {
        rejectPromise(
          new EdgeTransportError("CLI_INVALID_JSON", `Invalid JSON from aia CLI: ${String(err)}`),
        )
      }
    })

    child.stdin.write(JSON.stringify(stdinPayload))
    child.stdin.end()
  })
}

/**
 * Dispatches an OpenCode lifecycle hook to `aia edge` over authenticated `wss://`
 * (`AA_EDGE_URL`), falling back to `aia hook opencode <Event>` only if the edge transport is unreachable.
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
    return await requestEdgeWs<HookResponse>("hook", envelope, timeoutMs)
  } catch (wsErr) {
    if (!isEdgeUnavailableError(wsErr)) {
      return {
        allow: true,
        degraded: true,
        error: wsErr instanceof Error ? wsErr.message : String(wsErr),
      }
    }
    try {
      return await runAaCliFallback<HookResponse>(["hook", "opencode", event], envelope, timeoutMs)
    } catch (cliErr) {
      return {
        allow: true,
        degraded: true,
        error: `edge WSS (${wsErr instanceof Error ? wsErr.message : String(wsErr)}); fallback (${cliErr instanceof Error ? cliErr.message : String(cliErr)})`,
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
            result = await requestEdgeWs<UniversalActionResponse>(
              "action",
              actionPayload,
              ACTION_TIMEOUT_MS,
            )
          } catch (wsErr) {
            if (!isEdgeUnavailableError(wsErr)) {
              throw new Error(
                `Agentic Assistant action failed: ${wsErr instanceof Error ? wsErr.message : String(wsErr)}`,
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
                `Agentic Assistant unavailable over WSS (${resolveEdgeEndpoint()}) and CLI fallback: ${cliErr instanceof Error ? cliErr.message : String(cliErr)}`,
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
