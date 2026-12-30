import type { JsonValue, OrcaWorkerApi } from 'orca/worker'
import { Buffer } from 'node:buffer'
import { spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { existsSync, readFileSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { basename, dirname, isAbsolute, join, resolve } from 'node:path'
import process from 'node:process'
import { clearInterval, clearTimeout, setInterval, setTimeout } from 'node:timers'
import tls from 'node:tls'
import { URL } from 'node:url'

const DEFAULT_URL = 'http://127.0.0.1:3847'
const STATUS_BAR_ITEM_ID = 'agentic-assistant-status'
const HEALTH_TIMEOUT_MS = 1_500
const SNAPSHOT_TIMEOUT_MS = 2_500
const MUTATION_TIMEOUT_MS = 8_000
const EDGE_TIMEOUT_MS = 1_200
const STATUS_POLL_MS = 5_000
const DEFAULT_DONE_RETENTION_SECS = 300

export type ServerHealth = {
  running: boolean
  ea_enabled: boolean
  tpm_enabled: boolean
  error: string | null
}

export type ServiceStartResult = {
  started: boolean
  running: boolean
  edgeRunning: boolean
  ea_enabled: boolean
  tpm_enabled: boolean
  method: string
  message: string
}

export type BoardItem = {
  id: string
  name: string
  workspace_path?: string
  repo?: string | null
  gh_org?: string | null
  gh_project_number?: number | null
  created_at?: string
  updated_at?: string
}

export type TaskItem = {
  id: string
  board_id: string
  title: string
  description?: string
  plan?: string
  status: string
  status_code?: number
  priority?: string
  priority_code?: number
  assigned_to?: string | null
  branch?: string | null
  touched_paths?: string[]
  linked_files?: string[]
  gh_item_id?: string | null
  gh_issue_number?: number | null
  created_at?: string
  updated_at?: string
  done_at?: string | null
  expires_in_secs?: number | null
}

export type TaskNoteItem = {
  id: string
  task_id: string
  author: string
  kind: string
  content: string
  created_at?: string
}

export type HandoffItem = {
  id: string
  from_harness?: string
  to_harness?: string
  from_pane_id?: string
  to_pane_id?: string | null
  status?: string
  status_code?: number
  claimed_by?: string | null
  title: string
  summary: string
  open_files?: string[]
  next_steps?: string[]
  blocker_notes?: string[]
  task_ids?: string[]
  memory_ids?: string[]
  created_at?: string
  expires_at?: string | null
}

export type ActivityItem = {
  id: string
  pane_id: string
  session_id?: string
  harness?: string
  harness_kind?: number | string
  activity_kind?: string
  summary: string
  active_file_path?: string | null
  tool_name?: string | null
  git_branch?: string | null
  touched_paths?: string[]
  workspace_id?: string | null
  occurred_at?: string
  occurred_at_unix_ms?: number
}

export type GitRepoIdentity = {
  canonicalRepoRoot: string | null
  worktreePath: string | null
  repoSlug: string | null
  repoName: string | null
}

export type NormalizedOrcaWorkspace = {
  id: string | null
  projectId: string | null
  path: string | null
  repoPath: string | null
  projectPath: string | null
  repoName: string | null
  projectName: string | null
  branch: string | null
  displayName: string | null
  terminalIds: string[]
}

export type NormalizedOrcaProject = {
  id: string | null
  name: string | null
  path: string | null
  repo: string | null
}

export type WorkspaceContext = {
  workspaceId: string | null
  projectId: string | null
  workspacePath: string | null
  projectPath: string | null
  canonicalRepoRoot: string | null
  repoSlug: string | null
  repoName: string | null
  projectName: string | null
  branch: string | null
  displayName: string | null
  workspaceKey: string | null
  terminalIds: string[]
}

export type BoardMatchContext = {
  displayName?: string | null
  workspacePath?: string | null
  projectPath?: string | null
  canonicalRepoRoot?: string | null
  repoSlug?: string | null
  repoName?: string | null
  projectName?: string | null
  branch?: string | null
}

export type BoardMatchResult = {
  boardId: string | null
  matched: boolean
}

export type PanelSnapshot = {
  url: string
  running: boolean
  edgeRunning: boolean
  ea_enabled: boolean
  tpm_enabled: boolean
  error: string | null
  branch: string | null
  displayName: string | null
  workspacePath?: string | null
  repoName?: string | null
  repoSlug?: string | null
  workspaceKey?: string | null
  boardPinned?: boolean
  autoMatchedBoardId?: string | null
  seq?: number
  done_retention_secs: number
  boards: BoardItem[]
  activeBoardId: string | null
  tasks: TaskItem[]
  handoffs: HandoffItem[]
  activities: ActivityItem[]
  fetchedAtMs: number
}

type EdgeHookResponse = {
  allow?: boolean
  block_reason?: string
  injected_context?: string
  warnings?: string[]
}

const HOST_LIST_CACHE_TTL_MS = 2_000
const GENERIC_BRANCH_NAMES = new Set(['main', 'master', 'develop', 'dev', 'trunk', 'head'])

let statusPollTimer: ReturnType<typeof setInterval> | null = null
let lastHookErrorLogAt = 0
let workerActive = false
let manualBoardId: string | null = null
let manualBoardWorkspaceKey: string | null = null
let lastAutoBoardId: string | null = null
let lastWorkspaceKey: string | null = null
let lastResolvedWorkspaceCtx: WorkspaceContext | null = null
let lastHookWorkspaceId: string | null = null
let lastHookTerminalId: string | null = null
let snapshotSeq = 0
let cachedHostLists: {
  fetchedAtMs: number
  workspaces: NormalizedOrcaWorkspace[]
  projects: NormalizedOrcaProject[]
} | null = null
let workspaceEventDisposable: { dispose(): void } | null = null
let backgroundRefreshInFlight: Promise<void> | null = null
let backgroundRefreshQueued = false
const inFlightControllers = new Set<AbortController>()

function resolveBaseUrl(settingsUrl?: unknown): string {
  if (typeof settingsUrl === 'string' && settingsUrl.trim().length > 0) {
    return settingsUrl.trim().replace(/\/+$/, '')
  }
  const envUrl =
    process.env.AGENTIC_ASSISTANT_URL?.trim() ||
    process.env.AA_HTTP_URL?.trim() ||
    process.env.AGENTIC_KANBAN_URL?.trim()
  if (envUrl && envUrl.length > 0) {
    return envUrl.replace(/\/+$/, '')
  }
  return DEFAULT_URL
}

const DEFAULT_EDGE_ENDPOINT = 'wss://127.0.0.1:3848/v1/ws'
const SANDBOX_EDGE_CA_PATH = '/etc/agentic-assistant/edge-ca.pem'
const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
const MAX_WS_HEADER_BYTES = 64 * 1024
const TOKEN_REFRESH_LEEWAY_MS = 60_000
const TOKEN_CMD_TIMEOUT_MS = 1_500

let cachedEdgeToken: string | null = null
let cachedEdgeExpMs = 0
let inFlightEdgeToken: Promise<string> | null = null
let edgeTokenGeneration = 0
let edgeReqSeq = 0

/**
 * Auth/security error returned by `aia edge` (`401`/`403` HTTP or `4401`/`4403` WS).
 */
export class EdgeAuthError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.name = 'EdgeAuthError'
    this.status = status
  }
}

/**
 * Resolves the `aia` CLI binary name/path, checking `AIA_BIN`, then `AA_BIN`, defaulting to `'aia'`.
 */
function resolveCliBin(): string {
  return process.env.AIA_BIN?.trim() || process.env.AA_BIN?.trim() || 'aia'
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
    throw new Error(`Invalid AA_EDGE_URL '${raw}': ${String(err)}`)
  }
  if (parsed.protocol !== 'wss:') {
    throw new Error(`aia edge requires wss:// TLS WebSocket URL; got '${parsed.protocol}'`)
  }
  if (!parsed.pathname || parsed.pathname === '/') {
    parsed.pathname = '/v1/ws'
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
  const stateHome = process.env.XDG_STATE_HOME?.trim() || join(homedir(), '.local', 'state')
  const userCa = join(stateHome, 'agentic-assistant', 'tls', 'edge-ca.pem')
  if (existsSync(userCa)) {
    return userCa
  }
  if (existsSync(SANDBOX_EDGE_CA_PATH)) {
    return SANDBOX_EDGE_CA_PATH
  }
  return userCa
}

function isIpLiteral(host: string): boolean {
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(host)) {
    return true
  }
  return host.includes(':')
}

