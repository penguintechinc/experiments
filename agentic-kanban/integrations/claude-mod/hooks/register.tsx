import { atom, read, update } from 'claude-code'
import type { Register } from 'claude-code'

import type { BoardSnapshot, KanbanBoard, KanbanNote, KanbanTask } from '../types'

const PANE = 'agentic-kanban-panel'
const DEFAULT_URL = 'http://127.0.0.1:3847'
const DEFAULT_POLL_MS = 10_000
const CONTROL = /\x1b\[[0-?]*[ -\/]*[@-~]|\x1b\][^\x07]*(\x07|\x1b\\)|[\u0000-\u001f\u007f-\u009f]/g
const MAX_LEN = 120

declare const process: { env?: Record<string, string | undefined> } | undefined
declare function fetch(input: string, init?: { signal?: unknown }): Promise<{ ok: boolean; status: number; json(): Promise<unknown> }>
declare function setInterval(handler: () => void, ms: number): unknown

function resolveBoardUrl(): string {
  const raw = process?.env?.AGENTIC_KANBAN_URL?.trim() || DEFAULT_URL
  return raw.replace(/\/+$/, '')
}

function resolvePollMs(): number {
  const parsed = Number(process?.env?.AGENTIC_KANBAN_POLL_MS ?? DEFAULT_POLL_MS)
  return Number.isFinite(parsed) && parsed >= 2_000 ? parsed : DEFAULT_POLL_MS
}

const INITIAL_SNAPSHOT: BoardSnapshot = {
  url: resolveBoardUrl(),
  online: false,
  boards: [],
  tasks: [],
  notes: [],
}

const snapshot = atom(
  { plugin: 'agentic-kanban-panel', key: 'snapshot' } as const,
  INITIAL_SNAPSHOT,
  { shape: 'kanban-snapshot-1' },
)

/** Strips ANSI escape sequences and control characters so untrusted board text renders safely. */
export function sanitize(text: unknown, maxLen = MAX_LEN): string {
  const clean = String(text ?? '').replace(CONTROL, '').replace(/\s+/g, ' ').trim()
  return clean.length > maxLen ? `${clean.slice(0, maxLen - 1)}…` : clean
}

async function fetchJson<T>(url: string): Promise<T> {
  const res = await fetch(url)
  if (!res.ok) {
    throw new Error(`HTTP ${res.status}`)
  }
  return (await res.json()) as T
}

/** Pulls the latest boards, tasks, and recent handoff notes from the local agentic-kanban server. */
async function fetchSnapshot(): Promise<BoardSnapshot> {
  const url = resolveBoardUrl()
  try {
    const [boardsRes, tasksRes] = await Promise.all([
      fetchJson<{ boards?: KanbanBoard[] }>(`${url}/api/v1/boards`),
      fetchJson<{ tasks?: KanbanTask[] }>(`${url}/api/v1/tasks`),
    ])
    const boards = Array.isArray(boardsRes.boards) ? boardsRes.boards : []
    const tasks = Array.isArray(tasksRes.tasks) ? tasksRes.tasks : []

    const activeTask = tasks.find(t => t.status === 'in_progress') ?? tasks[0]
    let notes: KanbanNote[] = []
    if (activeTask) {
      try {
        const notesRes = await fetchJson<{ notes?: KanbanNote[] }>(`${url}/api/v1/tasks/${encodeURIComponent(activeTask.id)}/notes`)
        notes = Array.isArray(notesRes.notes) ? notesRes.notes.slice(-3) : []
      } catch {
        notes = []
      }
    }

    return {
      url,
      online: true,
      updatedAt: new Date().toISOString().slice(11, 19),
      boards,
      tasks,
      notes,
    }
  } catch (err) {
    return {
      url,
      online: false,
      error: sanitize(err instanceof Error ? err.message : String(err), 80),
      boards: [],
      tasks: [],
      notes: [],
    }
  }
}

let pollerStarted = false

/** Registers the right-side Kanban panel, slash command, and live refresh hooks. */
export const register: Register = on => {
  const refresh = async ($: Parameters<Parameters<Register>[1]>[0]) => {
    const nextSnapshot = await fetchSnapshot()
    await update($, snapshot, () => nextSnapshot)
    return nextSnapshot
  }

  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: 'agentic-kanban',
      description: 'Open and refresh the Agentic Kanban right-side board panel',
    })
    void $.ui.open({ id: PANE, title: 'Kanban' })
    void refresh($)

    if (!pollerStarted) {
      pollerStarted = true
      setInterval(() => {
        void refresh($)
      }, resolvePollMs())
    }

    return next(e)
  })

  on('command.run', { command: 'agentic-kanban' }, async $ => {
    await $.ui.open({ id: PANE, title: 'Kanban' })
    const state = await refresh($)
    if (!state.online) {
      return { text: `Kanban panel opened (server offline at ${state.url}).` }
    }
    return { text: `Kanban panel opened (${state.tasks.length} tasks across ${state.boards.length} boards).` }
  })

  // Refresh immediately whenever an agentic-kanban MCP tool mutates tasks or notes.
  on('tool.call', { tool: /agentic-kanban/i }, async ($, e, next) => {
    const ran = await next(e)
    void refresh($)
    return ran
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text } = $.ui.resolve(e)
    const state = await read($, snapshot)
    const room = Math.max(3, Math.floor(((e.viewport?.rows ?? 24) - 10) / 2))

    const inProgress = state.tasks.filter(t => t.status === 'in_progress')
    const review = state.tasks.filter(t => t.status === 'review')
    const backlog = state.tasks.filter(t => t.status === 'backlog' || t.status === 'todo')
    const done = state.tasks.filter(t => t.status === 'done')

    return (
      <Box flexDirection="column">
        <Text bold>Agentic Kanban {state.online ? '●' : '○'}</Text>
        <Text dimColor>{sanitize(state.url, 60)}</Text>
        {!state.online && (
          <Text dimColor>Offline ({sanitize(state.error ?? 'start agentic-kanban serve', 60)})</Text>
        )}
        {state.online && (
          <>
            <Text dimColor>
              Todo {backlog.length} · Active {inProgress.length} · Review {review.length} · Done {done.length}
            </Text>
            <Text bold>In Progress</Text>
            {inProgress.length === 0 && <Text dimColor>none</Text>}
            {inProgress.slice(0, room).map(task => (
              <Text>
                ● {sanitize(task.title, 44)}
                {task.assignee ? ` [${sanitize(task.assignee, 16)}]` : ''}
              </Text>
            ))}
            <Text bold>Review</Text>
            {review.length === 0 && <Text dimColor>none</Text>}
            {review.slice(0, Math.max(2, Math.floor(room / 2))).map(task => (
              <Text>◐ {sanitize(task.title, 48)}</Text>
            ))}
            <Text bold>Handoff Notes</Text>
            {state.notes.length === 0 && <Text dimColor>no recent notes</Text>}
            {state.notes.slice(-3).map(note => (
              <Text>
                › {sanitize(note.author, 14)}: {sanitize(note.content, 48)}
              </Text>
            ))}
          </>
        )}
      </Box>
    )
  })
}
