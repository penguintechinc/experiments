/**
 * Typed HTTP/WebSocket API client for the `aa-server` localhost bridge (/api/v1 and /ws).
 * Strictly unwraps every Rust DTO response envelope and fails loudly on malformed shapes.
 */

import {
  normalizeTaskStatus,
  type AckHandoffInput,
  type Board,
  type CreateBoardInput,
  type CreateHandoffInput,
  type CreateLessonInput,
  type CreateMemoryInput,
  type CreateNoteInput,
  type CreateRuleInput,
  type CreateTaskInput,
  type DistillRunResult,
  type DocWatch,
  type Handoff,
  type HealthResponse,
  type MemoriesResult,
  type MemoryEdge,
  type MemoryRecord,
  type ModesStatus,
  type Note,
  type PaneActivity,
  type RuleProposal,
  type RuleRecord,
  type RulesAndWatches,
  type ScopeLevel,
  type SkillPackage,
  type SkillsOverview,
  type SyncResult,
  type Task,
  type UpdateModesInput,
  type UpdateTaskInput,
} from './types';

const API_BASE = '/api/v1';

/** WebSocket connection lifecycle state. */
export type WsStatus = 'connecting' | 'connected' | 'disconnected';

function asRecord(value: unknown, context: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error(`Invalid API response for ${context}: expected JSON object envelope`);
  }
  return value as Record<string, unknown>;
}

function unwrapArray<T>(envelope: unknown, key: string, context: string): T[] {
  const obj = asRecord(envelope, context);
  const items = obj[key];
  if (!Array.isArray(items)) {
    throw new Error(`Invalid API response for ${context}: missing "${key}" array`);
  }
  return items as T[];
}

function unwrapEntity<T>(envelope: unknown, key: string, context: string): T {
  const obj = asRecord(envelope, context);
  const entity = obj[key];
  if (!entity || typeof entity !== 'object' || Array.isArray(entity)) {
    throw new Error(`Invalid API response for ${context}: missing "${key}" object`);
  }
  return entity as T;
}

async function parseErrorMessage(res: Response): Promise<string> {
  const text = await res.text().catch(() => '');
  if (!text) return `Request failed with status ${res.status}`;
  try {
    const parsed = JSON.parse(text) as { error?: unknown; message?: unknown };
    if (typeof parsed.error === 'string' && parsed.error.trim()) return parsed.error;
    if (typeof parsed.message === 'string' && parsed.message.trim()) return parsed.message;
  } catch {
    // Non-JSON error body; fall back to raw response text below.
  }
  return text;
}

