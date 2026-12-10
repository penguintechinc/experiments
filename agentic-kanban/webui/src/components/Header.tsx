import { FolderPlus, Plus, RefreshCw } from 'lucide-react';
import type { Board } from '../types';
import { AGENT_PROVIDERS } from '../types';
import type { WsStatus } from '../api';

interface HeaderProps {
  boards: Board[];
  activeBoardId: string;
  onSelectBoard: (boardId: string) => void;
  onOpenNewBoard: () => void;
  onOpenNewTask: () => void;
  assigneeFilter: string;
  onAssigneeFilterChange: (value: string) => void;
  onSyncGitHub: () => void;
  syncing: boolean;
  wsStatus: WsStatus;
}

export function Header({
  boards,
  activeBoardId,
  onSelectBoard,
  onOpenNewBoard,
  onOpenNewTask,
  assigneeFilter,
  onAssigneeFilterChange,
  onSyncGitHub,
  syncing,
  wsStatus,
}: HeaderProps) {
  const activeBoard = boards.find((b) => b.id === activeBoardId) ?? null;
  const ghConfigured = Boolean(activeBoard?.gh_org && activeBoard?.gh_project_number);

  return (
    <header className="app-header">
      <div className="header-left">
        <div className="brand">
          <span className="brand-mark" aria-hidden="true">
            AK
          </span>
          <span>Agentic Kanban</span>
        </div>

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
          style={{ minWidth: 140 }}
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

      <div className="header-right">
        <span className="ws-indicator" title={`Live updates: ${wsStatus}`}>
          <span className={`ws-dot ${wsStatus}`} />
          <span>{wsStatus === 'connected' ? 'Live' : wsStatus}</span>
        </span>

        {activeBoard && (
          <button
            type="button"
            className="btn"
            onClick={onSyncGitHub}
            disabled={syncing}
            title={
              ghConfigured
                ? `Sync ${activeBoard.gh_org}#${activeBoard.gh_project_number}`
                : 'Trigger GitHub Projects v2 sync'
            }
          >
            <RefreshCw size={14} aria-hidden="true" />
            <span>
              {syncing
                ? 'Syncing...'
                : ghConfigured
                  ? `GH Sync (${activeBoard.gh_org}#${activeBoard.gh_project_number})`
                  : 'GH Sync'}
            </span>
          </button>
        )}

        <button
          type="button"
          className="btn btn-primary"
          onClick={onOpenNewTask}
          disabled={!activeBoard}
        >
          <Plus size={14} aria-hidden="true" />
          <span>New Task</span>
        </button>
      </div>
    </header>
  );
}
