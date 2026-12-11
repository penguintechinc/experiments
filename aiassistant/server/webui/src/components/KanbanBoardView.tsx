import { useMemo, useState } from 'react';
import { FileText, FolderPlus, Package, Plus, RefreshCw } from 'lucide-react';
import type { SectionState } from '../hooks/useAssistantData';
import {
  AGENT_PROVIDERS,
  COLUMNS,
  type Board,
  type CreateHandoffInput,
  type Handoff,
  type Task,
  type TaskStatus,
} from '../types';
import { HandoffTray } from './HandoffTray';
import { KanbanColumn } from './KanbanColumn';

interface KanbanBoardViewProps {
  boards: Board[];
  boardsState: SectionState;
  activeBoardId: string;
  onSelectBoard: (boardId: string) => void;
  onRetryBoards: () => void;
  onOpenNewBoard: () => void;
  onOpenNewTask: (status: TaskStatus) => void;
  assigneeFilter: string;
  onAssigneeFilterChange: (value: string) => void;
  onSyncBoard: () => void;
  syncingBoard: boolean;
  onImportTodoPlan: () => void;
  importingTodoPlan: boolean;
  tasks: Task[];
  tasksState: SectionState;
  onRetryTasks: () => void;
  onSelectTask: (task: Task) => void;
  onMoveTask: (taskId: string, newStatus: TaskStatus) => void;
  handoffs: Handoff[];
  handoffsState: SectionState;
  onRetryHandoffs: () => void;
  onCreateHandoff: (input: CreateHandoffInput) => Promise<void>;
  onClaimHandoff: (id: string, claimedBy?: string) => Promise<void>;
  onAckHandoff: (id: string) => Promise<void>;
}

/**
 * Renders the Kanban & Handoffs tab containing board toolbar controls,
 * the 5-column Kanban board, and the Agent Handoff Packages tray.
 */
export function KanbanBoardView({
  boards,
  boardsState,
  activeBoardId,
  onSelectBoard,
  onRetryBoards,
  onOpenNewBoard,
  onOpenNewTask,
  assigneeFilter,
  onAssigneeFilterChange,
  onSyncBoard,
  syncingBoard,
  onImportTodoPlan,
  importingTodoPlan,
  tasks,
  tasksState,
  onRetryTasks,
  onSelectTask,
  onMoveTask,
  handoffs,
  handoffsState,
  onRetryHandoffs,
  onCreateHandoff,
  onClaimHandoff,
  onAckHandoff,
}: KanbanBoardViewProps) {
  const [showHandoffTray, setShowHandoffTray] = useState(true);

  const activeBoard = boards.find((b) => b.id === activeBoardId) ?? null;
  const ghConfigured = Boolean(activeBoard?.gh_org && activeBoard?.gh_project_number);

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

  return (
    <div className="kanban-workspace">
      <div className="subtoolbar">
        <div className="subtoolbar-left">
          <select
            aria-label="Select board"
            className="select-control"
            value={activeBoardId}
            onChange={(e) => onSelectBoard(e.target.value)}
          >
            {boards.length === 0 ? (
              <option value="">No boards yet</option>
            ) : (
              boards.map((board) => (
                <option key={board.id} value={board.id}>
                  {board.name}
                  {board.repo ? ` (${board.repo})` : ''}
                </option>
              ))
            )}
          </select>

          <button type="button" className="btn" onClick={onOpenNewBoard}>
            <FolderPlus size={14} aria-hidden="true" />
            <span>+ New Board</span>
          </button>

          <select
            aria-label="Filter by assignee"
            className="select-control"
            style={{ minWidth: 150 }}
            value={assigneeFilter}
            onChange={(e) => onAssigneeFilterChange(e.target.value)}
          >
            <option value="">All assignees</option>
            {AGENT_PROVIDERS.map((agent) => (
              <option key={agent} value={agent}>
                {agent}
              </option>
            ))}
          </select>
        </div>

        <div className="subtoolbar-right">
          {activeBoard && (
            <>
              <button
                type="button"
                className="btn"
                onClick={onImportTodoPlan}
                disabled={importingTodoPlan}
                title="Import workspace .TODO and .PLAN entries into board tasks"
              >
                <FileText size={14} aria-hidden="true" />
                <span>{importingTodoPlan ? 'Importing...' : 'Sync .TODO / .PLAN'}</span>
              </button>

              <button
                type="button"
                className="btn"
                onClick={onSyncBoard}
                disabled={syncingBoard}
                title={
                  ghConfigured
                    ? `Sync ${activeBoard.gh_org}#${activeBoard.gh_project_number}`
                    : 'Trigger GitHub Projects v2 sync'
                }
              >
                <RefreshCw size={14} aria-hidden="true" />
                <span>
                  {syncingBoard
                    ? 'Syncing...'
                    : ghConfigured
                      ? `GH Sync (${activeBoard.gh_org}#${activeBoard.gh_project_number})`
                      : 'GH Sync'}
                </span>
              </button>
            </>
          )}

          <button
            type="button"
            className={`btn ${showHandoffTray ? 'btn-active-subtle' : ''}`}
            onClick={() => setShowHandoffTray((prev) => !prev)}
          >
            <Package size={14} aria-hidden="true" />
            <span>Handoffs ({handoffs.length})</span>
          </button>

          <button
            type="button"
            className="btn btn-primary"
            onClick={() => onOpenNewTask('todo')}
            disabled={!activeBoard}
          >
            <Plus size={14} aria-hidden="true" />
            <span>New Task</span>
          </button>
        </div>
      </div>

      <div className={`kanban-split ${showHandoffTray ? 'with-tray' : ''}`}>
        <div className="board-pane">
          {boardsState.error ? (
            <div className="empty-state" role="alert">
              <p>Failed to load boards: {boardsState.error}</p>
              <button type="button" className="btn btn-primary" onClick={onRetryBoards}>
                Retry Boards
              </button>
            </div>
          ) : boardsState.loading && boards.length === 0 ? (
            <div className="empty-state">Loading boards...</div>
          ) : boards.length === 0 ? (
            <div className="empty-state">
              <p>No Kanban boards yet. Create your first board to coordinate agent tasks.</p>
              <button type="button" className="btn btn-primary" onClick={onOpenNewBoard}>
                <FolderPlus size={15} aria-hidden="true" />
                <span>Create First Board</span>
              </button>
            </div>
          ) : tasksState.error ? (
            <div className="empty-state" role="alert">
              <p>Failed to load tasks: {tasksState.error}</p>
              <button type="button" className="btn btn-primary" onClick={onRetryTasks}>
                Retry Tasks
              </button>
            </div>
          ) : (
            <div className="board-viewport">
              <div className="board-columns">
                {COLUMNS.map((col) => (
                  <KanbanColumn
                    key={col.id}
                    status={col.id}
                    label={col.label}
                    accent={col.accent}
                    tasks={tasksByStatus[col.id]}
                    onSelectTask={onSelectTask}
                    onMoveTask={onMoveTask}
                    onQuickAdd={onOpenNewTask}
                  />
                ))}
              </div>
            </div>
          )}
        </div>

        {showHandoffTray && (
          <HandoffTray
            handoffs={handoffs}
            state={handoffsState}
            onRetry={onRetryHandoffs}
            onCreateHandoff={onCreateHandoff}
            onClaimHandoff={onClaimHandoff}
            onAckHandoff={onAckHandoff}
          />
        )}
      </div>
    </div>
  );
}