function decodeJwtExpMs(jwt: string): number {
  const parts = jwt.split('.')
  const payloadB64Url = parts[1]
  if (!payloadB64Url) {
    return 0
  }
  try {
    const padLen = (4 - (payloadB64Url.length % 4)) % 4
    const b64 = payloadB64Url.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat(padLen)
    const decoded = Buffer.from(b64, 'base64').toString('utf8')
    const parsed = JSON.parse(decoded) as { exp?: unknown }
    return typeof parsed.exp === 'number' && Number.isFinite(parsed.exp) ? parsed.exp * 1000 : 0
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

    const child = spawn(cliBin, ['auth', 'edge-token', '--raw'], {
      detached: false,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: process.env,
    })

    const stdoutChunks: Buffer[] = []
    const stderrChunks: Buffer[] = []
    child.stdout?.on('data', chunk => stdoutChunks.push(chunk))
    child.stderr?.on('data', chunk => stderrChunks.push(chunk))

    const timer = setTimeout(() => {
      child.kill('SIGTERM')
      finish(() => rejectPromise(new Error('aia auth edge-token timed out')))
    }, TOKEN_CMD_TIMEOUT_MS)

    child.on('error', err => {
      finish(() => rejectPromise(new Error(`aia auth edge-token spawn failed: ${err.message}`)))
    })

    child.on('close', code => {
      const stdout = Buffer.concat(stdoutChunks).toString('utf8').trim()
      const stderr = Buffer.concat(stderrChunks).toString('utf8').trim()
      if (code === 0 && stdout.length > 0) {
        finish(() => resolvePromise(stdout))
        return
      }
      finish(() =>
        rejectPromise(
          new Error(`aia auth edge-token exited ${String(code)}: ${stderr || 'no active token'}`),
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

async function requestEdgeWsOnce<T>(
  route: string,
  body: unknown,
  token: string,
  timeoutMs: number,
): Promise<T> {
  const endpoint = resolveEdgeEndpoint()
  const parsed = new URL(endpoint)
  const rawHost = parsed.hostname
  const host = rawHost.startsWith('[') && rawHost.endsWith(']') ? rawHost.slice(1, -1) : rawHost
  const port = parsed.port ? Number(parsed.port) : 443
  const path = `${parsed.pathname || '/v1/ws'}${parsed.search || ''}`

  const explicitCa = process.env.AA_EDGE_TLS_CA?.trim()
  const caPath = resolveEdgeCaPath()
  if (explicitCa && !existsSync(caPath)) {
    throw new Error(`Configured AA_EDGE_TLS_CA does not exist: ${caPath}`)
  }
  const ca = existsSync(caPath) ? readFileSync(caPath) : undefined

  const reqId = `orca-${++edgeReqSeq}-${Date.now()}`
  const wsKey = randomBytes(16).toString('base64')
  const expectedAccept = createHash('sha1').update(`${wsKey}${WS_GUID}`).digest('base64')
  const hostHeader = host.includes(':') ? `[${host}]:${port}` : `${host}:${port}`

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
    minVersion: 'TLSv1.2',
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
      finish(() => rejectPromise(new Error(`aia edge ${route} timed out after ${timeoutMs}ms`)))
    })

    socket.on('error', err => finish(() => rejectPromise(err)))

    socket.on('close', () => {
      if (!settled) {
        finish(() => rejectPromise(new Error(`aia edge ${route} closed before response`)))
      }
    })

    socket.on('secureConnect', () => {
      if (!socket.authorized) {
        finish(() =>
          rejectPromise(
            socket.authorizationError || new Error(`TLS certificate verification failed for ${endpoint}`),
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
            finish(() => rejectPromise(new Error(`aia edge ${route} frame exceeded size limit`)))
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
          const closeReason = payload.length > 2 ? payload.subarray(2).toString('utf8') : ''
          if (closeCode === 4401 || closeCode === 4403) {
            finish(() =>
              rejectPromise(
                new EdgeAuthError(
                  closeCode === 4401 ? 401 : 403,
                  `aia edge closed (${closeCode}): ${closeReason || 'unauthorized'}`,
                ),
              ),
            )
          } else {
            finish(() =>
              rejectPromise(
                new Error(`aia edge closed (${closeCode}): ${closeReason || 'unexpected close'}`),
              ),
            )
          }
          return
        }

        if (opcode === 0x1 || opcode === 0x0) {
          fragmentedChunks.push(payload)
          if (!fin) {
            continue
          }
          const fullText = Buffer.concat(fragmentedChunks.splice(0)).toString('utf8')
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
              rejectPromise(new Error(`Invalid JSON from aia edge ${route}: ${String(err)}`)),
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
          } else if (status === 401 || status === 403) {
            const errMsg = parsedMsg.error ?? `HTTP ${status}`
            finish(() => rejectPromise(new EdgeAuthError(status, `aia edge ${route} ${errMsg}`)))
          } else {
            const errMsg = parsedMsg.error ?? JSON.stringify(parsedMsg.data ?? {})
            finish(() => rejectPromise(new Error(`aia edge ${route} status ${status}: ${errMsg}`)))
          }
          return
        }
      }
    }

    socket.on('data', chunk => {
      if (settled) return
      recvBuf = Buffer.concat([recvBuf, chunk])
      if (!upgraded) {
        const hdrEnd = findHeaderEnd(recvBuf)
        if (hdrEnd === -1) {
          if (recvBuf.length > MAX_WS_HEADER_BYTES) {
            finish(() => rejectPromise(new Error('aia edge WebSocket upgrade header too large')))
          }
          return
        }
        const headerText = recvBuf.subarray(0, hdrEnd).toString('utf8')
        recvBuf = recvBuf.subarray(hdrEnd + 4)
        const lines = headerText.split('\r\n')
        const statusLine = lines[0] ?? ''
        const statusMatch = /^HTTP\/\d+\.\d+\s+(\d{3})/.exec(statusLine)
        const statusCode = statusMatch?.[1] ? Number(statusMatch[1]) : 0
        if (statusCode !== 101) {
          if (statusCode === 401 || statusCode === 403) {
            finish(() =>
              rejectPromise(new EdgeAuthError(statusCode, `aia edge ${route} HTTP ${statusCode}`)),
            )
          } else {
            finish(() =>
              rejectPromise(new Error(`aia edge ${route} upgrade failed: ${statusLine}`)),
            )
          }
          return
        }
        let acceptHeader = ''
        for (let i = 1; i < lines.length; i += 1) {
          const line = lines[i] ?? ''
          const colon = line.indexOf(':')
          if (colon > 0 && line.slice(0, colon).trim().toLowerCase() === 'sec-websocket-accept') {
            acceptHeader = line.slice(colon + 1).trim()
          }
        }
        if (acceptHeader !== expectedAccept) {
          finish(() => rejectPromise(new Error('aia edge returned invalid Sec-WebSocket-Accept')))
          return
        }
        upgraded = true
        const framePayload = Buffer.from(
          JSON.stringify({ id: reqId, route, payload: body ?? {} }),
          'utf8',
        )
        socket.write(encodeClientWsFrame(0x1, framePayload))
      }
      processFrames()
    })
  })
}

/**
 * Sends a JSON request to `aia edge` over authenticated `wss://` TLS WebSocket.
 */
export async function requestEdgeWs<T>(
  route: string,
  body?: unknown,
  timeoutMs = EDGE_TIMEOUT_MS,
): Promise<T> {
  const { token, fromEnv } = await resolveEdgeBearerToken(false)
  try {
    return await requestEdgeWsOnce<T>(route, body, token, timeoutMs)
  } catch (err) {
    if (err instanceof EdgeAuthError && err.status === 401 && !fromEnv) {
      cachedEdgeToken = null
      cachedEdgeExpMs = 0
      const refreshed = await resolveEdgeBearerToken(true)
      return requestEdgeWsOnce<T>(route, body, refreshed.token, timeoutMs)
    }
    throw err
  }
}

type EdgeProbeResult = {
  running: boolean
  listening: boolean
  authError: string | null
}

async function probeEdgeStatus(): Promise<EdgeProbeResult> {
  try {
    const data = await requestEdgeWs<{ status?: unknown }>('health', undefined, 800)
    return {
      running: data?.status === 'ok',
      listening: true,
      authError: null,
    }
  } catch (err) {
    if (err instanceof EdgeAuthError) {
      return {
        running: false,
        listening: true,
        authError: err.message,
      }
    }
    return {
      running: false,
      listening: false,
      authError: null,
    }
  }
}

/**
 * Checks whether `aia edge` is actively serving its authenticated TLS WebSocket endpoint.
 */
export async function isEdgeRunning(): Promise<boolean> {
  return (await probeEdgeStatus()).running
}

async function requestServerJson<T>(
  url: string,
  options: {
    method?: 'GET' | 'POST' | 'PATCH' | 'DELETE'
    body?: unknown
    timeoutMs?: number
  } = {},
): Promise<T> {
  const method = options.method ?? 'GET'
  const timeoutMs = options.timeoutMs ?? SNAPSHOT_TIMEOUT_MS
  const controller = new AbortController()
  inFlightControllers.add(controller)
  const timer = setTimeout(() => controller.abort(), timeoutMs)
  try {
    const headers: Record<string, string> = {
      accept: 'application/json',
    }
    let serializedBody: string | undefined
    if (options.body !== undefined) {
      headers['content-type'] = 'application/json'
      serializedBody = JSON.stringify(options.body)
    }
    const res = await fetch(url, {
      method,
      headers,
      body: serializedBody,
      signal: controller.signal,
    })
    const rawText = await res.text().catch(() => '')
    if (!res.ok) {
      let detail = rawText
      try {
        const parsedErr = JSON.parse(rawText) as { error?: unknown; message?: unknown } | null
        if (typeof parsedErr?.error === 'string' && parsedErr.error.trim()) {
          detail = parsedErr.error
        } else if (typeof parsedErr?.message === 'string' && parsedErr.message.trim()) {
          detail = parsedErr.message
        }
      } catch {
        // Keep raw text when response body isn't JSON.
      }
      throw new Error(`${method} ${url} HTTP ${res.status}${detail ? `: ${detail}` : ''}`)
    }
    if (res.status === 204 || rawText.trim().length === 0) {
      return {} as T
    }
    return JSON.parse(rawText) as T
  } finally {
    clearTimeout(timer)
    inFlightControllers.delete(controller)
  }
}

/**
 * Queries `GET /api/v1/health` and returns explicit server liveness plus live EA/TPM toggles.
 */
export async function checkServerHealth(baseUrl: string): Promise<ServerHealth> {
  const controller = new AbortController()
  inFlightControllers.add(controller)
  const timer = setTimeout(() => controller.abort(), HEALTH_TIMEOUT_MS)
  try {
    const res = await fetch(`${baseUrl}/api/v1/health`, {
      method: 'GET',
      headers: { accept: 'application/json' },
      signal: controller.signal,
    })
    if (!res.ok) {
      return {
        running: false,
        ea_enabled: false,
        tpm_enabled: false,
        error: `Health endpoint returned HTTP ${res.status}`,
      }
    }
    const data = (await res.json()) as {
      status?: unknown
      ea_enabled?: unknown
      tpm_enabled?: unknown
    } | null
    if (!data || data.status !== 'ok') {
      return {
        running: false,
        ea_enabled: false,
        tpm_enabled: false,
        error: `Unexpected health status: ${String(data?.status ?? 'missing')}`,
      }
    }

    let eaEnabled = typeof data.ea_enabled === 'boolean' ? data.ea_enabled : true
    let tpmEnabled = typeof data.tpm_enabled === 'boolean' ? data.tpm_enabled : true

    if (typeof data.ea_enabled !== 'boolean' || typeof data.tpm_enabled !== 'boolean') {
      try {
        const statusRes = await fetch(`${baseUrl}/api/v1/status`, {
          method: 'GET',
          headers: { accept: 'application/json' },
          signal: controller.signal,
        })
        if (statusRes.ok) {
          const statusJson = (await statusRes.json()) as {
            ea_enabled?: unknown
            tpm_enabled?: unknown
          } | null
          if (typeof statusJson?.ea_enabled === 'boolean') {
            eaEnabled = statusJson.ea_enabled
          }
          if (typeof statusJson?.tpm_enabled === 'boolean') {
            tpmEnabled = statusJson.tpm_enabled
          }
        }
      } catch {
        // Keep health status ok if optional /api/v1/status isn't exposed separately.
      }
    }

    return {
      running: true,
      ea_enabled: eaEnabled,
      tpm_enabled: tpmEnabled,
      error: null,
    }
  } catch (err) {
    return {
      running: false,
      ea_enabled: false,
      tpm_enabled: false,
      error: err instanceof Error ? err.message : String(err),
    }
  } finally {
    clearTimeout(timer)
    inFlightControllers.delete(controller)
  }
}

/**
 * Verifies `aia serve` readiness strictly via `GET /api/v1/health` with `data?.status === 'ok'`.
 */
export async function isServerRunning(baseUrl: string): Promise<boolean> {
  const health = await checkServerHealth(baseUrl)
  return health.running
}

function extractArrayField<T>(payload: unknown, key: string): T[] {
  if (Array.isArray(payload)) {
    return payload as T[]
  }
  if (payload && typeof payload === 'object') {
    const value = (payload as Record<string, unknown>)[key]
    if (Array.isArray(value)) {
      return value as T[]
    }
  }
  return []
}

/**
 * Normalizes a filesystem path for cross-platform comparisons by converting backslashes
 * to forward slashes, lowercasing Windows drive letters, and trimming trailing slashes.
 */
export function normalizePathForCompare(raw: string): string {
  let normalized = raw.trim().replace(/\\/g, '/')
  if (/^[A-Za-z]:/.test(normalized)) {
    normalized = normalized.slice(0, 1).toLowerCase() + normalized.slice(1)
  }
  while (normalized.length > 1 && normalized.endsWith('/')) {
    if (/^[a-z]:\/$/.test(normalized)) {
      break
    }
    normalized = normalized.slice(0, -1)
  }
  return normalized
}

/**
 * Extracts the final non-empty path segment across POSIX and Windows separators.
 */
export function pathLeaf(raw: string): string {
  const segments = raw
    .trim()
    .split(/[/\\]+/)
    .filter(seg => seg.length > 0)
  return segments[segments.length - 1] ?? ''
}

/**
 * Parses SSH or HTTP(S) git remote URLs into sanitized `{ owner, repo, slug }`
 * metadata without preserving credentials, query strings, fragments, or `.git`.
 */
export function parseGitRemoteSlug(
  rawUrl: string,
): { owner: string; repo: string; slug: string } | null {
  const trimmed = rawUrl.trim().replace(/\/+$/, '')
  if (!trimmed) {
    return null
  }

  let pathPart = ''
  const schemeIdx = trimmed.indexOf('://')
  if (schemeIdx !== -1) {
    const afterScheme = trimmed.slice(schemeIdx + 3)
    const slashIdx = afterScheme.indexOf('/')
    if (slashIdx === -1) {
      return null
    }
    pathPart = afterScheme.slice(slashIdx + 1)
  } else {
    const atIdx = trimmed.indexOf('@')
    const colonIdx = trimmed.indexOf(':')
    if (atIdx !== -1 && colonIdx > atIdx) {
      pathPart = trimmed.slice(colonIdx + 1)
    } else {
      return null
    }
  }

  const beforeQuery = pathPart.split(/[?#]/, 1)[0] ?? ''
  const cleaned = beforeQuery.replace(/^\/+/, '').replace(/\.git$/i, '')
  const segments = cleaned
    .split('/')
    .map(seg => seg.trim())
    .filter(seg => seg.length > 0)
  const owner = segments[0]
  const repo = segments[1]
  if (!owner || !repo) {
    return null
  }
  return { owner, repo, slug: `${owner}/${repo}` }
}

function extractStructuralRepoRoot(rawPath: string): string | null {
  const worktreeMatch = /^(.+?)[/\\]\.worktrees[/\\][^/\\]+/.exec(rawPath)
  if (worktreeMatch?.[1]) {
    return worktreeMatch[1]
  }
  const gitWorktreeMatch = /^(.+?)[/\\]\.git[/\\]worktrees[/\\][^/\\]+/.exec(rawPath)
  if (gitWorktreeMatch?.[1]) {
    return gitWorktreeMatch[1]
  }
  return null
}

function isLinkedWorktreePath(rawPath: string): boolean {
  return extractStructuralRepoRoot(rawPath) !== null
}

function readOriginRemoteFromGitConfig(commonGitDir: string): {
  owner: string
  repo: string
  slug: string
} | null {
  const configPath = join(commonGitDir, 'config')
  if (!existsSync(configPath)) {
    return null
  }
  const text = readFileSync(configPath, 'utf8')
  const lines = text.split(/\r?\n/)
  let inOriginSection = false
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i] ?? ''
    const sectionMatch = /^\s*\[([^\]]+)\]\s*$/.exec(line)
    if (sectionMatch?.[1]) {
      inOriginSection = /^remote\s+"origin"$/i.test(sectionMatch[1].trim())
      continue
    }
    if (!inOriginSection) {
      continue
    }
    const urlMatch = /^\s*url\s*=\s*(.+?)\s*$/i.exec(line)
    if (urlMatch?.[1]) {
      return parseGitRemoteSlug(urlMatch[1])
    }
  }
  return null
}

/**
 * Resolves canonical repository root, linked worktree path, and `owner/repo` slug
 * for a local checkout or worktree path, falling back to structural worktree parsing
 * when the path does not exist locally (for example on remote SSH hosts).
 */
export function resolveGitRepoIdentity(
  rawPath: string | null | undefined,
): GitRepoIdentity | null {
  const trimmed = typeof rawPath === 'string' ? rawPath.trim() : ''
  if (!trimmed) {
    return null
  }

  const structuralRepoRoot = extractStructuralRepoRoot(trimmed)
  let canonicalRepoRoot: string | null = null
  let worktreePath: string | null = null
  let parsedRemote: { owner: string; repo: string; slug: string } | null = null

  try {
    const candidate = isAbsolute(trimmed) ? trimmed : resolve(trimmed)
    if (existsSync(candidate)) {
      const targetStat = statSync(candidate)
      let current = targetStat.isDirectory() ? candidate : dirname(candidate)
      let commonGitDir: string | null = null

      for (let depth = 0; depth <= 12; depth += 1) {
        const dotGit = join(current, '.git')
        if (existsSync(dotGit)) {
          const gitStat = statSync(dotGit)
          if (gitStat.isDirectory()) {
            commonGitDir = dotGit
            canonicalRepoRoot = current
            worktreePath = current
          } else if (gitStat.isFile()) {
            const gitFile = readFileSync(dotGit, 'utf8')
            const gitDirMatch = /^\s*gitdir:\s*(.+?)\s*$/m.exec(gitFile)
            if (gitDirMatch?.[1]) {
              const rawGitDir = gitDirMatch[1].trim()
              const gitDir = isAbsolute(rawGitDir) ? rawGitDir : resolve(current, rawGitDir)
              const commonDirFile = join(gitDir, 'commondir')
              if (existsSync(commonDirFile)) {
                const rawCommon = readFileSync(commonDirFile, 'utf8').trim()
                if (rawCommon) {
                  commonGitDir = isAbsolute(rawCommon) ? rawCommon : resolve(gitDir, rawCommon)
                }
              } else {
                const worktreeGitMatch = /^(.+[/\\]\.git)[/\\]worktrees[/\\]/.exec(gitDir)
                if (worktreeGitMatch?.[1]) {
                  commonGitDir = worktreeGitMatch[1]
                }
              }
              if (commonGitDir && basename(commonGitDir) === '.git') {
                canonicalRepoRoot = dirname(commonGitDir)
              }
              worktreePath = current
            }
          }
          break
        }
        const parent = dirname(current)
        if (parent === current) {
          break
        }
        current = parent
      }

      if (commonGitDir) {
        parsedRemote = readOriginRemoteFromGitConfig(commonGitDir)
      }
    }
  } catch {
    // Non-fatal: fall back to structural path parsing when local FS inspection fails.
  }

  const effectiveRepoRoot = canonicalRepoRoot ?? structuralRepoRoot
  const leafName = effectiveRepoRoot ? pathLeaf(effectiveRepoRoot) : ''
  const effectiveRepoName = parsedRemote?.repo ?? (leafName || null)

  return {
    canonicalRepoRoot: effectiveRepoRoot,
    worktreePath: worktreePath ?? trimmed,
    repoSlug: parsedRemote?.slug ?? null,
    repoName: effectiveRepoName,
  }
}

function pickFirstString(
  obj: Record<string, unknown>,
  keys: readonly string[],
): string | null {
  for (let i = 0; i < keys.length; i += 1) {
    const key = keys[i]
    if (!key) continue
    const val = optionalTrimmedString(obj[key])
    if (val) {
      return val
    }
  }
  return null
}

function extractTerminalIds(obj: Record<string, unknown>): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  const addId = (raw: unknown) => {
    const id = optionalTrimmedString(raw)
    if (id && !seen.has(id)) {
      seen.add(id)
      out.push(id)
    }
  }

  if (Array.isArray(obj.terminals)) {
    for (let i = 0; i < obj.terminals.length; i += 1) {
      const entry = obj.terminals[i]
      if (typeof entry === 'string') {
        addId(entry)
      } else if (entry && typeof entry === 'object' && !Array.isArray(entry)) {
        addId((entry as Record<string, unknown>).id)
      }
    }
  }
  if (Array.isArray(obj.terminalIds)) {
    for (let i = 0; i < obj.terminalIds.length; i += 1) {
      addId(obj.terminalIds[i])
    }
  }
  return out
}

function extractListItems(raw: unknown, keys: readonly string[]): unknown[] {
  if (Array.isArray(raw)) {
    return raw
  }
  if (!raw || typeof raw !== 'object') {
    return []
  }
  const obj = raw as Record<string, unknown>
  for (let i = 0; i < keys.length; i += 1) {
    const key = keys[i]
    if (!key) continue
    const val = obj[key]
    if (Array.isArray(val)) {
      return val
    }
  }
  return []
}

/**
 * Normalizes raw `workspace.list` payloads (arrays or wrapped objects) into a
 * consistent list of workspace entries with defensive field aliases.
 */
export function normalizeWorkspaceList(raw: unknown): NormalizedOrcaWorkspace[] {
  const items = extractListItems(raw, ['workspaces', 'items', 'data'])
  const out: NormalizedOrcaWorkspace[] = []
  for (let i = 0; i < items.length; i += 1) {
    const item = items[i]
    if (!item || typeof item !== 'object' || Array.isArray(item)) {
      continue
    }
    const obj = item as Record<string, unknown>
    out.push({
      id: pickFirstString(obj, ['id', 'workspaceId']),
      projectId: pickFirstString(obj, ['projectId', 'repoId']),
      path: pickFirstString(obj, ['path', 'worktreePath', 'workspacePath', 'cwd', 'rootPath']),
      repoPath: pickFirstString(obj, ['repoPath']),
      projectPath: pickFirstString(obj, ['projectPath']),
      repoName: pickFirstString(obj, ['repoName', 'repo']),
      projectName: pickFirstString(obj, ['projectName']),
      branch: pickFirstString(obj, ['branch']),
      displayName: pickFirstString(obj, ['displayName', 'name']),
      terminalIds: extractTerminalIds(obj),
    })
  }
  return out
}

/**
 * Normalizes raw `project.list` payloads (arrays or wrapped objects) into a
 * consistent list of project entries with defensive field aliases.
 */
export function normalizeProjectList(raw: unknown): NormalizedOrcaProject[] {
  const items = extractListItems(raw, ['projects', 'items', 'data'])
  const out: NormalizedOrcaProject[] = []
  for (let i = 0; i < items.length; i += 1) {
    const item = items[i]
    if (!item || typeof item !== 'object' || Array.isArray(item)) {
      continue
    }
    const obj = item as Record<string, unknown>
    out.push({
      id: pickFirstString(obj, ['id', 'projectId', 'repoId']),
      name: pickFirstString(obj, ['name', 'displayName', 'repoName']),
      path: pickFirstString(obj, ['path', 'repoPath', 'projectPath', 'rootPath']),
      repo: pickFirstString(obj, ['repo', 'slug']),
    })
  }
  return out
}

function tieBreakWorkspaceCandidates(
  candidates: readonly NormalizedOrcaWorkspace[],
  hookHint?: { workspaceId?: string | null; terminalId?: string | null } | null,
): NormalizedOrcaWorkspace | null {
  if (candidates.length === 0) {
    return null
  }
  if (candidates.length === 1) {
    return candidates[0] ?? null
  }
  const hintWsId = optionalTrimmedString(hookHint?.workspaceId)
  if (hintWsId) {
    const byWs = candidates.find(w => w.id === hintWsId)
    if (byWs) {
      return byWs
    }
  }
  const hintTermId = optionalTrimmedString(hookHint?.terminalId)
  if (hintTermId) {
    const byTerm = candidates.find(w => w.terminalIds.includes(hintTermId))
    if (byTerm) {
      return byTerm
    }
  }
  return null
}

/**
 * Matches the focused `workspace.readContext` metadata against `workspace.list`
 * entries using ID, path, terminal overlap, display name, branch, and optional
 * hook tie-breakers without letting background hooks override a matched context.
 */
export function matchWorkspaceEntry(
  workspaces: readonly NormalizedOrcaWorkspace[],
  ctx: {
    workspaceId?: string | null
    workspacePath?: string | null
    displayName?: string | null
    branch?: string | null
    terminalIds?: readonly string[]
  },
  hookHint?: { workspaceId?: string | null; terminalId?: string | null } | null,
): NormalizedOrcaWorkspace | null {
  if (workspaces.length === 0) {
    return null
  }

  const wsId = optionalTrimmedString(ctx.workspaceId) ?? null
  if (wsId) {
    const byId = workspaces.find(w => w.id === wsId)
    if (byId) {
      return byId
    }
  }

  const wsPath = optionalTrimmedString(ctx.workspacePath) ?? null
  if (wsPath) {
    const normWsPath = normalizePathForCompare(wsPath)
    const byPath = workspaces.find(
      w => w.path !== null && normalizePathForCompare(w.path) === normWsPath,
    )
    if (byPath) {
      return byPath
    }
  }

  let pool: readonly NormalizedOrcaWorkspace[] = workspaces
  const termIds = ctx.terminalIds ?? []
  if (termIds.length > 0) {
    const termSet = new Set(termIds)
    const termMatches = workspaces.filter(w => w.terminalIds.some(tid => termSet.has(tid)))
    if (termMatches.length === 1) {
      return termMatches[0] ?? null
    }
    if (termMatches.length > 1) {
      pool = termMatches
    }
  }

  const targetDisplay = optionalTrimmedString(ctx.displayName)?.toLowerCase() ?? null
  const targetBranch = optionalTrimmedString(ctx.branch)?.toLowerCase() ?? null

  if (targetDisplay && targetBranch) {
    const bothMatches = pool.filter(
      w =>
        w.displayName !== null &&
        w.branch !== null &&
        w.displayName.toLowerCase() === targetDisplay &&
        w.branch.toLowerCase() === targetBranch,
    )
    if (bothMatches.length === 1) {
      return bothMatches[0] ?? null
    }
    if (bothMatches.length > 1) {
      const tied = tieBreakWorkspaceCandidates(bothMatches, hookHint)
      if (tied) {
        return tied
      }
      const firstProjectId = bothMatches[0]?.projectId ?? null
      if (firstProjectId && bothMatches.every(w => w.projectId === firstProjectId)) {
        return bothMatches[0] ?? null
      }
    }
  }

  if (targetDisplay) {
    const nameMatches = pool.filter(
      w => w.displayName !== null && w.displayName.toLowerCase() === targetDisplay,
    )
    const resolved = tieBreakWorkspaceCandidates(nameMatches, hookHint)
    if (resolved) {
      return resolved
    }
  }

  if (targetBranch) {
    const branchMatches = pool.filter(
      w => w.branch !== null && w.branch.toLowerCase() === targetBranch,
    )
    const resolved = tieBreakWorkspaceCandidates(branchMatches, hookHint)
    if (resolved) {
      return resolved
    }
  }

  if (!wsId && !wsPath && !targetDisplay && !targetBranch) {
    const hintWsId = optionalTrimmedString(hookHint?.workspaceId)
    if (hintWsId) {
      const byHintWs = workspaces.find(w => w.id === hintWsId)
      if (byHintWs) {
        return byHintWs
      }
    }
    const hintTermId = optionalTrimmedString(hookHint?.terminalId)
    if (hintTermId) {
      const byHintTerm = workspaces.find(w => w.terminalIds.includes(hintTermId))
      if (byHintTerm) {
        return byHintTerm
      }
    }
  }

  return null
}

function findMatchingProject(
  projects: readonly NormalizedOrcaProject[],
  projectId: string | null,
  candidatePaths: readonly string[],
): NormalizedOrcaProject | null {
  if (projectId) {
    const byId = projects.find(p => p.id === projectId)
    if (byId) {
      return byId
    }
  }

  let best: NormalizedOrcaProject | null = null
  let bestLen = -1
  for (let i = 0; i < candidatePaths.length; i += 1) {
    const rawCandidate = candidatePaths[i]
    if (!rawCandidate) continue
    const normCand = normalizePathForCompare(rawCandidate)
    for (let j = 0; j < projects.length; j += 1) {
      const proj = projects[j]
      if (!proj?.path) continue
      const normProj = normalizePathForCompare(proj.path)
      if (!normProj || normProj === '/' || /^[a-z]:\/?$/.test(normProj)) {
        continue
      }
      if (normCand === normProj || normCand.startsWith(`${normProj}/`)) {
        if (normProj.length > bestLen) {
          best = proj
          bestLen = normProj.length
        }
      }
    }
  }
  return best
}

function matchExactWorkspacePath(
  boards: readonly BoardItem[],
  rawPath: string | null | undefined,
): BoardItem | null {
  const clean = optionalTrimmedString(rawPath)
  if (!clean) {
    return null
  }
  const target = normalizePathForCompare(clean)
  return (
    boards.find(b => {
      const wp = optionalTrimmedString(b.workspace_path)
      return wp !== undefined && normalizePathForCompare(wp) === target
    }) ?? null
  )
}

function matchLongestPrefixBoard(
  boards: readonly BoardItem[],
  candidatePaths: readonly string[],
): BoardItem | null {
  let best: BoardItem | null = null
  let bestLen = -1
  for (let i = 0; i < candidatePaths.length; i += 1) {
    const rawCandidate = candidatePaths[i]
    if (!rawCandidate) continue
    const candNorm = normalizePathForCompare(rawCandidate)
    for (let j = 0; j < boards.length; j += 1) {
      const board = boards[j]
      const wp = board ? optionalTrimmedString(board.workspace_path) : undefined
      if (!board || !wp) continue
      const boardNorm = normalizePathForCompare(wp)
      if (!boardNorm || boardNorm === '/' || /^[a-z]:\/?$/.test(boardNorm)) {
        continue
      }
      if (candNorm.startsWith(`${boardNorm}/`) && boardNorm.length > bestLen) {
        best = board
        bestLen = boardNorm.length
      }
    }
  }
  return best
}

function matchBoardByName(
  boards: readonly BoardItem[],
  rawName: string | null | undefined,
): BoardItem | null {
  const target = optionalTrimmedString(rawName)?.toLowerCase() ?? ''
  if (!target) {
    return null
  }

  const exactName = boards.find(b => b.name.trim().toLowerCase() === target)
  if (exactName) {
    return exactName
  }

  const repoMatch = boards.find(b => {
    const repo = typeof b.repo === 'string' ? b.repo.trim().toLowerCase() : ''
    if (!repo) return false
    const suffix = repo.split('/').pop() ?? ''
    return repo === target || suffix === target
  })
  if (repoMatch) {
    return repoMatch
  }

  return (
    boards.find(b => {
      const wp = optionalTrimmedString(b.workspace_path)
      if (!wp) return false
      return pathLeaf(wp).toLowerCase() === target
    }) ?? null
  )
}

function matchBoardByDisplayToken(
  boards: readonly BoardItem[],
  rawDisplay: string,
): BoardItem | null {
  const target = rawDisplay.trim().toLowerCase()
  if (!target) {
    return null
  }

  const tokens = target
    .split(/\s+[·•—–-]\s+|:\s*|[/\\]/)
    .map(tok => tok.trim())
    .filter(tok => tok.length > 0)
  for (let i = 0; i < tokens.length; i += 1) {
    const tok = tokens[i]
    if (!tok) continue
    const tokenMatch = matchBoardByName(boards, tok)
    if (tokenMatch) {
      return tokenMatch
    }
  }

  return (
    boards.find(b => {
      const bName = b.name.trim().toLowerCase()
      const repoSuffix =
        typeof b.repo === 'string' ? (b.repo.trim().toLowerCase().split('/').pop() ?? '') : ''
      return (
        (bName.length >= 2 &&
          (target.startsWith(`${bName} `) ||
            target.startsWith(`${bName}/`) ||
            target.startsWith(`${bName}:`) ||
            target.startsWith(`${bName}-`) ||
            target.includes(`(${bName})`) ||
            target.includes(`[${bName}]`))) ||
        (repoSuffix.length >= 2 &&
          (target.startsWith(`${repoSuffix} `) ||
            target.startsWith(`${repoSuffix}/`) ||
            target.startsWith(`${repoSuffix}:`) ||
            target.startsWith(`${repoSuffix}-`) ||
            target.includes(`(${repoSuffix})`) ||
            target.includes(`[${repoSuffix}]`) ||
            target.includes(repoSuffix)))
      )
    }) ?? null
  )
}

/**
 * Matches the focused repository/worktree context against available Kanban boards
 * using exact path, ancestor prefix, `owner/repo` slug, repo/project name, and
 * display-name token heuristics.
 */
export function matchActiveBoard(
  boards: readonly BoardItem[],
  ctx: BoardMatchContext,
): BoardMatchResult {
  if (boards.length === 0) {
    return { boardId: null, matched: false }
  }

  const wsPath = optionalTrimmedString(ctx.workspacePath) ?? null
  const canonicalRoot = optionalTrimmedString(ctx.canonicalRepoRoot) ?? null
  const projectPath = optionalTrimmedString(ctx.projectPath) ?? null

  if (wsPath && !isLinkedWorktreePath(wsPath)) {
    const exactWs = matchExactWorkspacePath(boards, wsPath)
    if (exactWs) {
      return { boardId: exactWs.id, matched: true }
    }
  }
  const exactCanonical = matchExactWorkspacePath(boards, canonicalRoot)
  if (exactCanonical) {
    return { boardId: exactCanonical.id, matched: true }
  }
  const exactProject = matchExactWorkspacePath(boards, projectPath)
  if (exactProject) {
    return { boardId: exactProject.id, matched: true }
  }
  if (wsPath) {
    const exactLinked = matchExactWorkspacePath(boards, wsPath)
    if (exactLinked) {
      return { boardId: exactLinked.id, matched: true }
    }
  }

  const candidatePaths = [wsPath, canonicalRoot, projectPath].filter(
    (p): p is string => p !== null,
  )
  const prefixMatch = matchLongestPrefixBoard(boards, candidatePaths)
  if (prefixMatch) {
    return { boardId: prefixMatch.id, matched: true }
  }

  const slugLower = optionalTrimmedString(ctx.repoSlug)?.toLowerCase() ?? ''
  if (slugLower) {
    const slugMatch = boards.find(
      b => typeof b.repo === 'string' && b.repo.trim().toLowerCase() === slugLower,
    )
    if (slugMatch) {
      return { boardId: slugMatch.id, matched: true }
    }
  }

  const rawNames = [
    optionalTrimmedString(ctx.repoName) ?? '',
    optionalTrimmedString(ctx.projectName) ?? '',
    canonicalRoot ? pathLeaf(canonicalRoot) : '',
    projectPath ? pathLeaf(projectPath) : '',
  ]
  const seenNames = new Set<string>()
  for (let i = 0; i < rawNames.length; i += 1) {
    const name = rawNames[i]
    if (!name) continue
    const key = name.toLowerCase()
    if (seenNames.has(key)) continue
    seenNames.add(key)
    const nameMatch = matchBoardByName(boards, name)
    if (nameMatch) {
      return { boardId: nameMatch.id, matched: true }
    }
  }

  const displayName = optionalTrimmedString(ctx.displayName)
  if (displayName) {
    const exactDisplay = matchBoardByName(boards, displayName)
    if (exactDisplay) {
      return { boardId: exactDisplay.id, matched: true }
    }
    const tokenDisplay = matchBoardByDisplayToken(boards, displayName)
    if (tokenDisplay) {
      return { boardId: tokenDisplay.id, matched: true }
    }
  }

  return { boardId: boards[0]?.id ?? null, matched: false }
}

/**
 * Resolves the active board ID by honoring an explicit request when valid, matching the
 * focused Orca workspace/worktree context or display name, or falling back to the first board.
 */
export function selectActiveBoardId(
  boards: readonly BoardItem[],
  displayNameOrCtx: string | null | BoardMatchContext,
  requestedBoardId?: string | null,
): string | null {
  const reqId = typeof requestedBoardId === 'string' ? requestedBoardId.trim() : ''
  if (reqId && boards.some(b => b.id === reqId)) {
    return reqId
  }

  const ctx: BoardMatchContext =
    typeof displayNameOrCtx === 'string' || displayNameOrCtx === null
      ? { displayName: displayNameOrCtx }
      : displayNameOrCtx
  return matchActiveBoard(boards, ctx).boardId
}

/**
 * Returns true for empty or generic default branch names that should not be used to
 * infer a repository board from task branch metadata.
 */
export function isGenericBranch(branch: string | null | undefined): boolean {
  const clean = optionalTrimmedString(branch)?.toLowerCase() ?? ''
  return !clean || GENERIC_BRANCH_NAMES.has(clean)
}

/**
 * Infers a board ID from tasks sharing a non-generic active branch name, preferring
 * non-done tasks and the most recently updated matching task when multiple boards match.
 */
export function selectBoardIdByBranch(
  boards: readonly BoardItem[],
  tasks: readonly TaskItem[],
  branch: string | null | undefined,
): string | null {
  if (isGenericBranch(branch)) {
    return null
  }
  const targetBranch = optionalTrimmedString(branch)?.toLowerCase() ?? ''
  const boardIds = new Set(boards.map(b => b.id))
  const matches = tasks.filter(t => {
    const tb = optionalTrimmedString(t.branch)?.toLowerCase() ?? ''
    return tb === targetBranch && boardIds.has(t.board_id)
  })
  if (matches.length === 0) {
    return null
  }

  const activeMatches = matches.filter(t => {
    const st = typeof t.status === 'string' ? t.status.trim().toLowerCase() : ''
    return st !== 'done' && st !== 'completed' && st !== 'cancelled'
  })
  const pool = activeMatches.length > 0 ? activeMatches : matches
  const uniqueBoardIds = new Set(pool.map(t => t.board_id))
  if (uniqueBoardIds.size === 1) {
    return pool[0]?.board_id ?? null
  }

  let bestTask: TaskItem | null = null
  let bestTs = -1
  for (let i = 0; i < pool.length; i += 1) {
    const task = pool[i]
    if (!task) continue
    const rawTs = optionalTrimmedString(task.updated_at) ?? optionalTrimmedString(task.created_at)
    const parsed = rawTs ? Date.parse(rawTs) : NaN
    const ts = Number.isFinite(parsed) ? parsed : 0
    if (ts > bestTs) {
      bestTs = ts
      bestTask = task
    }
  }
  return bestTask?.board_id ?? null
}

/**
 * Keeps only items labelled for the current board/workspace. Tasks must match `activeBoardId`;
 * handoffs must reference a task on that board; activities must report the workspace path.
 * Unlabelled items and everything when no board/workspace is active are dropped.
 */
export function scopeItemsToBoard(params: {
  tasks: readonly TaskItem[]
  handoffs: readonly HandoffItem[]
  activities: readonly ActivityItem[]
  activeBoardId: string | null
  workspacePath: string | null
}): { tasks: TaskItem[]; handoffs: HandoffItem[]; activities: ActivityItem[] } {
  const { tasks, handoffs, activities, activeBoardId, workspacePath } = params
  if (!activeBoardId) {
    return { tasks: [], handoffs: [], activities: [] }
  }
  const boardTasks = tasks.filter(t => t.board_id === activeBoardId)
  const boardTaskIds = new Set(boardTasks.map(t => t.id))
  const scopedHandoffs = handoffs.filter(h =>
    (h.task_ids ?? []).some(id => boardTaskIds.has(id)),
  )
  const normWs = workspacePath ? normalizePathForCompare(workspacePath) : null
  const scopedActivities = normWs
    ? activities.filter(a => {
        const ws = typeof a.workspace_id === 'string' ? a.workspace_id.trim() : ''
        return ws.length > 0 && normalizePathForCompare(ws) === normWs
      })
    : []
  return { tasks: boardTasks, handoffs: scopedHandoffs, activities: scopedActivities }
}

/**
 * Filters out expired `done` tasks client-side whenever `expires_in_secs <= 0` or age exceeds `doneRetentionSecs`.
 */
export function filterActiveTasks(
  tasks: readonly TaskItem[],
  doneRetentionSecs = DEFAULT_DONE_RETENTION_SECS,
  nowMs = Date.now(),
): TaskItem[] {
  const retention =
    typeof doneRetentionSecs === 'number' &&
    Number.isFinite(doneRetentionSecs) &&
    doneRetentionSecs >= 0
      ? doneRetentionSecs
      : DEFAULT_DONE_RETENTION_SECS

  return tasks.filter(task => {
    const status = typeof task.status === 'string' ? task.status.trim().toLowerCase() : ''
    if (status !== 'done' && status !== 'completed' && status !== 'cancelled') {
      return true
    }
    if (
      typeof task.expires_in_secs === 'number' &&
      Number.isFinite(task.expires_in_secs) &&
      task.expires_in_secs <= 0
    ) {
      return false
    }
    const tsStr =
      typeof task.done_at === 'string' && task.done_at.trim().length > 0
        ? task.done_at
        : typeof task.updated_at === 'string'
          ? task.updated_at
          : ''
    const tsMs = tsStr ? Date.parse(tsStr) : NaN
    if (Number.isFinite(tsMs)) {
      const ageSecs = (nowMs - tsMs) / 1000
      if (ageSecs > retention) {
        return false
      }
    }
    return true
  })
}

async function callHostOptional(orca: OrcaWorkerApi, method: string): Promise<unknown> {
  if (!orca.host.has(method)) {
    return null
  }
  const callFn = orca.host.call as unknown as (
    m: string,
    params?: Record<string, unknown>,
  ) => Promise<unknown>
  try {
    return await callFn(method, {})
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err)
    if (/invalid_params/i.test(msg)) {
      try {
        return await callFn(method)
      } catch {
        return null
      }
    }
    return null
  }
}

