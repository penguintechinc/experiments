import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { App } from './App';
import type { Board, Note, Task } from './types';

const mockBoard: Board = {
  id: 'board-1',
  name: 'Agentic Core',
  repo: 'penguintechinc/agentic-kanban',
  gh_org: 'penguintechinc',
  gh_project_number: 7,
  created_at: '2026-12-01T00:00:00Z',
  updated_at: '2026-12-01T00:00:00Z',
};

const mockTasks: Task[] = [
  {
    id: 'task-1',
    board_id: 'board-1',
    title: 'Wire Rust Axum WebSocket broadcaster',
    description: 'Broadcast task mutations to /ws clients',
    plan: '1. Add tokio::sync::broadcast\n2. Emit on POST/PATCH/DELETE',
    status: 'todo',
    priority: 'high',
    assigned_to: 'claude',
    branch: 'feature/ws-broadcast',
    created_at: '2026-12-01T01:00:00Z',
    updated_at: '2026-12-01T01:00:00Z',
  },
  {
    id: 'task-2',
    board_id: 'board-1',
    title: 'Build dark-mode Kanban WebUI',
    description: 'React 18 + Vite + TS',
    plan: '1. Columns\n2. Drawer\n3. Tests',
    status: 'in_progress',
    priority: 'urgent',
    assigned_to: 'agy',
    branch: 'feature/webui',
    created_at: '2026-12-01T02:00:00Z',
    updated_at: '2026-12-01T02:00:00Z',
  },
];

const mockNotes: Note[] = [
  {
    id: 'note-1',
    task_id: 'task-1',
    author: 'claude',
    kind: 'handoff',
    content: 'Broadcast channel wired, needs frontend reconnect test.',
    created_at: '2026-12-01T03:00:00Z',
  },
];