async function requestEnvelope<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${API_BASE}${path}`, {
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
    ...init,
  });

  if (!res.ok) {
    throw new Error(await parseErrorMessage(res));
  }

  if (res.status === 204) {
    return undefined as T;
  }

  return (await res.json()) as T;
}

function normalizeTaskDto(task: Task): Task {
  return {
    ...task,
    status: normalizeTaskStatus(task.status),
  };
}

/**
 * Fetches server health status from GET /api/v1/health.
 */
export async function getHealth(): Promise<HealthResponse> {
  const raw = await requestEnvelope<unknown>('/health');
  const obj = asRecord(raw, 'GET /health');
  if (typeof obj.status !== 'string') {
    throw new Error('Invalid API response for GET /health: missing "status" string');
  }
  return obj as unknown as HealthResponse;
}

/**
 * Fetches active EA/TPM modes and auth/scope metadata from GET /api/v1/modes.
 */
export async function getModes(): Promise<ModesStatus> {
  const raw = await requestEnvelope<unknown>('/modes');
  const obj = asRecord(raw, 'GET /modes');
  const modesObj = asRecord(obj.modes, 'GET /modes.modes');
  if (typeof modesObj.ea !== 'boolean' || typeof modesObj.tpm !== 'boolean') {
    throw new Error('Invalid API response for GET /modes: modes.ea and modes.tpm must be booleans');
  }
  return {
    modes: { ea: modesObj.ea, tpm: modesObj.tpm },
    auth_mode: typeof obj.auth_mode === 'string' ? obj.auth_mode : 'local',
    tenant: typeof obj.tenant === 'string' ? obj.tenant : 'default',
    team: typeof obj.team === 'string' ? obj.team : 'default',
  };
}

/**
 * Mutates independent EA and/or TPM modes via PATCH /api/v1/modes.
 */
export async function updateModes(patch: UpdateModesInput): Promise<ModesStatus> {
  const raw = await requestEnvelope<unknown>('/modes', {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
  const obj = asRecord(raw, 'PATCH /modes');
  const modesObj = asRecord(obj.modes, 'PATCH /modes.modes');
  if (typeof modesObj.ea !== 'boolean' || typeof modesObj.tpm !== 'boolean') {
    throw new Error('Invalid API response for PATCH /modes: modes.ea and modes.tpm must be booleans');
  }
  return {
    modes: { ea: modesObj.ea, tpm: modesObj.tpm },
    auth_mode: typeof obj.auth_mode === 'string' ? obj.auth_mode : 'local',
    tenant: typeof obj.tenant === 'string' ? obj.tenant : 'default',
    team: typeof obj.team === 'string' ? obj.team : 'default',
  };
}

/**
 * Lists Kanban boards from GET /api/v1/boards (`{ boards: Board[] }`).
 */
export async function listBoards(): Promise<Board[]> {
  const raw = await requestEnvelope<unknown>('/boards');
  return unwrapArray<Board>(raw, 'boards', 'GET /boards');
}

/**
 * Creates a Kanban board via POST /api/v1/boards (`{ board: Board }`).
 */
export async function createBoard(input: CreateBoardInput): Promise<Board> {
  const raw = await requestEnvelope<unknown>('/boards', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<Board>(raw, 'board', 'POST /boards');
}

async function postBoardAction(
  path: string,
  unconfiguredMessage: string,
  defaultSuccessMessage: string
): Promise<SyncResult> {
  const res = await fetch(`${API_BASE}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
  });

  if (res.status === 404 || res.status === 501) {
    return {
      ok: false,
      unconfigured: true,
      message: unconfiguredMessage,
    };
  }

  if (!res.ok) {
    return {
      ok: false,
      message: await parseErrorMessage(res),
    };
  }

  const body = (await res.json().catch(() => null)) as Record<string, unknown> | null;
  const report =
    body && typeof body.report === 'object' && body.report !== null && !Array.isArray(body.report)
      ? (body.report as Record<string, unknown>)
      : null;
  const ok = body && typeof body.ok === 'boolean' ? body.ok : true;
  const message =
    (body && typeof body.message === 'string' && body.message.trim() ? body.message : null) ||
    (report && typeof report.summary === 'string' && report.summary.trim()
      ? report.summary
      : null) ||
    (ok ? defaultSuccessMessage : 'Board action reported failure.');

  return report ? { ok, message, report } : { ok, message };
}

/**
 * Triggers GitHub Projects synchronization for a board via POST /api/v1/boards/:id/sync.
 */
export function syncBoard(boardId: string): Promise<SyncResult> {
  return postBoardAction(
    `/boards/${encodeURIComponent(boardId)}/sync`,
    'GitHub Projects sync is not configured for this board.',
    'Synced with GitHub Projects v2.'
  );
}

/**
 * Imports workspace .TODO and .PLAN entries into a board via POST /api/v1/boards/:id/import-todo-plan.
 */
export function importTodoPlan(boardId: string): Promise<SyncResult> {
  return postBoardAction(
    `/boards/${encodeURIComponent(boardId)}/import-todo-plan`,
    'Workspace .TODO / .PLAN import is not configured for this board.',
    'Imported .TODO / .PLAN into board tasks.'
  );
}

