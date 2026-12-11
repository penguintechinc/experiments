import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type {
  AssistantSnapshot,
  HandoffItem,
  KanbanBoard,
  KanbanNote,
  KanbanTask,
  PaneActivity,
} from '../types/index.js'

const PANE = 'agentic-assistant-panel'
const DEFAULT_URL = 'http://127.0.0.1:3847'
const DEFAULT_POLL_MS = 4_000
const REFRESH_THROTTLE_MS = 1_500
const DEFAULT_DONE_RETENTION_SECS = 300
const TOOL_IMMEDIATE = /agentic[-_]?assistant|agentic[-_]?kanban|kanban|mem0/i
const CONTROL = /\x1b\[[0-?]*[ -\/]*[@-~]|\x1b\][^\x07]*(\x07|\x1b\\)|[\u0000-\u001f\u007f-\u009f]/g
const MAX_LEN = 120

const INITIAL_SNAPSHOT: AssistantSnapshot = {
  url: DEFAULT_URL,
  online: false,
  ea_enabled: true,
  tpm_enabled: true,
  warnings: [],
  done_retention_secs: DEFAULT_DONE_RETENTION_SECS,
  boards: [],
  tasks: [],
  notes: [],
  handoffs: [],
  activities: [],
}

const snapshot = atom(
  { plugin: 'agentic-assistant-panel', key: 'snapshot' } as const,
  INITIAL_SNAPSHOT,
  { shape: 'assistant-snapshot-1' },
)

type HealthEnvelope = {
  status?: unknown
  ea_enabled?: unknown
  tpm_enabled?: unknown
}

type StatusEnvelope = {
  ea_enabled?: unknown
  tpm_enabled?: unknown
}

/**
 * Strips ANSI escape sequences and control characters so untrusted workspace,
 * task, or handoff text renders safely inside the terminal pane.
 */
export function sanitize(text: unknown, maxLen = MAX_LEN): string {
  const clean = String(text ?? '')
    .replace(/[\r\n\t]+/g, ' ')
    .replace(CONTROL, '')
    .replace(/\s+/g, ' ')
    .trim()
  return clean.length > maxLen ? `${clean.slice(0, maxLen - 1)}…` : clean
}

/**
 * Determines whether a `done` task remains within the retention window and
 * returns a compact countdown label (e.g. `4m left` or `45s left`), `''` when
 * retention age-off is disabled or no timing metadata is present, or `null`
 * once the task has aged out.
 */
export function formatDoneRemaining(
  task: KanbanTask,
  nowMs: number,
  retentionSecs = DEFAULT_DONE_RETENTION_SECS,
  snapshotNowMs?: number,
): string | null {
  if (task.status !== undefined && task.status !== 'done') {
    return null
  }
  if (!Number.isFinite(retentionSecs) || retentionSecs <= 0) {
    return ''
  }

  const elapsedSinceSnapshot =
    snapshotNowMs !== undefined && Number.isFinite(snapshotNowMs)
      ? Math.max(0, (nowMs - snapshotNowMs) / 1000)
      : 0

  let remainingSecs: number | null = null
  if (typeof task.expires_in_secs === 'number' && Number.isFinite(task.expires_in_secs)) {
    remainingSecs = task.expires_in_secs - elapsedSinceSnapshot
  } else if (typeof task.completed_age_secs === 'number' && Number.isFinite(task.completed_age_secs)) {
    remainingSecs = retentionSecs - (task.completed_age_secs + elapsedSinceSnapshot)
  } else if (typeof task.updated_at === 'string' && task.updated_at.trim().length > 0) {
    const updatedMs = Date.parse(task.updated_at)
    if (Number.isFinite(updatedMs)) {
      const ageSecs = Math.max(0, (nowMs - updatedMs) / 1000)
      remainingSecs = retentionSecs - ageSecs
    }
  }

  if (remainingSecs === null) {
    return ''
  }
  if (remainingSecs <= 0) {
    return null
  }

  const secs = Math.ceil(remainingSecs)
  if (secs < 60) {
    return `${secs}s left`
  }
  return `${Math.ceil(secs / 60)}m left`
}

function formatHarnessLabel(kind: number | string | null | undefined): string {
  if (typeof kind === 'string' && kind.trim().length > 0) {
    return kind.trim()
  }
  switch (kind) {
    case 1:
      return 'claude'
    case 2:
      return 'agy'
    case 3:
      return 'codex'
    case 4:
      return 'opencode'
    case 5:
      return 'cursor'
    default:
      return 'pane'
  }
}