async function fetchHostLists(
  orca: OrcaWorkerApi,
  allowCached: boolean,
): Promise<{
  workspaces: NormalizedOrcaWorkspace[]
  projects: NormalizedOrcaProject[]
}> {
  const now = Date.now()
  if (allowCached && cachedHostLists && now - cachedHostLists.fetchedAtMs < HOST_LIST_CACHE_TTL_MS) {
    return {
      workspaces: cachedHostLists.workspaces,
      projects: cachedHostLists.projects,
    }
  }
  const [wsRaw, projRaw] = await Promise.all([
    callHostOptional(orca, 'workspace.list'),
    callHostOptional(orca, 'project.list'),
  ])
  const workspaces = normalizeWorkspaceList(wsRaw)
  const projects = normalizeProjectList(projRaw)
  cachedHostLists = { fetchedAtMs: now, workspaces, projects }
  return { workspaces, projects }
}

function emptyWorkspaceContext(): WorkspaceContext {
  return {
    workspaceId: null,
    projectId: null,
    workspacePath: null,
    projectPath: null,
    canonicalRepoRoot: null,
    repoSlug: null,
    repoName: null,
    projectName: null,
    branch: null,
    displayName: null,
    workspaceKey: null,
    terminalIds: [],
  }
}

function computeWorkspaceKey(fields: {
  workspaceId: string | null
  workspacePath: string | null
  canonicalRepoRoot: string | null
  displayName: string | null
  branch: string | null
}): string | null {
  if (fields.workspaceId) {
    return `id:${fields.workspaceId}`
  }
  if (fields.workspacePath) {
    return `path:${normalizePathForCompare(fields.workspacePath)}`
  }
  if (fields.canonicalRepoRoot) {
    return `repo:${normalizePathForCompare(fields.canonicalRepoRoot)}|${(fields.branch ?? '').toLowerCase()}`
  }
  if (fields.displayName || fields.branch) {
    return `ctx:${(fields.displayName ?? '').toLowerCase()}|${(fields.branch ?? '').toLowerCase()}`
  }
  return null
}