/**
 * Lists Kanban tasks from GET /api/v1/tasks (`{ tasks: Task[] }`).
 */
export async function listTasks(params?: {
  board_id?: string;
  status?: string;
  assigned_to?: string;
}): Promise<Task[]> {
  const search = new URLSearchParams();
  if (params?.board_id) search.set('board_id', params.board_id);
  if (params?.status) search.set('status', params.status);
  if (params?.assigned_to) search.set('assigned_to', params.assigned_to);
  const qs = search.toString();
  const raw = await requestEnvelope<unknown>(`/tasks${qs ? `?${qs}` : ''}`);
  return unwrapArray<Task>(raw, 'tasks', 'GET /tasks').map(normalizeTaskDto);
}

/**
 * Creates a Kanban task via POST /api/v1/tasks (`{ task: Task }`).
 */
export async function createTask(input: CreateTaskInput): Promise<Task> {
  const raw = await requestEnvelope<unknown>('/tasks', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return normalizeTaskDto(unwrapEntity<Task>(raw, 'task', 'POST /tasks'));
}

/**
 * Patches an existing Kanban task via PATCH /api/v1/tasks/:id (`{ task: Task }`).
 */
export async function updateTask(id: string, patch: UpdateTaskInput): Promise<Task> {
  const raw = await requestEnvelope<unknown>(`/tasks/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
  return normalizeTaskDto(unwrapEntity<Task>(raw, 'task', 'PATCH /tasks/:id'));
}

/**
 * Deletes a Kanban task via DELETE /api/v1/tasks/:id.
 */
export async function deleteTask(id: string): Promise<void> {
  await requestEnvelope<unknown>(`/tasks/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
}

/**
 * Lists task handoff/status notes from GET /api/v1/tasks/:id/notes (`{ notes: Note[] }`).
 */
export async function listNotes(taskId: string): Promise<Note[]> {
  const raw = await requestEnvelope<unknown>(`/tasks/${encodeURIComponent(taskId)}/notes`);
  return unwrapArray<Note>(raw, 'notes', 'GET /tasks/:id/notes');
}

/**
 * Appends a note to a task via POST /api/v1/tasks/:id/notes (`{ note: Note }`).
 */
export async function createNote(taskId: string, input: CreateNoteInput): Promise<Note> {
  const raw = await requestEnvelope<unknown>(`/tasks/${encodeURIComponent(taskId)}/notes`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<Note>(raw, 'note', 'POST /tasks/:id/notes');
}

/**
 * Lists active and recent agent handoff packages from GET /api/v1/handoffs (`{ handoffs: Handoff[] }`).
 */
export async function listHandoffs(): Promise<Handoff[]> {
  const raw = await requestEnvelope<unknown>('/handoffs');
  return unwrapArray<Handoff>(raw, 'handoffs', 'GET /handoffs');
}

/**
 * Drops a new cross-pane agent handoff package via POST /api/v1/handoffs (`{ handoff: Handoff }`).
 */
export async function createHandoff(input: CreateHandoffInput): Promise<Handoff> {
  const raw = await requestEnvelope<unknown>('/handoffs', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<Handoff>(raw, 'handoff', 'POST /handoffs');
}

/**
 * Claims or acknowledges a handoff package via POST /api/v1/handoffs/:id/ack (`{ handoff: Handoff }`).
 */
export async function ackHandoff(id: string, input: AckHandoffInput = { action: 'ack' }): Promise<Handoff> {
  const raw = await requestEnvelope<unknown>(`/handoffs/${encodeURIComponent(id)}/ack`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<Handoff>(raw, 'handoff', 'POST /handoffs/:id/ack');
}

/**
 * Convenience wrapper to claim a handoff package for a target agent or pane via POST /api/v1/handoffs/:id/ack.
 */
export function claimHandoff(id: string, claimedBy?: string): Promise<Handoff> {
  return ackHandoff(id, { action: 'claim', claimed_by: claimedBy });
}

/**
 * Fetches live cross-pane activity entries from GET /api/v1/panes (`{ activities: PaneActivity[] }`).
 */
export async function listPanes(): Promise<PaneActivity[]> {
  const raw = await requestEnvelope<unknown>('/panes');
  return unwrapArray<PaneActivity>(raw, 'activities', 'GET /panes');
}

/**
 * Queries persisted memories and graph edges from GET /api/v1/memories (`{ memories, edges? }`).
 */
export async function listMemories(params?: {
  q?: string;
  kind?: string;
  scope?: ScopeLevel | '';
}): Promise<MemoriesResult> {
  const search = new URLSearchParams();
  if (params?.q?.trim()) search.set('q', params.q.trim());
  if (params?.kind && params.kind !== 'all') search.set('kind', params.kind);
  if (params?.scope) search.set('scope', params.scope);
  const qs = search.toString();
  const raw = await requestEnvelope<unknown>(`/memories${qs ? `?${qs}` : ''}`);
  const obj = asRecord(raw, 'GET /memories');
  const memories = unwrapArray<MemoryRecord>(obj, 'memories', 'GET /memories');
  let edges: MemoryEdge[] = [];
  if (obj.edges !== undefined) {
    if (!Array.isArray(obj.edges)) {
      throw new Error('Invalid API response for GET /memories: "edges" must be an array');
    }
    edges = obj.edges as MemoryEdge[];
  }
  return { memories, edges };
}

/**
 * Creates a preference or fact memory record via POST /api/v1/memories (`{ memory: MemoryRecord }`).
 */
export async function createMemory(input: CreateMemoryInput): Promise<MemoryRecord> {
  const raw = await requestEnvelope<unknown>('/memories', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<MemoryRecord>(raw, 'memory', 'POST /memories');
}

/**
 * Lists shared team lessons from GET /api/v1/lessons (`{ lessons: MemoryRecord[] }`).
 */
export async function listLessons(params?: { kind?: string; scope?: string }): Promise<MemoryRecord[]> {
  const search = new URLSearchParams();
  if (params?.kind && params.kind !== 'all') search.set('kind', params.kind);
  if (params?.scope) search.set('scope', params.scope);
  const qs = search.toString();
  const raw = await requestEnvelope<unknown>(`/lessons${qs ? `?${qs}` : ''}`);
  return unwrapArray<MemoryRecord>(raw, 'lessons', 'GET /lessons');
}

/**
 * Creates a shared team lesson via POST /api/v1/lessons (`{ lesson: MemoryRecord }`).
 */
export async function createLesson(input: CreateLessonInput): Promise<MemoryRecord> {
  const raw = await requestEnvelope<unknown>('/lessons', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<MemoryRecord>(raw, 'lesson', 'POST /lessons');
}

/**
 * Fetches architectural guardrail rules and doc watches from GET /api/v1/rules (`{ rules, doc_watches }`).
 */
export async function listRules(): Promise<RulesAndWatches> {
  const raw = await requestEnvelope<unknown>('/rules');
  return {
    rules: unwrapArray<RuleRecord>(raw, 'rules', 'GET /rules'),
    doc_watches: unwrapArray<DocWatch>(raw, 'doc_watches', 'GET /rules'),
  };
}

/**
 * Creates a new architectural rule via POST /api/v1/rules (`{ rule: RuleRecord }`).
 */
export async function createRule(input: CreateRuleInput): Promise<RuleRecord> {
  const raw = await requestEnvelope<unknown>('/rules', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return unwrapEntity<RuleRecord>(raw, 'rule', 'POST /rules');
}

/**
 * Lists distilled skill packages and rule proposals from GET /api/v1/skills (`{ packages, proposals }`).
 */
export async function listSkills(): Promise<SkillsOverview> {
  const raw = await requestEnvelope<unknown>('/skills');
  return {
    packages: unwrapArray<SkillPackage>(raw, 'packages', 'GET /skills'),
    proposals: unwrapArray<RuleProposal>(raw, 'proposals', 'GET /skills'),
  };
}

/**
 * Approves and writes a distilled skill package via POST /api/v1/skills/:id/approve (`{ package }`).
 */
export async function approveSkill(id: string): Promise<SkillPackage> {
  const raw = await requestEnvelope<unknown>(`/skills/${encodeURIComponent(id)}/approve`, {
    method: 'POST',
    body: JSON.stringify({}),
  });
  return unwrapEntity<SkillPackage>(raw, 'package', 'POST /skills/:id/approve');
}

/**
 * Dismisses a candidate skill package or proposal via POST /api/v1/skills/:id/dismiss (`{ ok }`).
 */
export async function dismissSkill(id: string): Promise<boolean> {
  const raw = await requestEnvelope<unknown>(`/skills/${encodeURIComponent(id)}/dismiss`, {
    method: 'POST',
    body: JSON.stringify({}),
  });
  const obj = asRecord(raw, 'POST /skills/:id/dismiss');
  if (typeof obj.ok !== 'boolean') {
    throw new Error('Invalid API response for POST /skills/:id/dismiss: missing "ok" boolean');
  }
  return obj.ok;
}

/**
 * Triggers a skill and rule distillation run via POST /api/v1/distill/run.
 */
export async function runDistillation(): Promise<DistillRunResult> {
  const raw = await requestEnvelope<unknown>('/distill/run', {
    method: 'POST',
    body: JSON.stringify({}),
  });
  const obj = asRecord(raw, 'POST /distill/run');
  if (typeof obj.examined_events !== 'number') {
    throw new Error('Invalid API response for POST /distill/run: missing "examined_events" number');
  }
  return {
    run_id: typeof obj.run_id === 'string' ? obj.run_id : undefined,
    examined_events: obj.examined_events,
    distilled_memories: unwrapArray<MemoryRecord>(obj, 'distilled_memories', 'POST /distill/run'),
    candidate_packages: unwrapArray<SkillPackage>(obj, 'candidate_packages', 'POST /distill/run'),
    rule_proposals: unwrapArray<RuleProposal>(obj, 'rule_proposals', 'POST /distill/run'),
    completed_at_unix_ms:
      typeof obj.completed_at_unix_ms === 'number' ? obj.completed_at_unix_ms : undefined,
  };
}

/**
 * Connects to the /ws live event bridge and invokes `onEvent` on every server message.
 * Automatically reconnects with backoff while mounted and cleans up on unmount.
 */
export function connectAssistantWs(
  onEvent: (rawEvent: unknown) => void,
  onStatusChange?: (status: WsStatus) => void
): () => void {
  if (typeof WebSocket === 'undefined') {
    onStatusChange?.('disconnected');
    return () => {};
  }

  let closed = false;
  let ws: WebSocket | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

  const scheduleReconnect = () => {
    if (closed || reconnectTimer) return;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      connect();
    }, 3000);
  };

  const connect = () => {
    if (closed) return;
    onStatusChange?.('connecting');
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${protocol}//${window.location.host}/ws`;

    try {
      ws = new WebSocket(url);
    } catch {
      onStatusChange?.('disconnected');
      scheduleReconnect();
      return;
    }

    ws.onopen = () => {
      if (!closed) onStatusChange?.('connected');
    };

    ws.onmessage = (event) => {
      if (closed) return;
      try {
        const parsed: unknown =
          typeof event.data === 'string' && event.data.trim() ? JSON.parse(event.data) : null;
        onEvent(parsed);
      } catch {
        onEvent(event.data);
      }
    };

    ws.onclose = () => {
      if (closed) return;
      onStatusChange?.('disconnected');
      scheduleReconnect();
    };

    ws.onerror = () => {
      ws?.close();
    };
  };

  connect();

  return () => {
    closed = true;
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    if (ws) {
      ws.onclose = null;
      ws.close();
    }
  };
}
