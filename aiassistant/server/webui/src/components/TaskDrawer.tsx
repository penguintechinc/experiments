import { useCallback, useEffect, useState } from 'react';
import { Send, Trash2, X } from 'lucide-react';
import { createNote, listNotes } from '../api';
import {
  AGENT_PROVIDERS,
  COLUMNS,
  getTaskTouchedPaths,
  NOTE_KINDS,
  PRIORITIES,
  type Note,
  type NoteKind,
  type Task,
  type TaskPriority,
  type TaskStatus,
  type UpdateTaskInput,
} from '../types';
import { AgentBadge } from './AgentBadge';

interface TaskDrawerProps {
  task: Task;
  onClose: () => void;
  onSave: (taskId: string, patch: UpdateTaskInput) => Promise<void>;
  onDelete: (taskId: string) => Promise<void>;
}

/**
 * Slide-over detail drawer for editing a Kanban task, its touched paths,
 * execution plan, and agent handoff notes.
 */
export function TaskDrawer({ task, onClose, onSave, onDelete }: TaskDrawerProps) {
  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description ?? '');
  const [plan, setPlan] = useState(task.plan ?? '');
  const [status, setStatus] = useState<TaskStatus>(task.status);
  const [priority, setPriority] = useState<TaskPriority>(task.priority);
  const [assignedTo, setAssignedTo] = useState(task.assigned_to || 'unassigned');
  const [branch, setBranch] = useState(task.branch ?? '');
  const [touchedPathsRaw, setTouchedPathsRaw] = useState(getTaskTouchedPaths(task).join(', '));

  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [notes, setNotes] = useState<Note[]>([]);
  const [loadingNotes, setLoadingNotes] = useState(true);
  const [notesError, setNotesError] = useState<string | null>(null);
  const [noteAuthor, setNoteAuthor] = useState<string>('claude');
  const [noteKind, setNoteKind] = useState<NoteKind>('handoff');
  const [noteContent, setNoteContent] = useState('');
  const [postingNote, setPostingNote] = useState(false);

  useEffect(() => {
    setTitle(task.title);
    setDescription(task.description ?? '');
    setPlan(task.plan ?? '');
    setStatus(task.status);
    setPriority(task.priority);
    setAssignedTo(task.assigned_to || 'unassigned');
    setBranch(task.branch ?? '');
    setTouchedPathsRaw(getTaskTouchedPaths(task).join(', '));
  }, [task]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const loadTaskNotes = useCallback(async () => {
    setLoadingNotes(true);
    setNotesError(null);
    try {
      const data = await listNotes(task.id);
      setNotes(data);
    } catch (err) {
      setNotesError(err instanceof Error ? err.message : 'Failed to load task notes.');
    } finally {
      setLoadingNotes(false);
    }
  }, [task.id]);

  useEffect(() => {
    void loadTaskNotes();
  }, [loadTaskNotes]);

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim()) {
      setError('Title is required.');
      return;
    }
    const touchedPaths = touchedPathsRaw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);

    setSaving(true);
    setError(null);
    try {
      await onSave(task.id, {
        title: title.trim(),
        description,
        plan,
        status,
        priority,
        assigned_to: assignedTo,
        branch: branch.trim() || null,
        touched_paths: touchedPaths,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to save task.');
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    setDeleting(true);
    setError(null);
    try {
      await onDelete(task.id);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to delete task.');
      setDeleting(false);
    }
  };

  const handleAddNote = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!noteContent.trim()) return;
    setPostingNote(true);
    setError(null);
    try {
      const created = await createNote(task.id, {
        author: noteAuthor,
        kind: noteKind,
        content: noteContent.trim(),
      });
      setNotes((prev) => [...prev, created]);
      setNoteContent('');
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to post note.');
    } finally {
      setPostingNote(false);
    }
  };

  return (
    <div className="drawer-backdrop" role="dialog" aria-modal="true" aria-label="Task Details">
      <div className="drawer-panel">
        <div className="drawer-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <span className="note-time">#{task.id.slice(0, 8)}</span>
            {task.gh_issue_number && (
              <span className="note-kind-pill">GH #{task.gh_issue_number}</span>
            )}
          </div>
          <button type="button" className="btn-ghost" onClick={onClose} aria-label="Close drawer">
            <X size={16} />
          </button>
        </div>

        <div className="drawer-body">
          {error && (
            <div className="status-banner error" style={{ borderRadius: 6 }} role="alert">
              {error}
            </div>
          )}

          <form id="task-edit-form" onSubmit={handleSave} style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <div className="field">
              <label htmlFor="drawer-title">Title</label>
              <input
                id="drawer-title"
                className="input"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                required
              />
            </div>

            <div className="field-row-3">
              <div className="field">
                <label htmlFor="drawer-status">Column</label>
                <select
                  id="drawer-status"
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
                <label htmlFor="drawer-priority">Priority</label>
                <select
                  id="drawer-priority"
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
                <label htmlFor="drawer-assignee">Assignee</label>
                <select
                  id="drawer-assignee"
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
                <label htmlFor="drawer-branch">Git Branch</label>
                <input
                  id="drawer-branch"
                  className="input"
                  value={branch}
                  onChange={(e) => setBranch(e.target.value)}
                  placeholder="feature/..."
                />
              </div>

              <div className="field">
                <label htmlFor="drawer-touched-paths">Touched Paths (comma-separated)</label>
                <input
                  id="drawer-touched-paths"
                  className="input"
                  value={touchedPathsRaw}
                  onChange={(e) => setTouchedPathsRaw(e.target.value)}
                  placeholder="src/api.ts, src/App.tsx"
                />
              </div>
            </div>

            <div className="field">
              <label htmlFor="drawer-description">Description</label>
              <textarea
                id="drawer-description"
                className="textarea"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                placeholder="Task context and requirements..."
              />
            </div>

            <div className="field">
              <label htmlFor="drawer-plan">Plan (.PLAN)</label>
              <textarea
                id="drawer-plan"
                className="textarea mono"
                rows={4}
                value={plan}
                onChange={(e) => setPlan(e.target.value)}
                placeholder="Structured execution plan..."
              />
            </div>
          </form>

          <section className="notes-section" aria-label="Agent Handoff Notes">
            <div className="notes-header">
              <h3>Task Notes</h3>
              <span className="column-count">{notes.length}</span>
            </div>

            <div className="notes-list">
              {notesError ? (
                <div className="inline-alert error" role="alert">
                  <span>{notesError}</span>
                  <button type="button" className="btn btn-sm" onClick={() => void loadTaskNotes()}>
                    Retry
                  </button>
                </div>
              ) : loadingNotes ? (
                <div className="column-empty">Loading notes...</div>
              ) : notes.length === 0 ? (
                <div className="column-empty">No task notes yet.</div>
              ) : (
                notes.map((note) => (
                  <div key={note.id} className="note-item">
                    <div className="note-item-head">
                      <div className="note-item-badges">
                        <AgentBadge provider={note.author} />
                        <span className={`note-kind-pill note-kind-${note.kind}`}>{note.kind}</span>
                      </div>
                      <span className="note-time">
                        {new Date(note.created_at).toLocaleString()}
                      </span>
                    </div>
                    <p className="note-content">{note.content}</p>
                  </div>
                ))
              )}
            </div>

            <form className="note-form" onSubmit={handleAddNote}>
              <div className="field-row">
                <div className="field">
                  <label htmlFor="note-author">Author</label>
                  <select
                    id="note-author"
                    className="input"
                    value={noteAuthor}
                    onChange={(e) => setNoteAuthor(e.target.value)}
                  >
                    {AGENT_PROVIDERS.filter((a) => a !== 'unassigned').map((a) => (
                      <option key={a} value={a}>
                        {a}
                      </option>
                    ))}
                  </select>
                </div>

                <div className="field">
                  <label htmlFor="note-kind">Kind</label>
                  <select
                    id="note-kind"
                    className="input"
                    value={noteKind}
                    onChange={(e) => setNoteKind(e.target.value as NoteKind)}
                  >
                    {NOTE_KINDS.map((k) => (
                      <option key={k} value={k}>
                        {k}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <textarea
                aria-label="Handoff note content"
                className="textarea"
                rows={3}
                placeholder="Write a handoff note, blocker, or review summary..."
                value={noteContent}
                onChange={(e) => setNoteContent(e.target.value)}
              />

              <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={postingNote || !noteContent.trim()}
                >
                  <Send size={13} aria-hidden="true" />
                  <span>{postingNote ? 'Posting...' : 'Add Note'}</span>
                </button>
              </div>
            </form>
          </section>
        </div>

        <div className="drawer-footer">
          <button
            type="button"
            className="btn btn-danger"
            onClick={handleDelete}
            disabled={deleting}
          >
            <Trash2 size={14} aria-hidden="true" />
            <span>{deleting ? 'Deleting...' : 'Delete Task'}</span>
          </button>

          <div style={{ display: 'flex', gap: 8 }}>
            <button type="button" className="btn" onClick={onClose}>
              Cancel
            </button>
            <button
              type="submit"
              form="task-edit-form"
              className="btn btn-primary"
              disabled={saving}
            >
              {saving ? 'Saving...' : 'Save Changes'}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