async function readWorkspaceContext(
  orca: OrcaWorkerApi,
  options: { allowCachedLists?: boolean } = {},
): Promise<WorkspaceContext> {
  let rawCtx: Record<string, unknown> | null = null
  if (orca.host.has('workspace.readContext')) {
    try {
      const ctx = await orca.host.call('workspace.readContext', {})
      if (ctx && typeof ctx === 'object') {
        rawCtx = ctx as unknown as Record<string, unknown>
      }
    } catch (err) {
      orca.log(`workspace.readContext failed: ${String(err)}`)
    }
  }

  const baseWorkspaceId = rawCtx ? pickFirstString(rawCtx, ['id', 'workspaceId']) : null
  const baseProjectId = rawCtx ? pickFirstString(rawCtx, ['projectId', 'repoId']) : null
  const baseWorkspacePath = rawCtx
    ? pickFirstString(rawCtx, ['path', 'worktreePath', 'workspacePath', 'cwd', 'rootPath'])
    : null
  const baseRepoPath = rawCtx ? pickFirstString(rawCtx, ['repoPath']) : null
  const baseProjectPath = rawCtx ? pickFirstString(rawCtx, ['projectPath']) : null
  const baseRepoName = rawCtx ? pickFirstString(rawCtx, ['repoName']) : null
  const baseProjectName = rawCtx ? pickFirstString(rawCtx, ['projectName']) : null
  const baseBranch = rawCtx ? pickFirstString(rawCtx, ['branch']) : null
  const baseDisplayName = rawCtx ? pickFirstString(rawCtx, ['displayName', 'name']) : null
  const baseTerminalIds = rawCtx ? extractTerminalIds(rawCtx) : []

  const { workspaces, projects } = await fetchHostLists(orca, options.allowCachedLists === true)
  const matchedWs = matchWorkspaceEntry(
    workspaces,
    {
      workspaceId: baseWorkspaceId,
      workspacePath: baseWorkspacePath,
      displayName: baseDisplayName,
      branch: baseBranch,
      terminalIds: baseTerminalIds,
    },
    { workspaceId: lastHookWorkspaceId, terminalId: lastHookTerminalId },
  )

  const workspaceId = baseWorkspaceId ?? matchedWs?.id ?? null
  const projectId = baseProjectId ?? matchedWs?.projectId ?? null
  const workspacePath = baseWorkspacePath ?? matchedWs?.path ?? null
  const directRepoPath = baseRepoPath ?? matchedWs?.repoPath ?? null
  const directProjectPath = baseProjectPath ?? matchedWs?.projectPath ?? null
  const branch = baseBranch ?? matchedWs?.branch ?? null
  const displayName = baseDisplayName ?? matchedWs?.displayName ?? null
  const terminalIds = baseTerminalIds.length > 0 ? baseTerminalIds : (matchedWs?.terminalIds ?? [])

  const candidatePaths = [workspacePath, directRepoPath, directProjectPath].filter(
    (p): p is string => p !== null,
  )
  const matchedProject = findMatchingProject(projects, projectId, candidatePaths)

  const projectPath = directProjectPath ?? directRepoPath ?? matchedProject?.path ?? null
  const gitIdentity = resolveGitRepoIdentity(workspacePath ?? projectPath)
  const canonicalRepoRoot = gitIdentity?.canonicalRepoRoot ?? directRepoPath ?? null

  const rawRepoSlug =
    gitIdentity?.repoSlug ??
    (matchedProject?.repo && matchedProject.repo.includes('/') ? matchedProject.repo : null) ??
    (matchedWs?.repoName && matchedWs.repoName.includes('/') ? matchedWs.repoName : null)
  const parsedProjRepoLeaf = matchedProject?.repo ? pathLeaf(matchedProject.repo) : null
  const projectName = baseProjectName ?? matchedWs?.projectName ?? matchedProject?.name ?? null
  const repoName =
    gitIdentity?.repoName ??
    baseRepoName ??
    (matchedWs?.repoName ? pathLeaf(matchedWs.repoName) : null) ??
    parsedProjRepoLeaf ??
    projectName ??
    null

  const workspaceKey = computeWorkspaceKey({
    workspaceId,
    workspacePath,
    canonicalRepoRoot,
    displayName,
    branch,
  })

  const resolved: WorkspaceContext =
    workspaceId ||
    workspacePath ||
    projectPath ||
    canonicalRepoRoot ||
    repoSlugOrNull(rawRepoSlug) ||
    repoName ||
    displayName ||
    branch
      ? {
          workspaceId,
          projectId: projectId ?? matchedProject?.id ?? null,
          workspacePath,
          projectPath,
          canonicalRepoRoot,
          repoSlug: rawRepoSlug,
          repoName,
          projectName,
          branch,
          displayName,
          workspaceKey,
          terminalIds,
        }
      : emptyWorkspaceContext()

  lastResolvedWorkspaceCtx = resolved
  return resolved
}