async function resolveServerUrl($: EngineInterface): Promise<string> {
  const primary = await $.env.get('AGENTIC_ASSISTANT_URL')
  const secondary = await $.env.get('AA_HTTP_URL')
  const legacy = await $.env.get('AGENTIC_KANBAN_URL')
  const raw = (primary ?? secondary ?? legacy ?? DEFAULT_URL).trim()
  return (raw || DEFAULT_URL).replace(/\/+$/, '')
}

async function resolvePollMs($: EngineInterface): Promise<number> {
  const raw = await $.env.get('AGENTIC_ASSISTANT_POLL_MS')
  const parsed = Number(raw ?? DEFAULT_POLL_MS)
  return Number.isFinite(parsed) && parsed >= 2_000 ? parsed : DEFAULT_POLL_MS
}

async function fetchJson<T>($: EngineInterface, url: string): Promise<T> {
  const res = await $.http.fetch(url, { method: 'GET', timeoutMs: 2_500 })
  if (!res.ok) {
    throw new Error(`HTTP ${res.status}`)
  }
  return JSON.parse(res.text) as T
}

function assertArrayEnvelope<T>(obj: unknown, key: string): T[] {
  if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
    throw new Error(`Invalid DTO envelope for ${key}: expected object`)
  }
  const value = (obj as Record<string, unknown>)[key]
  if (!Array.isArray(value)) {
    throw new Error(`Invalid DTO envelope for ${key}: missing array`)
  }
  return value as T[]
}

/**
 * Fetches live health, EA/TPM mode flags, Kanban boards/tasks, active panes,
 * inbound handoffs, and recent task notes from the local aa-server HTTP bridge.
 */
async function fetchSnapshot($: EngineInterface): Promise<AssistantSnapshot> {
  const url = await resolveServerUrl($)
  const warnings: string[] = []
  try {
    const [healthRes, boardsRaw, tasksRaw] = await Promise.all([
      fetchJson<HealthEnvelope>($, `${url}/api/v1/health`),
      fetchJson<unknown>($, `${url}/api/v1/boards`),
      fetchJson<unknown>($, `${url}/api/v1/tasks`),
    ])

    if (healthRes.status !== 'ok') {
      throw new Error(`Unhealthy server status: ${String(healthRes.status ?? 'unknown')}`)
    }

    const boards = assertArrayEnvelope<KanbanBoard>(boardsRaw, 'boards')
    const tasks = assertArrayEnvelope<KanbanTask>(tasksRaw, 'tasks')
    const tasksEnvelope = tasksRaw as Record<string, unknown>
    const rawRetention = tasksEnvelope.done_retention_secs
    const doneRetentionSecs =
      typeof rawRetention === 'number' && Number.isFinite(rawRetention) && rawRetention >= 0
        ? rawRetention
        : DEFAULT_DONE_RETENTION_SECS
    const rawBoardName = boards[0]?.name
    const activeBoardName =
      typeof rawBoardName === 'string' && rawBoardName.trim().length > 0
        ? rawBoardName.trim()
        : undefined
    const nowMs = await $.clock.now()

    let eaEnabled = typeof healthRes.ea_enabled === 'boolean' ? healthRes.ea_enabled : true
    let tpmEnabled = typeof healthRes.tpm_enabled === 'boolean' ? healthRes.tpm_enabled : true

    const inProgress = tasks.filter(t => t.status === 'in_progress' || t.status === 'blocked')
    const doneVisible = tasks.filter(
      t => t.status === 'done' && formatDoneRemaining(t, nowMs, doneRetentionSecs) !== null,
    )
    const review = tasks.filter(t => t.status === 'review' || t.status === 'in_review')
    const activeTask = inProgress[0] ?? doneVisible[0] ?? review[0] ?? tasks[0]

    const [statusResult, handoffsResult, activitiesResult, notesResult] = await Promise.allSettled([
      typeof healthRes.ea_enabled === 'boolean' && typeof healthRes.tpm_enabled === 'boolean'
        ? Promise.resolve<StatusEnvelope | null>(null)
        : fetchJson<StatusEnvelope>($, `${url}/api/v1/status`),
      fetchJson<unknown>($, `${url}/api/v1/handoffs`),
      fetchJson<unknown>($, `${url}/api/v1/activities`),
      activeTask
        ? fetchJson<unknown>($, `${url}/api/v1/tasks/${encodeURIComponent(activeTask.id)}/notes`)
        : Promise.resolve<unknown>(null),
    ])

    if (statusResult.status === 'fulfilled' && statusResult.value) {
      if (typeof statusResult.value.ea_enabled === 'boolean') {
        eaEnabled = statusResult.value.ea_enabled
      }
      if (typeof statusResult.value.tpm_enabled === 'boolean') {
        tpmEnabled = statusResult.value.tpm_enabled
      }
    } else if (statusResult.status === 'rejected') {
      warnings.push(`status: ${sanitize(statusResult.reason, 48)}`)
    }

    let handoffs: HandoffItem[] = []
    if (handoffsResult.status === 'fulfilled') {
      try {
        handoffs = assertArrayEnvelope<HandoffItem>(handoffsResult.value, 'handoffs')
      } catch (err) {
        warnings.push(sanitize(err instanceof Error ? err.message : String(err), 64))
      }
    } else {
      warnings.push(`handoffs: ${sanitize(handoffsResult.reason, 48)}`)
    }

    let activities: PaneActivity[] = []
    if (activitiesResult.status === 'fulfilled') {
      try {
        activities = assertArrayEnvelope<PaneActivity>(activitiesResult.value, 'activities')
      } catch (err) {
        warnings.push(sanitize(err instanceof Error ? err.message : String(err), 64))
      }
    } else {
      warnings.push(`activities: ${sanitize(activitiesResult.reason, 48)}`)
    }

    let notes: KanbanNote[] = []
    if (notesResult.status === 'fulfilled' && notesResult.value !== null) {
      try {
        notes = assertArrayEnvelope<KanbanNote>(notesResult.value, 'notes').slice(-3)
      } catch (err) {
        warnings.push(sanitize(err instanceof Error ? err.message : String(err), 64))
      }
    } else if (notesResult.status === 'rejected') {
      warnings.push(`notes: ${sanitize(notesResult.reason, 48)}`)
    }

    return {
      url,
      online: true,
      ea_enabled: eaEnabled,
      tpm_enabled: tpmEnabled,
      warnings,
      updatedAt: new Date(nowMs).toISOString().slice(11, 19),
      nowMs,
      done_retention_secs: doneRetentionSecs,
      activeBoardName,
      boards,
      tasks,
      notes,
      handoffs,
      activities,
    }
  } catch (err) {
    return {
      url,
      online: false,
      ea_enabled: false,
      tpm_enabled: false,
      error: sanitize(err instanceof Error ? err.message : String(err), 80),
      warnings,
      done_retention_secs: DEFAULT_DONE_RETENTION_SECS,
      boards: [],
      tasks: [],
      notes: [],
      handoffs: [],
      activities: [],
    }
  }
}