function jsonResponse(data: unknown, status = 200): Response {
  return new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('Agentic Kanban App', () => {
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    // Stub WebSocket so jsdom does not attempt real socket connections
    // @ts-expect-error test stub
    globalThis.WebSocket = undefined;
  });

  afterEach(() => {
    vi.restoreAllMocks();
    globalThis.WebSocket = originalWebSocket;
  });

  it('renders 5 Kanban columns, tasks, priority pills, and agent badges', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input);
      if (url.endsWith('/api/v1/boards')) return jsonResponse([mockBoard]);
      if (url.includes('/api/v1/tasks')) return jsonResponse(mockTasks);
      return jsonResponse([], 404);
    });

    render(<App />);

    expect(await screen.findByText('Wire Rust Axum WebSocket broadcaster')).toBeInTheDocument();
    expect(screen.getByText('Build dark-mode Kanban WebUI')).toBeInTheDocument();

    expect(screen.getByLabelText('Backlog column')).toBeInTheDocument();
    expect(screen.getByLabelText('To Do column')).toBeInTheDocument();
    expect(screen.getByLabelText('In Progress column')).toBeInTheDocument();
    expect(screen.getByLabelText('Review column')).toBeInTheDocument();
    expect(screen.getByLabelText('Done column')).toBeInTheDocument();

    expect(screen.getByText('high')).toBeInTheDocument();
    expect(screen.getByText('urgent')).toBeInTheDocument();
    expect(screen.getByText('feature/ws-broadcast')).toBeInTheDocument();
  });

  it('moves a task via quick status-move button', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.endsWith('/api/v1/boards')) return jsonResponse([mockBoard]);
      if (url.includes('/api/v1/tasks/task-1') && init?.method === 'PATCH') {
        return jsonResponse({ ...mockTasks[0], status: 'in_progress' });
      }
      if (url.includes('/api/v1/tasks')) return jsonResponse(mockTasks);
      return jsonResponse([], 404);
    });

    render(<App />);
    await screen.findByText('Wire Rust Axum WebSocket broadcaster');

    fireEvent.click(screen.getByLabelText('Move Wire Rust Axum WebSocket broadcaster right'));

    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/tasks/task-1',
        expect.objectContaining({
          method: 'PATCH',
          body: JSON.stringify({ status: 'in_progress' }),
        })
      );
    });
  });

  it('opens TaskDrawer, edits plan, and posts a handoff note', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.endsWith('/api/v1/boards')) return jsonResponse([mockBoard]);
      if (url.endsWith('/api/v1/tasks/task-1/notes') && init?.method === 'POST') {
        return jsonResponse({
          id: 'note-2',
          task_id: 'task-1',
          author: 'codex',
          kind: 'review',
          content: 'Looks solid, ready for merge.',
          created_at: '2026-12-01T04:00:00Z',
        });
      }
      if (url.endsWith('/api/v1/tasks/task-1/notes')) return jsonResponse(mockNotes);
      if (url.endsWith('/api/v1/tasks/task-1') && init?.method === 'PATCH') {
        const body = JSON.parse(String(init.body));
        return jsonResponse({ ...mockTasks[0], ...body });
      }
      if (url.includes('/api/v1/tasks')) return jsonResponse(mockTasks);
      return jsonResponse([], 404);
    });

    render(<App />);
    fireEvent.click(await screen.findByText('Wire Rust Axum WebSocket broadcaster'));

    expect(await screen.findByText('Broadcast channel wired, needs frontend reconnect test.')).toBeInTheDocument();

    const planField = screen.getByLabelText('Plan (.PLAN)');
    fireEvent.change(planField, { target: { value: 'Updated plan steps' } });
    fireEvent.click(screen.getByText('Save Changes'));

    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/tasks/task-1',
        expect.objectContaining({ method: 'PATCH' })
      );
    });

    fireEvent.change(screen.getByLabelText('Author'), { target: { value: 'codex' } });
    fireEvent.change(screen.getByLabelText('Kind'), { target: { value: 'review' } });
    fireEvent.change(screen.getByLabelText('Handoff note content'), {
      target: { value: 'Looks solid, ready for merge.' },
    });
    fireEvent.click(screen.getByText('Add Note'));

    expect(await screen.findByText('Looks solid, ready for merge.')).toBeInTheDocument();
  });

  it('gracefully handles unconfigured GitHub sync (501)', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.endsWith('/api/v1/boards')) return jsonResponse([mockBoard]);
      if (url.endsWith('/api/v1/boards/board-1/sync') && init?.method === 'POST') {
        return new Response('Not Implemented', { status: 501 });
      }
      if (url.includes('/api/v1/tasks')) return jsonResponse(mockTasks);
      return jsonResponse([], 404);
    });

    render(<App />);
    const syncBtn = await screen.findByRole('button', { name: /GH Sync/i });
    fireEvent.click(syncBtn);

    expect(
      await screen.findByText('GitHub Projects sync is not configured for this board.')
    ).toBeInTheDocument();
  });

  it('creates a new board via + New Board modal', async () => {
    const newBoard: Board = {
      id: 'board-2',
      name: 'Release v2',
      repo: 'penguintechinc/release',
      gh_org: 'penguintechinc',
      gh_project_number: 12,
      created_at: '2026-12-02T00:00:00Z',
      updated_at: '2026-12-02T00:00:00Z',
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.endsWith('/api/v1/boards') && init?.method === 'POST') {
        return jsonResponse(newBoard, 201);
      }
      if (url.endsWith('/api/v1/boards')) return jsonResponse([mockBoard]);
      if (url.includes('/api/v1/tasks')) return jsonResponse([]);
      return jsonResponse([], 404);
    });

    render(<App />);
    await screen.findByLabelText('Select board');

    fireEvent.click(screen.getByRole('button', { name: /\+ New Board/i }));
    fireEvent.change(screen.getByLabelText('Board Name'), { target: { value: 'Release v2' } });
    fireEvent.change(screen.getByLabelText('GitHub Org (optional)'), {
      target: { value: 'penguintechinc' },
    });
    fireEvent.change(screen.getByLabelText('GH Project # (optional)'), {
      target: { value: '12' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Create Board' }));

    expect(await screen.findByText('Created board "Release v2".')).toBeInTheDocument();
  });
});
