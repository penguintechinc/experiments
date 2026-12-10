import { useCallback, useEffect, useMemo, useState } from 'react';
import { FolderPlus } from 'lucide-react';
import type {
  Board,
  CreateBoardInput,
  CreateTaskInput,
  Task,
  TaskStatus,
  UpdateTaskInput,
} from './types';
import { COLUMNS } from './types';
import {
  connectBoardWs,
  createBoard,
  createTask,
  deleteTask,
  listBoards,
  listTasks,
  syncBoard,
  updateTask,
  type WsStatus,
} from './api';
import { Header } from './components/Header';
import { KanbanColumn } from './components/KanbanColumn';
import { NewBoardModal } from './components/NewBoardModal';
import { NewTaskModal } from './components/NewTaskModal';
import { TaskDrawer } from './components/TaskDrawer';

interface BannerState {
  tone: 'info' | 'success' | 'warning' | 'error';
  message: string;
}

export function App() {
  const [boards, setBoards] = useState<Board[]>([]);
  const [activeBoardId, setActiveBoardId] = useState<string>('');
  const [tasks, setTasks] = useState<Task[]>([]);
  const [assigneeFilter, setAssigneeFilter] = useState<string>('');
  const [loading, setLoading] = useState(true);
  const [wsStatus, setWsStatus] = useState<WsStatus>('disconnected');
  const [syncing, setSyncing] = useState(false);
  const [banner, setBanner] = useState<BannerState | null>(null);

  const [showNewBoard, setShowNewBoard] = useState(false);
  const [newTaskStatus, setNewTaskStatus] = useState<TaskStatus | null>(null);
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);

  const fetchBoards = useCallback(async () => {
    try {
      const data = await listBoards();
      setBoards(data);
      setActiveBoardId((prev) => {
        if (prev && data.some((b) => b.id === prev)) return prev;
        return data[0]?.id ?? '';
      });
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to load boards.',
      });
    } finally {
      setLoading(false);
    }
  }, []);

  const fetchTasks = useCallback(async () => {
    if (!activeBoardId) {
      setTasks([]);
      return;
    }
    try {
      const data = await listTasks({
        board_id: activeBoardId,
        assigned_to: assigneeFilter || undefined,
      });
      setTasks(data);
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to load tasks.',
      });
    }
  }, [activeBoardId, assigneeFilter]);

  useEffect(() => {
    void fetchBoards();
  }, [fetchBoards]);

  useEffect(() => {
    void fetchTasks();
  }, [fetchTasks]);

  useEffect(() => {
    const disconnect = connectBoardWs(
      () => {
        void fetchBoards();
        void fetchTasks();
      },
      (status) => setWsStatus(status)
    );
    return disconnect;
  }, [fetchBoards, fetchTasks]);

  const tasksByStatus = useMemo(() => {
    const map: Record<TaskStatus, Task[]> = {
      backlog: [],
      todo: [],
      in_progress: [],
      review: [],
      done: [],
    };
    for (const task of tasks) {
      if (map[task.status]) {
        map[task.status].push(task);
      }
    }
    return map;
  }, [tasks]);

  const selectedTask = useMemo(
    () => tasks.find((t) => t.id === selectedTaskId) ?? null,
    [tasks, selectedTaskId]
  );

  const handleCreateBoard = async (input: CreateBoardInput) => {
    const created = await createBoard(input);
    setBoards((prev) => [...prev, created]);
    setActiveBoardId(created.id);
    setBanner({ tone: 'success', message: `Created board "${created.name}".` });
  };

  const handleCreateTask = async (input: CreateTaskInput) => {
    const created = await createTask(input);
    setTasks((prev) => [...prev, created]);
  };

  const handleMoveTask = async (taskId: string, newStatus: TaskStatus) => {
    const existing = tasks.find((t) => t.id === taskId);
    if (!existing || existing.status === newStatus) return;

    setTasks((prev) =>
      prev.map((t) => (t.id === taskId ? { ...t, status: newStatus } : t))
    );

    try {
      const updated = await updateTask(taskId, { status: newStatus });
      setTasks((prev) => prev.map((t) => (t.id === taskId ? updated : t)));
    } catch (err) {
      setTasks((prev) => prev.map((t) => (t.id === taskId ? existing : t)));
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to move task.',
      });
    }
  };

  const handleSaveTask = async (taskId: string, patch: UpdateTaskInput) => {
    const updated = await updateTask(taskId, patch);
    setTasks((prev) => prev.map((t) => (t.id === taskId ? updated : t)));
    setBanner({ tone: 'success', message: `Saved "${updated.title}".` });
  };

  const handleDeleteTask = async (taskId: string) => {
    await deleteTask(taskId);
    setTasks((prev) => prev.filter((t) => t.id !== taskId));
    setSelectedTaskId(null);
  };

  const handleSyncGitHub = async () => {
    if (!activeBoardId) return;
    setSyncing(true);
    try {
      const result = await syncBoard(activeBoardId);
      if (result.ok) {
        setBanner({ tone: 'success', message: result.message });
        await fetchTasks();
      } else if (result.unconfigured) {
        setBanner({ tone: 'warning', message: result.message });
      } else {
        setBanner({ tone: 'error', message: result.message });
      }
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'GitHub sync failed.',
      });
    } finally {
      setSyncing(false);
    }
  };

  return (
    <div className="app-shell">
      <Header
        boards={boards}
        activeBoardId={activeBoardId}
        onSelectBoard={setActiveBoardId}
        onOpenNewBoard={() => setShowNewBoard(true)}
        onOpenNewTask={() => setNewTaskStatus('todo')}
        assigneeFilter={assigneeFilter}
        onAssigneeFilterChange={setAssigneeFilter}
        onSyncGitHub={handleSyncGitHub}
        syncing={syncing}
        wsStatus={wsStatus}
      />

      {banner && (
        <div className={`status-banner ${banner.tone}`} role="status">
          <span>{banner.message}</span>
          <button
            type="button"
            className="btn-ghost"
            onClick={() => setBanner(null)}
            aria-label="Dismiss notification"
          >
            Dismiss
          </button>
        </div>
      )}

      {loading ? (
        <div className="empty-state">Loading workspace...</div>
      ) : !activeBoardId ? (
        <div className="empty-state">
          <p>No Kanban boards yet. Create your first board to start tracking agent work.</p>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setShowNewBoard(true)}
          >
            <FolderPlus size={15} aria-hidden="true" />
            <span>Create Board</span>
          </button>
        </div>
      ) : (
        <main className="board-viewport">
          <div className="board-columns">
            {COLUMNS.map((col) => (
              <KanbanColumn
                key={col.id}
                status={col.id}
                label={col.label}
                accent={col.accent}
                tasks={tasksByStatus[col.id]}
                onSelectTask={(t) => setSelectedTaskId(t.id)}
                onMoveTask={handleMoveTask}
                onQuickAdd={(st) => setNewTaskStatus(st)}
              />
            ))}
          </div>
        </main>
      )}

      {showNewBoard && (
        <NewBoardModal
          onClose={() => setShowNewBoard(false)}
          onCreate={handleCreateBoard}
        />
      )}

      {newTaskStatus && activeBoardId && (
        <NewTaskModal
          boardId={activeBoardId}
          initialStatus={newTaskStatus}
          onClose={() => setNewTaskStatus(null)}
          onCreate={handleCreateTask}
        />
      )}

      {selectedTask && (
        <TaskDrawer
          task={selectedTask}
          onClose={() => setSelectedTaskId(null)}
          onSave={handleSaveTask}
          onDelete={handleDeleteTask}
        />
      )}
    </div>
  );
}
export default App;
