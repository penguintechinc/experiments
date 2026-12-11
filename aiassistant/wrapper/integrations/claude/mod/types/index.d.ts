export type KanbanBoard = {
  id: string
  name: string
  repo?: string | null
}

export type KanbanTask = {
  id: string
  board_id: string
  title: string
  description?: string
  plan?: string
  status: string
  assigned_to?: string | null
  priority?: string | null
  branch?: string | null
  touched_paths?: string[]
  completed_age_secs?: number | null
  expires_in_secs?: number | null
  created_at?: string
  updated_at?: string
}

export type KanbanNote = {
  id: string
  task_id: string
  author: string
  kind: string
  content: string
  created_at?: string | null
}

export type HandoffItem = {
  id: string
  title: string
  summary: string
  from_pane_id?: string | null
  to_pane_id?: string | null
  from_harness?: number | string | null
  to_harness?: number | string | null
  status_code?: number | string | null
  next_steps?: string[]
  open_files?: string[]
  created_at_unix_ms?: number | null
}

export type PaneActivity = {
  id: string
  pane_id: string
  harness_kind: number | string
  activity_kind: string
  summary: string
  active_file_path?: string | null
  git_branch?: string | null
  occurred_at_unix_ms?: number | null
}

export type AssistantSnapshot = {
  url: string
  online: boolean
  ea_enabled: boolean
  tpm_enabled: boolean
  error?: string
  warnings: string[]
  updatedAt?: string
  nowMs?: number
  done_retention_secs?: number
  activeBoardName?: string
  boards: KanbanBoard[]
  tasks: KanbanTask[]
  notes: KanbanNote[]
  handoffs: HandoffItem[]
  activities: PaneActivity[]
}

declare module 'claude-code' {
  interface PluginState {
    'agentic-assistant-panel': {
      snapshot: Shaped<AssistantSnapshot>
    }
  }
}
