import type { JsonValue, OrcaWorkerApi } from 'orca/worker'
import { Buffer } from 'node:buffer'
import { spawn } from 'node:child_process'
import http from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import process from 'node:process'
import { clearInterval, clearTimeout, setInterval, setTimeout } from 'node:timers'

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
  occurred_at?: string
  occurred_at_unix_ms?: number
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

let statusPollTimer: ReturnType<typeof setInterval> | null = null
let lastHookErrorLogAt = 0
let workerActive = false
let rememberedBoardId: string | null = null
let lastAutoBoardId: string | null = null
let lastWorkspaceDisplayName: string | null = null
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

/**
 * Resolves the Unix Domain Socket path for the local `aa edge` daemon,
 * checking `AA_EDGE_SOCKET`, then `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`.
 */
export function resolveEdgeSocketPath(): string {
  const explicit = process.env.AA_EDGE_SOCKET?.trim()
  if (explicit) {
    return explicit
  }
  const runtimeDir = process.env.XDG_RUNTIME_DIR?.trim()
  if (runtimeDir) {
    return join(runtimeDir, 'agentic-assistant-edge.sock')
  }
  const uid = typeof process.getuid === 'function' ? String(process.getuid()) : 'user'
  return join(tmpdir(), `agentic-assistant-${uid}-edge.sock`)
}

/**
 * Sends a JSON HTTP request over the `aa edge` Unix Domain Socket (`node:http`).
 */
export async function requestEdgeUds<T>(
  method: 'GET' | 'POST',
  path: string,
  body?: unknown,
  timeoutMs = EDGE_TIMEOUT_MS,
): Promise<T> {
  const socketPath = resolveEdgeSocketPath()
  const payload = body === undefined ? null : Buffer.from(JSON.stringify(body), 'utf8')
  const headers: Record<string, string> = {
    accept: 'application/json',
  }
  if (payload !== null) {
    headers['content-type'] = 'application/json'
    headers['content-length'] = String(payload.byteLength)
  }

  return new Promise<T>((resolvePromise, rejectPromise) => {
    let settled = false
    const finish = (fn: () => void) => {
      if (!settled) {
        settled = true
        fn()
      }
    }

    const req = http.request({ socketPath, path, method, headers }, res => {
      const chunks: Buffer[] = []
      res.on('data', (chunk: Buffer) => chunks.push(chunk))
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8')
        const status = res.statusCode ?? 0
        if (status < 200 || status >= 300) {
          finish(() => rejectPromise(new Error(`aa edge ${path} HTTP ${status}: ${text}`)))
          return
        }
        try {
          finish(() => resolvePromise(JSON.parse(text || '{}') as T))
        } catch (err) {
          finish(() => rejectPromise(new Error(`Invalid JSON from aa edge ${path}: ${String(err)}`)))
        }
      })
    })

    req.setTimeout(timeoutMs, () => {
      req.destroy(new Error(`aa edge ${path} timed out after ${timeoutMs}ms`))
    })
    req.on('error', err => finish(() => rejectPromise(err)))

    if (payload !== null) {
      req.write(payload)
    }
    req.end()
  })
}

/**
 * Checks whether `aa edge` is actively serving its Unix Domain Socket by calling `GET /v1/health`.
 */