function repoSlugOrNull(value: string | null): string | null {
  return value && value.trim().length > 0 ? value.trim() : null
}

function resolveHookWorkspaceFields(
  hookWorkspaceId: string | null,
  hookTerminalId: string | null,
): { workspaceRoot: string | null; gitBranch: string | null } {
  const cleanWsId = optionalTrimmedString(hookWorkspaceId) ?? null
  const cleanTermId = optionalTrimmedString(hookTerminalId) ?? null

  if (cachedHostLists && Date.now() - cachedHostLists.fetchedAtMs < HOST_LIST_CACHE_TTL_MS) {
    let matched: NormalizedOrcaWorkspace | null = null
    if (cleanWsId) {
      matched = cachedHostLists.workspaces.find(w => w.id === cleanWsId) ?? null
    }
    if (!matched && cleanTermId) {
      matched = cachedHostLists.workspaces.find(w => w.terminalIds.includes(cleanTermId)) ?? null
    }
    if (matched) {
      const targetPath = matched.path ?? matched.repoPath ?? matched.projectPath ?? null
      const gitId = resolveGitRepoIdentity(targetPath)
      return {
        workspaceRoot: gitId?.canonicalRepoRoot ?? targetPath,
        gitBranch: matched.branch ?? null,
      }
    }
  }

  if (lastResolvedWorkspaceCtx) {
    const wsOk = !cleanWsId || lastResolvedWorkspaceCtx.workspaceId === cleanWsId
    const termOk = !cleanTermId || lastResolvedWorkspaceCtx.terminalIds.includes(cleanTermId)
    if (wsOk && termOk) {
      return {
        workspaceRoot:
          lastResolvedWorkspaceCtx.canonicalRepoRoot ??
          lastResolvedWorkspaceCtx.workspacePath ??
          lastResolvedWorkspaceCtx.projectPath ??
          null,
        gitBranch: lastResolvedWorkspaceCtx.branch ?? null,
      }
    }
  }

  return { workspaceRoot: null, gitBranch: null }
}

