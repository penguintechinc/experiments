import { useEffect, useState } from 'react';
import { X } from 'lucide-react';
import {
  AGENT_PROVIDERS,
  COLUMNS,
  PRIORITIES,
  type CreateTaskInput,
  type TaskPriority,
  type TaskStatus,
} from '../types';

interface NewTaskModalProps {
  boardId: string;
  initialStatus: TaskStatus;
  onClose: () => void;
  onCreate: (input: CreateTaskInput) => Promise<void>;
}

/**
 * Modal dialog for creating a new Kanban task with assignee, branch, and touched_paths.
 */
export function NewTaskModal({
  boardId,
  initialStatus,
  onClose,
  onCreate,
}: NewTaskModalProps) {
  const [title, setTitle] = useState('');
  const [status, setStatus] = useState<TaskStatus>(initialStatus);
  const [priority, setPriority] = useState<TaskPriority>('medium');
  const [assignedTo, setAssignedTo] = useState<string>('unassigned');
  const [branch, setBranch] = useState('');
  const [touchedPathsRaw, setTouchedPathsRaw] = useState('');
  const [description, setDescription] = useState('');
  const [plan, setPlan] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim()) {
      setError('Task title is required.');
      return;
    }

    const touchedPaths = touchedPathsRaw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);

    setSubmitting(true);
    setError(null);
    try {
      await onCreate({
        board_id: boardId,
        title: title.trim(),
        description: description.trim(),
        plan: plan.trim(),
        status,
        priority,
        assigned_to: assignedTo,
        branch: branch.trim() || undefined,
        touched_paths: touchedPaths.length > 0 ? touchedPaths : undefined,
      });
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create task.');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="overlay-backdrop" role="dialog" aria-modal="true" aria-label="New Task">
      <div className="modal-card" style={{ maxWidth: 560 }}>
        <div className="modal-header">
          <h2>New Task</h2>
          <button type="button" className="btn-ghost" onClick={onClose} aria-label="Close modal">
            <X size={16} />
          </button>
        </div>

        <form onSubmit={handleSubmit}>
          <div className="modal-body">
            {error && (
              <div className="status-banner error" style={{ borderRadius: 6 }}>
                {error}
              </div>
            )}

            <div className="field">
              <label htmlFor="new-task-title">Title</label>
              <input
                id="new-task-title"
                className="input"
                placeholder="e.g. Enforce OIDC tenant claim check in REST bridge"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                autoFocus
                required
              />
            </div>

            <div className="field-row-3">
              <div className="field">
                <label htmlFor="new-task-status">Column</label>
                <select
                  id="new-task-status"
                  className="input"
                  value={status}
                  onChange={(e) => setStatus(e.target.value as TaskStatus)}
                >
                  {COLUMNS.map((col) => (
                    <option key={col.id} value={col.id}>
                      {col.label}
                    </option>
                  ))}
                </select>
              </div>

              <div className="field">
                <label htmlFor="new-task-priority">Priority</label>
                <select
                  id="new-task-priority"
                  className="input"
                  value={priority}
                  onChange={(e) => setPriority(e.target.value as TaskPriority)}
                >
                  {PRIORITIES.map((p) => (
                    <option key={p} value={p}>
                      {p}
                    </option>
                  ))}
                </select>
              </div>

              <div className="field">
                <label htmlFor="new-task-assignee">Assignee</label>
                <select
                  id="new-task-assignee"
                  className="input"
                  value={assignedTo}
                  onChange={(e) => setAssignedTo(e.target.value)}
                >
                  {AGENT_PROVIDERS.map((a) => (
                    <option key={a} value={a}>
                      {a}
                    </option>
                  ))}
                </select>
              </div>
            </div>

            <div className="field-row">
              <div className="field">
                <label htmlFor="new-task-branch">Git Branch (optional)</label>
                <input
                  id="new-task-branch"
                  className="input"
                  placeholder="e.g. feature/ws-live-updates"
                  value={branch}
                  onChange={(e) => setBranch(e.target.value)}
                />
              </div>

              <div className="field">
                <label htmlFor="new-task-paths">Touched Paths (comma-separated)</label>
                <input
                  id="new-task-paths"
                  className="input"
                  placeholder="server/webui/src/api.ts, crates/server/src/lib.rs"
                  value={touchedPathsRaw}
                  onChange={(e) => setTouchedPathsRaw(e.target.value)}
                />
              </div>
            </div>

            <div className="field">
              <label htmlFor="new-task-desc">Description</label>
              <textarea
                id="new-task-desc"
                className="textarea"
                placeholder="Context, acceptance criteria..."
                value={description}
                onChange={(e) => setDescription(e.target.value)}
              />
            </div>

            <div className="field">
              <label htmlFor="new-task-plan">Plan (.PLAN)</label>
              <textarea
                id="new-task-plan"
                className="textarea mono"
                placeholder="Step-by-step execution plan for agents..."
                value={plan}
                onChange={(e) => setPlan(e.target.value)}
              />
            </div>
          </div>

          <div className="modal-footer">
            <button type="button" className="btn" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? 'Creating...' : 'Create Task'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