type LaneCardItem = {
  text: string
  color?: string
}

type UiKit = ReturnType<EngineInterface['ui']['resolve']>

function formatStandardCard(task: KanbanTask, marker: string, titleMax: number): LaneCardItem {
  const title = sanitize(task.title, titleMax)
  const branch = task.branch ? ` [${sanitize(task.branch, 18)}]` : ''
  const assignee = task.assigned_to ? ` [${sanitize(task.assigned_to, 16)}]` : ''
  const blocked = task.status === 'blocked' ? ' [blocked]' : ''
  return {
    text: `${marker} ${title}${branch}${assignee}${blocked}`,
    color: task.status === 'blocked' ? 'yellow' : undefined,
  }
}

function formatDoneCard(task: KanbanTask, remaining: string, titleMax: number): LaneCardItem {
  const title = sanitize(task.title, titleMax)
  const ttl = remaining ? ` (${remaining})` : ''
  const assignee = task.assigned_to ? ` [${sanitize(task.assigned_to, 16)}]` : ''
  return {
    text: `✓ ${title}${ttl}${assignee}`,
    color: 'green',
  }
}

function renderLane(
  ui: UiKit,
  opts: {
    title: string
    color: string
    items: LaneCardItem[]
    limit: number
    bordered: boolean
  },
) {
  const { Box, Text } = ui
  const visible = opts.items.slice(0, opts.limit)
  const overflow = Math.max(0, opts.items.length - visible.length)
  const inner = (
    <Box flexDirection="column">
      <Text bold color={opts.color}>
        {`${opts.title} (${opts.items.length})`}
      </Text>
      {visible.length === 0 && <Text dimColor>none</Text>}
      {visible.map(item =>
        item.color ? (
          <Text color={item.color} wrap="truncate-end">
            {item.text}
          </Text>
        ) : (
          <Text wrap="truncate-end">{item.text}</Text>
        ),
      )}
      {overflow > 0 && <Text dimColor>{`+${overflow} more`}</Text>}
    </Box>
  )

  if (opts.bordered) {
    return (
      <Box
        flexDirection="column"
        width="100%"
        borderStyle="round"
        borderColor={opts.color}
        paddingX={1}
      >
        {inner}
      </Box>
    )
  }

  return inner
}