async function buildPanelSnapshot(params: {
  baseUrl: string
  health: ServerHealth
  edgeRunning: boolean
  wsCtx: WorkspaceContext
  boards: BoardItem[]
  pinnedBoardId: string | null
  autoMatch: BoardMatchResult
  seq: number
}): Promise<PanelSnapshot> {
  const { baseUrl, health, edgeRunning, wsCtx, boards, pinnedBoardId, autoMatch, seq } = params
  const fetchedAtMs = Date.now()
  const displayWorkspacePath = wsCtx.canonicalRepoRoot ?? wsCtx.workspacePath ?? wsCtx.projectPath
  const displayRepoName = wsCtx.repoName ?? wsCtx.projectName

  if (!health.running) {
    return {
      url: baseUrl,
      running: false,
      edgeRunning,
      ea_enabled: false,
      tpm_enabled: false,
      error: health.error,
      branch: wsCtx.branch,
      displayName: wsCtx.displayName,
      workspacePath: displayWorkspacePath,
      repoName: displayRepoName,
      repoSlug: wsCtx.repoSlug,
      workspaceKey: wsCtx.workspaceKey,
      boardPinned: false,
      autoMatchedBoardId: null,
      seq,
      done_retention_secs: DEFAULT_DONE_RETENTION_SECS,
      boards: [],
      activeBoardId: null,
      tasks: [],
      handoffs: [],
      activities: [],
      fetchedAtMs,
    }
  }

  const shouldTryBranchFallback =
    !pinnedBoardId && !autoMatch.matched && !isGenericBranch(wsCtx.branch)
  let activeBoardId = pinnedBoardId ?? autoMatch.boardId
  const tasksUrl =
    shouldTryBranchFallback || !activeBoardId
      ? `${baseUrl}/api/v1/tasks`
      : `${baseUrl}/api/v1/tasks?board_id=${encodeURIComponent(activeBoardId)}`

  const [tasksRaw, handoffsRaw, activitiesRaw] = await Promise.all([
    requestServerJson<unknown>(tasksUrl, {
      timeoutMs: SNAPSHOT_TIMEOUT_MS,
    }).catch(() => null),
    requestServerJson<unknown>(`${baseUrl}/api/v1/handoffs`, {
      timeoutMs: SNAPSHOT_TIMEOUT_MS,
    }).catch(() => null),
    requestServerJson<unknown>(`${baseUrl}/api/v1/activities`, {
      timeoutMs: SNAPSHOT_TIMEOUT_MS,
    }).catch(() => null),
  ])

  const rawRetention =
    tasksRaw && typeof tasksRaw === 'object' && !Array.isArray(tasksRaw)
      ? (tasksRaw as Record<string, unknown>).done_retention_secs
      : undefined
  const doneRetentionSecs =
    typeof rawRetention === 'number' && Number.isFinite(rawRetention) && rawRetention >= 0
      ? Math.floor(rawRetention)
      : DEFAULT_DONE_RETENTION_SECS

  const rawTasks = extractArrayField<TaskItem>(tasksRaw, 'tasks')
  let branchBoardId: string | null = null
  if (shouldTryBranchFallback) {
    branchBoardId = selectBoardIdByBranch(boards, rawTasks, wsCtx.branch)
    if (branchBoardId) {
      activeBoardId = branchBoardId
    }
  }

  const autoMatchedBoardId = autoMatch.matched ? autoMatch.boardId : branchBoardId
  const scoped = scopeItemsToBoard({
    tasks: rawTasks,
    handoffs: extractArrayField<HandoffItem>(handoffsRaw, 'handoffs'),
    activities: extractArrayField<ActivityItem>(activitiesRaw, 'activities'),
    activeBoardId,
    workspacePath: displayWorkspacePath,
  })
  const tasks = filterActiveTasks(scoped.tasks, doneRetentionSecs, fetchedAtMs)
  const handoffs = scoped.handoffs.slice(0, 40)
  const activities = scoped.activities.slice(0, 40)

  return {
    url: baseUrl,
    running: true,
    edgeRunning,
    ea_enabled: health.ea_enabled,
    tpm_enabled: health.tpm_enabled,
    error: null,
    branch: wsCtx.branch,
    displayName: wsCtx.displayName,
    workspacePath: displayWorkspacePath,
    repoName: displayRepoName,
    repoSlug: wsCtx.repoSlug,
    workspaceKey: wsCtx.workspaceKey,
    boardPinned: pinnedBoardId !== null,
    autoMatchedBoardId,
    seq,
    done_retention_secs: doneRetentionSecs,
    boards,
    activeBoardId,
    tasks,
    handoffs,
    activities,
    fetchedAtMs,
  }
}

/**
 * Fetches `/api/v1/health`, `/api/v1/boards`, `/api/v1/tasks`, `/api/v1/handoffs`,
 * and `/api/v1/activities` concurrently from `aia serve`, resolving active board context
 * from repo/worktree metadata and applying `done_retention_secs` filtering.
 */
export async function fetchPanelSnapshot(
  orca: OrcaWorkerApi,
  baseUrl: string,
  requestedBoardId?: string | null,
): Promise<PanelSnapshot> {
  const [health, edgeRunning, wsCtx, boardsRaw] = await Promise.all([
    checkServerHealth(baseUrl),
    isEdgeRunning(),
    readWorkspaceContext(orca),
    requestServerJson<unknown>(`${baseUrl}/api/v1/boards`, {
      timeoutMs: SNAPSHOT_TIMEOUT_MS,
    }).catch(() => null),
  ])

  const boards = extractArrayField<BoardItem>(boardsRaw, 'boards')
  const autoMatch = matchActiveBoard(boards, wsCtx)
  const reqId = optionalTrimmedString(requestedBoardId) ?? null
  const pinnedBoardId = reqId && boards.some(b => b.id === reqId) ? reqId : null

  return buildPanelSnapshot({
    baseUrl,
    health,
    edgeRunning,
    wsCtx,
    boards,
    pinnedBoardId,
    autoMatch,
    seq: snapshotSeq,
  })
}

/**
 * Fetches task handoff and progress notes via `GET /api/v1/tasks/:id/notes`.
 */
export async function fetchTaskNotes(baseUrl: string, taskId: string): Promise<TaskNoteItem[]> {
  const cleanId = taskId.trim()
  if (!cleanId) {
    throw new Error('Task id is required')
  }
  const payload = await requestServerJson<unknown>(
    `${baseUrl}/api/v1/tasks/${encodeURIComponent(cleanId)}/notes`,
    { timeoutMs: SNAPSHOT_TIMEOUT_MS },
  )
  return extractArrayField<TaskNoteItem>(payload, 'notes')
}

function spawnDetached(bin: string, args: string[], orca: OrcaWorkerApi): void {
  const child = spawn(bin, args, {
    detached: true,
    stdio: 'ignore',
    env: process.env,
  })
  child.on('error', err => {
    orca.log(`Failed to spawn ${bin} ${args.join(' ')}: ${err.message}`)
  })
  child.unref()
}