export async function isEdgeRunning(): Promise<boolean> {
  try {
    const data = await requestEdgeUds<{ status?: unknown }>('GET', '/v1/health', undefined, 800)
    return data?.status === 'ok'
  } catch {
    return false
  }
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
 * Verifies `aa-server` readiness strictly via `GET /api/v1/health` with `data?.status === 'ok'`.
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
 * Resolves the active board ID by honoring an explicit request when valid, matching the
 * focused Orca workspace name/repo suffix/path basename, or falling back to the first board.
 */
export function selectActiveBoardId(
  boards: readonly BoardItem[],
  displayName: string | null,
  requestedBoardId?: string | null,
): string | null {
  const reqId = typeof requestedBoardId === 'string' ? requestedBoardId.trim() : ''
  if (reqId && boards.some(b => b.id === reqId)) {
    return reqId
  }

  const target = typeof displayName === 'string' ? displayName.trim().toLowerCase() : ''
  if (target) {
    const exactName = boards.find(b => b.name.trim().toLowerCase() === target)
    if (exactName) {
      return exactName.id
    }

    const repoMatch = boards.find(b => {
      const repo = typeof b.repo === 'string' ? b.repo.trim().toLowerCase() : ''
      if (!repo) return false
      const suffix = repo.split('/').pop() ?? ''
      return repo === target || suffix === target
    })
    if (repoMatch) {
      return repoMatch.id
    }

    const pathMatch = boards.find(b => {
      const wp =
        typeof b.workspace_path === 'string'
          ? b.workspace_path.trim().replace(/\/+$/, '').toLowerCase()
          : ''
      if (!wp) return false
      const base = wp.split('/').pop() ?? ''
      return base === target
    })
    if (pathMatch) {
      return pathMatch.id
    }

    const prefixMatch = boards.find(b => {
      const bName = b.name.trim().toLowerCase()
      const repoSuffix =
        typeof b.repo === 'string' ? (b.repo.trim().toLowerCase().split('/').pop() ?? '') : ''
      return (
        (bName.length >= 2 &&
          (target.startsWith(`${bName} `) ||
            target.startsWith(`${bName}/`) ||
            target.includes(`(${bName})`))) ||
        (repoSuffix.length >= 2 &&
          (target.startsWith(`${repoSuffix} `) || target.includes(repoSuffix)))
      )
    })
    if (prefixMatch) {
      return prefixMatch.id
    }
  }

  return boards[0]?.id ?? null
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

async function readWorkspaceContext(orca: OrcaWorkerApi): Promise<{
  workspaceId: string | null
  branch: string | null
  displayName: string | null
  terminalIds: string[]
}> {
  if (!orca.host.has('workspace.readContext')) {
    return { workspaceId: null, branch: null, displayName: null, terminalIds: [] }
  }
  try {
    const ctx = await orca.host.call('workspace.readContext', {})
    if (!ctx) {
      return { workspaceId: null, branch: null, displayName: null, terminalIds: [] }
    }
    return {
      workspaceId:
        typeof ctx.workspaceId === 'string' && ctx.workspaceId.trim() ? ctx.workspaceId.trim() : null,
      branch: typeof ctx.branch === 'string' && ctx.branch.trim() ? ctx.branch.trim() : null,
      displayName:
        typeof ctx.displayName === 'string' && ctx.displayName.trim() ? ctx.displayName.trim() : null,
      terminalIds: Array.isArray(ctx.terminals) ? ctx.terminals.map(t => t.id) : [],
    }
  } catch (err) {
    orca.log(`workspace.readContext failed: ${String(err)}`)
    return { workspaceId: null, branch: null, displayName: null, terminalIds: [] }
  }
}

/**
 * Fetches `/api/v1/health`, `/api/v1/boards`, `/api/v1/tasks`, `/api/v1/handoffs`,
 * and `/api/v1/activities` concurrently from `aa-server`, resolving active board context
 * and applying `done_retention_secs` filtering.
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

  const fetchedAtMs = Date.now()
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
      done_retention_secs: DEFAULT_DONE_RETENTION_SECS,
      boards: [],
      activeBoardId: null,
      tasks: [],
      handoffs: [],
      activities: [],
      fetchedAtMs,
    }
  }

  const boards = extractArrayField<BoardItem>(boardsRaw, 'boards')
  const activeBoardId = selectActiveBoardId(boards, wsCtx.displayName, requestedBoardId)
  const tasksUrl = activeBoardId
    ? `${baseUrl}/api/v1/tasks?board_id=${encodeURIComponent(activeBoardId)}`
    : `${baseUrl}/api/v1/tasks`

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
  const boardScopedTasks = activeBoardId
    ? rawTasks.filter(t => !t.board_id || t.board_id === activeBoardId)
    : rawTasks
  const tasks = filterActiveTasks(boardScopedTasks, doneRetentionSecs, fetchedAtMs)
  const handoffs = extractArrayField<HandoffItem>(handoffsRaw, 'handoffs').slice(0, 40)
  const activities = extractArrayField<ActivityItem>(activitiesRaw, 'activities').slice(0, 40)

  return {
    url: baseUrl,
    running: true,
    edgeRunning,
    ea_enabled: health.ea_enabled,
    tpm_enabled: health.tpm_enabled,
    error: null,
    branch: wsCtx.branch,
    displayName: wsCtx.displayName,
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

async function startAssistantServices(
  orca: OrcaWorkerApi,
  baseUrl: string,
): Promise<ServiceStartResult> {
  const initialHealth = await checkServerHealth(baseUrl)
  const initialEdge = await isEdgeRunning()

  if (initialHealth.running && initialEdge) {
    return {
      started: false,
      running: true,
      edgeRunning: true,
      ea_enabled: initialHealth.ea_enabled,
      tpm_enabled: initialHealth.tpm_enabled,
      method: 'existing',
      message: `Agentic Assistant server (${baseUrl}) and aa edge are already running`,
    }
  }

  let method = 'existing'
  let serverStarted = false

  if (!initialHealth.running) {
    method = 'spawn'
    try {
      if (orca.host.has('workspace.readContext') && orca.host.has('terminal.create')) {
        const ctx = await orca.host.call('workspace.readContext', {})
        if (ctx?.workspaceId) {
          await orca.host.call('terminal.create', {
            workspaceId: ctx.workspaceId,
            title: 'Agentic Assistant Server',
            command: 'aa-server',
          })
          method = 'terminal'
        }
      }
    } catch (err) {
      orca.log(`terminal.create unavailable, falling back to detached spawn: ${String(err)}`)
    }

    if (method === 'spawn') {
      spawnDetached('aa-server', [], orca)
    }
    serverStarted = true
  }

  if (!initialEdge) {
    spawnDetached('aa', ['edge'], orca)
  }

  let latestHealth = initialHealth
  let latestEdge = initialEdge
  const maxAttempts = serverStarted ? 12 : 8
  for (let i = 0; i < maxAttempts; i++) {
    await new Promise<void>(resolveSleep => setTimeout(resolveSleep, serverStarted ? 500 : 250))
    latestHealth = await checkServerHealth(baseUrl)
    latestEdge = await isEdgeRunning()
    if (latestHealth.running && latestEdge) {
      return {
        started: true,
        running: true,
        edgeRunning: true,
        ea_enabled: latestHealth.ea_enabled,
        tpm_enabled: latestHealth.tpm_enabled,
        method,
        message: `Agentic Assistant running (${method}) at ${baseUrl} + aa edge UDS`,
      }
    }
  }

  return {
    started: true,
    running: latestHealth.running,
    edgeRunning: latestEdge,
    ea_enabled: latestHealth.ea_enabled,
    tpm_enabled: latestHealth.tpm_enabled,
    method,
    message: `Launched aa-server (${latestHealth.running ? 'up' : 'waiting'}) and aa edge (${latestEdge ? 'up' : 'waiting'})`,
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
      tooltip = `Agentic Assistant (${baseUrl}) · Edge UDS: ${edgeRunning ? 'connected' : 'offline'}`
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

async function broadcastSnapshot(
  orca: OrcaWorkerApi,
  baseUrl: string,
  requestedBoardId?: string | null,
): Promise<PanelSnapshot> {
  const effectiveRequestedBoardId = requestedBoardId ?? rememberedBoardId
  const snap = await fetchPanelSnapshot(orca, baseUrl, effectiveRequestedBoardId)
  if (snap.displayName !== lastWorkspaceDisplayName) {
    const workspaceChanged = lastWorkspaceDisplayName !== null
    lastWorkspaceDisplayName = snap.displayName
    if (workspaceChanged && requestedBoardId === undefined) {
      rememberedBoardId = null
      snap.activeBoardId = selectActiveBoardId(snap.boards, snap.displayName, null)
    }
  }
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
      message: `Cannot toggle ${mode.toUpperCase()}: aa-server is offline at ${baseUrl}`,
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

  // Keep edge daemon cache synchronized when UDS is active.
  try {
    await requestEdgeUds('POST', '/v1/modes', body, 800)
  } catch {
    // Non-fatal if edge daemon is offline while HTTP bridge accepted the update.
  }

  const snap = await broadcastSnapshot(orca, baseUrl, rememberedBoardId)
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
    await requestEdgeUds('POST', '/v1/handoffs', payload, 1_500)
    message = `Created handoff via aa edge: ${payload.title}`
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
    void broadcastSnapshot(orca, baseUrl, rememberedBoardId).catch(() => {})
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
      `aa edge ${eventName} hook failed: ${err instanceof Error ? err.message : String(err)}`,
    )
  }
}

/**
 * Activates the Agentic Assistant Orca worker: registers panel RPC handlers, commands,
 * Orca agent hooks forwarding `ORCA_PANE_KEY` over UDS, status bar updates, and auto-start.
 */
export default function activate(orca: OrcaWorkerApi): void {
  workerActive = true
  rememberedBoardId = null
  lastAutoBoardId = null
  lastWorkspaceDisplayName = null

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
    if (explicitBoardId) {
      rememberedBoardId = explicitBoardId
    }
    const snap = await broadcastSnapshot(orca, url, explicitBoardId ?? rememberedBoardId)
    return snap
  })

  orca.panels.handle('startServer', async () => {
    const url = await getBaseUrl()
    const result = await startAssistantServices(orca, url)
    await broadcastSnapshot(orca, url, rememberedBoardId)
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
    if (resData?.board?.id) {
      rememberedBoardId = resData.board.id
    }
    const snapshot = await broadcastSnapshot(orca, url, rememberedBoardId)
    return { ok: true, board: resData?.board ?? null, snapshot }
  })

  orca.panels.handle('createTask', async input => {
    const url = await getBaseUrl()
    const obj = asInputObject(input)
    const title = requireNonEmptyString(obj.title, 'title')
    const boardId =
      optionalTrimmedString(obj.board_id) ?? rememberedBoardId ?? lastAutoBoardId ?? undefined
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
    const snapshot = await broadcastSnapshot(orca, url, boardId ?? rememberedBoardId)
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
    const snapshot = await broadcastSnapshot(orca, url, rememberedBoardId)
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
    const snapshot = await broadcastSnapshot(orca, url, rememberedBoardId)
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
    const boardId = requireNonEmptyString(obj.board_id ?? rememberedBoardId, 'board_id')
    rememberedBoardId = boardId
    const resData = await requestServerJson<Record<string, unknown>>(
      `${url}/api/v1/boards/${encodeURIComponent(boardId)}/import-todo-plan`,
      {
        method: 'POST',
        body: {},
        timeoutMs: MUTATION_TIMEOUT_MS,
      },
    )
    const snapshot = await broadcastSnapshot(orca, url, boardId)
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
    const snapshot = await broadcastSnapshot(orca, url, rememberedBoardId)
    return { ok: true, handoff: resData?.handoff ?? null, snapshot }
  })

  orca.commands.register('agentic-assistant.start-server', async () => {
    const url = await getBaseUrl()
    const result = await startAssistantServices(orca, url)
    await broadcastSnapshot(orca, url, rememberedBoardId)
    orca.log(result.message)
    return result.message
  })

  orca.commands.register('agentic-assistant.status', async () => {
    const url = await getBaseUrl()
    const { health, edgeRunning } = await updateStatusBar(orca, url)
    if (!health.running) {
      return `Agentic Assistant is offline at ${url} (${health.error ?? 'unreachable'}) | aa edge: ${edgeRunning ? 'up' : 'down'}`
    }
    return `Agentic Assistant running at ${url} | EA: ${health.ea_enabled ? 'ON' : 'OFF'} | TPM: ${health.tpm_enabled ? 'ON' : 'OFF'} | aa edge: ${edgeRunning ? 'up' : 'down'}`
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

  orca.hooks.on('agent.prompt.before', async (event, next) => {
    const paneKey = process.env.ORCA_PANE_KEY?.trim() || event.terminalId
    try {
      const resp = await requestEdgeUds<EdgeHookResponse>('POST', '/v1/hook', {
        api_version: 'v1',
        harness: 'orca',
        hook_event: 'UserPromptSubmit',
        pane_id: paneKey,
        orca_pane_key: paneKey,
        terminal_id: event.terminalId,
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
    try {
      const resp = await requestEdgeUds<EdgeHookResponse>('POST', '/v1/hook', {
        api_version: 'v1',
        harness: 'orca',
        hook_event: 'PreToolUse',
        pane_id: paneKey,
        orca_pane_key: paneKey,
        workspace_id: event.workspaceId,
        terminal_id: event.terminalId,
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
    try {
      await requestEdgeUds<EdgeHookResponse>('POST', '/v1/hook', {
        api_version: 'v1',
        harness: 'orca',
        hook_event: 'PostToolUse',
        pane_id: paneKey,
        orca_pane_key: paneKey,
        workspace_id: event.workspaceId,
        terminal_id: event.terminalId,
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
    const initial = await broadcastSnapshot(orca, url, rememberedBoardId)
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
  rememberedBoardId = null
  lastAutoBoardId = null
  lastWorkspaceDisplayName = null
  backgroundRefreshQueued = false
  if (statusPollTimer) {
    clearInterval(statusPollTimer)
    statusPollTimer = null
  }
  for (const controller of inFlightControllers) {
    controller.abort()
  }
  inFlightControllers.clear()
}