let refreshInFlight: Promise<AssistantSnapshot> | null = null
let refreshQueued = false
let lastRefreshMs = -Infinity

/**
 * Refreshes the shared AssistantSnapshot atom from aa-server and returns the
 * updated state for callers and pane rendering.
 */
async function refreshSnapshot($: EngineInterface): Promise<AssistantSnapshot> {
  const nextSnapshot = await fetchSnapshot($)
  if (typeof nextSnapshot.nowMs === 'number') {
    lastRefreshMs = nextSnapshot.nowMs
  }
  await update($, snapshot, () => nextSnapshot)
  return nextSnapshot
}

/**
 * Schedules a non-blocking snapshot refresh, coalescing concurrent runs and
 * throttling non-board tool calls to at most once every REFRESH_THROTTLE_MS.
 */
async function scheduleRefresh($: EngineInterface, immediate: boolean): Promise<void> {
  if (refreshInFlight) {
    if (immediate) {
      refreshQueued = true
    }
    return
  }

  const now = await $.clock.now()
  if (!immediate && now - lastRefreshMs < REFRESH_THROTTLE_MS) {
    return
  }
  lastRefreshMs = now

  refreshInFlight = refreshSnapshot($)
  try {
    await refreshInFlight
  } finally {
    refreshInFlight = null
  }

  if (refreshQueued) {
    refreshQueued = false
    await scheduleRefresh($, true)
  }
}

let pollerStarted = false

/**
 * Registers the right-side Agentic Assistant Kanban panel, `/agentic-assistant`
 * command, turn/tool refresh hooks, and periodic background poller.
 */
