import type {
  Board,
  CreateBoardInput,
  CreateNoteInput,
  CreateTaskInput,
  Note,
  SyncResult,
  Task,
  UpdateTaskInput,
} from './types';

const API_BASE = '/api/v1';

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${API_BASE}${path}`, {
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
    ...init,
  });

  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new Error(text || `Request failed with status ${res.status}`);
  }

  if (res.status === 204) {
    return undefined as T;
  }

  return (await res.json()) as T;
}

export function listBoards(): Promise<Board[]> {
  return requestJson<Board[]>('/boards');
}

export function createBoard(input: CreateBoardInput): Promise<Board> {
  return requestJson<Board>('/boards', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function listTasks(params?: {
  board_id?: string;
  status?: string;
  assigned_to?: string;
}): Promise<Task[]> {
  const search = new URLSearchParams();
  if (params?.board_id) search.set('board_id', params.board_id);
  if (params?.status) search.set('status', params.status);
  if (params?.assigned_to) search.set('assigned_to', params.assigned_to);
  const qs = search.toString();
  return requestJson<Task[]>(`/tasks${qs ? `?${qs}` : ''}`);
}

export function createTask(input: CreateTaskInput): Promise<Task> {
  return requestJson<Task>('/tasks', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function updateTask(id: string, patch: UpdateTaskInput): Promise<Task> {
  return requestJson<Task>(`/tasks/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function deleteTask(id: string): Promise<void> {
  return requestJson<void>(`/tasks/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
}

export function listNotes(taskId: string): Promise<Note[]> {
  return requestJson<Note[]>(`/tasks/${encodeURIComponent(taskId)}/notes`);
}

export function createNote(taskId: string, input: CreateNoteInput): Promise<Note> {
  return requestJson<Note>(`/tasks/${encodeURIComponent(taskId)}/notes`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export async function syncBoard(boardId: string): Promise<SyncResult> {
  const res = await fetch(`${API_BASE}/boards/${encodeURIComponent(boardId)}/sync`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
  });

  if (res.status === 404 || res.status === 501) {
    return {
      ok: false,
      unconfigured: true,
      message: 'GitHub Projects sync is not configured for this board.',
    };
  }

  if (!res.ok) {
    const text = await res.text().catch(() => '');
    return {
      ok: false,
      message: text || `Sync failed (${res.status})`,
    };
  }

  const body = await res.json().catch(() => null);
  const message =
    (body && typeof body.message === 'string' && body.message) ||
    'Synced with GitHub Projects v2.';
  return { ok: true, message };
}

export type WsStatus = 'connecting' | 'connected' | 'disconnected';

export function connectBoardWs(
  onEvent: () => void,
  onStatusChange?: (status: WsStatus) => void
): () => void {
  if (typeof WebSocket === 'undefined') {
    onStatusChange?.('disconnected');
    return () => {};
  }

  let closed = false;
  let ws: WebSocket | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

  const connect = () => {
    if (closed) return;
    onStatusChange?.('connecting');
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${protocol}//${window.location.host}/ws`;

    try {
      ws = new WebSocket(url);
    } catch {
      onStatusChange?.('disconnected');
      return;
    }

    ws.onopen = () => {
      if (!closed) onStatusChange?.('connected');
    };

    ws.onmessage = () => {
      if (!closed) onEvent();
    };

    ws.onclose = () => {
      if (closed) return;
      onStatusChange?.('disconnected');
      reconnectTimer = setTimeout(connect, 3000);
    };

    ws.onerror = () => {
      ws?.close();
    };
  };

  connect();

  return () => {
    closed = true;
    if (reconnectTimer) clearTimeout(reconnectTimer);
    if (ws) {
      ws.onclose = null;
      ws.close();
    }
  };
}
