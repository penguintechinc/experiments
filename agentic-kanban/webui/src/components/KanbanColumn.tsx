import { useState } from 'react';
import { ChevronLeft, ChevronRight, GitBranch, Plus } from 'lucide-react';
import type { Task, TaskStatus } from '../types';
import { COLUMNS } from '../types';
import { PriorityPill } from './PriorityPill';
import { AgentBadge } from './AgentBadge';

interface KanbanColumnProps {
  status: TaskStatus;
  label: string;
  accent: string;
  tasks: Task[];
  onSelectTask: (task: Task) => void;
  onMoveTask: (taskId: string, newStatus: TaskStatus) => void;
  onQuickAdd: (status: TaskStatus) => void;
}

export function KanbanColumn({
  status,
  label,
  accent,
  tasks,
  onSelectTask,
  onMoveTask,
  onQuickAdd,
}: KanbanColumnProps) {
  const [isDragOver, setIsDragOver] = useState(false);
  const [draggingId, setDraggingId] = useState<string | null>(null);

  const colIndex = COLUMNS.findIndex((c) => c.id === status);
  const prevStatus = colIndex > 0 ? COLUMNS[colIndex - 1].id : null;
  const nextStatus = colIndex < COLUMNS.length - 1 ? COLUMNS[colIndex + 1].id : null;

  const handleDragOver = (e: React.DragEvent) => {
    e.preventDefault();
    e.dataTransfer.dropEffect = 'move';
    if (!isDragOver) setIsDragOver(true);
  };

  const handleDragLeave = () => {
    setIsDragOver(false);
  };

  const handleDrop = (e: React.DragEvent) => {
    e.preventDefault();
    setIsDragOver(false);
    const taskId = e.dataTransfer.getData('text/plain');
    if (taskId) {
      onMoveTask(taskId, status);
    }
  };

  return (
    <section
      className={`kanban-column ${isDragOver ? 'drag-over' : ''}`}
      data-column={status}
      aria-label={`${label} column`}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <div className="column-header">
        <div className="column-title-group">
          <span className="column-dot" style={{ backgroundColor: accent }} aria-hidden="true" />
          <h2 className="column-title">{label}</h2>
          <span className="column-count">{tasks.length}</span>
        </div>
        <button
          type="button"
          className="btn-ghost"
          onClick={() => onQuickAdd(status)}
          aria-label={`Add task to ${label}`}
          title={`Add task to ${label}`}
        >
          <Plus size={14} />
        </button>
      </div>

      <div className="column-body">
        {tasks.length === 0 ? (
          <div className="column-empty">Drop tasks here</div>
        ) : (
          tasks.map((task) => (
            <article
              key={task.id}
              className={`task-card ${draggingId === task.id ? 'dragging' : ''}`}
              draggable
              onDragStart={(e) => {
                e.dataTransfer.setData('text/plain', task.id);
                e.dataTransfer.effectAllowed = 'move';
                setDraggingId(task.id);
              }}
              onDragEnd={() => setDraggingId(null)}
              onClick={() => onSelectTask(task)}
            >
              <div className="task-card-top">
                <h3 className="task-title">{task.title}</h3>
                <PriorityPill priority={task.priority} />
              </div>

              {task.branch && (
                <div className="task-meta">
                  <span className="task-branch" title={task.branch}>
                    <GitBranch size={11} aria-hidden="true" />
                    <span>{task.branch}</span>
                  </span>
                </div>
              )}

              <div className="task-card-footer">
                <AgentBadge provider={task.assigned_to} />

                <div className="quick-move-group" onClick={(e) => e.stopPropagation()}>
                  <button
                    type="button"
                    className="quick-move-btn"
                    disabled={!prevStatus}
                    aria-label={`Move ${task.title} left`}
                    title={prevStatus ? `Move to ${COLUMNS[colIndex - 1].label}` : undefined}
                    onClick={() => prevStatus && onMoveTask(task.id, prevStatus)}
                  >
                    <ChevronLeft size={14} />
                  </button>
                  <button
                    type="button"
                    className="quick-move-btn"
                    disabled={!nextStatus}
                    aria-label={`Move ${task.title} right`}
                    title={nextStatus ? `Move to ${COLUMNS[colIndex + 1].label}` : undefined}
                    onClick={() => nextStatus && onMoveTask(task.id, nextStatus)}
                  >
                    <ChevronRight size={14} />
                  </button>
                </div>
              </div>
            </article>
          ))
        )}
      </div>
    </section>
  );
}