export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: 'agentic-assistant',
      description: 'Open and refresh the Agentic Assistant (EA + TPM + Kanban) right-side panel',
    })
    void $.ui.open({ id: PANE, title: 'Assistant' })
    void scheduleRefresh($, true)

    if (!pollerStarted) {
      pollerStarted = true
      const pollMs = await resolvePollMs($)
      $.clock.every(pollMs, () => {
        void scheduleRefresh($, true)
      })
    }

    return next(e)
  })

  on('command.run', { command: 'agentic-assistant' }, async $ => {
    await $.ui.open({ id: PANE, title: 'Assistant' })
    const state = await refreshSnapshot($)
    if (!state.online) {
      return {
        text: `Agentic Assistant panel opened (offline at ${state.url}: ${state.error ?? 'start aa-server'}).`,
      }
    }
    const modeLabel = `EA:${state.ea_enabled ? 'on' : 'off'} TPM:${state.tpm_enabled ? 'on' : 'off'}`
    return {
      text: `Agentic Assistant panel opened (${modeLabel} | ${state.tasks.length} tasks, ${state.activities.length} panes, ${state.handoffs.length} handoffs).`,
    }
  })

  on('prompt.submit', async ($, e, next) => {
    const submitted = await next(e)
    void scheduleRefresh($, true)
    return submitted
  })

  on('agent.report', async ($, e, next) => {
    const reported = await next(e)
    void scheduleRefresh($, true)
    return reported
  })

  on('tool.call', async ($, e, next) => {
    const ran = await next(e)
    void scheduleRefresh($, TOOL_IMMEDIATE.test(e.tool))
    return ran
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const ui = $.ui.resolve(e)
    const { Box, Text } = ui
    const state = await read($, snapshot)
    const columns = e.viewport?.columns ?? 80
    const rows = e.viewport?.rows ?? 32
    const titleMax = Math.max(28, Math.min(72, columns - 22))
    const renderNowMs = state.online ? await $.clock.now() : (state.nowMs ?? 0)
    const retentionSecs = state.done_retention_secs ?? DEFAULT_DONE_RETENTION_SECS

    const todoTasks = state.tasks.filter(t => t.status === 'backlog' || t.status === 'todo')
    const activeTasks = state.tasks.filter(t => t.status === 'in_progress' || t.status === 'blocked')
    const reviewTasks = state.tasks.filter(t => t.status === 'review' || t.status === 'in_review')
    const doneEntries = state.tasks
      .filter(t => t.status === 'done')
      .map(task => ({
        task,
        remaining: formatDoneRemaining(task, renderNowMs, retentionSecs, state.nowMs),
      }))
      .filter((entry): entry is { task: KanbanTask; remaining: string } => entry.remaining !== null)

    const visibleTasks = [...activeTasks, ...reviewTasks, ...todoTasks, ...doneEntries.map(d => d.task)]
    const planTask = visibleTasks.find(
      t => (typeof t.plan === 'string' && t.plan.trim().length > 0) || t.title.includes('[PLAN]'),
    )

    const todoItems = todoTasks.map(t => formatStandardCard(t, '○', titleMax))
    const activeItems = activeTasks.map(t => formatStandardCard(t, '●', titleMax))
    const reviewItems = reviewTasks.map(t => formatStandardCard(t, '◐', titleMax))
    const doneItems = doneEntries.map(entry => formatDoneCard(entry.task, entry.remaining, titleMax))

    const boardBudget = Math.max(8, rows - 12)
    const nonEmptyCount = Math.max(
      1,
      [todoItems, activeItems, reviewItems, doneItems].filter(arr => arr.length > 0).length,
    )
    const borderedRows = rows >= 28
    const laneLimit = Math.max(2, Math.floor((boardBudget - (borderedRows ? 8 : 4)) / nonEmptyCount))
    const bottomLimit = Math.max(1, Math.min(3, Math.floor((rows - 12) / 6)))

    return (
      <Box flexDirection="column">
        <Box flexDirection="row" flexWrap="wrap" justifyContent="space-between" gap={1}>
          <Text bold color={state.online ? 'green' : 'yellow'}>
            {`Agentic Kanban ${state.online ? '●' : '○'}${state.activeBoardName ? ` · ${sanitize(state.activeBoardName, 24)}` : ''}`}
          </Text>
          <Text bold color={state.online ? 'cyan' : 'gray'}>
            {`EA: ${state.ea_enabled ? 'ON' : 'OFF'} · TPM: ${state.tpm_enabled ? 'ON' : 'OFF'}`}
          </Text>
        </Box>
        <Text dimColor>
          {`${sanitize(state.url, 44)}${state.updatedAt ? ` · ${state.updatedAt}` : ''}`}
        </Text>

        {!state.online && (
          <Text color="red">
            {`Offline (${sanitize(state.error ?? 'start aa-server on 127.0.0.1:3847', 64)})`}
          </Text>
        )}

        {state.online && (
          <Box flexDirection="column">
            {state.warnings.length > 0 && (
              <Text color="yellow">
                {`⚠ ${sanitize(state.warnings[0], 64)}`}
              </Text>
            )}

            {planTask && (
              <Text color="magenta" wrap="truncate-end">
                {`Plan: ${sanitize(planTask.title, 64)}`}
              </Text>
            )}

            <Text dimColor>
              {`Todo ${todoTasks.length} · Active ${activeTasks.length} · Review ${reviewTasks.length} · Done (5m) ${doneEntries.length}`}
            </Text>

            <Box flexDirection="column">
              {renderLane(ui, {
                title: 'Todo',
                color: 'gray',
                items: todoItems,
                limit: laneLimit,
                bordered: borderedRows,
              })}
              {renderLane(ui, {
                title: 'In Progress',
                color: 'cyan',
                items: activeItems,
                limit: laneLimit,
                bordered: borderedRows,
              })}
              {renderLane(ui, {
                title: 'Review',
                color: 'yellow',
                items: reviewItems,
                limit: laneLimit,
                bordered: borderedRows,
              })}
              {renderLane(ui, {
                title: 'Done (5m)',
                color: 'green',
                items: doneItems,
                limit: laneLimit,
                bordered: borderedRows,
              })}
            </Box>

            <Text bold>{`Active Panes (${state.activities.length})`}</Text>
            {state.activities.length === 0 && <Text dimColor>no active panes</Text>}
            {state.activities.slice(0, bottomLimit).map(act => (
              <Text wrap="truncate-end">
                {`▸ ${sanitize(formatHarnessLabel(act.harness_kind), 10)}: ${sanitize(act.summary || act.active_file_path || act.activity_kind, 48)}`}
              </Text>
            ))}

            <Text bold>{`Inbound Handoffs (${state.handoffs.length})`}</Text>
            {state.handoffs.length === 0 && <Text dimColor>no pending handoffs</Text>}
            {state.handoffs.slice(0, bottomLimit).map(handoff => (
              <Text wrap="truncate-end">
                {`⇄ ${sanitize(handoff.title || handoff.summary, 52)}`}
              </Text>
            ))}

            <Text bold>Recent Notes</Text>
            {state.notes.length === 0 && <Text dimColor>no recent notes</Text>}
            {state.notes.slice(-bottomLimit).map(note => (
              <Text wrap="truncate-end">
                {`› ${sanitize(note.author, 14)}: ${sanitize(note.content, 48)}`}
              </Text>
            ))}
          </Box>
        )}
      </Box>
    )
  })
}
