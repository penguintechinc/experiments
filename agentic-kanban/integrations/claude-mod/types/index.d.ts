export type KanbanBoard = {
  id: string
  name: string
  repo?: string | null
}

export type KanbanTask = {
  id: string
  board_id: string
  title: string
  status: string
  assignee?: string | null
  priority?: string | null
}

export type KanbanNote = {
  id: string
  task_id: string
  author: string
  kind: string
  content: string
}

export type BoardSnapshot = {
  url: string
  online: boolean
  error?: string
  updatedAt?: string
  boards: KanbanBoard[]
  tasks: KanbanTask[]
  notes: KanbanNote[]
}

declare module 'claude-code' {
  interface PluginState {
    'agentic-kanban-panel': {
      snapshot: Shaped<BoardSnapshot>
    }
  }
}
