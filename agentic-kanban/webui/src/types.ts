export type TaskStatus = 'backlog' | 'todo' | 'in_progress' | 'review' | 'done';

export type TaskPriority = 'low' | 'medium' | 'high' | 'urgent';

export type AgentProvider = 'claude' | 'agy' | 'codex' | 'human' | 'unassigned';

export type NoteKind = 'handoff' | 'plan' | 'blocker' | 'review' | 'note';

export interface Board {
  id: string;
  name: string;
  repo?: string | null;
  gh_project_number?: number | null;
  gh_org?: string | null;
  created_at: string;
  updated_at: string;
}

export interface Task {
  id: string;
  board_id: string;
  title: string;
  description: string;
  plan: string;
  status: TaskStatus;
  priority: TaskPriority;
  assigned_to: string;
  branch?: string | null;
  gh_item_id?: string | null;
  gh_issue_number?: number | null;
  created_at: string;
  updated_at: string;
}

export interface Note {
  id: string;
  task_id: string;
  author: string;
  kind: NoteKind;
  content: string;
  created_at: string;
}

export interface CreateBoardInput {
  name: string;
  repo?: string;
  gh_org?: string;
  gh_project_number?: number;
}

export interface CreateTaskInput {
  board_id: string;
  title: string;
  description?: string;
  plan?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  assigned_to?: string;
  branch?: string;
}

export interface UpdateTaskInput {
  title?: string;
  description?: string;
  plan?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  assigned_to?: string;
  branch?: string | null;
}

export interface CreateNoteInput {
  author: string;
  kind?: NoteKind;
  content: string;
}

export interface SyncResult {
  ok: boolean;
  unconfigured?: boolean;
  message: string;
}

export const COLUMNS: { id: TaskStatus; label: string; accent: string }[] = [
  { id: 'backlog', label: 'Backlog', accent: '#64748b' },
  { id: 'todo', label: 'To Do', accent: '#3b82f6' },
  { id: 'in_progress', label: 'In Progress', accent: '#f59e0b' },
  { id: 'review', label: 'Review', accent: '#a855f7' },
  { id: 'done', label: 'Done', accent: '#10b981' },
];

export const PRIORITIES: TaskPriority[] = ['low', 'medium', 'high', 'urgent'];

export const AGENT_PROVIDERS: AgentProvider[] = [
  'claude',
  'agy',
  'codex',
  'human',
  'unassigned',
];

export const NOTE_KINDS: NoteKind[] = ['handoff', 'plan', 'blocker', 'review', 'note'];