function quoteShellArg(arg: string): string {
  if (/^[a-zA-Z0-9_./:-]+$/.test(arg)) {
    return arg
  }
  if (process.platform === 'win32') {
    return `"${arg.replace(/"/g, '\\"')}"`
  }
  return `'${arg.replace(/'/g, `'\\''`)}'`
}

async function startAssistantServices(
  orca: OrcaWorkerApi,
  baseUrl: string,
): Promise<ServiceStartResult> {
  const [initialHealth, initialEdgeProbe] = await Promise.all([
    checkServerHealth(baseUrl),
    probeEdgeStatus(),
  ])
  const initialEdge = initialEdgeProbe.running
  const edgeAlreadyBound = initialEdgeProbe.listening

  if (initialHealth.running && initialEdge) {
    return {
      started: false,
      running: true,
      edgeRunning: true,
      ea_enabled: initialHealth.ea_enabled,
      tpm_enabled: initialHealth.tpm_enabled,
      method: 'existing',
      message: `Agentic Assistant server (${baseUrl}) and aia edge are already running`,
    }
  }

  if (initialHealth.running && !initialEdge && edgeAlreadyBound) {
    return {
      started: false,
      running: true,
      edgeRunning: false,
      ea_enabled: initialHealth.ea_enabled,
      tpm_enabled: initialHealth.tpm_enabled,
      method: 'existing',
      message: `aia edge is already listening but rejected authentication (${initialEdgeProbe.authError ?? 'unauthorized'})`,
    }
  }

  const cliBin = resolveCliBin()
  let method = 'existing'
  let serverStarted = false
  let edgeStarted = false

  if (!initialHealth.running) {
    const serveArgs = edgeAlreadyBound ? ['serve', '--no-edge'] : ['serve']
    method = 'spawn'
    try {
      if (orca.host.has('workspace.readContext') && orca.host.has('terminal.create')) {
        const ctx = await orca.host.call('workspace.readContext', {})
        if (ctx?.workspaceId) {
          await orca.host.call('terminal.create', {
            workspaceId: ctx.workspaceId,
            title: 'Agentic Assistant Server',
            command: [cliBin, ...serveArgs].map(quoteShellArg).join(' '),
          })
          method = 'terminal'
        }
      }
    } catch (err) {
      orca.log(`terminal.create unavailable, falling back to detached spawn: ${String(err)}`)
    }

    if (method === 'spawn') {
      spawnDetached(cliBin, serveArgs, orca)
    }
    serverStarted = true
  } else if (!edgeAlreadyBound) {
    method = 'spawn'
    spawnDetached(cliBin, ['edge'], orca)
    edgeStarted = true
  }

  let latestHealth = initialHealth
  let latestEdge = initialEdge
  const maxAttempts = serverStarted ? 12 : 8
  for (let i = 0; i < maxAttempts; i++) {
    await new Promise<void>(resolveSleep => setTimeout(resolveSleep, serverStarted ? 500 : 250))
    latestHealth = await checkServerHealth(baseUrl)
    latestEdge = await isEdgeRunning()
    if (latestHealth.running && latestEdge) {
      const launchDesc = serverStarted
        ? `aia serve at ${baseUrl} + Edge WSS`
        : edgeStarted
          ? `aia edge WSS (server at ${baseUrl})`
          : `Agentic Assistant at ${baseUrl}`
      return {
        started: true,
        running: true,
        edgeRunning: true,
        ea_enabled: latestHealth.ea_enabled,
        tpm_enabled: latestHealth.tpm_enabled,
        method,
        message: `Agentic Assistant running (${method}) via ${launchDesc}`,
      }
    }
  }

  const launchedTarget = serverStarted ? 'aia serve' : 'aia edge'
  return {
    started: true,
    running: latestHealth.running,
    edgeRunning: latestEdge,
    ea_enabled: latestHealth.ea_enabled,
    tpm_enabled: latestHealth.tpm_enabled,
    method,
    message: `Launched ${launchedTarget} (${latestHealth.running ? 'server up' : 'server waiting'}, Edge WSS ${latestEdge ? 'up' : 'waiting'})`,
  }
}

async function applyStatusBarState(
  orca: OrcaWorkerApi,
  baseUrl: string,
  health: ServerHealth,
  edgeRunning: boolean,
): Promise<void> {
  if (orca.host.has('statusBar.update')) {
    let text = 'AA: offline'
    let tone: 'neutral' | 'accent' | 'success' | 'warning' = 'warning'
    let tooltip = `Agentic Assistant offline at ${baseUrl}`

    if (health.running) {
      if (health.ea_enabled && health.tpm_enabled) {
        text = 'AA: EA+TPM'
        tone = 'success'
      } else if (health.ea_enabled) {
        text = 'AA: EA'
        tone = 'accent'
      } else if (health.tpm_enabled) {
        text = 'AA: TPM'
        tone = 'accent'
      } else {
        text = 'AA: paused'
        tone = 'neutral'
      }
      tooltip = `Agentic Assistant (${baseUrl}) · Edge WSS: ${edgeRunning ? 'connected' : 'offline'}`
    }

    try {
      await orca.host.call('statusBar.update', {
        id: STATUS_BAR_ITEM_ID,
        text,
        icon: 'bot',
        tone,
        tooltip,
      })
    } catch (err) {
      orca.log(`statusBar.update failed: ${String(err)}`)
    }
  }

  orca.panels.post('status.changed', {
    url: baseUrl,
    running: health.running,
    edgeRunning,
    ea_enabled: health.ea_enabled,
    tpm_enabled: health.tpm_enabled,
    error: health.error,
  })
}

async function updateStatusBar(orca: OrcaWorkerApi, baseUrl: string): Promise<{
  health: ServerHealth
  edgeRunning: boolean
}> {
  const [health, edgeRunning] = await Promise.all([checkServerHealth(baseUrl), isEdgeRunning()])
  await applyStatusBarState(orca, baseUrl, health, edgeRunning)
  return { health, edgeRunning }
}

type BroadcastSnapshotOptions = {
  explicitBoardId?: string | null
  followWorkspace?: boolean
}

async function broadcastSnapshot(
  orca: OrcaWorkerApi,
  baseUrl: string,
  options: BroadcastSnapshotOptions = {},
): Promise<PanelSnapshot> {
  const seq = ++snapshotSeq
  const [health, edgeRunning, wsCtx, boardsRaw] = await Promise.all([
    checkServerHealth(baseUrl),
    isEdgeRunning(),
    readWorkspaceContext(orca),
    requestServerJson<unknown>(`${baseUrl}/api/v1/boards`, {
      timeoutMs: SNAPSHOT_TIMEOUT_MS,
    }).catch(() => null),
  ])

  const boards = extractArrayField<BoardItem>(boardsRaw, 'boards')
  const explicitId = optionalTrimmedString(options.explicitBoardId) ?? null
  const workspaceChanged =
    wsCtx.workspaceKey !== null &&
    lastWorkspaceKey !== null &&
    wsCtx.workspaceKey !== lastWorkspaceKey

  if (
    options.followWorkspace ||
    (!explicitId &&
      (workspaceChanged ||
        (manualBoardId !== null &&
          wsCtx.workspaceKey !== null &&
          manualBoardWorkspaceKey !== wsCtx.workspaceKey)))
  ) {
    manualBoardId = null
    manualBoardWorkspaceKey = null
  }

  const autoMatch = matchActiveBoard(boards, wsCtx)
  if (explicitId && boards.some(b => b.id === explicitId)) {
    if (autoMatch.matched && explicitId === autoMatch.boardId) {
      manualBoardId = null
      manualBoardWorkspaceKey = null
    } else {
      manualBoardId = explicitId
      manualBoardWorkspaceKey = wsCtx.workspaceKey
    }
  }

  if (wsCtx.workspaceKey !== null) {
    lastWorkspaceKey = wsCtx.workspaceKey
  }

  if (manualBoardId !== null && !boards.some(b => b.id === manualBoardId)) {
    manualBoardId = null
    manualBoardWorkspaceKey = null
  }

  const effectivePinnedId = manualBoardId
  const snap = await buildPanelSnapshot({
    baseUrl,
    health,
    edgeRunning,
    wsCtx,
    boards,
    pinnedBoardId: effectivePinnedId,
    autoMatch,
    seq,
  })

  if (seq === snapshotSeq) {
    lastAutoBoardId = snap.activeBoardId
    await applyStatusBarState(
      orca,
      baseUrl,
      {
        running: snap.running,
        ea_enabled: snap.ea_enabled,
        tpm_enabled: snap.tpm_enabled,
        error: snap.error,
      },
      snap.edgeRunning,
    )
    orca.panels.post('snapshot.updated', snap as unknown as JsonValue)
  }
  return snap
}

function scheduleBackgroundSnapshot(
  orca: OrcaWorkerApi,
  getBaseUrl: () => Promise<string>,
): void {
  if (!workerActive) {
    return
  }
  if (backgroundRefreshInFlight) {
    backgroundRefreshQueued = true
    return
  }
  backgroundRefreshInFlight = (async () => {
    try {
      do {
        backgroundRefreshQueued = false
        if (!workerActive) {
          break
        }
        const url = await getBaseUrl()
        if (!workerActive) {
          break
        }
        await broadcastSnapshot(orca, url)
      } while (backgroundRefreshQueued && workerActive)
    } catch {
      // Background refresh failures are surfaced via offline snapshot or next poll.
    } finally {
      backgroundRefreshInFlight = null
    }
  })()
}

async function toggleMode(
  orca: OrcaWorkerApi,
  baseUrl: string,
  mode: 'ea' | 'tpm',
): Promise<{ ok: boolean; ea_enabled: boolean; tpm_enabled: boolean; message: string }> {
  const current = await checkServerHealth(baseUrl)
  if (!current.running) {
    return {
      ok: false,
      ea_enabled: false,
      tpm_enabled: false,
      message: `Cannot toggle ${mode.toUpperCase()}: aia serve is offline at ${baseUrl}`,
    }
  }

  const nextEa = mode === 'ea' ? !current.ea_enabled : current.ea_enabled
  const nextTpm = mode === 'tpm' ? !current.tpm_enabled : current.tpm_enabled
  const body = { ea_enabled: nextEa, tpm_enabled: nextTpm }

  await requestServerJson(`${baseUrl}/api/v1/modes`, {
    method: 'POST',
    body,
    timeoutMs: MUTATION_TIMEOUT_MS,
  })

  // Keep edge daemon cache synchronized when WSS edge is active.
  try {
    await requestEdgeWs('modes.update', body, 800)
  } catch {
    // Non-fatal if edge daemon is offline while HTTP bridge accepted the update.
  }

  const snap = await broadcastSnapshot(orca, baseUrl)
  const label = `${mode.toUpperCase()} ${mode === 'ea' ? (snap.ea_enabled ? 'ON' : 'OFF') : snap.tpm_enabled ? 'ON' : 'OFF'}`
  return {
    ok: true,
    ea_enabled: snap.ea_enabled,
    tpm_enabled: snap.tpm_enabled,
    message: `Agentic Assistant: ${label} (EA=${snap.ea_enabled}, TPM=${snap.tpm_enabled})`,
  }
}

async function createContextHandoff(
  orca: OrcaWorkerApi,
  baseUrl: string,
  rawInput?: unknown,
): Promise<{ ok: boolean; message: string }> {
  const wsCtx = await readWorkspaceContext(orca)
  const branch = wsCtx.branch ?? 'unknown'
  const displayName = wsCtx.displayName ?? 'workspace'
  const terminalIds = wsCtx.terminalIds

  const inputObj =
    rawInput && typeof rawInput === 'object' ? (rawInput as Record<string, unknown>) : {}
  const paneKey = process.env.ORCA_PANE_KEY?.trim() || terminalIds[0] || 'orca-workspace'
  const toPane =
    typeof inputObj.to_pane_id === 'string' && inputObj.to_pane_id.trim()
      ? inputObj.to_pane_id.trim()
      : undefined
  const fromHarness =
    typeof inputObj.from_harness === 'string' && inputObj.from_harness.trim()
      ? inputObj.from_harness.trim()
      : undefined
  const toHarness =
    typeof inputObj.to_harness === 'string' && inputObj.to_harness.trim()
      ? inputObj.to_harness.trim()
      : undefined
  const openFiles = Array.isArray(inputObj.open_files)
    ? inputObj.open_files.filter((f): f is string => typeof f === 'string' && f.trim().length > 0)
    : undefined
  const nextSteps = Array.isArray(inputObj.next_steps)
    ? inputObj.next_steps.filter((s): s is string => typeof s === 'string' && s.trim().length > 0)
    : undefined
  const blockerNotes = Array.isArray(inputObj.blocker_notes)
    ? inputObj.blocker_notes.filter((b): b is string => typeof b === 'string' && b.trim().length > 0)
    : undefined

  const payload = {
    title:
      typeof inputObj.title === 'string' && inputObj.title.trim()
        ? inputObj.title.trim()
        : `Handoff from ${displayName} (${branch})`,
    summary:
      typeof inputObj.summary === 'string' && inputObj.summary.trim()
        ? inputObj.summary.trim()
        : `Active Orca pane ${paneKey} on branch ${branch} with ${terminalIds.length} terminal(s).`,
    from_pane_id: paneKey,
    ...(toPane ? { to_pane_id: toPane } : {}),
    ...(fromHarness ? { from_harness: fromHarness } : {}),
    ...(toHarness ? { to_harness: toHarness } : {}),
    ...(openFiles && openFiles.length > 0 ? { open_files: openFiles } : {}),
    ...(nextSteps && nextSteps.length > 0 ? { next_steps: nextSteps } : {}),
    ...(blockerNotes && blockerNotes.length > 0 ? { blocker_notes: blockerNotes } : {}),
    git_branch: branch,
  }

  let message: string
  try {
    await requestEdgeWs('handoffs', payload, 1_500)
    message = `Created handoff via aia edge: ${payload.title}`
  } catch (edgeErr) {
    try {
      await requestServerJson(`${baseUrl}/api/v1/handoffs`, {
        method: 'POST',
        body: payload,
        timeoutMs: MUTATION_TIMEOUT_MS,
      })
      message = `Created handoff via ${baseUrl}: ${payload.title}`
    } catch (httpErr) {
      throw new Error(
        `Failed to create handoff (edge: ${String(edgeErr)}; http: ${String(httpErr)})`,
      )
    }
  }

  if (workerActive) {
    void broadcastSnapshot(orca, baseUrl).catch(() => {})
  }
  return { ok: true, message }
}

function asInputObject(input: unknown): Record<string, unknown> {
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return {}
  }
  return input as Record<string, unknown>
}

function requireNonEmptyString(value: unknown, fieldName: string): string {
  if (typeof value !== 'string' || value.trim().length === 0) {
    throw new Error(`${fieldName} is required`)
  }
  return value.trim()
}

function optionalTrimmedString(value: unknown): string | undefined {
  if (typeof value !== 'string') {
    return undefined
  }
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

function optionalStringArray(value: unknown): string[] | undefined {
  if (!Array.isArray(value)) {
    return undefined
  }
  return value.filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
}

function logHookErrorRateLimited(orca: OrcaWorkerApi, eventName: string, err: unknown): void {
  const now = Date.now()
  if (now - lastHookErrorLogAt >= 30_000) {
    lastHookErrorLogAt = now
    orca.log(
      `aia edge ${eventName} hook failed: ${err instanceof Error ? err.message : String(err)}`,
    )
  }
}

/**
 * Activates the Agentic Assistant Orca worker: registers panel RPC handlers, commands,
 * Orca agent hooks forwarding `ORCA_PANE_KEY` over authenticated WSS, status bar updates, and auto-start.
 */
export default function activate(orca: OrcaWorkerApi): void {
  workerActive = true
  manualBoardId = null
  manualBoardWorkspaceKey = null
  lastAutoBoardId = null
  lastWorkspaceKey = null
  lastResolvedWorkspaceCtx = null
  lastHookWorkspaceId = null
  lastHookTerminalId = null
  snapshotSeq = 0
  cachedHostLists = null
  if (workspaceEventDisposable) {
    try {
      workspaceEventDisposable.dispose()
    } catch {
      // Ignore dispose errors during reactivation.
    }
    workspaceEventDisposable = null
  }

  const getSettings = async (): Promise<{ url: string; autoStart: boolean }> => {
    try {
      const all = await orca.settings.get()
      return {
        url: resolveBaseUrl(all?.url),
        autoStart: all?.autoStart !== false,
      }
    } catch {
      return {
        url: resolveBaseUrl(),
        autoStart: true,
      }
    }
  }

  const getBaseUrl = async (): Promise<string> => (await getSettings()).url

  orca.panels.handle('getConfig', async () => {
    const url = await getBaseUrl()
    const { health, edgeRunning } = await updateStatusBar(orca, url)
    return {
      url,
      running: health.running,
      edgeRunning,
      ea_enabled: health.ea_enabled,
      tpm_enabled: health.tpm_enabled,
      error: health.error,
    }
  })

  orca.panels.handle('getSnapshot', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const explicitBoardId = optionalTrimmedString(obj.boardId)
    const followWorkspace = obj.followWorkspace === true
    const snap = await broadcastSnapshot(orca, url, {
      explicitBoardId,
      followWorkspace,
    })
    return snap
  })

  orca.panels.handle('startServer', async () => {
    const url = await getBaseUrl()
    const result = await startAssistantServices(orca, url)
    await broadcastSnapshot(orca, url)
    return { url, ...result }
  })

  orca.panels.handle('toggleMode', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const modeRaw = obj.mode
    if (modeRaw !== 'ea' && modeRaw !== 'tpm') {
      throw new Error(`Invalid mode: expected 'ea' or 'tpm', got ${String(modeRaw)}`)
    }
    return toggleMode(orca, url, modeRaw)
  })

  orca.panels.handle('createHandoff', async input => {
    const url = await getBaseUrl()
    return createContextHandoff(orca, url, input)
  })

  orca.panels.handle('createBoard', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const name = requireNonEmptyString(obj.name, 'name')
    const workspacePath = optionalTrimmedString(obj.workspace_path)
    const repo = optionalTrimmedString(obj.repo)
    const resData = await requestServerJson<{ board?: BoardItem }>(`${url}/api/v1/boards`, {
      method: 'POST',
      body: {
        name,
        ...(workspacePath ? { workspace_path: workspacePath } : {}),
        ...(repo ? { repo } : {}),
      },
      timeoutMs: MUTATION_TIMEOUT_MS,
    })
    const snapshot = await broadcastSnapshot(orca, url, {
      explicitBoardId: resData?.board?.id ?? null,
    })
    return { ok: true, board: resData?.board ?? null, snapshot }
  })

  orca.panels.handle('createTask', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const title = requireNonEmptyString(obj.title, 'title')
    const explicitTaskBoardId = optionalTrimmedString(obj.board_id)
    const boardId = explicitTaskBoardId ?? manualBoardId ?? lastAutoBoardId ?? undefined
    const description = typeof obj.description === 'string' ? obj.description : undefined
    const plan = typeof obj.plan === 'string' ? obj.plan : undefined
    const status = optionalTrimmedString(obj.status)
    const priority = optionalTrimmedString(obj.priority)
    const assignedTo = optionalTrimmedString(obj.assigned_to)
    const branch = optionalTrimmedString(obj.branch)
    const touchedPaths = optionalStringArray(obj.touched_paths)

    const resData = await requestServerJson<{ task?: TaskItem }>(`${url}/api/v1/tasks`, {
      method: 'POST',
      body: {
        ...(boardId ? { board_id: boardId } : {}),
        title,
        ...(description !== undefined ? { description } : {}),
        ...(plan !== undefined ? { plan } : {}),
        ...(status ? { status } : {}),
        ...(priority ? { priority } : {}),
        ...(assignedTo ? { assigned_to: assignedTo } : {}),
        ...(branch ? { branch } : {}),
        ...(touchedPaths ? { touched_paths: touchedPaths } : {}),
      },
      timeoutMs: MUTATION_TIMEOUT_MS,
    })
    const snapshot = await broadcastSnapshot(
      orca,
      url,
      explicitTaskBoardId ? { explicitBoardId: explicitTaskBoardId } : {},
    )
    return { ok: true, task: resData?.task ?? null, snapshot }
  })

  orca.panels.handle('updateTask', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const id = requireNonEmptyString(obj.id, 'id')
    const patch: Record<string, unknown> = {}
    if (typeof obj.title === 'string') patch.title = obj.title.trim()
    if (typeof obj.description === 'string') patch.description = obj.description
    if (typeof obj.plan === 'string') patch.plan = obj.plan
    if (typeof obj.status === 'string') patch.status = obj.status.trim()
    if (typeof obj.priority === 'string') patch.priority = obj.priority.trim()
    if (obj.assigned_to === null || typeof obj.assigned_to === 'string') {
      patch.assigned_to = obj.assigned_to
    }
    if (obj.branch === null || typeof obj.branch === 'string') {
      patch.branch = obj.branch
    }
    const touchedPaths = optionalStringArray(obj.touched_paths)
    if (touchedPaths !== undefined) {
      patch.touched_paths = touchedPaths
    } else if (Array.isArray(obj.touched_paths) && obj.touched_paths.length === 0) {
      patch.touched_paths = []
    }

    const resData = await requestServerJson<{ task?: TaskItem }>(
      `${url}/api/v1/tasks/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        body: patch,
        timeoutMs: MUTATION_TIMEOUT_MS,
      },
    )
    const snapshot = await broadcastSnapshot(orca, url)
    return { ok: true, task: resData?.task ?? null, snapshot }
  })

  orca.panels.handle('deleteTask', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const id = requireNonEmptyString(obj.id, 'id')
    await requestServerJson(`${url}/api/v1/tasks/${encodeURIComponent(id)}`, {
      method: 'DELETE',
      timeoutMs: MUTATION_TIMEOUT_MS,
    })
    const snapshot = await broadcastSnapshot(orca, url)
    return { ok: true, id, snapshot }
  })

  orca.panels.handle('getTaskNotes', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const id = requireNonEmptyString(obj.id, 'id')
    const notes = await fetchTaskNotes(url, id)
    return { ok: true, notes }
  })

  orca.panels.handle('addTaskNote', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const id = requireNonEmptyString(obj.id, 'id')
    const content = requireNonEmptyString(obj.content, 'content')
    const kind = optionalTrimmedString(obj.kind)
    const author = optionalTrimmedString(obj.author) ?? 'orca'

    const resData = await requestServerJson<{ note?: TaskNoteItem }>(
      `${url}/api/v1/tasks/${encodeURIComponent(id)}/notes`,
      {
        method: 'POST',
        body: {
          content,
          author,
          ...(kind ? { kind } : {}),
        },
        timeoutMs: MUTATION_TIMEOUT_MS,
      },
    )
    return { ok: true, note: resData?.note ?? null }
  })

  orca.panels.handle('importTodoPlan', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const explicitImportBoardId = optionalTrimmedString(obj.board_id)
    const boardId = requireNonEmptyString(
      explicitImportBoardId ?? manualBoardId ?? lastAutoBoardId,
      'board_id',
    )
    const resData = await requestServerJson<Record<string, unknown>>(
      `${url}/api/v1/boards/${encodeURIComponent(boardId)}/import-todo-plan`,
      {
        method: 'POST',
        body: {},
        timeoutMs: MUTATION_TIMEOUT_MS,
      },
    )
    const snapshot = await broadcastSnapshot(
      orca,
      url,
      explicitImportBoardId ? { explicitBoardId: boardId } : {},
    )
    return { ok: true, ...resData, snapshot }
  })

  orca.panels.handle('ackHandoff', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const id = requireNonEmptyString(obj.id, 'id')
    const action = optionalTrimmedString(obj.action) ?? 'ack'
    const claimedBy = optionalTrimmedString(obj.claimed_by)
    const resData = await requestServerJson<{ handoff?: HandoffItem }>(
      `${url}/api/v1/handoffs/${encodeURIComponent(id)}/ack`,
      {
        method: 'POST',
        body: {
          action,
          ...(claimedBy ? { claimed_by: claimedBy } : {}),
        },
        timeoutMs: MUTATION_TIMEOUT_MS,
      },
    )
    const snapshot = await broadcastSnapshot(orca, url)
    return { ok: true, handoff: resData?.handoff ?? null, snapshot }
  })

  orca.commands.register('agentic-assistant.start-server', async () => {
    const url = await getBaseUrl()
    const result = await startAssistantServices(orca, url)
    await broadcastSnapshot(orca, url)
    orca.log(result.message)
    return result.message
  })

  orca.commands.register('agentic-assistant.status', async () => {
    const url = await getBaseUrl()
    const { health, edgeRunning } = await updateStatusBar(orca, url)
    if (!health.running) {
      return `Agentic Assistant is offline at ${url} (${health.error ?? 'unreachable'}) | aia edge: ${edgeRunning ? 'up' : 'down'}`
    }
    return `Agentic Assistant running at ${url} | EA: ${health.ea_enabled ? 'ON' : 'OFF'} | TPM: ${health.tpm_enabled ? 'ON' : 'OFF'} | aia edge: ${edgeRunning ? 'up' : 'down'}`
  })

  orca.commands.register('agentic-assistant.toggle-ea', async () => {
    const url = await getBaseUrl()
    const res = await toggleMode(orca, url, 'ea')
    orca.log(res.message)
    return res.message
  })

  orca.commands.register('agentic-assistant.toggle-tpm', async () => {
    const url = await getBaseUrl()
    const res = await toggleMode(orca, url, 'tpm')
    orca.log(res.message)
    return res.message
  })

  orca.commands.register('agentic-assistant.handoff', async args => {
    const url = await getBaseUrl()
    const res = await createContextHandoff(orca, url, args)
    orca.log(res.message)
    return res.message
  })

  const maybeEvents = (
    orca as unknown as {
      events?: {
        on?: (event: string, handler: (payload: unknown) => void) => { dispose(): void }
      }
    }
  ).events
  if (maybeEvents?.on) {
    try {
      workspaceEventDisposable = maybeEvents.on('workspace.changed', () => {
        cachedHostLists = null
        scheduleBackgroundSnapshot(orca, getBaseUrl)
      })
    } catch (err) {
      orca.log(`workspace.changed subscription unavailable: ${String(err)}`)
    }
  }

  orca.hooks.on('agent.prompt.before', async (event, next) => {
    const paneKey = process.env.ORCA_PANE_KEY?.trim() || event.terminalId
    const termId = optionalTrimmedString(event.terminalId) ?? null
    if (termId) {
      lastHookTerminalId = termId
    }
    const wsFields = resolveHookWorkspaceFields(null, termId)
    try {
      const resp = await requestEdgeWs<EdgeHookResponse>('hook', {
        api_version: 'v1',
        harness: 'orca',
        hook_event: 'UserPromptSubmit',
        pane_id: paneKey,
        orca_pane_key: paneKey,
        terminal_id: event.terminalId,
        ...(wsFields.workspaceRoot ? { workspace_root: wsFields.workspaceRoot } : {}),
        ...(wsFields.gitBranch ? { git_branch: wsFields.gitBranch } : {}),
        agent: event.agent,
        input_kind: event.inputKind,
        prompt_text: event.prompt,
        timestamp_unix_ms: Date.now(),
      })
      scheduleBackgroundSnapshot(orca, getBaseUrl)
      if (resp.allow === false) {
        return { deny: resp.block_reason || 'Blocked by Agentic Assistant' }
      }
      if (typeof resp.injected_context === 'string' && resp.injected_context.trim().length > 0) {
        return next({
          ...event,
          prompt: `${resp.injected_context.trim()}\n\n${event.prompt}`,
        })
      }
    } catch (err) {
      logHookErrorRateLimited(orca, 'agent.prompt.before', err)
      scheduleBackgroundSnapshot(orca, getBaseUrl)
    }
    return next(event)
  })

  orca.hooks.on('agent.tool.before', async (event, next) => {
    const paneKey = process.env.ORCA_PANE_KEY?.trim() || event.terminalId || ''
    const wsId = optionalTrimmedString(event.workspaceId) ?? null
    const termId = optionalTrimmedString(event.terminalId) ?? null
    if (wsId) {
      lastHookWorkspaceId = wsId
    }
    if (termId) {
      lastHookTerminalId = termId
    }
    const wsFields = resolveHookWorkspaceFields(wsId, termId)
    try {
      const resp = await requestEdgeWs<EdgeHookResponse>('hook', {
        api_version: 'v1',
        harness: 'orca',
        hook_event: 'PreToolUse',
        pane_id: paneKey,
        orca_pane_key: paneKey,
        workspace_id: event.workspaceId,
        terminal_id: event.terminalId,
        ...(wsFields.workspaceRoot ? { workspace_root: wsFields.workspaceRoot } : {}),
        ...(wsFields.gitBranch ? { git_branch: wsFields.gitBranch } : {}),
        agent: event.agent,
        tool_name: event.tool,
        call_id: event.callId,
        tool_input: event.input,
        timestamp_unix_ms: Date.now(),
      })
      if (resp.allow === false) {
        return { deny: resp.block_reason || 'Blocked by Agentic Assistant' }
      }
    } catch (err) {
      logHookErrorRateLimited(orca, 'agent.tool.before', err)
    }
    return next(event)
  })

  orca.hooks.on('agent.tool.after', async event => {
    const paneKey = process.env.ORCA_PANE_KEY?.trim() || event.terminalId || ''
    const wsId = optionalTrimmedString(event.workspaceId) ?? null
    const termId = optionalTrimmedString(event.terminalId) ?? null
    if (wsId) {
      lastHookWorkspaceId = wsId
    }
    if (termId) {
      lastHookTerminalId = termId
    }
    const wsFields = resolveHookWorkspaceFields(wsId, termId)
    try {
      await requestEdgeWs<EdgeHookResponse>('hook', {
        api_version: 'v1',
        harness: 'orca',
        hook_event: 'PostToolUse',
        pane_id: paneKey,
        orca_pane_key: paneKey,
        workspace_id: event.workspaceId,
        terminal_id: event.terminalId,
        ...(wsFields.workspaceRoot ? { workspace_root: wsFields.workspaceRoot } : {}),
        ...(wsFields.gitBranch ? { git_branch: wsFields.gitBranch } : {}),
        agent: event.agent,
        tool_name: event.tool,
        call_id: event.callId,
        tool_input: event.input,
        tool_output: event.output,
        timestamp_unix_ms: Date.now(),
      })
    } catch (err) {
      logHookErrorRateLimited(orca, 'agent.tool.after', err)
    } finally {
      scheduleBackgroundSnapshot(orca, getBaseUrl)
    }
  })

  void (async () => {
    const { url, autoStart } = await getSettings()
    if (!workerActive) return
    const initial = await broadcastSnapshot(orca, url)
    if (workerActive && autoStart && (!initial.running || !initial.edgeRunning)) {
      const started = await startAssistantServices(orca, url)
      orca.log(started.message)
      if (workerActive) {
        await broadcastSnapshot(orca, url)
      }
    }
  })()

  if (statusPollTimer) {
    clearInterval(statusPollTimer)
  }
  statusPollTimer = setInterval(() => {
    scheduleBackgroundSnapshot(orca, getBaseUrl)
  }, STATUS_POLL_MS)
  statusPollTimer.unref?.()

  orca.log('Agentic Assistant (EA + TPM) Orca plugin activated')
}

/**
 * Cleans up background status bar polling timers before the Orca worker stops.
 */
export function deactivate(): void {
  workerActive = false
  manualBoardId = null
  manualBoardWorkspaceKey = null
  lastAutoBoardId = null
  lastWorkspaceKey = null
  lastResolvedWorkspaceCtx = null
  lastHookWorkspaceId = null
  lastHookTerminalId = null
  snapshotSeq = 0
  cachedHostLists = null
  if (workspaceEventDisposable) {
    try {
      workspaceEventDisposable.dispose()
    } catch {
      // Ignore dispose errors during shutdown.
    }
    workspaceEventDisposable = null
  }
  backgroundRefreshQueued = false
  cachedEdgeToken = null
  cachedEdgeExpMs = 0
  inFlightEdgeToken = null
  edgeTokenGeneration += 1
  if (statusPollTimer) {
    clearInterval(statusPollTimer)
    statusPollTimer = null
  }
  for (const controller of inFlightControllers) {
    controller.abort()
  }
  inFlightControllers.clear()
}
